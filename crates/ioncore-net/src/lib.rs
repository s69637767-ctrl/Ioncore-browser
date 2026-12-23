//! DoH-only Rust networking. Cloneable resolver handles share Hickory's bounded
//! cache; lookups run on the caller's Tokio I/O runtime. No system DNS bootstrap.
//! OS/Chromium enforcement is a separate deployment boundary (see docs/network.md).

use hickory_resolver::{
    ConnectionProvider, PoolContext, Resolver,
    config::{ConnectionConfig, NameServerConfig, ProtocolConfig, ResolveHosts, ResolverConfig},
    net::runtime::TokioRuntimeProvider,
};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::{
    net::{TcpStream, UdpSocket},
    sync::Semaphore,
};

mod https;
pub use https::{HttpsClient, validate_endpoint};

#[cfg(feature = "cef-doh")]
mod cef;
#[cfg(feature = "cef-doh")]
pub use cef::install_doh_hook;

const DNS_PATH: &str = "/dns-query";
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("invalid DoH endpoint: {0}")]
    Endpoint(&'static str),
    #[error("DNS lookup failed: {0}")]
    Dns(#[from] hickory_resolver::net::NetError),
    #[error("network I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("outbound destination is blocked by network policy")]
    Blocked,
    #[error("DNS concurrency limit reached")]
    Busy,
    #[error("invalid or local DNS name")]
    InvalidName,
    #[error("DoH lookup timed out")]
    Timeout,
    #[error("DoH returned no IP addresses")]
    NoAddresses,
    #[error("HTTPS URL rejected: {0}")]
    Url(&'static str),
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("HTTP response error: {0}")]
    Http(String),
    #[error("endpoint returned HTTP status {0}")]
    Status(u16),
}

/// Bootstrap addresses must be provisioned by trusted configuration, never by
/// resolving `tls_name` through libc. TLS certificate/hostname checks stay on.
#[derive(Clone, Debug)]
pub struct DohEndpoint {
    addresses: Vec<IpAddr>,
    tls_name: Arc<str>,
}

impl DohEndpoint {
    pub fn provisioned() -> Result<Self, NetError> {
        Self::new("cloudflare-dns.com", vec![Ipv4Addr::new(1, 1, 1, 1).into()])
    }

    pub fn new(tls_name: &str, addresses: Vec<IpAddr>) -> Result<Self, NetError> {
        if addresses.is_empty()
            || addresses.len() > 8
            || addresses
                .iter()
                .map(IpAddr::to_canonical)
                .any(|ip| ip.is_unspecified() || ip.is_multicast() || ip == Ipv4Addr::BROADCAST)
        {
            return Err(NetError::Endpoint("supply 1..=8 unicast bootstrap IPs"));
        }
        if tls_name.len() > 253
            || tls_name.parse::<IpAddr>().is_ok()
            || !tls_name.contains('.')
            || tls_name.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err(NetError::Endpoint("TLS name must be an ASCII DNS hostname"));
        }
        Ok(Self {
            addresses,
            tls_name: Arc::from(tls_name),
        })
    }

    fn config(&self) -> ResolverConfig {
        ResolverConfig::from_name_servers(
            self.addresses
                .iter()
                .map(|ip| {
                    NameServerConfig::https(*ip, self.tls_name.clone(), Some(Arc::from(DNS_PATH)))
                })
                .collect(),
        )
    }
}

#[derive(Clone)]
struct HttpsOnly {
    endpoint: DohEndpoint,
    port: u16,
    runtime: TokioRuntimeProvider,
}

impl HttpsOnly {
    fn permits(&self, ip: IpAddr, config: &ConnectionConfig) -> bool {
        self.endpoint.addresses.contains(&ip)
            && config.port == self.port
            && matches!(&config.protocol, ProtocolConfig::Https { server_name, path }
                if server_name == &self.endpoint.tls_name && path.as_ref() == DNS_PATH)
    }
}

impl ConnectionProvider for HttpsOnly {
    type Conn = <TokioRuntimeProvider as ConnectionProvider>::Conn;
    type FutureConn = <TokioRuntimeProvider as ConnectionProvider>::FutureConn;
    type RuntimeProvider = TokioRuntimeProvider;

    fn new_connection(
        &self,
        ip: IpAddr,
        config: &ConnectionConfig,
        context: &PoolContext,
    ) -> Result<Self::FutureConn, hickory_resolver::net::NetError> {
        if !self.permits(ip, config) {
            return Err("DoH transport policy rejected the connection".into());
        }
        self.runtime.new_connection(ip, config, context)
    }

    fn runtime_provider(&self) -> &Self::RuntimeProvider {
        &self.runtime
    }
}

#[derive(Clone)]
pub struct DohResolver {
    inner: Resolver<HttpsOnly>,
    permits: Arc<Semaphore>,
}

impl DohResolver {
    pub fn new(endpoint: DohEndpoint) -> Result<Self, NetError> {
        let builder = Self::builder(endpoint, 443);
        Self::build(builder)
    }

    fn builder(endpoint: DohEndpoint, port: u16) -> hickory_resolver::ResolverBuilder<HttpsOnly> {
        let mut config = endpoint.config();
        for server in &mut config.name_servers {
            server.connections[0].port = port;
        }
        let provider = HttpsOnly {
            endpoint,
            port,
            runtime: TokioRuntimeProvider::default(),
        };
        let mut builder = Resolver::builder_with_config(config, provider);
        let options = builder.options_mut();
        options.use_hosts_file = ResolveHosts::Never;
        options.try_tcp_on_error = false;
        options.timeout = Duration::from_secs(3);
        options.attempts = 1;
        options.cache_size = 256;
        builder
    }

    fn build(builder: hickory_resolver::ResolverBuilder<HttpsOnly>) -> Result<Self, NetError> {
        Ok(Self {
            inner: builder.build()?,
            permits: Arc::new(Semaphore::new(32)),
        })
    }

    pub async fn lookup(&self, name: &str) -> Result<Vec<IpAddr>, NetError> {
        STATS.queries.fetch_add(1, Ordering::Relaxed);
        if let Ok(ip) = name.parse::<IpAddr>() {
            STATS.answers.fetch_add(1, Ordering::Relaxed);
            return Ok(vec![ip]);
        }
        let name = match absolute_name(name) {
            Ok(name) => name,
            Err(error) => {
                STATS.failures.fetch_add(1, Ordering::Relaxed);
                return Err(error);
            }
        };
        let _permit = self.permits.try_acquire().map_err(|_| NetError::Busy)?;
        let answer =
            match tokio::time::timeout(LOOKUP_TIMEOUT, self.inner.lookup_ip(name.as_str())).await {
                Ok(answer) => answer,
                Err(_) => {
                    STATS.failures.fetch_add(1, Ordering::Relaxed);
                    return Err(NetError::Timeout);
                }
            }
            .inspect_err(|_| {
                STATS.failures.fetch_add(1, Ordering::Relaxed);
            })?;
        let addresses: Vec<_> = answer.iter().collect();
        if addresses.is_empty() {
            STATS.failures.fetch_add(1, Ordering::Relaxed);
            return Err(NetError::NoAddresses);
        }
        STATS.answers.fetch_add(1, Ordering::Relaxed);
        Ok(addresses)
    }
}

/// Process-global DoH resolver counters for the diagnostics overlay.
pub struct DohStats {
    pub queries: u64,
    pub answers: u64,
    pub failures: u64,
}

static STATS: Stats = Stats {
    queries: AtomicU64::new(0),
    answers: AtomicU64::new(0),
    failures: AtomicU64::new(0),
};

struct Stats {
    queries: AtomicU64,
    answers: AtomicU64,
    failures: AtomicU64,
}

/// Snapshots the DoH resolver counters (queries, answered, failed).
pub fn doh_stats() -> DohStats {
    DohStats {
        queries: STATS.queries.load(Ordering::Relaxed),
        answers: STATS.answers.load(Ordering::Relaxed),
        failures: STATS.failures.load(Ordering::Relaxed),
    }
}

fn absolute_name(name: &str) -> Result<String, NetError> {
    if name.len() > 1024 {
        return Err(NetError::InvalidName);
    }
    let ascii = idna::domain_to_ascii_strict(name.strip_suffix('.').unwrap_or(name))
        .map_err(|_| NetError::InvalidName)?;
    if !ascii.contains('.')
        || ascii.ends_with(".local")
        || ascii.ends_with(".localhost")
        || ascii.ends_with(".onion")
        || ascii.parse::<IpAddr>().is_ok()
    {
        return Err(NetError::InvalidName);
    }
    Ok(format!("{ascii}."))
}

/// Shared policy for Rust sockets and deployment rules. WebRTC itself must be
/// disabled in the Chromium integration: port lists cannot identify TURN on 443.
pub struct EgressPolicy;
impl EgressPolicy {
    pub fn check(destination: SocketAddr) -> Result<(), NetError> {
        if matches!(
            destination.port(),
            53 | 3478 | 5349 | 5353 | 5355 | 19302..=19309
        ) {
            return Err(NetError::Blocked);
        }
        Ok(())
    }

    pub async fn connect_tcp(destination: SocketAddr) -> Result<TcpStream, NetError> {
        Self::check(destination)?;
        Ok(TcpStream::connect(destination).await?)
    }

    /// Connected UDP limits send/receive to the checked peer. The raw socket is
    /// intentionally private so callers cannot bypass the policy with send_to.
    pub async fn connect_udp(destination: SocketAddr) -> Result<DatagramPeer, NetError> {
        Self::check(destination)?;
        let bind = if destination.is_ipv4() {
            SocketAddr::from(([0; 4], 0))
        } else {
            SocketAddr::from(([0; 8], 0))
        };
        let socket = UdpSocket::bind(bind).await?;
        socket.connect(destination).await?;
        Ok(DatagramPeer(socket))
    }
}

pub struct DatagramPeer(UdpSocket);
impl DatagramPeer {
    pub async fn send(&self, data: &[u8]) -> Result<usize, NetError> {
        Ok(self.0.send(data).await?)
    }
    pub async fn recv(&self, data: &mut [u8]) -> Result<usize, NetError> {
        Ok(self.0.recv(data).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod doh;

    #[test]
    fn only_https_without_system_bootstrap() -> Result<(), Box<dyn std::error::Error>> {
        let endpoint = DohEndpoint::new(
            "cloudflare-dns.com",
            vec!["1.1.1.1".parse()?, "2606:4700:4700::1111".parse()?],
        )?;
        let config = endpoint.config();
        assert!(config.domain.is_none() && config.search.is_empty());
        for server in config.name_servers {
            assert_eq!(server.connections.len(), 1);
            assert!(matches!(
                server.connections[0].protocol,
                ProtocolConfig::Https { .. }
            ));
            assert_eq!(server.connections[0].port, 443);
        }
        assert!(DohEndpoint::new("https://resolver.test", vec!["127.0.0.1".parse()?]).is_err());
        assert!(DohEndpoint::new("resolver.test", vec![]).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn blocked_sockets_fail_before_io() -> Result<(), Box<dyn std::error::Error>> {
        for ip in ["127.0.0.1", "::1"] {
            for port in [53, 3478, 5349, 5353, 5355, 19302, 19309] {
                let address = SocketAddr::new(ip.parse()?, port);
                assert!(matches!(
                    EgressPolicy::connect_tcp(address).await,
                    Err(NetError::Blocked)
                ));
                assert!(matches!(
                    EgressPolicy::connect_udp(address).await,
                    Err(NetError::Blocked)
                ));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn failed_https_does_not_fall_back_to_plaintext() -> Result<(), Box<dyn std::error::Error>>
    {
        use tokio::{io::AsyncReadExt, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = DohEndpoint::new("resolver.test", vec![listener.local_addr()?.ip()])?;
        let resolver = DohResolver::build(DohResolver::builder(
            endpoint,
            listener.local_addr()?.port(),
        ))?;
        let server = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await?;
            let mut header = [0; 3];
            connection.read_exact(&mut header).await?;
            // TLS handshake record, TLS record legacy version 3.x.
            assert_eq!(header[0], 22);
            assert_eq!(header[1], 3);
            Ok::<_, std::io::Error>(())
        });
        assert!(
            tokio::time::timeout(Duration::from_secs(10), resolver.lookup("example.test."))
                .await?
                .is_err()
        );
        tokio::time::timeout(Duration::from_secs(5), server).await???;
        Ok(())
    }
}

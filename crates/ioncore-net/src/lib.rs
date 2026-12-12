//! DoH-only Rust networking. Cloneable resolver handles share Hickory's bounded
//! cache; lookups run on the caller's Tokio I/O runtime. No system DNS bootstrap.
//! OS/Chromium enforcement is a separate deployment boundary (see docs/network.md).

use hickory_resolver::{
    Resolver,
    config::{NameServerConfig, ResolveHosts, ResolverConfig},
    net::runtime::TokioRuntimeProvider,
};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpStream, UdpSocket},
    sync::Semaphore,
};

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
}

/// Bootstrap addresses must be provisioned by trusted configuration, never by
/// resolving `tls_name` through libc. TLS certificate/hostname checks stay on.
#[derive(Clone, Debug)]
pub struct DohEndpoint {
    addresses: Vec<IpAddr>,
    tls_name: Arc<str>,
}

impl DohEndpoint {
    pub fn new(tls_name: &str, addresses: Vec<IpAddr>) -> Result<Self, NetError> {
        if addresses.is_empty()
            || addresses.len() > 8
            || addresses
                .iter()
                .any(|ip| ip.is_unspecified() || ip.is_multicast())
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
                    NameServerConfig::https(
                        *ip,
                        self.tls_name.clone(),
                        Some(Arc::from("/dns-query")),
                    )
                })
                .collect(),
        )
    }
}

#[derive(Clone)]
pub struct DohResolver {
    inner: Resolver<TokioRuntimeProvider>,
    permits: Arc<Semaphore>,
}

impl DohResolver {
    pub fn new(endpoint: DohEndpoint) -> Result<Self, NetError> {
        Self::from_config(endpoint.config())
    }

    fn from_config(config: ResolverConfig) -> Result<Self, NetError> {
        let mut builder = Resolver::builder_with_config(config, TokioRuntimeProvider::default());
        let options = builder.options_mut();
        options.use_hosts_file = ResolveHosts::Never;
        options.try_tcp_on_error = false;
        options.timeout = Duration::from_secs(3);
        options.attempts = 1;
        options.cache_size = 256;
        Ok(Self {
            inner: builder.build()?,
            permits: Arc::new(Semaphore::new(32)),
        })
    }

    pub async fn lookup(&self, name: &str) -> Result<Vec<IpAddr>, NetError> {
        let _permit = self.permits.try_acquire().map_err(|_| NetError::Busy)?;
        Ok(self.inner.lookup_ip(name).await?.iter().collect())
    }
}

/// Shared policy for Rust sockets and deployment rules. WebRTC itself must be
/// disabled in the Chromium integration: port lists cannot identify TURN on 443.
pub struct EgressPolicy;
impl EgressPolicy {
    pub fn check(destination: SocketAddr) -> Result<(), NetError> {
        if matches!(destination.port(), 53 | 3478 | 5349 | 19302..=19309) {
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
            "0.0.0.0:0"
        } else {
            "[::]:0"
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
    use hickory_resolver::config::ProtocolConfig;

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
            for port in [53, 3478, 5349, 19302, 19309] {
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
        let mut config = DohEndpoint::new("resolver.test", vec!["127.0.0.1".parse()?])?.config();
        config.name_servers[0].connections[0].port = listener.local_addr()?.port();
        let resolver = DohResolver::from_config(config)?;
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

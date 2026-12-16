//! Strict HTTPS POST client: endpoints are resolved through the configured DoH
//! resolver, connected by IP with TLS SNI/hostname verification, and never fall
//! back to system DNS, plaintext or redirects. Intended for JSON API calls.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::TlsConnector;
use url::{Host, Url};

use super::{DohResolver, EgressPolicy, NetError};

const MAX_ENDPOINT_BYTES: usize = 2048;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct HttpsClient {
    resolver: DohResolver,
    tls: Arc<ClientConfig>,
}

struct Endpoint {
    host: String,
    port: u16,
    host_header: String,
    path: String,
}

fn parse_endpoint(endpoint: &str) -> Result<Endpoint, NetError> {
    if endpoint.len() > MAX_ENDPOINT_BYTES || endpoint.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(NetError::Url(
            "endpoint is too long or contains control bytes",
        ));
    }
    let url = Url::parse(endpoint).map_err(|_| NetError::Url("invalid endpoint URL"))?;
    if url.scheme() != "https" {
        return Err(NetError::Url("only https endpoints are allowed"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(NetError::Url("endpoint credentials are not allowed"));
    }
    if url.fragment().is_some() {
        return Err(NetError::Url("endpoint fragment is not allowed"));
    }
    let host = match url.host().ok_or(NetError::Url("endpoint has no host"))? {
        Host::Domain(domain) => domain.to_owned(),
        Host::Ipv4(address) => address.to_string(),
        Host::Ipv6(address) => address.to_string(),
    };
    if host.is_empty() || host.len() > 253 {
        return Err(NetError::Url("endpoint host is out of bounds"));
    }
    let port = url
        .port_or_known_default()
        .ok_or(NetError::Url("endpoint has no port"))?;
    if port == 0 {
        return Err(NetError::Url("endpoint port is invalid"));
    }
    let host_header = if host.contains(':') {
        format!("[{host}]:{port}")
    } else if port == 443 {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let mut path = url.path().to_owned();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    Ok(Endpoint {
        host,
        port,
        host_header,
        path,
    })
}

fn build_request(
    endpoint: &Endpoint,
    bearer: Option<&str>,
    body: &str,
) -> Result<Vec<u8>, NetError> {
    if body.len() > MAX_REQUEST_BYTES {
        return Err(NetError::Http("request body exceeds limit".into()));
    }
    if let Some(token) = bearer
        && (token.is_empty() || token.len() > 8192 || token.bytes().any(|b| b < 0x20 || b == 0x7f))
    {
        return Err(NetError::Http("invalid authorization token".into()));
    }
    let mut request = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ioncore/0.1\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        endpoint.path,
        endpoint.host_header,
        body.len()
    );
    if let Some(token) = bearer {
        request.push_str("Authorization: Bearer ");
        request.push_str(token);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    let mut bytes = request.into_bytes();
    bytes.extend_from_slice(body.as_bytes());
    Ok(bytes)
}

fn find_headers(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|window| window == b"\r\n\r\n")
}

struct ResponseHead {
    status: u16,
    content_length: Option<usize>,
    chunked: bool,
}

fn parse_head(bytes: &[u8]) -> Result<ResponseHead, NetError> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| NetError::Http("non-UTF-8 headers".into()))?;
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| NetError::Http("missing status line".into()))?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") {
        return Err(NetError::Http("unsupported HTTP version".into()));
    }
    let status = parts
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| NetError::Http("invalid HTTP status".into()))?;
    let mut content_length = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        match name.as_str() {
            "content-length" => {
                let length = value
                    .parse::<usize>()
                    .map_err(|_| NetError::Http("invalid Content-Length".into()))?;
                if content_length.is_some_and(|current| current != length) {
                    return Err(NetError::Http("conflicting Content-Length".into()));
                }
                content_length = Some(length);
            }
            "transfer-encoding" => {
                chunked = value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("chunked"));
            }
            _ => {}
        }
    }
    if chunked && content_length.is_some() {
        return Err(NetError::Http(
            "both chunked and Content-Length encoding".into(),
        ));
    }
    Ok(ResponseHead {
        status,
        content_length,
        chunked,
    })
}

enum ChunkState {
    NeedMore,
    Chunk {
        consumed: usize,
        data: Vec<u8>,
        last: bool,
    },
}

fn parse_chunk(data: &[u8]) -> Result<ChunkState, NetError> {
    let Some(line_end) = data.windows(2).position(|window| window == b"\r\n") else {
        return Ok(ChunkState::NeedMore);
    };
    let line = std::str::from_utf8(&data[..line_end])
        .map_err(|_| NetError::Http("invalid chunk size line".into()))?;
    let size_text = line.split(';').next().unwrap_or("").trim();
    if size_text.is_empty() || size_text.len() > 16 {
        return Err(NetError::Http("invalid chunk size".into()));
    }
    let size = usize::from_str_radix(size_text, 16)
        .map_err(|_| NetError::Http("invalid chunk size".into()))?;
    let body_start = line_end + 2;
    if size == 0 {
        if data.len() < body_start + 2 {
            return Ok(ChunkState::NeedMore);
        }
        if &data[body_start..body_start + 2] != b"\r\n" {
            return Err(NetError::Http("invalid final chunk".into()));
        }
        return Ok(ChunkState::Chunk {
            consumed: body_start + 2,
            data: Vec::new(),
            last: true,
        });
    }
    if size > MAX_RESPONSE_BYTES {
        return Err(NetError::Http("chunk exceeds response limit".into()));
    }
    let body_end = body_start
        .checked_add(size)
        .ok_or_else(|| NetError::Http("chunk length overflow".into()))?;
    if data.len() < body_end + 2 {
        return Ok(ChunkState::NeedMore);
    }
    if &data[body_end..body_end + 2] != b"\r\n" {
        return Err(NetError::Http("chunk terminator is missing".into()));
    }
    Ok(ChunkState::Chunk {
        consumed: body_end + 2,
        data: data[body_start..body_end].to_vec(),
        last: false,
    })
}

async fn read_response<S: AsyncRead + Unpin>(
    stream: &mut S,
    max_response: usize,
) -> Result<Vec<u8>, NetError> {
    let mut raw = Vec::new();
    let head_len;
    loop {
        if let Some(position) = find_headers(&raw) {
            head_len = position;
            break;
        }
        if raw.len() >= MAX_HEADER_BYTES {
            return Err(NetError::Http("response headers exceed limit".into()));
        }
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err(NetError::Http("connection closed before headers".into()));
        }
        raw.extend_from_slice(&chunk[..read]);
    }
    let head = parse_head(&raw[..head_len])?;
    if !(200..=299).contains(&head.status) {
        return Err(NetError::Http(format!(
            "endpoint returned HTTP status {}",
            head.status
        )));
    }
    let mut body = raw.split_off(head_len + 4);
    if let Some(length) = head.content_length {
        if length > max_response {
            return Err(NetError::Http("response exceeds limit".into()));
        }
        while body.len() < length {
            let mut chunk = [0u8; 4096];
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                return Err(NetError::Http("connection closed before body".into()));
            }
            body.extend_from_slice(&chunk[..read]);
            if body.len() > max_response {
                return Err(NetError::Http("response exceeds limit".into()));
            }
        }
        body.truncate(length);
        return Ok(body);
    }
    if head.chunked {
        let mut cursor = 0usize;
        let mut out = Vec::new();
        loop {
            match parse_chunk(&body[cursor..])? {
                ChunkState::NeedMore => {
                    if body.len() - cursor > max_response + 64 * 1024 {
                        return Err(NetError::Http("chunked response exceeds limit".into()));
                    }
                    let mut chunk = [0u8; 4096];
                    let read = stream.read(&mut chunk).await?;
                    if read == 0 {
                        return Err(NetError::Http(
                            "connection closed inside chunked body".into(),
                        ));
                    }
                    body.extend_from_slice(&chunk[..read]);
                }
                ChunkState::Chunk {
                    consumed,
                    data,
                    last,
                } => {
                    cursor += consumed;
                    if last {
                        return Ok(out);
                    }
                    if out.len() + data.len() > max_response {
                        return Err(NetError::Http("response exceeds limit".into()));
                    }
                    out.extend_from_slice(&data);
                }
            }
        }
    }
    while body.len() <= max_response {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Err(NetError::Http("response exceeds limit".into()))
}

impl HttpsClient {
    pub fn new(resolver: DohResolver) -> Result<Self, NetError> {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        Self::with_roots(resolver, roots)
    }

    fn with_roots(resolver: DohResolver, roots: RootCertStore) -> Result<Self, NetError> {
        let provider = hickory_resolver::TlsConfig::new()?
            .config
            .crypto_provider()
            .clone();
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| NetError::Tls(error.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            resolver,
            tls: Arc::new(config),
        })
    }

    async fn post_inner(
        &self,
        endpoint: &Endpoint,
        bearer: Option<&str>,
        body: &str,
        max_response: usize,
    ) -> Result<String, NetError> {
        let request = build_request(endpoint, bearer, body)?;
        let addresses = self.resolver.lookup(&endpoint.host).await?;
        let mut last_error = None;
        let mut stream = None;
        for address in addresses {
            let destination = SocketAddr::new(address, endpoint.port);
            if let Err(error) = EgressPolicy::check(destination) {
                last_error = Some(error);
                continue;
            }
            match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(destination)).await {
                Ok(Ok(connection)) => {
                    stream = Some(connection);
                    break;
                }
                Ok(Err(error)) => last_error = Some(NetError::Io(error)),
                Err(_) => last_error = Some(NetError::Http("TCP connect timed out".into())),
            }
        }
        let Some(stream) = stream else {
            return Err(last_error.unwrap_or(NetError::NoAddresses));
        };
        let server_name = ServerName::try_from(endpoint.host.clone())
            .map_err(|_| NetError::Url("endpoint host is not a valid TLS name"))?;
        let connector = TlsConnector::from(self.tls.clone());
        let mut tls = connector
            .connect(server_name, stream)
            .await
            .map_err(|error| NetError::Tls(error.to_string()))?;
        tls.write_all(&request).await?;
        tls.flush().await?;
        let response = read_response(&mut tls, max_response).await?;
        String::from_utf8(response)
            .map_err(|_| NetError::Http("response body is not valid UTF-8".into()))
    }

    /// POST a JSON body and return the UTF-8 response body. No redirects are
    /// followed and only 2xx responses are accepted.
    pub async fn post_json(
        &self,
        endpoint: &str,
        bearer: Option<&str>,
        body: &str,
        max_response: usize,
    ) -> Result<String, NetError> {
        if !(1..=MAX_RESPONSE_BYTES).contains(&max_response) {
            return Err(NetError::Http("response limit is out of bounds".into()));
        }
        let endpoint = parse_endpoint(endpoint)?;
        tokio::time::timeout(
            REQUEST_TIMEOUT,
            self.post_inner(&endpoint, bearer, body, max_response),
        )
        .await
        .map_err(|_| NetError::Http("request timed out".into()))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_resolver::proto::{
        op::Message,
        rr::{RData, Record, RecordType},
    };
    use rustls::{RootCertStore, ServerConfig, pki_types::PrivatePkcs8KeyDer};
    use std::net::{IpAddr, Ipv4Addr};
    use tokio::{net::TcpListener, task::JoinSet};
    use tokio_rustls::{TlsAcceptor, rustls::ClientConfig};

    type Error = Box<dyn std::error::Error + Send + Sync>;

    #[test]
    fn endpoint_and_request_validation_is_strict() -> Result<(), Error> {
        let endpoint = parse_endpoint("https://api.example.com/v1/chat?q=1")?;
        assert_eq!(endpoint.host, "api.example.com");
        assert_eq!(endpoint.port, 443);
        assert_eq!(endpoint.host_header, "api.example.com");
        assert_eq!(endpoint.path, "/v1/chat?q=1");
        for invalid in [
            "http://api.example.com/v1",
            "https://user:pass@api.example.com/v1",
            "https://api.example.com/v1#frag",
            "not a url",
            "https://api.example.com/a\nb",
        ] {
            assert!(
                matches!(parse_endpoint(invalid), Err(NetError::Url(_))),
                "{invalid}"
            );
        }
        let request = build_request(&endpoint, Some("token"), "{\"a\":1}")?;
        let text = std::str::from_utf8(&request)?;
        assert!(text.starts_with("POST /v1/chat?q=1 HTTP/1.1\r\n"));
        assert!(text.contains("Authorization: Bearer token\r\n"));
        assert!(text.ends_with("\r\n\r\n{\"a\":1}"));
        assert!(matches!(
            build_request(&endpoint, Some("bad\r\n"), "{}"),
            Err(NetError::Http(_))
        ));
        assert!(matches!(parse_chunk(b"zz\r\n"), Err(NetError::Http(_))));
        assert!(matches!(parse_chunk(b"4\r\nabc"), Ok(ChunkState::NeedMore)));
        assert!(matches!(
            parse_chunk(b"3\r\nabc\r\n"),
            Ok(ChunkState::Chunk { consumed: 8, ref data, last: false }) if data == b"abc"
        ));
        Ok(())
    }

    async fn tls_acceptor_and_roots(name: &str) -> Result<(TlsAcceptor, RootCertStore), Error> {
        let identity = rcgen::generate_simple_self_signed(vec![name.to_owned()])?;
        let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
        let certificate = identity.cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(certificate.clone())?;
        let provider = hickory_resolver::TlsConfig::new()?
            .config
            .crypto_provider()
            .clone();
        let mut server = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key.into())?;
        server.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok((TlsAcceptor::from(Arc::new(server)), roots))
    }

    async fn serve_doh(
        socket: TcpStream,
        tls: TlsAcceptor,
        lookup_ip: IpAddr,
    ) -> Result<(), Error> {
        let stream = tls.accept(socket).await?;
        let mut conn = h2::server::handshake(stream).await?;
        while let Some(request) = conn.accept().await {
            let (request, mut reply) = request?;
            let mut body = request.into_body();
            let mut data = Vec::new();
            while let Some(chunk) = body.data().await {
                data.extend_from_slice(&chunk?);
            }
            let request = Message::from_vec(&data)?;
            let query = request.queries.first().ok_or("missing query")?;
            let mut response = Message::response(request.metadata.id, request.metadata.op_code);
            response.metadata.recursion_available = true;
            response.add_query(query.clone());
            if query.query_type == RecordType::A {
                response.add_answer(Record::from_rdata(
                    query.name.clone(),
                    60,
                    RData::from(lookup_ip),
                ));
            }
            let headers = http::Response::builder()
                .header("content-type", "application/dns-message")
                .body(())?;
            reply
                .send_response(headers, false)?
                .send_data(bytes::Bytes::from(response.to_vec()?), true)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn posts_through_doh_with_sni_and_reads_chunked_response() -> Result<(), Error> {
        let doh_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let doh_addr = doh_listener.local_addr()?;
        let (doh_tls, doh_roots) = tls_acceptor_and_roots("resolver.test").await?;
        let doh_task = tokio::spawn(async move {
            loop {
                let (socket, _) = doh_listener.accept().await?;
                let tls = doh_tls.clone();
                tokio::spawn(async move {
                    let _ = serve_doh(socket, tls, Ipv4Addr::LOCALHOST.into()).await;
                });
            }
            #[allow(unreachable_code)]
            Ok::<_, Error>(())
        });
        let doh_endpoint = super::super::DohEndpoint::new("resolver.test", vec![doh_addr.ip()])?;
        let doh_provider = hickory_resolver::TlsConfig::new()?
            .config
            .crypto_provider()
            .clone();
        let doh_client = ClientConfig::builder_with_provider(doh_provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(doh_roots)
            .with_no_client_auth();
        let builder =
            DohResolver::builder(doh_endpoint, doh_addr.port()).with_tls_config(doh_client);
        let resolver = DohResolver::build(builder)?;

        let api_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let api_addr = api_listener.local_addr()?;
        let (api_tls, api_roots) = tls_acceptor_and_roots("api.test").await?;
        let api_task = tokio::spawn(async move {
            let (socket, _) = api_listener.accept().await?;
            let stream = api_tls.accept(socket).await?;
            assert_eq!(stream.get_ref().1.server_name(), Some("api.test"));
            let mut stream = stream;
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            let head_end = loop {
                let read = stream.read(&mut chunk).await?;
                assert!(read > 0);
                request.extend_from_slice(&chunk[..read]);
                if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
            };
            let head = std::str::from_utf8(&request[..head_end])?.to_owned();
            assert!(head.starts_with("POST /v1/chat HTTP/1.1\r\n"));
            assert!(head.contains("Host: api.test:"));
            assert!(head.contains("Authorization: Bearer secret"));
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .ok_or("missing length")?
                .parse()?;
            let mut body = request[head_end + 4..].to_vec();
            while body.len() < length {
                let read = stream.read(&mut chunk).await?;
                assert!(read > 0);
                body.extend_from_slice(&chunk[..read]);
            }
            assert_eq!(&body[..length], b"{\"model\":\"test\"}");
            let response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\n{\"ok\r\n4\r\n\":1}\r\n0\r\n\r\n";
            stream.write_all(response).await?;
            stream.flush().await?;
            Ok::<_, Error>(())
        });
        let client = HttpsClient::with_roots(resolver, api_roots)?;
        let response = client
            .post_json(
                &format!("https://api.test:{}/v1/chat", api_addr.port()),
                Some("secret"),
                "{\"model\":\"test\"}",
                1024,
            )
            .await?;
        assert_eq!(response, "{\"ok\":1}");
        tokio::time::timeout(Duration::from_secs(5), api_task).await???;
        doh_task.abort();
        Ok(())
    }

    #[tokio::test]
    async fn wrong_tls_name_fails_closed() -> Result<(), Error> {
        let doh_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let doh_addr = doh_listener.local_addr()?;
        let (doh_tls, doh_roots) = tls_acceptor_and_roots("resolver.test").await?;
        let doh_task = tokio::spawn(async move {
            loop {
                let (socket, _) = doh_listener.accept().await?;
                let tls = doh_tls.clone();
                tokio::spawn(async move {
                    let _ = serve_doh(socket, tls, Ipv4Addr::LOCALHOST.into()).await;
                });
            }
            #[allow(unreachable_code)]
            Ok::<_, Error>(())
        });
        let doh_endpoint = super::super::DohEndpoint::new("resolver.test", vec![doh_addr.ip()])?;
        let doh_provider = hickory_resolver::TlsConfig::new()?
            .config
            .crypto_provider()
            .clone();
        let doh_client = ClientConfig::builder_with_provider(doh_provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(doh_roots)
            .with_no_client_auth();
        let resolver = DohResolver::build(
            DohResolver::builder(doh_endpoint, doh_addr.port()).with_tls_config(doh_client),
        )?;

        let api_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let api_addr = api_listener.local_addr()?;
        let (api_tls, api_roots) = tls_acceptor_and_roots("other.test").await?;
        let mut connections = JoinSet::new();
        let post = client_post(HttpsClient::with_roots(resolver, api_roots)?, api_addr);
        tokio::pin!(post);
        let result = loop {
            tokio::select! {
                accepted = api_listener.accept() => {
                    let (socket, _) = accepted?;
                    let tls = api_tls.clone();
                    connections.spawn(async move {
                        let _ = tls.accept(socket).await;
                    });
                }
                Some(done) = connections.join_next(), if !connections.is_empty() => {
                    let _ = done;
                }
                result = &mut post => break result,
            }
        };
        assert!(result.is_err());
        doh_task.abort();
        Ok(())
    }

    async fn client_post(client: HttpsClient, api_addr: SocketAddr) -> Result<String, NetError> {
        client
            .post_json(
                &format!("https://api.test:{}/v1/chat", api_addr.port()),
                None,
                "{}",
                1024,
            )
            .await
    }

    #[tokio::test]
    async fn reads_content_length_and_rejects_http_errors() -> Result<(), Error> {
        use tokio::io::duplex;
        let (mut client, mut server) = duplex(1024);
        let writer = tokio::spawn(async move {
            server
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhelloextra")
                .await
        });
        let body = read_response(&mut client, 16).await?;
        assert_eq!(body, b"hello");
        writer.await??;

        let (mut client, mut server) = duplex(1024);
        let writer = tokio::spawn(async move {
            server
                .write_all(b"HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n")
                .await
        });
        assert!(matches!(
            read_response(&mut client, 16).await,
            Err(NetError::Http(_))
        ));
        writer.await??;
        Ok(())
    }
}

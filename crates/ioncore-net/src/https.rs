//! Strict HTTPS POST client: endpoints are resolved through the configured DoH
//! resolver, connected by IP with TLS SNI/hostname verification, and never fall
//! back to system DNS, plaintext or redirects. Intended for JSON API calls.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::TlsConnector;
use url::{Host, Url};

use super::{DohResolver, EgressPolicy, NetError};

const MAX_ENDPOINT_BYTES: usize = 2048;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Absolute cap for streamed GET downloads; callers may choose a lower limit.
const MAX_DOWNLOAD_BYTES: usize = 512 * 1024 * 1024;
const MAX_REDIRECTS: usize = 3;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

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
    tls: bool,
}

/// Validates an endpoint URL under the shared HTTPS/loopback-HTTP policy.
pub fn validate_endpoint(endpoint: &str) -> Result<(), NetError> {
    parse_endpoint(endpoint).map(|_| ())
}

fn parse_endpoint(endpoint: &str) -> Result<Endpoint, NetError> {
    if endpoint.len() > MAX_ENDPOINT_BYTES || endpoint.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(NetError::Url(
            "endpoint is too long or contains control bytes",
        ));
    }
    let url = Url::parse(endpoint).map_err(|_| NetError::Url("invalid endpoint URL"))?;
    let tls = match url.scheme() {
        "https" => true,
        "http" => false,
        _ => return Err(NetError::Url("only https endpoints are allowed")),
    };
    if !url.username().is_empty() || url.password().is_some() {
        return Err(NetError::Url("endpoint credentials are not allowed"));
    }
    if url.fragment().is_some() {
        return Err(NetError::Url("endpoint fragment is not allowed"));
    }
    if !tls {
        let loopback = match url.host() {
            Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
            Some(Host::Ipv4(address)) => address.is_loopback(),
            Some(Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        };
        if !loopback {
            return Err(NetError::Url(
                "plaintext HTTP is only allowed for loopback endpoints",
            ));
        }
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
    } else if (tls && port == 443) || (!tls && port == 80) {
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
        tls,
    })
}

fn local_addresses(host: &str) -> Result<Vec<IpAddr>, NetError> {
    if let Ok(address) = host.parse::<IpAddr>() {
        if !address.is_loopback() {
            return Err(NetError::Url(
                "plaintext HTTP is only allowed for loopback endpoints",
            ));
        }
        return Ok(vec![address]);
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(vec![
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ]);
    }
    Err(NetError::Url(
        "plaintext HTTP is only allowed for loopback endpoints",
    ))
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
    location: Option<String>,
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
    let mut location = None;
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
            "location" if value.len() <= MAX_ENDPOINT_BYTES => {
                location = Some(value.to_owned());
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
        location,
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

fn build_get_request(endpoint: &Endpoint) -> Vec<u8> {
    format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ioncore/0.1\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n",
        endpoint.path, endpoint.host_header
    )
    .into_bytes()
}

/// Reads the response head and any body bytes that arrived with it. No status
/// validation: redirect handling and streaming decide what is acceptable.
async fn fetch_head<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<(ResponseHead, Vec<u8>), NetError> {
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
    Ok((head, raw.split_off(head_len + 4)))
}

fn emit(
    sink: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    total: &mut u64,
    max_response: usize,
    data: &[u8],
) -> Result<(), NetError> {
    if data.is_empty() {
        return Ok(());
    }
    *total += data.len() as u64;
    if *total > max_response as u64 {
        return Err(NetError::Http("response exceeds limit".into()));
    }
    sink(data).map_err(|_| NetError::Http("response sink failed".into()))
}

/// Streams a 2xx body to `sink` and returns the byte count. Content-Length,
/// chunked and EOF-delimited bodies are all bounded by `max_response`.
async fn stream_body<S: AsyncRead + Unpin>(
    stream: &mut S,
    head: &ResponseHead,
    prefix: Vec<u8>,
    max_response: usize,
    sink: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
) -> Result<u64, NetError> {
    let mut total: u64 = 0;
    if let Some(length) = head.content_length {
        let taken = prefix.len().min(length);
        emit(sink, &mut total, max_response, &prefix[..taken])?;
        let mut remaining = length - taken;
        while remaining > 0 {
            let mut chunk = [0u8; 16384];
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                return Err(NetError::Http("connection closed before body".into()));
            }
            let take = (read as usize).min(remaining);
            emit(sink, &mut total, max_response, &chunk[..take])?;
            remaining -= take;
        }
        return Ok(total);
    }
    if head.chunked {
        let mut buffer = prefix;
        let mut cursor = 0usize;
        loop {
            match parse_chunk(&buffer[cursor..])? {
                ChunkState::NeedMore => {
                    if buffer.len() - cursor > max_response + 64 * 1024 {
                        return Err(NetError::Http("chunked response exceeds limit".into()));
                    }
                    buffer.drain(..cursor);
                    cursor = 0;
                    let mut chunk = [0u8; 16384];
                    let read = stream.read(&mut chunk).await?;
                    if read == 0 {
                        return Err(NetError::Http(
                            "connection closed inside chunked body".into(),
                        ));
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
                ChunkState::Chunk {
                    consumed,
                    data,
                    last,
                } => {
                    cursor += consumed;
                    if last {
                        return Ok(total);
                    }
                    emit(sink, &mut total, max_response, &data)?;
                }
            }
        }
    }
    emit(sink, &mut total, max_response, &prefix)?;
    loop {
        let mut chunk = [0u8; 16384];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(total);
        }
        emit(sink, &mut total, max_response, &chunk[..read])?;
    }
}

async fn read_response<S: AsyncRead + Unpin>(
    stream: &mut S,
    max_response: usize,
) -> Result<Vec<u8>, NetError> {
    let (head, body) = fetch_head(stream).await?;
    if !(200..=299).contains(&head.status) {
        return Err(NetError::Status(head.status));
    }
    let mut collected = Vec::new();
    {
        let mut sink = |data: &[u8]| -> std::io::Result<()> {
            collected.extend_from_slice(data);
            Ok(())
        };
        stream_body(stream, &head, body, max_response, &mut sink).await?;
    }
    Ok(collected)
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
        let addresses = if endpoint.tls {
            self.resolver.lookup(&endpoint.host).await?
        } else {
            local_addresses(&endpoint.host)?
        };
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
        let response = if endpoint.tls {
            let server_name = ServerName::try_from(endpoint.host.clone())
                .map_err(|_| NetError::Url("endpoint host is not a valid TLS name"))?;
            let connector = TlsConnector::from(self.tls.clone());
            let mut tls = connector
                .connect(server_name, stream)
                .await
                .map_err(|error| NetError::Tls(error.to_string()))?;
            tls.write_all(&request).await?;
            tls.flush().await?;
            read_response(&mut tls, max_response).await?
        } else {
            let mut stream = stream;
            stream.write_all(&request).await?;
            stream.flush().await?;
            read_response(&mut stream, max_response).await?
        };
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

    async fn get_once(
        stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
        endpoint: &Endpoint,
    ) -> Result<(ResponseHead, Vec<u8>), NetError> {
        let request = build_get_request(endpoint);
        stream.write_all(&request).await?;
        stream.flush().await?;
        fetch_head(stream).await
    }

    async fn connect(
        &self,
        endpoint: &Endpoint,
    ) -> Result<tokio_rustls::client::TlsStream<TcpStream>, NetError> {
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
        connector
            .connect(server_name, stream)
            .await
            .map_err(|error| NetError::Tls(error.to_string()))
    }

    /// GET a resource and stream the 2xx body into `sink`, returning the byte
    /// count. Up to three HTTPS redirects are followed; everything stays on
    /// DoH-resolved, certificate-verified TLS connections without plaintext
    /// fallback. `max_response` bounds the total streamed bytes.
    pub async fn get_stream(
        &self,
        endpoint: &str,
        max_response: usize,
        sink: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    ) -> Result<u64, NetError> {
        if !(1..=MAX_DOWNLOAD_BYTES).contains(&max_response) {
            return Err(NetError::Http("response limit is out of bounds".into()));
        }
        tokio::time::timeout(DOWNLOAD_TIMEOUT, async {
            let mut target = parse_endpoint(endpoint)?;
            if !target.tls {
                return Err(NetError::Url(
                    "only https endpoints are allowed for downloads",
                ));
            }
            for _ in 0..=MAX_REDIRECTS {
                let mut tls = self.connect(&target).await?;
                let (head, prefix) = Self::get_once(&mut tls, &target).await?;
                if (300..400).contains(&head.status) {
                    let Some(location) = head.location.as_deref() else {
                        return Err(NetError::Http("redirect without Location".into()));
                    };
                    if head.status != 301
                        && head.status != 302
                        && head.status != 307
                        && head.status != 308
                    {
                        return Err(NetError::Http(format!(
                            "endpoint returned HTTP status {}",
                            head.status
                        )));
                    }
                    let absolute = resolve_redirect(&target, location)?;
                    target = parse_endpoint(&absolute)?;
                    continue;
                }
                if !(200..=299).contains(&head.status) {
                    return Err(NetError::Status(head.status));
                }
                return stream_body(&mut tls, &head, prefix, max_response, sink).await;
            }
            Err(NetError::Http("too many redirects".into()))
        })
        .await
        .map_err(|_| NetError::Http("download timed out".into()))?
    }

    /// GET a small resource into memory with the same strictness as
    /// [`HttpsClient::get_stream`].
    pub async fn get_bytes(
        &self,
        endpoint: &str,
        max_response: usize,
    ) -> Result<Vec<u8>, NetError> {
        let mut collected = Vec::new();
        {
            let mut sink = |data: &[u8]| -> std::io::Result<()> {
                collected.extend_from_slice(data);
                Ok(())
            };
            self.get_stream(endpoint, max_response, &mut sink).await?;
        }
        Ok(collected)
    }
}

fn resolve_redirect(current: &Endpoint, location: &str) -> Result<String, NetError> {
    if location.len() > MAX_ENDPOINT_BYTES || location.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(NetError::Url(
            "redirect location is too long or has control bytes",
        ));
    }
    if location.starts_with("https://") {
        return Ok(location.to_owned());
    }
    if location.starts_with("http://") || location.starts_with("//") {
        return Err(NetError::Url("redirects to plaintext HTTP are rejected"));
    }
    if let Some(path) = location.strip_prefix('/') {
        return Ok(format!(
            "https://{}{}",
            current.host_header,
            path_prefix(path)
        ));
    }
    // Relative reference: resolve against the directory of the current path.
    let directory = current
        .path
        .split_once('?')
        .map_or(current.path.as_str(), |(path, _)| path);
    let directory = directory.rsplit_once('/').map_or("/", |(base, _)| base);
    let directory = if directory.is_empty() { "/" } else { directory };
    Ok(format!(
        "https://{}{}/{}",
        current.host_header, directory, location
    ))
}

fn path_prefix(path: &str) -> String {
    let path = path.split_once('?').map_or(path, |(clean, _)| clean);
    if path.is_empty() {
        "/".to_owned()
    } else {
        format!("/{path}")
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
            "http://127.0.0.1.evil.test/v1",
            "http://192.168.1.1/v1",
        ] {
            assert!(
                matches!(parse_endpoint(invalid), Err(NetError::Url(_))),
                "{invalid}"
            );
        }
        for allowed in [
            "http://localhost:11434/v1",
            "http://127.0.0.1:11434/v1",
            "http://[::1]:11434/v1",
        ] {
            let endpoint = parse_endpoint(allowed)?;
            assert!(!endpoint.tls, "{allowed}");
            assert!(endpoint.port == 11434, "{allowed}");
        }
        assert!(validate_endpoint("https://api.example.com/v1").is_ok());
        assert!(validate_endpoint("http://localhost:11434/v1").is_ok());
        assert!(validate_endpoint("http://api.example.com/v1").is_err());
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
            Err(NetError::Status(302))
        ));
        writer.await??;
        Ok(())
    }

    #[tokio::test]
    async fn posts_plain_http_to_loopback_only() -> Result<(), Error> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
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
            assert!(head.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
            assert!(head.contains(&format!("Host: 127.0.0.1:{port}\r\n")));
            assert!(head.contains("Content-Type: application/json\r\n"));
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
            assert_eq!(&body[..length], b"{\"model\":\"local\"}");
            stream
                .write_all(
                    b"HTTP/1.1 201 Created\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello world",
                )
                .await?;
            stream.flush().await?;
            Ok::<_, Error>(())
        });
        let resolver = DohResolver::new(super::super::DohEndpoint::provisioned()?)?;
        let client = HttpsClient::new(resolver)?;
        let response = client
            .post_json(
                &format!("http://127.0.0.1:{port}/v1/chat/completions"),
                None,
                "{\"model\":\"local\"}",
                1024,
            )
            .await?;
        assert_eq!(response, "hello world");
        tokio::time::timeout(Duration::from_secs(5), server).await???;
        let error = client
            .post_json(&format!("https://127.0.0.1:{port}/v1"), None, "{}", 1024)
            .await;
        assert!(error.is_err());
        Ok(())
    }
}

#[cfg(test)]
mod get_tests {
    use super::*;
    use hickory_resolver::proto::{
        op::Message,
        rr::{RData, Record, RecordType},
    };
    use rustls::{RootCertStore, ServerConfig, pki_types::PrivatePkcs8KeyDer};
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio_rustls::{TlsAcceptor, rustls::ClientConfig};

    type Error = Box<dyn std::error::Error + Send + Sync>;

    #[test]
    fn redirects_stay_https_and_bounded() -> Result<(), Error> {
        let current = parse_endpoint("https://cdn.test/models/all/?dl=1")?;
        assert_eq!(
            resolve_redirect(&current, "https://files.test/m.bin")?,
            "https://files.test/m.bin"
        );
        assert_eq!(
            resolve_redirect(&current, "/files/m.bin")?,
            "https://cdn.test/files/m.bin"
        );
        assert_eq!(
            resolve_redirect(&current, "m.bin")?,
            "https://cdn.test/models/all/m.bin"
        );
        for rejected in ["http://files.test/m.bin", "//files.test/m.bin"] {
            assert!(matches!(
                resolve_redirect(&current, rejected),
                Err(NetError::Url(_))
            ));
        }
        assert!(matches!(
            resolve_redirect(&current, "bad\r\nlocation"),
            Err(NetError::Url(_))
        ));
        Ok(())
    }

    async fn doh_resolver(
        name: &str,
        lookup_ip: IpAddr,
    ) -> Result<(DohResolver, tokio::task::JoinHandle<()>), Error> {
        use hickory_resolver::TlsConfig;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let identity = rcgen::generate_simple_self_signed(vec![name.to_owned()])?;
        let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
        let certificate = identity.cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(certificate.clone())?;
        let provider = TlsConfig::new()?.config.crypto_provider().clone();
        let server = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key.into())?;
        let tls = TlsAcceptor::from(Arc::new(server));
        let task = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let tls = tls.clone();
                tokio::spawn(async move {
                    let Ok(stream) = tls.accept(socket).await else {
                        return;
                    };
                    let mut conn = match h2::server::handshake(stream).await {
                        Ok(conn) => conn,
                        Err(_) => return,
                    };
                    while let Some(Ok((request, mut reply))) = conn.accept().await {
                        let mut body = request.into_body();
                        let mut data = Vec::new();
                        while let Some(Ok(chunk)) = body.data().await {
                            data.extend_from_slice(&chunk);
                        }
                        let Ok(request) = Message::from_vec(&data) else {
                            continue;
                        };
                        let Some(query) = request.queries.first() else {
                            continue;
                        };
                        let mut response =
                            Message::response(request.metadata.id, request.metadata.op_code);
                        response.metadata.recursion_available = true;
                        response.add_query(query.clone());
                        if query.query_type == RecordType::A {
                            response.add_answer(Record::from_rdata(
                                query.name.clone(),
                                60,
                                RData::from(lookup_ip),
                            ));
                        }
                        let Some(headers) = http::Response::builder()
                            .header("content-type", "application/dns-message")
                            .body(())
                            .ok()
                        else {
                            return;
                        };
                        let Ok(mut send) = reply.send_response(headers, false) else {
                            return;
                        };
                        let encoded = match response.to_vec() {
                            Ok(encoded) => encoded,
                            Err(_) => return,
                        };
                        let _ = send.send_data(bytes::Bytes::from(encoded), true);
                    }
                });
            }
        });
        let endpoint = crate::DohEndpoint::new(name, vec![addr.ip()])?;
        let provider = TlsConfig::new()?.config.crypto_provider().clone();
        let client = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let resolver = DohResolver::build(
            DohResolver::builder(endpoint, addr.port()).with_tls_config(client),
        )?;
        Ok((resolver, task))
    }

    async fn serve_gets(
        listener: TcpListener,
        tls: TlsAcceptor,
        requests: usize,
        handler: impl Fn(String) -> String + Send + 'static,
    ) -> Result<(), Error> {
        for _ in 0..requests {
            let (socket, _) = listener.accept().await?;
            let mut stream = tls.accept(socket).await?;
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = stream.read(&mut chunk).await?;
                assert!(read > 0);
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8(request)?;
            let path = head
                .split_whitespace()
                .nth(1)
                .ok_or("missing request path")?
                .to_owned();
            let response = handler(path);
            stream.write_all(response.as_bytes()).await?;
            stream.flush().await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn streams_get_through_https_redirect() -> Result<(), Error> {
        let (resolver, doh_task) =
            doh_resolver("resolver.test", Ipv4Addr::LOCALHOST.into()).await?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let identity = rcgen::generate_simple_self_signed(vec!["cdn.test".to_owned()])?;
        let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
        let certificate = identity.cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(certificate.clone())?;
        let provider = hickory_resolver::TlsConfig::new()?
            .config
            .crypto_provider()
            .clone();
        let server_config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key.into())?;
        let tls = TlsAcceptor::from(Arc::new(server_config));
        let server = tokio::spawn(async move {
            serve_gets(listener, tls, 2, move |path| {
                if path.starts_with("/model") {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: https://cdn.test:{port}/files/model.bin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello world"
                        .to_owned()
                }
            })
            .await
        });
        let client = HttpsClient::with_roots(resolver, roots)?;
        let mut received = Vec::new();
        let count = client
            .get_stream(
                &format!("https://cdn.test:{port}/model"),
                1024,
                &mut |data| {
                    received.extend_from_slice(data);
                    Ok(())
                },
            )
            .await?;
        assert_eq!(count, 11);
        assert_eq!(received, b"hello world");
        server.await??;
        doh_task.abort();
        Ok(())
    }

    #[tokio::test]
    async fn get_rejects_plaintext_redirect_and_http_error() -> Result<(), Error> {
        let (resolver, doh_task) =
            doh_resolver("resolver.test", Ipv4Addr::LOCALHOST.into()).await?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let identity = rcgen::generate_simple_self_signed(vec!["cdn.test".to_owned()])?;
        let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
        let certificate = identity.cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(certificate.clone())?;
        let provider = hickory_resolver::TlsConfig::new()?
            .config
            .crypto_provider()
            .clone();
        let server_config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key.into())?;
        let tls = TlsAcceptor::from(Arc::new(server_config));
        let server = tokio::spawn(async move {
            serve_gets(listener, tls, 3, move |path| {
                if path.starts_with("/plain") {
                    "HTTP/1.1 302 Found\r\nLocation: http://cdn.test/files/model.bin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                } else if path.starts_with("/error") {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                } else {
                    "HTTP/1.1 302 Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                }
            })
            .await
        });
        let client = HttpsClient::with_roots(resolver, roots)?;
        let mut sink = |_: &[u8]| -> std::io::Result<()> { Ok(()) };
        assert!(matches!(
            client
                .get_stream(&format!("https://cdn.test:{port}/plain"), 1024, &mut sink)
                .await,
            Err(NetError::Url(_))
        ));
        assert!(matches!(
            client
                .get_stream(&format!("https://cdn.test:{port}/error"), 1024, &mut sink)
                .await,
            Err(NetError::Status(404))
        ));
        assert!(matches!(
            client
                .get_stream(&format!("https://cdn.test:{port}/noloc"), 1024, &mut sink)
                .await,
            Err(NetError::Http(_))
        ));
        server.abort();
        doh_task.abort();
        Ok(())
    }
}

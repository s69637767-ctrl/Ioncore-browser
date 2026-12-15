use super::*;
use bytes::Bytes;
use hickory_resolver::{
    TlsConfig,
    config::ResolverOpts,
    proto::{
        op::Message,
        rr::{RData, Record, RecordType},
    },
};
use tokio::net::TcpListener;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ClientConfig, RootCertStore, ServerConfig, pki_types::PrivatePkcs8KeyDer},
};

type Error = Box<dyn std::error::Error + Send + Sync>;

#[test]
fn only_provisioned_https_connections_reach_the_runtime() -> Result<(), Error> {
    let endpoint = DohEndpoint::provisioned()?;
    let ip = endpoint.addresses[0];
    let https = ConnectionConfig::https(endpoint.tls_name.clone(), None);
    let provider = HttpsOnly {
        endpoint,
        port: 443,
        runtime: TokioRuntimeProvider::default(),
    };
    let context = PoolContext::new(ResolverOpts::default(), TlsConfig::new()?);
    assert!(provider.permits(ip, &https));
    for mut invalid in [
        ConnectionConfig::tcp(),
        ConnectionConfig::udp(),
        ConnectionConfig::tls("cloudflare-dns.com".into()),
        ConnectionConfig::https("other.test".into(), None),
        ConnectionConfig::https("cloudflare-dns.com".into(), Some("/other".into())),
    ] {
        invalid.port = 443;
        assert!(provider.new_connection(ip, &invalid, &context).is_err());
    }
    let other = Ipv4Addr::LOCALHOST.into();
    assert!(provider.new_connection(other, &https, &context).is_err());
    let mut wrong_port = https;
    wrong_port.port = 53;
    assert!(provider.new_connection(ip, &wrong_port, &context).is_err());
    Ok(())
}

#[tokio::test]
async fn local_names_and_invalid_input_never_leave_the_process() -> Result<(), Error> {
    let resolver = DohResolver::new(DohEndpoint::provisioned()?)?;
    let _all = resolver.permits.acquire_many(32).await?;
    for name in [
        "",
        ".",
        "localhost",
        "printer",
        "Printer.LOCAL.",
        "local.test..",
        "foo.localhost",
        "foo.onion",
        "name\0.test",
        "a.test:80",
    ] {
        assert!(
            matches!(resolver.lookup(name).await, Err(NetError::InvalidName)),
            "{name}"
        );
    }
    assert!(matches!(
        resolver.lookup("example.test").await,
        Err(NetError::Busy)
    ));
    assert_eq!(
        resolver.lookup("::1").await?,
        [std::net::Ipv6Addr::LOCALHOST]
    );
    assert_eq!(absolute_name("BÜCHER.test.")?, "xn--bcher-kva.test.");
    Ok(())
}

async fn fixture(cert_name: &str) -> Result<(DohResolver, TcpListener, TlsAcceptor), Error> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let identity = rcgen::generate_simple_self_signed(vec![cert_name.to_owned()])?;
    let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
    let certificate = identity.cert.der().clone();
    let mut roots = RootCertStore::empty();
    roots.add(certificate.clone())?;
    let provider = TlsConfig::new()?.config.crypto_provider().clone();
    let client = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut server = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key.into())?;
    server.alpn_protocols = vec![b"h2".to_vec()];
    let endpoint = DohEndpoint::new("resolver.test", vec![addr.ip()])?;
    let builder = DohResolver::builder(endpoint, addr.port()).with_tls_config(client);
    Ok((
        DohResolver::build(builder)?,
        listener,
        TlsAcceptor::from(Arc::new(server)),
    ))
}

#[tokio::test]
async fn wrong_tls_name_fails_closed() -> Result<(), Error> {
    let (resolver, listener, tls) = fixture("different.test").await?;
    let peer = tokio::spawn(async move {
        let (socket, _) = listener.accept().await?;
        assert!(tls.accept(socket).await.is_err());
        Ok::<_, Error>(())
    });
    assert!(matches!(
        resolver.lookup("example.test.").await,
        Err(NetError::Dns(_))
    ));
    tokio::time::timeout(LOOKUP_TIMEOUT, peer).await???;
    Ok(())
}

async fn serve(socket: TcpStream, tls: TlsAcceptor) -> Result<(), Error> {
    let stream = tls.accept(socket).await?;
    assert_eq!(stream.get_ref().1.server_name(), Some("resolver.test"));
    assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
    let mut conn = h2::server::handshake(stream).await?;
    while let Some(request) = conn.accept().await {
        let (request, mut reply) = request?;
        assert_eq!(request.method(), http::Method::POST);
        assert_eq!(request.uri().host(), Some("resolver.test"));
        assert_eq!(request.uri().path(), DNS_PATH);
        assert_eq!(request.headers()["content-type"], "application/dns-message");
        let mut body = request.into_body();
        let mut data = Vec::new();
        while let Some(chunk) = body.data().await {
            data.extend_from_slice(&chunk?);
        }
        let request = Message::from_vec(&data)?;
        let query = request.queries.first().ok_or("missing query")?;
        assert_eq!(query.name.to_ascii(), "site.test.");
        let ip: IpAddr = match query.query_type {
            RecordType::A => "192.0.2.8".parse()?,
            RecordType::AAAA => "2001:db8::8".parse()?,
            _ => return Err("unexpected query type".into()),
        };
        let mut response = Message::response(request.metadata.id, request.metadata.op_code);
        response.metadata.recursion_available = true;
        response.add_query(query.clone());
        response.add_answer(Record::from_rdata(query.name.clone(), 120, RData::from(ip)));
        let headers = http::Response::builder()
            .header("content-type", "application/dns-message")
            .body(())?;
        reply
            .send_response(headers, false)?
            .send_data(Bytes::from(response.to_vec()?), true)?;
    }
    Ok(())
}

#[tokio::test]
async fn h2_lookup_returns_both_address_families_and_shares_cache() -> Result<(), Error> {
    let (resolver, listener, tls) = fixture("resolver.test").await?;
    let mut connections = tokio::task::JoinSet::new();
    let lookup = resolver.lookup("site.test");
    tokio::pin!(lookup);
    let addresses = loop {
        tokio::select! {
            client = listener.accept() => {
                connections.spawn(serve(client?.0, tls.clone()));
            }
            Some(result) = connections.join_next(), if !connections.is_empty() => result??,
            result = &mut lookup => break result?,
        }
    };
    assert!(addresses.contains(&"192.0.2.8".parse()?));
    assert!(addresses.contains(&"2001:db8::8".parse()?));
    drop(listener);
    connections.shutdown().await;
    assert_eq!(resolver.clone().lookup("SITE.TEST.").await?, addresses);
    Ok(())
}

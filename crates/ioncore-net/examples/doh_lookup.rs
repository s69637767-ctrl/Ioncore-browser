//! Optional live DoH smoke; requires outbound TLS/443 to the configured IP.
use ioncore_net::{DohEndpoint, DohResolver};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let endpoint = DohEndpoint::new("cloudflare-dns.com", vec!["1.1.1.1".parse()?])?;
    let resolver = DohResolver::new(endpoint)?;
    let addresses = resolver.lookup("example.com.").await?;
    if addresses.is_empty() {
        return Err("DoH returned no IP addresses".into());
    }
    println!("DoH/TLS lookup succeeded: {addresses:?}");
    Ok(())
}

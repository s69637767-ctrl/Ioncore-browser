use std::{net::IpAddr, sync::OnceLock};

use tokio::runtime::{Builder, Runtime};

use super::{DohEndpoint, DohResolver, NetError};

#[repr(C)]
struct Query {
    hostname: [u8; 255],
    addresses: [[u8; 17]; 32],
}

const _: () = assert!(size_of::<Query>() == 799);

impl Query {
    fn name(&self) -> Option<&str> {
        let len = self.hostname.iter().position(|&byte| byte == 0)?;
        std::str::from_utf8(&self.hostname[..len])
            .ok()
            .filter(|name| !name.is_empty())
    }

    fn write(&mut self, addresses: &[IpAddr]) -> u32 {
        let count = addresses.len().min(self.addresses.len());
        for (record, ip) in self.addresses.iter_mut().zip(addresses) {
            let bytes: &[u8] = match ip {
                IpAddr::V4(addr) => &addr.octets(),
                IpAddr::V6(addr) => &addr.octets(),
            };
            record[0] = bytes.len() as u8;
            record[1..=bytes.len()].copy_from_slice(bytes);
        }
        count as u32
    }
}

struct Service {
    resolver: DohResolver,
    runtime: Runtime,
}

impl Service {
    fn start() -> Result<Self, NetError> {
        let resolver = DohResolver::new(DohEndpoint::provisioned()?)?;
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("ioncore-doh")
            .enable_all()
            .build()?;
        Ok(Self { resolver, runtime })
    }

    fn resolve(&self, query: &mut Query) -> u32 {
        let Some(name) = query.name() else { return 0 };
        match self.runtime.block_on(self.resolver.lookup(name)) {
            Ok(ips) => query.write(&ips),
            Err(_) => 0,
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn ioncore_doh_lookup_v1(query: Option<&mut Query>) -> u32 {
    static SERVICE: OnceLock<Result<Service, NetError>> = OnceLock::new();
    let Some(query) = query else { return 0 };
    let Ok(service) = SERVICE.get_or_init(Service::start) else {
        return 0;
    };
    service.resolve(query)
}

type DohLookup = unsafe extern "C" fn(*mut Query) -> u32;

unsafe extern "C" {
    fn ioncore_install_doh_v1(lookup: Option<DohLookup>) -> bool;
}

unsafe extern "C" fn doh_trampoline(query: *mut Query) -> u32 {
    // SAFETY: the net stack passes either a live IoncoreDnsQuery or null.
    ioncore_doh_lookup_v1(unsafe { query.as_mut() })
}

/// Installs the Rust DoH resolver into the linked Chromium net stack. Must run
/// before `CefInitialize`; returns false when the net stack rejects the hook.
pub fn install_doh_hook() -> bool {
    // SAFETY: the trampoline matches the IoncoreDohLookup C ABI.
    unsafe { ioncore_install_doh_v1(Some(doh_trampoline)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_abi_handles_ip_families_and_rejects_bad_input() {
        let mut query = Query {
            hostname: [b'x'; 255],
            addresses: [[0; 17]; 32],
        };
        assert_eq!(ioncore_doh_lookup_v1(None), 0);
        assert_eq!(ioncore_doh_lookup_v1(Some(&mut query)), 0);
        query.hostname[..2].copy_from_slice(&[255, 0]);
        assert_eq!(ioncore_doh_lookup_v1(Some(&mut query)), 0);
        query.hostname[..10].copy_from_slice(b"127.0.0.1\0");
        assert_eq!(ioncore_doh_lookup_v1(Some(&mut query)), 1);
        assert_eq!(&query.addresses[0][..5], &[4, 127, 0, 0, 1]);
        let ip = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
        assert_eq!(query.write(&[ip; 33]), 32);
        assert_eq!(query.addresses[31][0], 16);
        assert_eq!(query.addresses[31][16], 1);
        assert_eq!(query.write(&[]), 0);
    }
}

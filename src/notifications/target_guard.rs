// src/notifications/target_guard.rs
//
// SSRF guard for user-owned webhook subscriptions (`/me/webhooks`).
//
// A user picks the URL we POST to, so the server must not be usable to reach
// loopback, private networks, link-local / cloud metadata (169.254.169.254)
// or other non-public addresses. Two layers:
//
//   1. On create, the URL host is checked: a literal IP must be public and a
//      hostname must resolve only to public addresses (early, clear 400).
//   2. On every delivery, the HTTP client resolves names through
//      [`PublicOnlyResolver`], which drops non-public addresses — this is
//      what defeats DNS rebinding after creation. User deliveries also
//      follow no redirects, so a public URL cannot bounce to an internal one.
//
// Staff subscriptions (`/admin/webhooks`) are not guarded: an ERP on the
// internal network is a legitimate target there.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// Whether `address` is a publicly routable unicast address.
pub fn is_public(address: IpAddr) -> bool {
	match address {
		IpAddr::V4(v4) => is_public_v4(v4),
		IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
			Some(v4) => is_public_v4(v4),
			None => is_public_v6(v6),
		},
	}
}

fn is_public_v4(address: Ipv4Addr) -> bool {
	let [first, second, ..] = address.octets();
	!(address.is_private()
		|| address.is_loopback()
		|| address.is_link_local()
		|| address.is_unspecified()
		|| address.is_broadcast()
		|| address.is_documentation()
		|| address.is_multicast()
		|| first == 0                                   // "this" network
		|| (first == 100 && (64..128).contains(&second)) // CGNAT 100.64/10
		|| (first == 192 && second == 0 && address.octets()[2] == 0) // IETF 192.0.0/24
		|| (first == 198 && (second == 18 || second == 19)) // benchmarking 198.18/15
		|| first >= 240) // reserved
}

fn is_public_v6(address: Ipv6Addr) -> bool {
	let first = address.segments()[0];
	!(address.is_loopback()
		|| address.is_unspecified()
		|| address.is_multicast()
		|| (first & 0xfe00) == 0xfc00 // unique local fc00::/7
		|| (first & 0xffc0) == 0xfe80 // link local fe80::/10
		|| first == 0x2001 && address.segments()[1] == 0x0db8 // documentation
		|| first == 0x0064 && address.segments()[1] == 0xff9b) // NAT64 → may embed private v4
}

/// Why a target was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetError {
	NoHost,
	NotPublic(IpAddr),
	Unresolvable(String),
}

impl std::fmt::Display for TargetError {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::NoHost => write!(formatter, "`url` has no host"),
			Self::NotPublic(address) => write!(formatter, "`url` must point to a public address (got {address})"),
			Self::Unresolvable(host) => write!(formatter, "`url` host `{host}` does not resolve"),
		}
	}
}

/// Creation-time check of `url` (layer 1).
pub async fn check_url(url: &reqwest::Url) -> Result<(), TargetError> {
	let host = url.host_str().ok_or(TargetError::NoHost)?;
	let port = url.port_or_known_default().unwrap_or(443);
	let literal = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().ok();
	let addresses: Vec<IpAddr> = match literal {
		Some(address) => vec![address],
		None => tokio::net::lookup_host((host, port))
			.await
			.map_err(|_| TargetError::Unresolvable(host.to_string()))?
			.map(|socket| socket.ip())
			.collect(),
	};
	if addresses.is_empty() {
		return Err(TargetError::Unresolvable(host.to_string()));
	}
	match addresses.into_iter().find(|address| !is_public(*address)) {
		Some(address) => Err(TargetError::NotPublic(address)),
		None => Ok(()),
	}
}

/// A non-public literal IP host in `raw` (send-time check: literal hosts
/// never reach [`PublicOnlyResolver`]). Unparsable URLs return `None` and
/// fail later in the HTTP client.
pub fn non_public_literal(raw: &str) -> Option<IpAddr> {
	let url = reqwest::Url::parse(raw).ok()?;
	let host = url.host_str()?;
	let address = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().ok()?;
	(!is_public(address)).then_some(address)
}

/// reqwest resolver that only ever returns public addresses (layer 2).
#[derive(Debug, Default, Clone, Copy)]
pub struct PublicOnlyResolver;

impl Resolve for PublicOnlyResolver {
	fn resolve(&self, name: Name) -> Resolving {
		Box::pin(async move {
			let host = name.as_str().to_string();
			let public: Vec<SocketAddr> =
				tokio::net::lookup_host((host.as_str(), 0)).await?.filter(|socket| is_public(socket.ip())).collect();
			if public.is_empty() {
				return Err(format!("`{host}` resolves to no public address").into());
			}
			let addresses: Addrs = Box::new(public.into_iter());
			Ok(addresses)
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn ip(raw: &str) -> IpAddr {
		raw.parse().unwrap()
	}

	#[test]
	fn private_and_special_addresses_are_not_public() {
		for raw in [
			"127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "0.0.0.0", "100.64.0.1",
			"255.255.255.255", "224.0.0.1", "192.0.0.8", "198.18.0.1", "240.0.0.1", "::1", "::", "fc00::1",
			"fd12::1", "fe80::1", "ff02::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "2001:db8::1", "64:ff9b::a00:1",
		] {
			assert!(!is_public(ip(raw)), "{raw} must be refused");
		}
	}

	#[test]
	fn public_addresses_pass() {
		for raw in ["1.1.1.1", "8.8.8.8", "200.44.32.12", "2606:4700:4700::1111", "::ffff:8.8.8.8"] {
			assert!(is_public(ip(raw)), "{raw} must be accepted");
		}
	}

	#[tokio::test]
	async fn literal_hosts_are_checked_without_dns() {
		async fn check(raw: &str) -> Result<(), TargetError> {
			check_url(&reqwest::Url::parse(raw).unwrap()).await
		}
		assert_eq!(check("https://127.0.0.1/x").await, Err(TargetError::NotPublic(ip("127.0.0.1"))));
		assert_eq!(check("https://[::1]:8443/x").await, Err(TargetError::NotPublic(ip("::1"))));
		assert!(check("https://1.1.1.1/hook").await.is_ok());
		assert!(matches!(check("https://localhost/x").await, Err(TargetError::NotPublic(_))));
	}

	#[test]
	fn send_time_literal_check() {
		assert_eq!(non_public_literal("http://127.0.0.1:9/x"), Some(ip("127.0.0.1")));
		assert_eq!(non_public_literal("http://[fe80::1]/x"), Some(ip("fe80::1")));
		assert_eq!(non_public_literal("https://1.1.1.1/x"), None);
		assert_eq!(non_public_literal("https://example.com/x"), None, "names are left to the resolver");
	}
}

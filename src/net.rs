//! Outgoing requests to addresses that customers configure. Those must never reach our own network:
//! a company's admin could otherwise point single sign-on at internal services and read the answers.
use crate::error::{AppError, Result};
use reqwest::{Client, Url, redirect};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_broadcast()
                || a.is_documentation()
                || a.is_unspecified()
                || a.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                || o[0] >= 240)
        }
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let s = a.segments();
            let v4 = |hi: u16, lo: u16| IpAddr::V4(std::net::Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo)));
            // Addresses that carry an IPv4 one lead to it: 6to4, NAT64 and the old compatible form. (::1 and :: are refused below.)
            if s[0] == 0x2002 && !is_public_ip(v4(s[1], s[2])) {
                return false;
            }
            if ((s[..6] == [0x64, 0xff9b, 0, 0, 0, 0]) || s[..6] == [0; 6]) && !is_public_ip(v4(s[6], s[7])) {
                return false;
            }
            // NAT64 for one site's own use, which only ever leads inside it.
            if s[..3] == [0x64, 0xff9b, 1] {
                return false;
            }
            !(a.is_loopback() || a.is_unspecified() || a.is_multicast() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80 || s[0] == 0x2001 && s[1] == 0xdb8)
        }
    }
}

/// A client pinned to the checked address, so a second DNS answer cannot redirect it inside. It follows no redirects.
pub async fn safe_client(url: &str, allow_private: bool) -> Result<(Client, Url)> {
    let bad = |m: &str| AppError::Rule(format!("That address cannot be used: {m}."));
    let parsed = Url::parse(url).map_err(|_| bad("it is not a valid web address"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(bad("it contains a user name or password"));
    }
    if parsed.scheme() != "https" && !(allow_private && parsed.scheme() == "http") {
        return Err(bad("it must use https"));
    }
    let host = parsed.host_str().ok_or_else(|| bad("it has no host"))?.to_string();
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.trim_matches(['[', ']']), port)).await.map_err(|_| bad("its host name does not resolve"))?.collect();
    if addrs.is_empty() {
        return Err(bad("its host name does not resolve"));
    }
    if !allow_private && addrs.iter().any(|a| !is_public_ip(a.ip())) {
        return Err(bad("it points at a private network"));
    }
    let client = Client::builder()
        .redirect(redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .resolve(&host, addrs[0])
        .build()
        .map_err(|e| anyhow::anyhow!("http client: {e}"))?;
    Ok((client, parsed))
}

/// Reads a JSON answer from an address a customer chose, up to a sensible size, so nobody can answer with gigabytes.
pub async fn read_json(mut res: reqwest::Response) -> Option<serde_json::Value> {
    const MAX: usize = 1024 * 1024;
    let mut buf = Vec::new();
    while let Some(chunk) = res.chunk().await.ok()? {
        if buf.len() + chunk.len() > MAX {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&buf).ok()
}

/// For the services Keelson itself talks to: HMRC, Stripe, the bank feed. One that stops answering gives an error in a
/// minute, rather than holding a record locked for as long as it likes.
pub fn http() -> &'static Client {
    static HTTP: std::sync::LazyLock<Client> = std::sync::LazyLock::new(|| patient_for(std::time::Duration::from_secs(60)));
    &HTTP
}

fn patient_for(limit: std::time::Duration) -> Client {
    Client::builder().pool_max_idle_per_host(0).connect_timeout(limit / 4).timeout(limit).build().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_service_that_never_answers_is_given_up_on() {
        let quiet = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", quiet.local_addr().unwrap());
        let asked = std::time::Instant::now();
        let e = patient_for(std::time::Duration::from_millis(300)).get(url).send().await.unwrap_err();
        assert!(e.is_timeout() && asked.elapsed().as_secs() < 5, "{e:?}");
    }

    #[test]
    fn private_addresses_are_recognised() {
        for ip in ["127.0.0.1", "10.0.0.1", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "::1", "fc00::1", "fe80::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "255.255.255.255", "224.0.0.1"] {
            assert!(!is_public_ip(ip.parse().unwrap()), "{ip} must be refused");
        }
        // IPv6 addresses that lead to a private IPv4 one: 6to4, NAT64 and the old compatible form.
        for ip in ["2002:7f00:1::", "2002:a00:1::1", "64:ff9b::a9fe:a9fe", "64:ff9b::c0a8:101", "64:ff9b:1::1", "::127.0.0.1", "::10.0.0.1"] {
            assert!(!is_public_ip(ip.parse().unwrap()), "{ip} must be refused");
        }
        for ip in ["1.1.1.1", "8.8.8.8", "2606:4700:4700::1111", "64:ff9b::808:808", "2002:808:808::1"] {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip} is public");
        }
    }

    #[tokio::test]
    async fn refuses_bad_addresses_before_connecting() {
        for url in ["http://example.com/", "https://127.0.0.1/", "https://169.254.169.254/latest/meta-data", "https://[::1]/", "https://user:pw@example.com/", "ftp://example.com/", "not a url", "https://10.1.2.3:8443/x", "https://localhost/"] {
            assert!(safe_client(url, false).await.is_err(), "{url} must be refused");
        }
    }
}

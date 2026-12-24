//! Where a request came from: this machine, the home's network, or the internet through
//! Cloudflare (`docs/specs/config.md` §3.5).
//!
//! `cloudflared` runs on the Irori machine and passes on what visitors ask, so each of their
//! requests arrives from a loopback address. Two rules keep that from being mistaken for a person
//! at the machine:
//!
//! - **A Cloudflare header only ever takes trust away.** Anyone can send one, so its presence
//!   makes a visitor an outside one, who can't open the terminal by default and who gets nothing
//!   from a home without an owner password. It never makes anyone more trusted.
//! - **The address in the header is believed only when it can be Cloudflare's word:** the request
//!   came from this machine, and an extension that makes Irori reachable from the internet is
//!   running. Otherwise a program could name a new address for every password it tries.

use std::net::{IpAddr, Ipv6Addr};

use axum::http::uri::PathAndQuery;
use axum::http::{HeaderMap, HeaderValue, header};
use irori_types::UserId;

/// Headers Cloudflare puts on every request it passes on.
const MARKS: [&str; 3] = ["cf-ray", "cf-connecting-ip", "cf-visitor"];

/// Where a request came from, when the server knows. Put on every request by the guard.
#[derive(Debug, Clone, Copy, Default)]
pub struct Client {
    pub ip: Option<IpAddr>,
    /// Whether it came from the internet, through Cloudflare.
    pub outside: bool,
}

/// A try at a password: who it counts against, and the name it was for.
#[derive(Debug, Clone)]
pub struct Trier {
    pub counted: Counted,
    /// As it was typed, tidied up, whether or not it is anybody's: a wait that depended on that
    /// would tell a stranger which names exist.
    pub name: String,
}

/// Whose password is being tried, and from where. Counted together, so somebody guessing from
/// one machine can't make the owner wait on another. A name that isn't anybody's is counted
/// as nobody, so made-up names can't fill the count.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Counted {
    /// Never said of somebody outside: all the names they try count together, so that being made
    /// to wait doesn't depend on whether a name exists.
    pub user: Option<UserId>,
    pub from: Option<IpAddr>,
    /// Counted apart from the home's own network, so a crowd outside can't use up the room to
    /// count in and leave the people at home waiting.
    pub outside: bool,
}

impl Client {
    /// `peer` is who opened the connection. `exposed` is whether an extension that makes Irori
    /// reachable from the internet is running; it is asked only when it matters.
    pub fn of(headers: &HeaderMap, peer: Option<IpAddr>, exposed: impl FnOnce() -> bool) -> Self {
        let outside = MARKS.iter().any(|mark| headers.contains_key(*mark));
        let local = peer.is_some_and(|ip| ip.to_canonical().is_loopback());
        let named = headers
            .get("cf-connecting-ip")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse().ok());
        Self {
            ip: named.filter(|_| local && exposed()).or(peer),
            outside,
        }
    }

    /// Whether the person is at the Irori machine.
    pub fn at_the_machine(&self) -> bool {
        !self.outside && self.ip.is_some_and(|ip| ip.to_canonical().is_loopback())
    }

    /// `name` is what was typed, and `user` whose it is, if it is anybody's.
    pub fn trier(&self, name: &str, user: Option<UserId>) -> Trier {
        Trier {
            counted: Counted {
                user: user.filter(|_| !self.outside),
                from: self
                    .ip
                    .map(|ip| if self.outside { one_visitor(ip) } else { ip }),
                outside: self.outside,
            },
            name: name.to_owned(),
        }
    }
}

/// One address for all that one visitor on the internet can choose from. An IPv6 customer is
/// given at least 2^64 of them, and anyone can have a /48 for free.
fn one_visitor(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => {
            let [a, b, c, ..] = ip.segments();
            IpAddr::V6(Ipv6Addr::new(a, b, c, 0, 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

/// Whether an outside visitor's browser spoke plain http to Cloudflare. Their password would
/// cross the internet unencrypted, and their browser would drop the sign-in's `Secure` cookie.
pub fn in_the_clear(headers: &HeaderMap) -> bool {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    match text("cf-visitor").and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
    {
        Some(visitor) if visitor["scheme"].is_string() => visitor["scheme"] == "http",
        _ => text("x-forwarded-proto") == Some("http"),
    }
}

/// The same address over https.
pub fn over_https(headers: &HeaderMap, path: Option<&PathAndQuery>) -> Option<HeaderValue> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let path = path.map_or("/", PathAndQuery::as_str);
    HeaderValue::from_str(&format!("https://{host}{path}")).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| ((*name).parse().unwrap(), value.parse().unwrap()))
            .collect()
    }

    fn ip(text: &str) -> Option<IpAddr> {
        Some(text.parse().unwrap())
    }

    #[test]
    fn cloudflares_word_is_taken_only_from_this_machine_while_exposed() {
        let visitor = headers(&[("cf-connecting-ip", "203.0.113.9")]);
        let through = Client::of(&visitor, ip("127.0.0.1"), || true);
        assert_eq!(through.ip, ip("203.0.113.9"));
        assert!(through.outside && !through.at_the_machine());

        // Nothing makes Irori reachable, or it came from another machine: it may be made up.
        for (peer, exposed) in [("127.0.0.1", false), ("192.0.2.7", true)] {
            let client = Client::of(&visitor, ip(peer), || exposed);
            assert_eq!(client.ip, ip(peer));
            assert!(client.outside && !client.at_the_machine());
        }
        // Naming this machine's own address gains nothing.
        let claims = headers(&[("cf-connecting-ip", "127.0.0.1")]);
        assert!(!Client::of(&claims, ip("127.0.0.1"), || true).at_the_machine());
        // The address header can be turned off in Cloudflare; the others still say outside.
        let bare = Client::of(&headers(&[("cf-ray", "1-NRT")]), ip("::1"), || true);
        assert!(bare.outside && !bare.at_the_machine());

        let here = Client::of(&HeaderMap::new(), ip("::ffff:127.0.0.1"), || true);
        assert!(here.at_the_machine());
    }

    #[test]
    fn an_ipv6_visitor_is_one_trier_however_many_addresses_they_use() {
        let from = |text: &str, outside| Client {
            ip: ip(text),
            outside,
        };
        let trier = |text: &str, outside| from(text, outside).trier("", None).counted;
        assert_eq!(
            trier("2001:db8:1::1", true),
            trier("2001:db8:1:ffff::2", true)
        );
        assert_ne!(trier("2001:db8:1::1", true), trier("2001:db8:2::1", true));
        assert_ne!(trier("203.0.113.9", true), trier("203.0.113.10", true));
        // At home, each device is its own.
        assert_ne!(trier("fd00::1", false), trier("fd00::2", false));
    }

    #[test]
    fn plain_http_is_told_from_https() {
        assert!(in_the_clear(&headers(&[(
            "cf-visitor",
            r#"{"scheme":"http"}"#
        )])));
        assert!(!in_the_clear(&headers(&[
            ("cf-visitor", r#"{"scheme":"https"}"#),
            ("x-forwarded-proto", "http"),
        ])));
        assert!(in_the_clear(&headers(&[("x-forwarded-proto", "http")])));
        assert!(!in_the_clear(&HeaderMap::new()));
    }
}

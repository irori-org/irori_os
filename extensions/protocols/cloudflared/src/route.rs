//! Which public addresses lead to Irori, and what is wrong when none does. A tunnel can serve
//! other programs too, so only the ones that reach this Irori are shown as its address.

use crate::tunnel::Route;

/// `scheme://host:port`, taken apart. The port is the scheme's own when it isn't said.
#[derive(Debug, PartialEq, Eq)]
struct Address<'a> {
    scheme: &'a str,
    host: &'a str,
    port: u16,
}

fn address(url: &str) -> Option<Address<'_>> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let usual = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let (host, port) = match authority.rsplit_once(':') {
        // The last colon of `[::1]` is not before a port.
        Some((host, port)) if !port.ends_with(']') => (host, port.parse().ok()?),
        _ => (authority, usual),
    };
    Some(Address { scheme, host, port })
}

fn this_machine(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// The public addresses that lead to the Irori at `irori`, or what to change in Cloudflare.
pub fn public(routes: &[Route], irori: &str) -> Result<Vec<String>, String> {
    let Some(here) = address(irori) else {
        return Err(format!(
            "Irori's own address is not one it can use: {irori}"
        ));
    };
    let fix = match here.scheme {
        "https" => format!("{irori}, with \"Disable TLS certificate verification\" turned on"),
        _ => irori.to_owned(),
    };
    if routes.is_empty() {
        return Err(format!(
            "The tunnel is connected, but it has no published application. In the Cloudflare \
             dashboard, add a published application route to the tunnel with the service URL {fix}"
        ));
    }
    let on_our_port = |route: &&Route| {
        address(&route.service)
            .is_some_and(|there| this_machine(there.host) && there.port == here.port)
    };
    let ours: Vec<&Route> = routes.iter().filter(on_our_port).collect();
    let right = |route: &&&Route| {
        address(&route.service).is_some_and(|there| there.scheme == here.scheme)
            && (here.scheme == "http" || route.any_certificate)
    };
    let mut good: Vec<String> = ours
        .iter()
        .filter(right)
        .map(|route| format!("https://{}", route.hostname))
        .collect();
    good.dedup();
    if !good.is_empty() {
        return Ok(good);
    }
    let wrong = ours.first().copied().unwrap_or(&routes[0]);
    Err(format!(
        "The tunnel is connected, but no public address leads to Irori. In the Cloudflare \
         dashboard, change the service URL of {} from {} to {fix}",
        wrong.hostname, wrong.service
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: &str = "http://127.0.0.1:8480";

    fn route(hostname: &str, service: &str) -> Route {
        Route {
            hostname: hostname.into(),
            service: service.into(),
            any_certificate: false,
        }
    }

    #[test]
    fn only_what_leads_to_irori_is_its_address() {
        let routes = [
            route("files.example.com", "http://localhost:9000"),
            route("home.example.com", "http://localhost:8480"),
            route("six.example.com", "http://[::1]:8480/"),
            route("shell.example.com", "ssh://localhost:22"),
        ];
        assert_eq!(
            public(&routes, HERE).expect("two"),
            ["https://home.example.com", "https://six.example.com"]
        );
    }

    #[test]
    fn what_to_change_is_said() {
        let none = public(&[], HERE).expect_err("none");
        assert!(none.contains("no published application"), "{none}");
        assert!(none.contains(HERE), "{none}");

        // Through the network rather than on this machine, Irori can't tell visitors apart.
        for service in ["http://localhost:8123", "http://192.0.2.7:8480"] {
            let why = public(&[route("home.example.com", service)], HERE).expect_err("wrong");
            assert!(why.contains("home.example.com"), "{why}");
            assert!(why.contains(service) && why.contains(HERE), "{why}");
        }
    }

    #[test]
    fn an_irori_with_its_own_certificate_needs_it_taken_as_it_is() {
        let here = "https://127.0.0.1:8480";
        let why = public(&[route("home.example.com", "http://localhost:8480")], here)
            .expect_err("plain http to an https port");
        assert!(
            why.contains("Disable TLS certificate verification"),
            "{why}"
        );
        let mut https = route("home.example.com", "https://localhost:8480");
        assert!(public(std::slice::from_ref(&https), here).is_err());
        https.any_certificate = true;
        assert!(public(&[https], here).is_ok());
    }

    #[test]
    fn a_port_left_out_is_the_schemes_own() {
        assert_eq!(address("http://localhost").map(|a| a.port), Some(80));
        assert_eq!(address("https://[::1]").map(|a| a.port), Some(443));
        assert_eq!(address("http_status:404"), None);
    }
}

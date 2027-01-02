//! The Phone app row of Settings: a QR code that connects the Android app to this home and signs
//! its person in.
//!
//! The server makes the sign-in code and suggests the addresses; the QR code is put together
//! here, so changing an address draws it again and needs no new sign-in code. What it holds is
//! read by `Connection.kt` in `android/`.

use leptos::prelude::*;
use leptos::task::spawn_local;
use web_sys::js_sys::Date;

use crate::api::{self, PhoneCode};

/// The first line of the text in the code. Plain text on purpose: a link would let another app on
/// the phone offer to open it, and take the sign-in code.
const MARK: &str = "Irori phone 1";

/// An address as it goes into the code: a host as browsers write it, with a port that isn't
/// https's own. `Err` with what is wrong with it; an empty one is no address. What passes here
/// must pass `Address.kt` in `android/`, which reads it.
fn address(typed: &str) -> Result<String, &'static str> {
    const INVALID: &str = "This is not a valid address.";
    let typed = typed.trim().to_lowercase();
    if typed.is_empty() {
        return Ok(String::new());
    }
    let rest = match typed.split_once("://") {
        Some(("https", rest)) => rest,
        Some(("http", _)) => return Err("The app connects over https only."),
        Some(_) => return Err(INVALID),
        None => &typed,
    };
    let place = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // The last colon of `[::1]` is not before a port.
    let (host, port) = match place.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => (host, Some(port)),
        _ => (place, None),
    };
    if !is_host(host) {
        return Err(INVALID);
    }
    match port {
        None | Some("443") => Ok(host.to_owned()),
        Some(port) if port.bytes().all(|b| b.is_ascii_digit()) => match port.parse::<u16>() {
            Ok(number) if number > 0 => Ok(format!("{host}:{number}")),
            _ => Err(INVALID),
        },
        Some(_) => Err(INVALID),
    }
}

fn is_host(host: &str) -> bool {
    if let Some(inner) = host.strip_prefix('[') {
        return inner
            .strip_suffix(']')
            .is_some_and(|ip| ip.parse::<std::net::Ipv6Addr>().is_ok());
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    let labels = name.split('.').all(|label| {
        !label.is_empty()
            && label.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || c == '-'
                    || c == '_'
                    || (!c.is_ascii() && c.is_alphanumeric())
            })
    });
    // Browsers read a name that ends in a number as an IPv4 address.
    let last = name.rsplit('.').next().unwrap_or_default();
    let numeric = last.bytes().all(|b| b.is_ascii_digit())
        || last
            .strip_prefix("0x")
            .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
    labels && (!numeric || host.parse::<std::net::Ipv4Addr>().is_ok())
}

/// The host of an address from [`address`].
fn host(address: &str) -> &str {
    let host = match address.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => host,
        _ => address,
    };
    host.strip_suffix('.').unwrap_or(host)
}

/// The text of the QR code: one thing a line, an absent one an empty line.
fn text(made: &PhoneCode, home: &str, outside: &str) -> Result<String, &'static str> {
    let (home, outside) = (address(home)?, address(outside)?);
    if home.is_empty() && outside.is_empty() {
        return Err("Enter at least one address.");
    }
    if home == outside {
        return Err("The two addresses are the same. Enter it once.");
    }
    // A browser's sign-in belongs to a host, whatever the port, so the app takes no such code.
    if host(&home) == host(&outside) {
        return Err("Both addresses have the same name. Enter one here, and the other in the app.");
    }
    let fingerprint = made.fingerprint.as_deref().unwrap_or_default();
    Ok([MARK, &home, &outside, fingerprint, &made.code].join("\n"))
}

/// How long the code still lasts, as a person reads a clock.
fn left(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[component]
pub fn Section() -> impl IntoView {
    let crate::Session(session) = expect_context::<crate::Session>();
    let signed_in =
        move || session.with(|s| s.as_ref().is_some_and(|s| s.locked && s.user.is_some()));
    let made = RwSignal::new(None::<PhoneCode>);
    let (home, outside) = (RwSignal::new(String::new()), RwSignal::new(String::new()));
    let trouble = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    // Seconds left, counted by the clock: a browser slows the timers of a page nobody sees.
    let seconds = RwSignal::new(0_u64);
    let ends = StoredValue::new(0.0_f64);
    let tick = set_interval_with_handle(
        move || {
            if made.with_untracked(Option::is_none) {
                return;
            }
            let now = ((ends.get_value() - Date::now()) / 1000.0).ceil();
            if now > 0.0 {
                seconds.set(now as u64);
            } else {
                made.set(None);
                trouble.set(Some("The code expired. Create a new one.".to_owned()));
            }
        },
        std::time::Duration::from_secs(1),
    )
    .ok();
    on_cleanup(move || {
        if let Some(tick) = tick {
            tick.clear();
        }
    });

    let make = move |_| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        trouble.set(None);
        spawn_local(async move {
            match api::make_phone_code().await {
                Ok(code) => {
                    home.set(code.home.clone().unwrap_or_default());
                    outside.set(code.outside.clone().unwrap_or_default());
                    seconds.set(code.seconds);
                    ends.set_value(Date::now() + code.seconds as f64 * 1000.0);
                    made.set(Some(code));
                }
                Err(why) => trouble.set(Some(why)),
            }
            busy.set(false);
        });
    };

    // Whoever hides a code because somebody saw it means it to be gone.
    let hide = move |_| {
        made.set(None);
        trouble.set(None);
        busy.set(true);
        spawn_local(async move {
            if let Err(why) = api::end_phone_code().await {
                trouble.set(Some(format!(
                    "The code could not be canceled and may work until it expires. {why}"
                )));
            }
            busy.set(false);
        });
    };

    let field = move |label: &'static str, help: &'static str, value: RwSignal<String>| {
        view! {
            <label class="settings-field">
                {label}
                <input
                    type="text"
                    inputmode="url"
                    autocomplete="off"
                    autocapitalize="off"
                    spellcheck="false"
                    prop:value=move || value.get()
                    on:input=move |event| value.set(event_target_value(&event))
                />
                <span class="muted small">{help}</span>
            </label>
        }
    };

    view! {
        <p class="muted small tokens-about">
            "Connects the Irori app for Android to this home and signs you in on the phone. In the \
             app, select Scan QR code."
        </p>
        {move || {
            if !signed_in() {
                return view! {
                    <p class="muted small">"Set an owner password first."</p>
                }.into_any();
            }
            let Some(code) = made.get() else {
                return view! {
                    <button type="button" class="press" disabled=move || busy.get() on:click=make>
                        "Show QR code"
                    </button>
                }.into_any();
            };
            let https = code.https;
            let unknown = https && code.home.is_none();
            let tunnel = code.outside_unknown;
            let drawn = move || match text(&code, &home.get(), &outside.get()) {
                Ok(text) => crate::qr::view(&text),
                Err(why) => view! { <p class="why">{why}</p> }.into_any(),
            };
            view! {
                <div class="phone-connect">
                    <div class="phone-connect-code">
                        {drawn}
                        <p class="muted small" role="timer">
                            "Expires in " {move || left(seconds.get())}
                        </p>
                    </div>
                    <div class="phone-connect-about">
                        <p>
                            "Do not share this code. Until it is used or expires, anyone who scans \
                             it is signed in as you."
                        </p>
                        {(!https).then(|| view! {
                            <p class="muted small">
                                "Irori does not serve https, so the app cannot connect at home. \
                                 Start Irori with --tls, or enter only an outside address."
                            </p>
                        })}
                        {unknown.then(|| view! {
                            <p class="muted small">
                                "Irori did not find its address on your home network. If it was \
                                 started for this computer only, start it with --bind 0.0.0.0:8480 \
                                 --allow-unauthenticated-lan."
                            </p>
                        })}
                        {https.then(|| field(
                            "Home address",
                            "How the phone reaches Irori on your home network.",
                            home,
                        ))}
                        {tunnel.then(|| view! {
                            <p class="muted small">
                                "An extension makes Irori reachable from the internet, but Irori \
                                 does not know the address. Add that extension's device on the \
                                 Devices page and create a new code, or enter the address here."
                            </p>
                        })}
                        {field(
                            "Outside address",
                            "How the phone reaches Irori from the internet, for example through a \
                             Cloudflare Tunnel. Leave it empty if you have none.",
                            outside,
                        )}
                        <button type="button" class="press" on:click=hide>
                            "Cancel code"
                        </button>
                    </div>
                </div>
            }.into_any()
        }}
        {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made() -> PhoneCode {
        PhoneCode {
            code: "c0de".into(),
            seconds: 300,
            https: true,
            fingerprint: Some("AB:CD".into()),
            home: None,
            outside: None,
            outside_unknown: false,
        }
    }

    #[test]
    fn the_code_holds_one_thing_a_line() {
        assert_eq!(
            text(
                &made(),
                " https://192.168.1.20:8480/settings ",
                "home.example.com"
            )
            .as_deref(),
            Ok("Irori phone 1\n192.168.1.20:8480\nhome.example.com\nAB:CD\nc0de")
        );
        let bare = PhoneCode {
            fingerprint: None,
            ..made()
        };
        assert_eq!(
            text(&bare, "", "home.example.com").as_deref(),
            Ok("Irori phone 1\n\nhome.example.com\n\nc0de")
        );
    }

    #[test]
    fn an_address_is_written_as_the_app_reads_it() {
        for (typed, written) in [
            ("HTTPS://Home.Example.com/settings", "home.example.com"),
            ("home.example.com:443", "home.example.com"),
            ("192.168.1.20:08480", "192.168.1.20:8480"),
            ("[FD00::1]:8480", "[fd00::1]:8480"),
            ("[fd00::1]", "[fd00::1]"),
            ("my_home.local", "my_home.local"),
            ("münchen.example", "münchen.example"),
        ] {
            assert_eq!(address(typed).as_deref(), Ok(written), "{typed}");
        }
    }

    #[test]
    fn an_address_the_app_cannot_use_draws_no_code() {
        for (home, outside) in [
            ("", " "),
            ("http://192.168.1.20", ""),
            ("a b", ""),
            ("a\nb", ""),
            ("me@home", ""),
            ("https://", ""),
            ("same.example", "https://same.example/"),
            ("same.example", "HTTPS://Same.Example:443"),
            ("same.example:8480", "same.example"),
            ("same.example.:8480", "same.example"),
            ("[fd00::1]:8480", "[fd00::1]"),
            ("ftp://a.example", ""),
            ("a.example:0", ""),
            ("a.example:99999", ""),
            ("a.example:", ""),
            ("a.example:+80", ""),
            ("a..example", ""),
            ("192.168.1.020", ""),
            ("192.168.1", ""),
            ("fd00::1", ""),
            ("[fd00::1", ""),
        ] {
            assert!(
                text(&made(), home, outside).is_err(),
                "{home:?} {outside:?}"
            );
        }
    }

    #[test]
    fn the_time_left_reads_as_a_clock() {
        assert_eq!(
            (left(300), left(61), left(9)),
            ("5:00".into(), "1:01".into(), "0:09".into())
        );
    }
}

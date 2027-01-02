//! The Phone app row of Settings: a QR code that connects the Android app to this home and signs
//! its person in.
//!
//! The addresses come first, filled in with what the server knows: a sign-in code lasts five
//! minutes, so none is made until there is an address to put beside it. The QR code is put
//! together here. What it holds is read by `Connection.kt` in `android/`.

use leptos::prelude::*;
use leptos::task::spawn_local;
use web_sys::js_sys::Date;

use crate::api::{self, PhoneAddresses, PhoneCode};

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

/// The home and the outside address as they go into the code, or what is wrong with them.
fn addresses(home: &str, outside: &str) -> Result<(String, String), &'static str> {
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
    Ok((home, outside))
}

/// The text of the QR code: one thing a line, an absent one an empty line.
fn text(made: &PhoneCode, home: &str, outside: &str) -> String {
    let fingerprint = made.fingerprint.as_deref().unwrap_or_default();
    [MARK, home, outside, fingerprint, &made.code].join("\n")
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
    // What Irori knows of its own addresses, asked before a code is made.
    let known = RwSignal::new(None::<PhoneAddresses>);
    // The code, and the two addresses it was made for.
    let made = RwSignal::new(None::<(PhoneCode, String, String)>);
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

    let look = move || {
        trouble.set(None);
        spawn_local(async move {
            match api::phone_addresses().await {
                Ok(found) => {
                    home.set(found.home.clone().unwrap_or_default());
                    outside.set(found.outside.clone().unwrap_or_default());
                    known.set(Some(found));
                }
                Err(why) => trouble.set(Some(why)),
            }
        });
    };
    let may = Memo::new(move |_| signed_in());
    Effect::new(move |_| {
        if may.get() && known.with_untracked(Option::is_none) {
            look();
        }
    });

    let ready = Memo::new(move |_| addresses(&home.get(), &outside.get()));
    let empty = move || home.with(|h| h.trim().is_empty()) && outside.with(|o| o.trim().is_empty());
    let make = move || {
        let Ok((to_home, to_outside)) = ready.get_untracked() else {
            return;
        };
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        trouble.set(None);
        spawn_local(async move {
            match api::make_phone_code().await {
                Ok(code) => {
                    seconds.set(code.seconds);
                    ends.set_value(Date::now() + code.seconds as f64 * 1000.0);
                    made.set(Some((code, to_home, to_outside)));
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
            if let Some((code, to_home, to_outside)) = made.get() {
                let to = |label: &'static str, address: String| {
                    (!address.is_empty()).then(|| view! {
                        <div><dt class="muted small">{label}</dt><dd>{address}</dd></div>
                    })
                };
                return view! {
                    <div class="phone-connect">
                        <div class="phone-connect-code">
                            {crate::qr::view(&text(&code, &to_home, &to_outside))}
                            <p class="muted small" role="timer">
                                "Expires in " {move || left(seconds.get())}
                            </p>
                        </div>
                        <div class="phone-connect-about">
                            <p>
                                "Do not share this code. Until it is used or expires, anyone who \
                                 scans it is signed in as you."
                            </p>
                            <dl>
                                {to("Home address", to_home)}
                                {to("Outside address", to_outside)}
                            </dl>
                            <button type="button" class="press" on:click=hide>
                                "Cancel code"
                            </button>
                        </div>
                    </div>
                }.into_any();
            }
            let Some(found) = known.get() else {
                // Nothing to press while it is asked; a way to ask again once that failed.
                return trouble.with(Option::is_some).then(|| view! {
                    <button type="button" class="press" on:click=move |_| look()>
                        "Try again"
                    </button>
                }).into_any();
            };
            let https = found.https;
            // With no way in from outside yet, home is a choice of its own, and it needs https.
            let choice = !https && found.outside.is_none() && !found.outside_unknown;
            const FOUND: &str = "Found by Irori. Change it if the phone uses another address.";
            view! {
                <form
                    class="phone-connect-about"
                    on:submit=move |event| {
                        event.prevent_default();
                        make();
                    }
                >
                    {choice.then(|| view! {
                        <div class="phone-connect-way">
                            <h4>"Only at home"</h4>
                            <p class="muted small">
                                "The app connects over https only, and this Irori does not serve \
                                 it. Stop Irori, add these options to the command that starts it, \
                                 and open this page again:"
                            </p>
                            <code>
                                <span>"--tls"</span> " "
                                <span>"--bind 0.0.0.0:8480"</span> " "
                                <span>"--allow-unauthenticated-lan"</span>
                            </code>
                            <p class="muted small">
                                "The browser then warns once about the certificate, because Irori \
                                 made it itself."
                            </p>
                        </div>
                        <h4>"At home and away"</h4>
                    })}
                    {https.then(|| field(
                        "Home address",
                        if found.home.is_some() {
                            FOUND
                        } else {
                            "How the phone reaches Irori on your home network. Irori did not find \
                             it. If Irori was started for this computer only, start it with \
                             --bind 0.0.0.0:8480 --allow-unauthenticated-lan."
                        },
                        home,
                    ))}
                    {field(
                        "Outside address",
                        if found.outside.is_some() {
                            FOUND
                        } else if found.outside_unknown {
                            "An extension makes Irori reachable from the internet, but Irori does \
                             not know the address. Enter it here, or add that extension's device on \
                             the Devices page."
                        } else if https {
                            "How the phone reaches Irori from the internet, for example through a \
                             Cloudflare Tunnel. Leave it empty if you have none."
                        } else {
                            "How the phone reaches Irori from the internet, for example through a \
                             Cloudflare Tunnel."
                        },
                        outside,
                    )}
                    {(!choice).then(|| view! {
                        <p class="muted small">
                            {if https {
                                "With both addresses, the app uses the home address when it \
                                 answers and the outside address when it does not. One is enough."
                            } else {
                                "The phone uses the outside address at home too. To let it connect \
                                 directly at home, start Irori with --tls, and change the address \
                                 of Irori in the tunnel's settings to https."
                            }}
                        </p>
                    })}
                    {move || ready.get().err().filter(|_| !empty()).map(|why| view! {
                        <p class="why">{why}</p>
                    })}
                    <button
                        type="submit"
                        class="press"
                        disabled=move || busy.get() || ready.with(Result::is_err)
                    >
                        "Show QR code"
                    </button>
                </form>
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
            fingerprint: Some("AB:CD".into()),
        }
    }

    /// The text of the code for addresses as they were typed.
    fn written(made: &PhoneCode, home: &str, outside: &str) -> Result<String, &'static str> {
        addresses(home, outside).map(|(home, outside)| text(made, &home, &outside))
    }

    #[test]
    fn the_code_holds_one_thing_a_line() {
        assert_eq!(
            written(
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
            written(&bare, "", "home.example.com").as_deref(),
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
            assert!(addresses(home, outside).is_err(), "{home:?} {outside:?}");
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

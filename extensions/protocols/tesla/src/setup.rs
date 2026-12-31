//! Setting up, as steps in the extension's settings, one at a time: the public key on the person's website and
//! registered with Tesla, signing in, and Irori's key on each car. None of them waits on a car:
//! a sleeping car doesn't hold setup up (Home Assistant's #181487).

use irori_types::{Name, UniqueId, Waiting, WaitingCopy, WaitingLater, WaitingLink};
use p256::PublicKey;
use p256::pkcs8::DecodePublicKey;

use crate::api::{Api, ApiError, Region};
use crate::keys::{self, Key};

/// The unique id the account's device has, which its setup steps belong to.
pub const ACCOUNT_DEVICE: &str = "tesla_account";

/// How registering with Tesla went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registered {
    /// Tesla has the app's key, and it's this key.
    Yes,
    /// Tesla registered the app, but with another key: the website serves a different one.
    KeyDiffers,
    /// Tesla refused to register the app, in its words per region.
    Refused(String),
    /// Tesla does not accept the Client ID and secret, in its words.
    BadSecret(String),
}

/// Registers the app with Tesla in both regions (it's harmless to do again) and checks the key
/// Tesla took from the website is `key`. An error is one to try again later, or billing.
pub async fn register(api: Api, domain: String, key: Key) -> Result<Registered, ApiError> {
    let mut registered = Vec::new();
    let mut refusals = Vec::new();
    let mut bad_secret = None;
    for region in Region::ALL {
        match api.register(region, &domain).await {
            Ok(()) => registered.push(region),
            Err(
                error @ (ApiError::Billing(_)
                | ApiError::Server(_)
                | ApiError::Unreachable(_)
                | ApiError::RateLimited(_)),
            ) => return Err(error),
            // Only the app's own sign-in answers so: the website and its key are not the problem.
            Err(ApiError::Refused {
                status: 401,
                message,
            }) => bad_secret = Some(message),
            Err(error) => refusals.push(format!("{}: {}", region.label(), error.describe())),
        }
    }
    if registered.is_empty() {
        if let Some(words) = bad_secret {
            return Ok(Registered::BadSecret(words));
        }
        return Ok(Registered::Refused(refusals.join("; ")));
    }
    for region in registered {
        let tesla_has = api.registered_key(region, &domain).await?;
        if !tesla_has.is_some_and(|has| same_key(&has, &key)) {
            return Ok(Registered::KeyDiffers);
        }
    }
    Ok(Registered::Yes)
}

/// Whether the key Tesla has on file is `key`. Tesla gives it as the point in hex; a PEM is
/// read too, in case that changes.
pub fn same_key(tesla_has: &str, key: &Key) -> bool {
    let tesla_has = tesla_has.trim();
    if tesla_has.contains("BEGIN") {
        return PublicKey::from_public_key_pem(tesla_has).is_ok_and(|has| has == key.public());
    }
    let hex: String = tesla_has
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    hex == key.public_hex()
}

/// Where the website has to serve the public key.
pub fn key_address(domain: &str) -> String {
    format!("https://{domain}{}", keys::WELL_KNOWN)
}

/// Where a person adds Irori's key to a car, on their phone with the Tesla app.
pub fn virtual_key_address(domain: &str, vin: &str) -> String {
    format!("https://www.tesla.com/_ak/{domain}?vin={vin}")
}

fn account_step(reason: String) -> Waiting {
    Waiting {
        unique_id: UniqueId::try_from(ACCOUNT_DEVICE).expect("a valid id"),
        name: Name::try_from("Tesla account").expect("a valid name"),
        reason,
        secret: None,
        link: None,
        copy: None,
        step: None,
        action: None,
        later: None,
        alternative: false,
    }
}

/// What each step is in the manifest's `setup`, counted from 1.
mod step {
    pub const APP: u8 = 1;
    pub const KEY: u8 = 2;
    pub const SIGN_IN: u8 = 3;
    pub const CAR: u8 = 4;
}

/// Shown while Irori registers the app with Tesla, before it's known whether the website has the
/// key. `trouble` is why that is being tried again, if it failed.
pub fn checking_step(trouble: Option<String>) -> Waiting {
    let reason = match trouble {
        Some(why) => {
            format!("Irori could not check the key with Tesla: {why}. Irori will try again.")
        }
        None => "Irori checks the key with Tesla.".to_owned(),
    };
    Waiting {
        step: Some(step::KEY),
        ..account_step(reason)
    }
}

/// Step 1 again, when the private key in the settings cannot be used. `why` is the health's words.
pub fn unusable_key_step(why: String) -> Waiting {
    Waiting {
        step: Some(step::APP),
        ..account_step(why)
    }
}

/// Shown after signing in until the first list of cars and sites. `trouble` is why there is
/// none, if asking for it failed.
pub fn looking_step(trouble: Option<String>) -> Waiting {
    Waiting {
        step: Some(step::CAR),
        ..account_step(
            trouble.unwrap_or_else(|| "Irori looks for your cars and energy sites.".to_owned()),
        )
    }
}

/// The step that corrects the Client ID and secret, when Tesla does not accept them.
pub fn secret_step(words: &str) -> Waiting {
    Waiting {
        step: Some(step::APP),
        ..account_step(format!(
            "Tesla did not accept the Client ID or the Client Secret ({}). Copy them again from \
             developer.tesla.com, then save.",
            words.trim_end_matches('.')
        ))
    }
}

/// How to give Irori a public address, for the way that needs no website.
const REMOTE_ACCESS: &str = "https://github.com/irori-org/irori_os/blob/main/docs/remote-access.md";

/// The step that puts the public key where Tesla reads it, when Tesla refused the app or has
/// another key for it: the two ways to do it, of which the person picks one. `asked` is whether
/// the person pressed the check themself: the first check, which Irori does on its own, is refused
/// for everyone whose website has no key yet, and saying so then would only read as a failure.
pub fn key_steps(domain: &str, key: &Key, why: &Registered, asked: bool) -> Vec<Waiting> {
    let address = key_address(domain);
    let differs = *why == Registered::KeyDiffers;
    let refused = match why {
        Registered::Refused(words) if asked => format!(
            "Tesla did not accept the key: {words}. Make sure that the Allowed Origin of your \
             Tesla app is https://{domain}.\n"
        ),
        _ => String::new(),
    };
    let way = |id: &str, name: &str, reason: String| Waiting {
        unique_id: UniqueId::try_from(id).expect("a valid id"),
        name: Name::try_from(name).expect("a valid name"),
        step: Some(step::KEY),
        action: Some("check_key".into()),
        alternative: true,
        ..account_step(reason)
    };
    // Said first, and as an answer when the person pressed the check: the step looks the same after.
    let not_ready = |what: &str| match (differs, asked) {
        (true, true) => format!("Checked. Not ready: {domain} {what}.\n"),
        (true, false) => format!("Not ready: {domain} {what}.\n"),
        (false, _) => String::new(),
    };
    let elsewhere = not_ready("opens a different website");
    let old_key = not_ready("has a different key");
    let other_program = if differs {
        "Does another program use the different key? Then do not replace it. Paste its private key \
         in step 1.\n"
    } else {
        ""
    };
    vec![
        Waiting {
            link: Some(WaitingLink {
                label: "Open the instructions".into(),
                url: REMOTE_ACCESS.into(),
                scan: false,
            }),
            ..way(
                "tesla_key_by_irori",
                "Irori publishes the key",
                format!(
                    "{refused}{elsewhere}1. Connect {domain} to this Irori. The Cloudflare Tunnel \
                     extension can do this.\n\
                     2. Press Check the key."
                ),
            )
        },
        Waiting {
            link: Some(WaitingLink {
                label: "Open the address".into(),
                url: address.clone(),
                scan: false,
            }),
            copy: Some(WaitingCopy {
                label: "Public key".into(),
                text: key.public_pem(),
            }),
            ..way(
                "tesla_key_on_website",
                "I use a different website",
                format!(
                    "{refused}{old_key}{other_program}1. Save the key below on your website, at this \
                     address:\n{address}\n\
                     2. Press Check the key."
                ),
            )
        },
    ]
}

/// The step that signs in, with the link to Tesla's sign-in page.
pub fn sign_in_step(url: String, again: bool) -> Waiting {
    let first = if again {
        "Tesla signed Irori out. "
    } else {
        ""
    };
    Waiting {
        link: Some(WaitingLink {
            label: "Open the sign-in page".into(),
            url,
            scan: false,
        }),
        step: Some(step::SIGN_IN),
        action: Some("sign_in".into()),
        ..account_step(format!(
            "{first}Open the sign-in page, sign in, and allow all access."
        ))
    }
}

/// The step that adds Irori's key to a car, so it takes commands. Reading works meanwhile, so
/// the person can put it off.
pub fn virtual_key_step(domain: &str, vin: &str, name: &str, put_off: bool) -> Option<Waiting> {
    Some(Waiting {
        unique_id: UniqueId::try_from(vin).ok()?,
        name: Name::try_from(name.trim())
            .or_else(|_| Name::try_from(vin))
            .ok()?,
        reason: "Irori can read this car. To send commands, Irori needs a key on the car.\n\
                 Scan the code with the phone that has the Tesla app, and approve the key. If you \
                 use that phone now, open the link instead. If the car asks for your key card, put \
                 the card on the console. Then press I approved the key."
            .into(),
        secret: None,
        link: Some(WaitingLink {
            label: "Add the key to the car".into(),
            url: virtual_key_address(domain, vin),
            scan: true,
        }),
        copy: None,
        step: Some(step::CAR),
        action: Some("check_car".into()),
        later: Some(WaitingLater {
            action: "car_later".into(),
            chosen: put_off,
        }),
        alternative: false,
    })
}

#[cfg(test)]
mod tests {
    use p256::pkcs8::{EncodePublicKey, LineEnding};

    use super::*;

    #[test]
    fn the_key_tesla_has_is_compared_whatever_its_shape() {
        let key = Key::generate().expect("a key");
        let other = Key::generate().expect("a key");
        assert!(same_key(&key.public_hex(), &key));
        assert!(same_key(
            &format!(" {}\n", key.public_hex().to_uppercase()),
            &key
        ));
        assert!(!same_key(&other.public_hex(), &key));
        let pem = key.public().to_public_key_pem(LineEnding::LF).expect("pem");
        assert!(same_key(&pem, &key));
        assert!(!same_key("", &key));
    }

    #[test]
    fn every_step_is_a_valid_waiting_item() {
        let key = Key::generate().expect("a key");
        let ways = key_steps("tesla.example.com", &key, &Registered::KeyDiffers, false);
        let [by_irori, step] = <[Waiting; 2]>::try_from(ways).expect("two ways");
        assert!(by_irori.alternative && step.alternative);
        assert!(by_irori.copy.is_none(), "no file to save");
        assert_eq!(
            step.link.as_ref().map(|link| link.url.as_str()),
            Some("https://tesla.example.com/.well-known/appspecific/com.tesla.3p.public-key.pem")
        );
        assert!(
            step.copy
                .as_ref()
                .is_some_and(|copy| copy.text.contains("PUBLIC KEY"))
        );
        let car = virtual_key_step("tesla.example.com", "5YJ3E1EA7KF000001", "Red car", false)
            .expect("a step");
        assert_eq!(
            car.link.as_ref().map(|link| link.url.clone()),
            Some("https://www.tesla.com/_ak/tesla.example.com?vin=5YJ3E1EA7KF000001".into())
        );
        assert!(car.link.as_ref().is_some_and(|link| link.scan), "a phone's");
        let signed_out = sign_in_step("https://auth.tesla.com/x".into(), true);
        assert!(signed_out.reason.contains("signed Irori out"));
        // Each says which of the manifest's steps it is, and what finishes it is one of its actions.
        let manifest =
            irori_protocol::parse_manifest(include_str!("../irori-extension.toml")).expect("valid");
        let protocol = &manifest.contributes.protocol[0];
        for step in [
            by_irori,
            step,
            signed_out,
            car,
            secret_step("invalid_client"),
            checking_step(None),
        ] {
            serde_json::to_value(&step).expect("serialises");
            let place = usize::from(step.step.expect("a setup step"));
            assert!((1..=protocol.setup.len()).contains(&place));
            let later = step.later.as_ref().map(|later| &later.action);
            for action in step.action.iter().chain(later) {
                assert!(protocol.actions.iter().any(|known| {
                    known.id == *action && known.place == irori_types::ActionPlace::Setup
                }));
            }
        }
        // Pressing the check says that it checked, although the step is the same as before.
        for way in key_steps("tesla.example.com", &key, &Registered::KeyDiffers, true) {
            assert!(way.reason.starts_with("Checked. Not ready"));
        }
        let refused = Registered::Refused("not found".into());
        for first in key_steps("tesla.example.com", &key, &refused, false) {
            assert!(
                !first.reason.contains("not found"),
                "expected the first time"
            );
        }
        for asked in key_steps("tesla.example.com", &key, &refused, true) {
            assert!(asked.reason.contains("not found"));
        }
    }
}

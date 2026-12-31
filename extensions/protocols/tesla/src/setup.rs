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
        unavailable: None,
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

/// The most of a page that is read to find what this Irori serves.
const MOST_READ: usize = 16 * 1024;

/// Whether the page at `address` shows `served`, as it does when the domain opens this Irori.
pub async fn shows(http: &irori_cloud::reqwest::Client, address: &str, served: &str) -> bool {
    let Ok(mut response) = http.get(address).send().await else {
        return false;
    };
    let mut page = Vec::new();
    while page.len() < MOST_READ {
        match response.chunk().await {
            Ok(Some(chunk)) => page.extend_from_slice(&chunk),
            _ => break,
        }
    }
    String::from_utf8_lossy(&page).contains(served)
}

/// Why Irori cannot publish the key.
pub fn not_reached(domain: &str) -> String {
    format!(
        "Not available: {domain} does not open this Irori from the internet. To connect it, you \
         can use the Cloudflare Tunnel extension"
    )
}

/// The step that proves to Tesla that the domain is the person's, when Tesla refused the app or
/// has another key for it: why, then the two ways to do it. `asked` is whether the person had the
/// key checked: the first check, which Irori does on its own, fails for everyone whose domain has
/// no key yet, and saying so then would only read as a failure. `reached` is whether the domain
/// opens this Irori.
pub fn key_steps(
    domain: &str,
    key: &Key,
    why: &Registered,
    asked: bool,
    reached: Option<bool>,
) -> Vec<Waiting> {
    let address = key_address(domain);
    let differs = *why == Registered::KeyDiffers;
    let outcome = match why {
        Registered::Refused(words) if asked => format!(
            "\nTesla did not accept the key: {words}. Make sure that the Allowed Origin of your \
             Tesla app is https://{domain}."
        ),
        Registered::KeyDiffers if asked => {
            format!("\nNot done yet: Tesla found a different key at {domain}.")
        }
        _ => String::new(),
    };
    let other_program = if differs {
        "\nA different key is there now. If another program uses it, do not replace it. Paste its \
         private key in step 1."
    } else {
        ""
    };
    let way = |id: &str, name: &str, action: &str, reason: String| Waiting {
        unique_id: UniqueId::try_from(id).expect("a valid id"),
        name: Name::try_from(name).expect("a valid name"),
        step: Some(step::KEY),
        action: Some(action.into()),
        alternative: true,
        ..account_step(reason)
    };
    vec![
        Waiting {
            step: Some(step::KEY),
            ..account_step(format!(
                "Tesla must read Irori's public key at {domain}. This proves that you own the \
                 domain.{outcome}"
            ))
        },
        Waiting {
            unavailable: match reached {
                Some(true) => None,
                Some(false) => Some(format!("{}.", not_reached(domain))),
                None => Some(format!("Irori checks if {domain} opens this Irori.")),
            },
            ..way(
                "tesla_key_by_irori",
                "Publish key",
                "publish_key",
                format!(
                    "Irori shows its public key at {domain}. A public key is safe to share. The \
                     private key stays in Irori."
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
                label: "Public key (safe to share)".into(),
                text: key.public_pem(),
            }),
            ..way(
                "tesla_key_by_person",
                "I will do it",
                "check_key",
                format!(
                    "1. Save the public key below as a file at this address:\n{address}\n\
                     2. Press Check the key.{other_program}"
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
        unavailable: None,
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
        let ways = key_steps(
            "tesla.example.com",
            &key,
            &Registered::KeyDiffers,
            false,
            Some(true),
        );
        let [why, publish, step] = <[Waiting; 3]>::try_from(ways).expect("why, and two ways");
        assert!(!why.alternative && publish.alternative && step.alternative);
        assert!(!why.reason.contains("different key"), "nobody asked yet");
        assert!(publish.unavailable.is_none());
        for reached in [None, Some(false)] {
            let ways = key_steps(
                "tesla.example.com",
                &key,
                &Registered::KeyDiffers,
                false,
                reached,
            );
            assert!(ways[1].unavailable.is_some(), "{reached:?}");
            assert!(ways[2].unavailable.is_none(), "always possible");
        }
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
            why,
            publish,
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
        let refused = Registered::Refused("not found".into());
        let said = |why: &Registered, asked| {
            let ways = key_steps("tesla.example.com", &key, why, asked, None);
            ways[0].reason.clone()
        };
        assert!(
            !said(&refused, false).contains("not found"),
            "expected the first time"
        );
        assert!(said(&refused, true).contains("not found"));
        // The step looks the same after a check, so it says how that went.
        assert!(said(&Registered::KeyDiffers, true).contains("different key"));
    }
}

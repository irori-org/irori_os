//! Setting up, as steps in the extension's settings, one at a time: the public key on the person's website and
//! registered with Tesla, signing in, and Irori's key on each car. None of them waits on a car:
//! a sleeping car doesn't hold setup up (Home Assistant's #181487).

use irori_types::{Name, UniqueId, Waiting, WaitingCopy, WaitingLink};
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
            format!("Irori could not check your website with Tesla: {why}. It tries again.")
        }
        None => "Irori checks your website with Tesla. This takes a few seconds.".to_owned(),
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
            "{}. Copy the Client ID and the Client Secret again from your app on \
             developer.tesla.com, and save.",
            words.trim_end_matches('.')
        ))
    }
}

/// The step that puts the public key on the website, when Tesla refused the app or has another
/// key for it. `asked` is whether the person pressed the check themself: the first check, which
/// Irori does on its own, is refused for everyone whose website has no key yet, and saying so
/// then would only read as a failure.
pub fn key_step(domain: &str, key: &Key, why: &Registered, asked: bool) -> Waiting {
    let address = key_address(domain);
    let trouble = match why {
        Registered::Yes | Registered::BadSecret(_) => String::new(),
        Registered::KeyDiffers => format!(
            "\nTesla has a different key for {domain} now. If another program uses this Tesla \
             app, do not replace its key. Open step 1 and paste that program's private key: then \
             nothing changes on the website or the car."
        ),
        Registered::Refused(_) if !asked => String::new(),
        Registered::Refused(words) => format!(
            "\nTesla's answer to the last check: {words}. If your website shows the key, check that \
             {domain} is the Allowed Origin of your app on developer.tesla.com."
        ),
    };
    let reason = format!(
        "Tesla reads this key from your website to know that Irori is yours. Save the text below \
         as a file at this address:\n{address}\n\
         Open the address to see that it shows the key. Then press Check the key.{trouble}"
    );
    Waiting {
        link: Some(WaitingLink {
            label: "Open the address".into(),
            url: address,
        }),
        copy: Some(WaitingCopy {
            label: "Public key".into(),
            text: key.public_pem(),
        }),
        step: Some(step::KEY),
        action: Some("check_key".into()),
        ..account_step(reason)
    }
}

/// The step that signs in, with the link to Tesla's sign-in page.
pub fn sign_in_step(url: String, again: bool) -> Waiting {
    let first = if again {
        "Tesla signed Irori out, so sign in again. "
    } else {
        ""
    };
    Waiting {
        link: Some(WaitingLink {
            label: "Open Tesla's sign-in page".into(),
            url,
        }),
        step: Some(step::SIGN_IN),
        action: Some("sign_in".into()),
        ..account_step(format!(
            "{first}Open Tesla's sign-in page, sign in, and allow everything that Irori asks for."
        ))
    }
}

/// The step that adds Irori's key to a car, so it takes commands. Reading works meanwhile.
pub fn virtual_key_step(domain: &str, vin: &str, name: &str) -> Option<Waiting> {
    Some(Waiting {
        unique_id: UniqueId::try_from(vin).ok()?,
        name: Name::try_from(name.trim())
            .or_else(|_| Name::try_from(vin))
            .ok()?,
        reason: "Irori can read this car now. To send it commands, the car needs Irori's key.\n\
                 On the phone that has the Tesla app, open the link below and approve the key. If \
                 the car asks, tap your key card on the console. Then press the button below.\n\
                 Without this step, everything except commands to the car works."
            .into(),
        secret: None,
        link: Some(WaitingLink {
            label: "Add the key to the car".into(),
            url: virtual_key_address(domain, vin),
        }),
        copy: None,
        step: Some(step::CAR),
        action: Some("check_car".into()),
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
        let step = key_step("tesla.example.com", &key, &Registered::KeyDiffers, false);
        assert_eq!(
            step.link.as_ref().map(|link| link.url.as_str()),
            Some("https://tesla.example.com/.well-known/appspecific/com.tesla.3p.public-key.pem")
        );
        assert!(
            step.copy
                .as_ref()
                .is_some_and(|copy| copy.text.contains("PUBLIC KEY"))
        );
        let car =
            virtual_key_step("tesla.example.com", "5YJ3E1EA7KF000001", "Red car").expect("a step");
        assert_eq!(
            car.link.as_ref().map(|link| link.url.clone()),
            Some("https://www.tesla.com/_ak/tesla.example.com?vin=5YJ3E1EA7KF000001".into())
        );
        let signed_out = sign_in_step("https://auth.tesla.com/x".into(), true);
        assert!(signed_out.reason.contains("signed Irori out"));
        // Each says which of the manifest's steps it is, and what finishes it is one of its actions.
        let manifest =
            irori_protocol::parse_manifest(include_str!("../irori-extension.toml")).expect("valid");
        let protocol = &manifest.contributes.protocol[0];
        for step in [
            step,
            signed_out,
            car,
            secret_step("invalid_client"),
            checking_step(None),
        ] {
            serde_json::to_value(&step).expect("serialises");
            let place = usize::from(step.step.expect("a setup step"));
            assert!((1..=protocol.setup.len()).contains(&place));
            if let Some(action) = &step.action {
                assert!(protocol.actions.iter().any(|known| {
                    known.id == *action && known.place == irori_types::ActionPlace::Setup
                }));
            }
        }
        let refused = Registered::Refused("not found".into());
        let first = key_step("tesla.example.com", &key, &refused, false);
        assert!(
            !first.reason.contains("not found"),
            "expected the first time"
        );
        let asked = key_step("tesla.example.com", &key, &refused, true);
        assert!(asked.reason.contains("not found"));
    }
}

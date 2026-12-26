//! SwitchBot's webhook: the cloud tells Irori of a change as it happens, at an address the owner
//! opened from the internet. A change then costs none of the account's calls.
//!
//! An account sends its events to one address. If it already sends them somewhere else (Home
//! Assistant does this), Irori leaves that alone, says so, and goes on reading as before. The only
//! address it ever deletes is one it registered itself.
//!
//! SwitchBot doesn't sign its events. The address ends with a secret made here, and an event is
//! believed only when it came to that address.

use irori_protocol::ProtocolContext;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::mpsc;

use crate::cloud::{Cloud, CloudError};
use crate::{Done, spent};

pub const KEY: &str = "webhook";

/// This extension's id, as it is in the address of its webhook.
const EXTENSION: &str = "switchbot";

/// What is kept between runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Saved {
    /// The end of the address: 32 random bytes as hex.
    secret: Option<String>,
    /// The address Irori gave SwitchBot, to delete it again. Kept from before SwitchBot is told,
    /// so an answer that never arrives doesn't leave an address nobody deletes.
    registered: Option<String>,
}

/// What the settings ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wanted {
    Off,
    /// At this address, from `https://` up to the path.
    At(String),
    /// The address given can't be used, and why.
    Bad(&'static str),
}

/// Reads the address Irori has from the internet, as the owner typed it.
pub fn wanted(typed: Option<&str>) -> Wanted {
    let Some(typed) = typed.map(str::trim).filter(|typed| !typed.is_empty()) else {
        return Wanted::Off;
    };
    let host = match typed.split_once("://") {
        Some((scheme, host)) if scheme.eq_ignore_ascii_case("https") => host,
        Some(_) => return Wanted::Bad("the address must start with https://"),
        None => typed,
    }
    .trim_end_matches('/');
    let plain = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'));
    if plain {
        Wanted::At(format!("https://{}", host.to_ascii_lowercase()))
    } else {
        Wanted::Bad("enter only the address, for example https://home.example.com")
    }
}

/// How it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// Not asked for.
    Off,
    /// SwitchBot hasn't answered yet.
    Asking,
    /// SwitchBot sends its events here.
    Registered,
    /// It isn't working, and why, as a sentence for the person.
    Not(String),
}

const NO_ACCOUNT: &str = "sign in to SwitchBot in this extension's settings.";

#[derive(Debug)]
pub struct Webhook {
    wanted: Wanted,
    saved: Saved,
    pub standing: Standing,
}

/// What came of asking SwitchBot, off the loop.
#[derive(Debug)]
pub struct Settled {
    pub standing: Standing,
    /// The address SwitchBot has from Irori now.
    registered: Option<String>,
    /// SwitchBot couldn't be asked: worth trying again soon.
    pub again: bool,
}

impl Webhook {
    /// `account` is whether there is an account to register the address on.
    pub async fn new(
        ctx: &ProtocolContext,
        typed: Option<&str>,
        saved: Option<Saved>,
        account: bool,
    ) -> Self {
        let mut hook = Self {
            wanted: wanted(typed),
            saved: saved.unwrap_or_default(),
            standing: Standing::Off,
        };
        if hook.forget_secret() {
            hook.save(ctx).await;
        }
        match &hook.wanted {
            Wanted::Off => {}
            Wanted::Bad(why) => hook.standing = Standing::Not(format!("{why}.")),
            Wanted::At(_) if hook.saved.secret.is_none() => {
                let mut bytes = [0u8; 32];
                // No random source, no secret: never a guessable one.
                if getrandom::fill(&mut bytes).is_err() {
                    hook.wanted = Wanted::Bad("");
                    hook.standing =
                        Standing::Not("this machine's random number source failed.".into());
                    return hook;
                }
                hook.saved.secret = Some(bytes.iter().map(|b| format!("{b:02x}")).collect());
                hook.save(ctx).await;
            }
            Wanted::At(_) => {}
        }
        if matches!(hook.wanted, Wanted::At(_)) {
            hook.standing = if account {
                Standing::Asking
            } else {
                Standing::Not(NO_ACCOUNT.into())
            };
        }
        hook
    }

    /// There is another account to register the address on now, or none.
    pub fn account(&mut self, account: bool) {
        if matches!(self.wanted, Wanted::At(_)) {
            self.standing = if account {
                Standing::Asking
            } else {
                Standing::Not(NO_ACCOUNT.into())
            };
        }
    }

    async fn save(&self, ctx: &ProtocolContext) {
        if let Ok(value) = serde_json::to_value(&self.saved) {
            let _ = ctx.store(KEY, value).await;
        }
    }

    /// The address SwitchBot should send to.
    fn address(&self) -> Option<String> {
        match (&self.wanted, &self.saved.secret) {
            (Wanted::At(base), Some(secret)) => {
                Some(format!("{base}/api/webhooks/{EXTENSION}/{secret}"))
            }
            _ => None,
        }
    }

    /// Whether there is anything to ask SwitchBot: an address to register, or an old one to
    /// delete.
    pub fn has_work(&self) -> bool {
        self.address().is_some() || self.saved.registered.is_some()
    }

    /// What to ask SwitchBot. The new address is kept first, so it can be deleted later whatever
    /// happens to the answer.
    pub fn work(&self) -> Work {
        Work {
            address: self.address(),
            registered: self.saved.registered.clone(),
        }
    }

    /// The work left when the extension is removed: deleting its address.
    pub fn removal(&self) -> Work {
        Work {
            address: None,
            registered: self.saved.registered.clone(),
        }
    }

    /// An address is about to be given to SwitchBot.
    pub async fn registering(&mut self, ctx: &ProtocolContext) {
        self.saved.registered = self.address();
        self.save(ctx).await;
    }

    pub async fn settled(&mut self, ctx: &ProtocolContext, settled: Settled) {
        self.standing = match settled.standing {
            Standing::Off if matches!(self.wanted, Wanted::Bad(_)) => self.standing.clone(),
            standing => standing,
        };
        let changed = self.saved.registered != settled.registered;
        self.saved.registered = settled.registered;
        if self.forget_secret() || changed {
            self.save(ctx).await;
        }
    }

    /// Forgets the secret once the webhook is off and SwitchBot has no address with it, so turning
    /// the webhook on again makes a new one. Answers whether there was one.
    fn forget_secret(&mut self) -> bool {
        !matches!(self.wanted, Wanted::At(_))
            && self.saved.registered.is_none()
            && self.saved.secret.take().is_some()
    }

    /// Whether a message came to the address Irori made. Every byte is compared, so how long it
    /// takes says nothing of how much was right.
    pub fn accepts(&self, token: &str) -> bool {
        let Some(secret) = self.address().and(self.saved.secret.as_ref()) else {
            return false;
        };
        secret.len() == token.len()
            && secret
                .bytes()
                .zip(token.bytes())
                .fold(0u8, |differs, (a, b)| differs | (a ^ b))
                == 0
    }
}

/// One round of asking SwitchBot.
#[derive(Debug)]
pub struct Work {
    address: Option<String>,
    registered: Option<String>,
}

/// What to do after SwitchBot said where it sends its events.
#[derive(Debug)]
pub enum Next {
    Done(Settled),
    /// Nothing is registered: give it this address.
    Register(String),
}

impl Work {
    pub fn is_nothing(&self) -> bool {
        self.address.is_none() && self.registered.is_none()
    }

    fn settled(&self, standing: Standing) -> Settled {
        Settled {
            standing,
            registered: self.registered.clone(),
            again: false,
        }
    }

    fn failed(&self, doing: &str, error: &CloudError) -> Settled {
        Settled {
            again: !matches!(error, CloudError::Refused { .. }),
            ..self.settled(Standing::Not(format!("{doing}: {}.", error.describe())))
        }
    }

    /// Asks where events go, and deletes an address of Irori's own that is no longer wanted.
    /// `done` is told of each call.
    pub async fn look(&self, cloud: &Cloud, done: &mpsc::Sender<Done>) -> Next {
        if self.address.is_none() {
            return Next::Done(self.take_back(cloud, done).await);
        }
        spent(done).await;
        let urls = match cloud.webhooks().await {
            Ok(urls) => urls,
            Err(error) => {
                return Next::Done(self.failed(
                    "Irori registered nothing, because SwitchBot did not say where the account's events go now",
                    &error,
                ));
            }
        };
        let listed = |url: &Option<String>| url.as_ref().is_some_and(|url| urls.contains(url));
        if let Some(address) = &self.address
            && urls.contains(address)
        {
            return Next::Done(Settled {
                standing: Standing::Registered,
                registered: Some(address.clone()),
                again: false,
            });
        }
        let ours = listed(&self.registered);
        if let Some(old) = self.registered.as_ref().filter(|_| ours) {
            spent(done).await;
            if let Err(error) = cloud.delete_webhook(old).await {
                return Next::Done(self.failed("Irori's earlier address was not deleted", &error));
            }
        }
        let others = urls.len() > usize::from(ours);
        match &self.address {
            Some(_) if others => Next::Done(Settled {
                standing: Standing::Not(
                    "this account already sends its events to another address, probably Home Assistant's, and Irori did not replace it. To use Irori's, remove the other one first."
                        .into(),
                ),
                registered: None,
                again: false,
            }),
            Some(address) => Next::Register(address.clone()),
            None => Next::Done(self.settled(Standing::Off)),
        }
    }

    /// Deletes the address Irori registered, if any, and nothing else.
    pub async fn take_back(&self, cloud: &Cloud, done: &mpsc::Sender<Done>) -> Settled {
        let gone = Settled {
            standing: Standing::Off,
            registered: None,
            again: false,
        };
        let Some(old) = &self.registered else {
            return gone;
        };
        spent(done).await;
        let Err(error) = cloud.delete_webhook(old).await else {
            return gone;
        };
        // Refused because someone else already deleted it is as good as deleted.
        if matches!(error, CloudError::Refused { .. }) {
            spent(done).await;
            if matches!(cloud.webhooks().await, Ok(urls) if !urls.contains(old)) {
                return gone;
            }
        }
        self.failed(
            "Irori's address was not deleted from the SwitchBot account",
            &error,
        )
    }

    pub async fn register(cloud: &Cloud, address: String) -> Settled {
        match cloud.set_webhook(&address).await {
            Ok(()) => Settled {
                standing: Standing::Registered,
                registered: Some(address),
                again: false,
            },
            // It may have been registered all the same: the address stays kept.
            Err(error) => Settled {
                standing: Standing::Not(format!(
                    "SwitchBot did not accept Irori's address: {}.",
                    error.describe()
                )),
                registered: Some(address),
                again: !matches!(error, CloudError::Refused { .. }),
            },
        }
    }
}

/// A device's change, as SwitchBot sends it.
#[derive(Debug)]
pub struct Event {
    /// The device's MAC address, as the account lists it.
    pub id: String,
    pub context: Map<String, Value>,
    /// When it happened (Unix milliseconds), when SwitchBot says.
    pub at: Option<u64>,
}

/// Reads an event. `None` for anything that isn't a device's change.
pub fn event(body: &str) -> Option<Event> {
    let body: Value = serde_json::from_str(body).ok()?;
    if body.get("eventType")?.as_str()? != "changeReport" {
        return None;
    }
    let context = body.get("context")?.as_object()?.clone();
    Some(Event {
        id: crate::settings::mac(context.get("deviceMac")?.as_str()?)?,
        at: context.get("timeOfSample").and_then(Value::as_u64),
        context,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_https_address_is_used() {
        for typed in ["https://Home.example.com/", " home.example.com "] {
            assert_eq!(
                wanted(Some(typed)),
                Wanted::At("https://home.example.com".into())
            );
        }
        assert_eq!(wanted(None), Wanted::Off);
        assert_eq!(wanted(Some("  ")), Wanted::Off);
        for typed in [
            "http://home.example.com",
            "https://home.example.com/irori",
            "https://user@home.example.com",
            "https://",
        ] {
            assert!(matches!(wanted(Some(typed)), Wanted::Bad(_)), "{typed}");
        }
    }

    #[test]
    fn a_change_is_read_and_anything_else_is_not() {
        let read = event(
            r#"{"eventType":"changeReport","eventVersion":"1","context":{"deviceType":"WoContact","deviceMac":"aa:bb:cc:dd:ee:06","openState":"open","timeOfSample":123456789}}"#,
        )
        .expect("a change");
        assert_eq!(read.id, "AABBCCDDEE06");
        assert_eq!(read.at, Some(123_456_789));
        for body in [
            "",
            "[]",
            r#"{"eventType":"other","context":{"deviceMac":"AABBCCDDEE06"}}"#,
            r#"{"eventType":"changeReport","context":{"deviceMac":"../../x"}}"#,
        ] {
            assert!(event(body).is_none(), "{body}");
        }
    }
}

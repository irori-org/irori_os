//! `irori update`: looks for a newer Irori, asks, installs it, and waits until it is back.
//!
//! The server does the work, as it does for the button on its page (`self_update`): it makes
//! the backup, checks the download and restarts. So this also updates an Irori elsewhere.

use std::time::{Duration, Instant};

use irori_client::{Client, Health, Home};
use irori_types::{Capabilities, Entity, EntityState, State, UpdateState};
use serde_json::{Value, json};

use super::args::UpdateArgs;
use super::{connect, output, prompt};
use crate::system_device::{CHECK_FAILED, EXTENSION_UPDATE, OWN_UPDATE};

/// How often the server is asked how it goes.
const ASK_EVERY: Duration = Duration::from_millis(500);
/// How long a look for a release gets: the server asks GitHub for its extensions, then for Irori.
const LOOK_WITHIN: Duration = Duration::from_secs(75);
/// How long an install gets: a backup, up to ten minutes of download, and the restart.
const INSTALL_WITHIN: Duration = Duration::from_secs(20 * 60);

fn err(error: irori_client::Error) -> String {
    output::explain(&error)
}

/// How long Irori may say nothing at all: it restarts in seconds, and a big change to its
/// database can take a minute or two.
const SILENT_FOR: Duration = Duration::from_secs(3 * 60);

/// An update entity with what it last said.
struct Update<'a> {
    entity: &'a Entity,
    state: &'a EntityState,
    says: &'a UpdateState,
}

impl Update<'_> {
    fn can_install(&self) -> bool {
        matches!(&self.entity.capabilities, Capabilities::Update(can) if can.install)
    }

    /// Why the last look for a release failed, if it did.
    fn check_failed(&self) -> Option<&str> {
        self.state
            .attributes
            .iter()
            .find(|(key, _)| key.as_str() == CHECK_FAILED)
            .and_then(|(_, why)| why.as_str())
    }
}

fn updates(home: &Home) -> impl Iterator<Item = Update<'_>> {
    home.entities
        .iter()
        .filter(|entity| entity.protocol.as_str() == irori_core::SYSTEM_PROTOCOL)
        .filter_map(|entity| {
            let state = home.states.iter().find(|s| s.entity_id == entity.id)?;
            match &state.state {
                Some(State::Update(says)) => Some(Update {
                    entity,
                    state,
                    says,
                }),
                _ => None,
            }
        })
}

/// Irori's own. Found by what it is: its id can be changed by a person.
fn own(home: &Home) -> Result<Update<'_>, String> {
    updates(home)
        .find(|update| update.entity.unique_id.as_str() == OWN_UPDATE)
        .ok_or_else(|| "This Irori does not show its updates to you.".to_owned())
}

/// The extensions with an update waiting, by id.
fn extensions(home: &Home) -> Vec<String> {
    updates(home)
        .filter(|update| update.says.available)
        .filter_map(|update| {
            let id = update.entity.unique_id.as_str();
            id.strip_prefix(EXTENSION_UPDATE).map(str::to_owned)
        })
        .collect()
}

/// Whether `now` is the answer to a look asked for when the state was `before`.
fn answered(before: &EntityState, now: &Update<'_>) -> bool {
    now.state.last_reported != before.last_reported
        && (now.says.latest_version.is_some() || now.check_failed().is_some())
}

/// Why the install asked for when the state was `before` failed, if it did. A failure from an
/// earlier try stays in the state until this one begins, and is not this one's.
fn install_failed(before: &EntityState, now: &Update<'_>) -> Option<String> {
    (now.state.last_updated != before.last_updated && !now.says.in_progress)
        .then(|| now.says.last_error.clone())
        .flatten()
}

async fn home(client: &Client) -> Result<Home, String> {
    client.get("/api/home").await.map_err(err)
}

async fn call(client: &Client, entity: &Entity, command: &str) -> Result<(), String> {
    let body = json!({ "entity_id": entity.id, "command": command });
    client
        .post::<Value>("/api/command", &body)
        .await
        .map(|_| ())
        .map_err(err)
}

/// Asks the server to look for a release, and waits for what it finds.
async fn look(client: &Client) -> Result<Home, String> {
    let first = home(client).await?;
    let before = own(&first)?;
    call(client, before.entity, "check").await?;
    let asked = Instant::now();
    loop {
        tokio::time::sleep(ASK_EVERY).await;
        let now = home(client).await?;
        if answered(before.state, &own(&now)?) {
            return Ok(now);
        }
        if asked.elapsed() > LOOK_WITHIN {
            return Err(
                "Irori did not find out in time whether there is a new version.".to_owned(),
            );
        }
    }
}

/// Waits for the new version to answer, or for the reason that it does not.
async fn installed(
    client: &Client,
    before: &EntityState,
    was: &Health,
    silent_for: Duration,
) -> Result<Health, String> {
    let asked = Instant::now();
    let mut heard = asked;
    loop {
        tokio::time::sleep(ASK_EVERY).await;
        // No answer is part of it: Irori restarts.
        if heard.elapsed() > silent_for {
            return Err(
                "Irori stopped to restart and does not answer. Look at its log, and start it \
                 again if it is not running. The version from before the update is next to its \
                 binary, as `irori.previous`."
                    .to_owned(),
            );
        }
        if let Ok(health) = client.get::<Health>("/api/health").await {
            heard = Instant::now();
            if health.version != was.version {
                return Ok(health);
            }
            if health.boot_id != was.boot_id {
                return Err(format!(
                    "Irori restarted, but it is still version {}.",
                    was.version
                ));
            }
            if let Ok(home) = home(client).await
                && let Some(why) = install_failed(before, &own(&home)?)
            {
                return Err(why);
            }
        }
        if asked.elapsed() > INSTALL_WITHIN {
            return Err(
                "The update did not finish in 20 minutes. Look at `irori logs`.".to_owned(),
            );
        }
    }
}

pub async fn update(args: UpdateArgs) -> Result<(), String> {
    let link = connect::connect(&args.remote)?;
    let say = |line: &str| {
        if !link.json {
            eprintln!("{line}");
        }
    };
    say("Looking for a new version...");
    let home = look(&link.client).await?;
    let found = own(&home)?;
    if let Some(why) = found.check_failed() {
        return Err(why.to_owned());
    }
    let is = found.says.installed_version.clone().unwrap_or_default();
    let latest = found.says.latest_version.clone().unwrap_or_default();
    let waiting = extensions(&home);
    let finish = |updated: bool, version: &str, sentence: String| {
        let value = json!({
            "version": version,
            "latest_version": latest,
            "available": found.says.available && !updated,
            "updated": updated,
            "extensions": waiting,
        });
        output::show(link.json, &value, || {
            println!("{sentence}");
            if !waiting.is_empty() {
                println!("Extensions with an update: {}.", waiting.join(", "));
                println!("Install one with `irori extensions install <id> --update`.");
            }
        })
    };
    if found.says.is_skipped() {
        let sentence = format!(
            "Irori {latest} is available, but this version was skipped. This is Irori {is}. To \
             install it, undo the skip on the Devices page."
        );
        return finish(false, &is, sentence);
    }
    if !found.says.available {
        return finish(
            false,
            &is,
            format!("Irori {is} is installed. There is no newer version."),
        );
    }
    let notes = found
        .says
        .release_url
        .as_ref()
        .map(|url| format!("\nWhat is new: {url}"))
        .unwrap_or_default();
    let available = format!("Irori {latest} is available. This is Irori {is}.{notes}");
    if args.check {
        return finish(false, &is, available);
    }
    if !found.can_install() {
        return Err(format!(
            "{available}\nThis Irori cannot update itself. Update it with the method used to \
             install it."
        ));
    }
    say(&available);
    if !prompt::confirm(
        "Update Irori? It makes a backup, installs the new version and restarts. Devices and \
         automations stop for a few seconds.",
        link.yes,
        link.json,
    )? {
        return finish(false, &is, "Nothing was changed.".to_owned());
    }
    let was: Health = link.client.get("/api/health").await.map_err(err)?;
    call(&link.client, found.entity, "install").await?;
    say("Installing. This can take a few minutes...");
    let now = installed(&link.client, found.state, &was, SILENT_FOR).await?;
    finish(
        true,
        &now.version,
        format!("Irori was updated from {is} to {}.", now.version),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(entity: &str, unique_id: &str, seconds: u32, state: Value, attributes: Value) -> Home {
        let at = format!("2027-01-02T10:00:{seconds:02}Z");
        serde_json::from_value(json!({
            "devices": [], "areas": [],
            "entities": [{
                "id": entity, "protocol": irori_core::SYSTEM_PROTOCOL, "unique_id": unique_id, "name": "Irori",
                "capabilities": { "kind": "update", "install": true, "check": true },
            }],
            "states": [{
                "entity_id": entity, "availability": "available", "state": state,
                "attributes": attributes,
                "last_changed": at, "last_updated": at, "last_reported": at,
                "context": {
                    "id": "01JAZ5E8Q0W3N4R5T6Y7V8V9W0",
                    "origin": { "type": "device", "protocol": irori_core::SYSTEM_PROTOCOL },
                },
            }],
        }))
        .expect("a home")
    }

    fn irori(seconds: u32, state: Value, attributes: Value) -> Home {
        home("update.renamed", OWN_UPDATE, seconds, state, attributes)
    }

    #[test]
    fn a_look_is_answered_by_a_later_report_that_says_something() {
        let nothing = json!({ "kind": "update", "available": false });
        let latest = json!({ "kind": "update", "available": false, "latest_version": "1.11.0" });
        let first = irori(1, latest.clone(), json!({}));
        let before = own(&first).expect("found under any id").state;
        let is = |home: Home| answered(before, &own(&home).expect("an update"));
        assert!(!is(irori(1, latest.clone(), json!({}))), "not reported yet");
        assert!(!is(irori(2, nothing.clone(), json!({}))), "still looking");
        assert!(is(irori(2, latest, json!({}))));
        assert!(is(irori(2, nothing, json!({ CHECK_FAILED: "offline" }))));
    }

    #[test]
    fn an_earlier_failure_is_not_this_installs() {
        let failed = json!({ "kind": "update", "available": true, "last_error": "No room." });
        let running = json!({ "kind": "update", "available": true, "in_progress": true });
        let first = irori(1, failed.clone(), json!({}));
        let before = own(&first).expect("an update").state;
        let why = |home: Home| install_failed(before, &own(&home).expect("an update"));
        assert_eq!(why(irori(1, failed.clone(), json!({}))), None);
        assert_eq!(why(irori(2, running, json!({}))), None);
        assert_eq!(why(irori(3, failed, json!({}))), Some("No room.".into()));
    }

    #[tokio::test]
    async fn an_irori_that_does_not_come_back_is_said_soon() {
        // Bound and dropped: nothing listens there.
        let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback");
        let at = socket.local_addr().expect("an address");
        drop(socket);
        let client = irori_client::Builder::new(format!("http://{at}"))
            .and_then(irori_client::Builder::build)
            .expect("a client");
        let first = irori(1, json!({ "kind": "update", "available": true }), json!({}));
        let before = own(&first).expect("an update").state;
        let was: Health = serde_json::from_value(json!({
            "status": "ok", "version": "1.10.0", "commit": "c", "built_at": "b", "boot_id": "i",
            "uptime_ms": 1, "features": [], "sqlite": { "version": "3", "journal_mode": "wal", "ok": true },
        }))
        .expect("a health");
        let why = installed(&client, before, &was, Duration::from_millis(600)).await;
        assert!(why.is_err_and(|why| why.contains("does not answer")));
    }

    #[test]
    fn only_extensions_with_an_update_are_named() {
        let id = format!("{EXTENSION_UPDATE}mqtt");
        let with = |available: bool| {
            let state = json!({ "kind": "update", "available": available });
            extensions(&home("update.irori_mqtt", &id, 1, state, json!({})))
        };
        assert_eq!(with(true), ["mqtt"]);
        assert!(with(false).is_empty());
        let own = json!({ "kind": "update", "available": true });
        assert!(extensions(&irori(1, own, json!({}))).is_empty());
    }
}

//! What the calendar extension can be told: the calendars by name, and a link for each.
//!
//! ```toml
//! # extensions/ical.toml
//! calendars = ["Family", "Bins"]
//!
//! # secrets.toml
//! [ical.links]
//! Family = "https://calendar.google.com/calendar/ical/…/basic.ics"
//! ```
//!
//! Whoever has a link can read the whole calendar, so links are secrets (`writeOnly`): kept in
//! `secrets.toml`, never sent back to a page, and never printed or logged. A calendar without a
//! link waits for one, with a box for it on the Devices page.

use std::collections::BTreeMap;

use irori_cloud::Secret;
use irori_cloud::reqwest::Url;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer};

/// How often each calendar is read, when the settings don't say.
pub const DEFAULT_MINUTES: u32 = 15;
/// The longest name. An entity's own limit is higher, but its id is made from it.
const LONGEST_NAME: usize = 60;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// A name for each calendar, for example `Family`. A calendar without a link then shows a
    /// link field on the Devices page. Removing a name here does not delete its link: the link
    /// stays in `secrets.toml` and is used again if the name returns.
    #[schemars(title = "Calendars")]
    pub calendars: Vec<String>,
    /// iCalendar (ICS) link of each calendar, as `name=link` pairs separated by commas. The link
    /// is normally entered on the Devices page instead. Entering links here replaces all of them,
    /// and they can then be changed only here.
    /// For a Google calendar, use "Secret address in iCal format" under Settings, Integrate
    /// calendar.
    #[serde(deserialize_with = "links_by_name")]
    #[schemars(title = "Links", schema_with = "links_schema")]
    pub links: Links,
    /// Interval in minutes between reads of each calendar, 5 to 1440. Default: 15.
    #[serde(deserialize_with = "minutes")]
    #[schemars(title = "Read interval (minutes)", range(min = 5, max = 1440))]
    pub refresh_minutes: Option<u32>,
}

/// The link of each calendar, by its name.
#[derive(Debug, Default)]
pub struct Links {
    by_name: BTreeMap<String, Secret>,
    /// Whether they are one text of `name=link` pairs in `secrets.toml`, rather than a table.
    pub typed: bool,
}

/// One calendar the settings name.
#[derive(Debug)]
pub struct Named {
    pub name: String,
    /// Where it's read from, or what is needed for it to be.
    pub link: Result<Url, String>,
}

impl Settings {
    pub fn every(&self) -> i64 {
        i64::from(self.refresh_minutes.unwrap_or(DEFAULT_MINUTES)) * 60
    }

    /// The calendars, each once, in the order given.
    pub fn named(&self) -> Result<Vec<Named>, String> {
        let mut all: Vec<Named> = Vec::new();
        for name in &self.calendars {
            let name = name.trim();
            if name.is_empty() || all.iter().any(|named| named.name == name) {
                continue;
            }
            if name.chars().count() > LONGEST_NAME {
                return Err(format!(
                    "A calendar name must be at most {LONGEST_NAME} characters."
                ));
            }
            if name.contains("://") {
                // Not quoted: it is a link, typed where the name goes.
                return Err(
                    "A calendar name contains a link. Enter only a name under Calendars, and the \
                     link on the Devices page."
                        .to_owned(),
                );
            }
            all.push(Named {
                name: name.to_owned(),
                link: match self.links.by_name.get(name) {
                    Some(link) => read_link(link),
                    None => Err("Link required.".to_owned()),
                },
            });
        }
        Ok(all)
    }
}

/// A link as it can be asked for. Never quotes it: the link is what gives access.
fn read_link(link: &Secret) -> Result<Url, String> {
    let text = link.expose();
    // What a "subscribe" button gives: the same address, for a calendar app to open.
    let text = match text.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("webcal") => format!("https://{rest}"),
        _ => text.to_owned(),
    };
    Url::parse(&text)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        .ok_or_else(|| {
            "The link is not valid. It must begin with https://, http:// or webcal://.".to_owned()
        })
}

/// Links, as a table by name or as `name=link` pairs. The whole setting is `writeOnly`, so
/// wherever links are typed they go to `secrets.toml`, and never come back to a page.
fn links_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "writeOnly": true,
        "anyOf": [
            { "type": "object", "additionalProperties": { "type": "string" } },
            { "type": "string" }
        ],
    })
}

/// Errors here never quote what was given: it is a secret, and the reason is logged and shown.
fn links_by_name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Links, D::Error> {
    use serde::de::Error;
    let given = serde_json::Value::deserialize(deserializer)?;
    let typed = given.is_string();
    let entries: Vec<(String, String)> = match given {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::String(text) => pairs(&text),
        serde_json::Value::Object(table) => table
            .into_iter()
            .map(|(name, link)| match link {
                serde_json::Value::String(link) => Ok((name, link)),
                _ => Err(D::Error::custom("a link in ical.links is not text")),
            })
            .collect::<Result<_, _>>()?,
        _ => {
            return Err(D::Error::custom(
                "ical.links must be a table by calendar name, or a list of `name=link` pairs",
            ));
        }
    };
    Ok(Links {
        by_name: entries
            .into_iter()
            .map(|(name, link)| (name.trim().to_owned(), Secret::from(link.trim().to_owned())))
            .collect(),
        typed,
    })
}

/// `Family=https://…, Bins=https://…`. A link can have commas and `=` in it: a comma ends one
/// only where another `name=scheme://` follows.
fn pairs(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for piece in text.split_inclusive([',', '\n']) {
        let bare = piece.trim_end_matches([',', '\n']);
        let begins = bare.split_once('=').filter(|(name, link)| {
            let scheme = link.trim_start().split("://").next().unwrap_or_default();
            !name.contains("://")
                && link.contains("://")
                && scheme.chars().all(|c| c.is_ascii_alphabetic())
        });
        match (begins, out.last_mut()) {
            (Some((name, link)), _) => out.push((name.to_owned(), link.to_owned())),
            // The rest of a link with a comma in it.
            (None, Some((_, link))) if !bare.trim().is_empty() => {
                link.push(',');
                link.push_str(bare);
            }
            (None, None) if !bare.trim().is_empty() => tracing::warn!(
                "an entry in ical.links was ignored: it does not have the form `name=link`"
            ),
            _ => {}
        }
    }
    out
}

fn minutes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    match Option::<u32>::deserialize(deserializer)? {
        Some(minutes) if !(5..=1440).contains(&minutes) => Err(serde::de::Error::custom(
            "refresh_minutes is between 5 and 1440",
        )),
        minutes => Ok(minutes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(value: serde_json::Value) -> Settings {
        serde_json::from_value(value).expect("settings")
    }

    fn links(settings: &Settings) -> Vec<(String, Result<String, String>)> {
        settings
            .named()
            .expect("names")
            .into_iter()
            .map(|named| (named.name, named.link.map(|url| url.to_string())))
            .collect()
    }

    #[test]
    fn each_name_has_its_link_or_waits_for_one() {
        let read = settings(json!({
            "calendars": ["Family", " Bins ", "Family", ""],
            "links": { "Family": "webcal://example.com/family.ics", "Gone": "https://example.com/x" }
        }));
        assert_eq!(
            links(&read),
            [
                (
                    "Family".to_owned(),
                    Ok("https://example.com/family.ics".to_owned())
                ),
                ("Bins".to_owned(), Err("Link required.".to_owned())),
            ]
        );
    }

    #[test]
    fn links_can_be_typed_as_pairs_and_have_commas_in_them() {
        let read = settings(json!({
            "calendars": ["Family", "Bins"],
            "links": "Family=https://example.com/a.ics?ids=1,2&k=v, Bins = http://127.0.0.1:9/b.ics"
        }));
        assert_eq!(
            links(&read),
            [
                (
                    "Family".to_owned(),
                    Ok("https://example.com/a.ics?ids=1,2&k=v".to_owned())
                ),
                ("Bins".to_owned(), Ok("http://127.0.0.1:9/b.ics".to_owned())),
            ]
        );
    }

    #[test]
    fn nothing_says_what_a_link_is() {
        let secret = "s3cret-token";
        let read = settings(json!({
            "calendars": ["Family"], "links": { "Family": format!("ftp://example.com/{secret}") }
        }));
        assert!(!format!("{read:?}").contains(secret));
        assert!(!format!("{:?}", links(&read)).contains(secret));

        let wrong = serde_json::from_value::<Settings>(json!({ "links": [secret] }))
            .expect_err("a list")
            .to_string();
        assert!(!wrong.contains(secret), "{wrong}");
        let misplaced = settings(json!({ "calendars": [format!("https://x.test/{secret}")] }))
            .named()
            .expect_err("a link for a name");
        assert!(!misplaced.contains(secret), "{misplaced}");
    }

    #[test]
    fn the_interval_has_a_least() {
        assert_eq!(settings(json!({})).every(), 900);
        assert!(serde_json::from_value::<Settings>(json!({ "refresh_minutes": 1 })).is_err());
    }
}

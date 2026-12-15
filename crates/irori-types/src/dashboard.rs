//! Dashboards (`docs/specs/dashboards.md`): what a dashboard's `dashboard.toml` says, which
//! entities its patterns reach, and what a dashboard's files may be.
//!
//! The server checks a dashboard with this when it is saved, and the shell checks every bridge
//! message a dashboard's page sends with the same code.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{EntityId, EntityKind, PackagePath, UserId};

/// The only bridge contract there is.
pub const BRIDGE: u32 = 1;
/// The most files one dashboard holds.
pub const MOST_FILES: usize = 64;
/// The most bytes one dashboard's files hold together.
pub const MOST_BYTES: usize = 1_500_000;
/// The longest name, in characters.
pub const NAME_MAX: usize = 80;
/// The longest description, in characters.
pub const DESCRIBED_MAX: usize = 200;
/// The longest glyph, in characters of SVG path data.
pub const ICON_MAX: usize = 2_000;
/// The file a dashboard's page starts from.
pub const ENTRY: &str = "index.html";
/// The file that describes a dashboard. It is not one of the page's files.
pub const DESCRIPTION: &str = "dashboard.toml";

/// Which theme a dashboard is drawn in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Follows the device.
    #[default]
    Auto,
    Dark,
    Light,
}

impl Theme {
    /// Whether the page is drawn dark, given whether the device prefers dark.
    pub fn dark(self, device_prefers_dark: bool) -> bool {
        match self {
            Self::Auto => device_prefers_dark,
            Self::Dark => true,
            Self::Light => false,
        }
    }

    /// The theme a screen asks for in its address (`?theme=dark`), if it is one.
    pub fn from_query(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }
}

/// `dashboard.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dashboard {
    pub name: String,
    /// What the screen is for, in a sentence, shown with its name in the list.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// The dashboard's glyph in Irori's sidebar: SVG path data in a 24 by 24 box, drawn as a
    /// line in the sidebar's colour. Only the shape: the shell draws it, never the dashboard.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon: String,
    pub bridge: u32,
    #[serde(default)]
    pub theme: Theme,
    /// Patterns of the entities the page may read.
    #[serde(default)]
    pub entities: Vec<String>,
    /// Patterns of the entities the page may send commands to, and read.
    #[serde(default)]
    pub control: Vec<String>,
    /// Regular users who may open the dashboard. The owner always may.
    #[serde(default)]
    pub people: Vec<UserId>,
}

impl Dashboard {
    /// Everything about the description that can be wrong, in one sentence.
    pub fn check(&self) -> Result<(), String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("`name` must not be empty".to_owned());
        }
        if name.chars().count() > NAME_MAX {
            return Err(format!("`name` must be at most {NAME_MAX} characters"));
        }
        if self.description.chars().count() > DESCRIBED_MAX {
            return Err(format!(
                "`description` must be at most {DESCRIBED_MAX} characters"
            ));
        }
        check_icon(&self.icon)?;
        if self.bridge != BRIDGE {
            return Err(format!(
                "`bridge` must be {BRIDGE}: this version of Irori has no bridge {}",
                self.bridge
            ));
        }
        for (field, patterns) in [("entities", &self.entities), ("control", &self.control)] {
            for pattern in patterns {
                check_pattern(pattern).map_err(|why| format!("`{field}`: {why}"))?;
            }
        }
        Ok(())
    }

    /// Whether the page may read `entity`.
    pub fn may_read(&self, entity: &str) -> bool {
        any_matches(&self.entities, entity) || self.may_control(entity)
    }

    /// Whether the page may send `entity` a command.
    pub fn may_control(&self, entity: &str) -> bool {
        any_matches(&self.control, entity)
    }

    /// Whether `person` may open it. An owner may open every dashboard.
    pub fn open_to(&self, person: &UserId) -> bool {
        self.people.contains(person)
    }

    /// The patterns that match none of `entities`: probably a typing mistake.
    pub fn unmatched<'a>(&'a self, entities: &[&str]) -> Vec<&'a str> {
        self.entities
            .iter()
            .chain(&self.control)
            .filter(|pattern| !entities.iter().any(|entity| matches(pattern, entity)))
            .map(String::as_str)
            .collect()
    }
}

/// Whether `icon` is SVG path data and nothing else: path commands, numbers and the spaces and
/// commas between them. The shell draws it inside its own `<path>`, so it can be no more than a
/// shape.
pub fn check_icon(icon: &str) -> Result<(), String> {
    if icon.chars().count() > ICON_MAX {
        return Err(format!("`icon` must be at most {ICON_MAX} characters"));
    }
    let path_data = |c: char| {
        c.is_ascii_digit()
            || c.is_ascii_whitespace()
            || matches!(c, '.' | ',' | '-' | '+' | 'e' | 'E')
            || "MmLlHhVvCcSsQqTtAaZz".contains(c)
    };
    if !icon.chars().all(path_data) {
        return Err(
            "`icon` must be SVG path data only, like \"M4 20h16M12 4v12\": path commands and \
             numbers"
                .to_owned(),
        );
    }
    Ok(())
}

/// Whether `pattern` is one: `*`, an entity id, or an entity id cut short and ending in `*`.
pub fn check_pattern(pattern: &str) -> Result<(), String> {
    if pattern == "*" {
        return Ok(());
    }
    let Some(prefix) = pattern.strip_suffix('*') else {
        return EntityId::try_from(pattern.to_owned())
            .map(|_| ())
            .map_err(|why| format!("`{pattern}` is not an entity id or a pattern: {why}"));
    };
    let wrong = || {
        format!(
            "`{pattern}` is not a pattern: write `*`, an entity id, or the start of one \
             followed by `*`, such as `light.*` or `light.living_room_*`"
        )
    };
    let (kind, rest) = prefix.split_once('.').ok_or_else(wrong)?;
    if EntityKind::from_domain(kind).is_none()
        || !rest
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(wrong());
    }
    Ok(())
}

/// Whether `pattern` matches `entity`. A pattern that is not one matches nothing.
pub fn matches(pattern: &str, entity: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    match pattern.strip_suffix('*') {
        Some(prefix) => prefix.contains('.') && entity.starts_with(prefix),
        None => pattern == entity,
    }
}

/// Whether any of `patterns` matches `entity`.
pub fn any_matches(patterns: &[String], entity: &str) -> bool {
    patterns.iter().any(|pattern| matches(pattern, entity))
}

/// Whether `files` can be a dashboard's page: an `index.html`, package paths only, and within
/// the limits.
pub fn check_files(files: &BTreeMap<String, String>) -> Result<(), String> {
    if !files.contains_key(ENTRY) {
        return Err(format!("a dashboard needs an `{ENTRY}`"));
    }
    if files.len() > MOST_FILES {
        return Err(format!("a dashboard holds at most {MOST_FILES} files"));
    }
    let bytes: usize = files.values().map(String::len).sum();
    if bytes > MOST_BYTES {
        return Err(format!(
            "a dashboard's files hold at most {MOST_BYTES} bytes together; these hold {bytes}"
        ));
    }
    for path in files.keys() {
        if path == DESCRIPTION {
            return Err(format!(
                "`{DESCRIPTION}` is the dashboard's description, not one of its page's files"
            ));
        }
        PackagePath::try_from(path.clone()).map_err(|why| format!("`{path}`: {why}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dashboard(entities: &[&str], control: &[&str]) -> Dashboard {
        Dashboard {
            name: "Living room".to_owned(),
            description: String::new(),
            icon: String::new(),
            bridge: BRIDGE,
            theme: Theme::Auto,
            entities: entities.iter().map(|p| (*p).to_owned()).collect(),
            control: control.iter().map(|p| (*p).to_owned()).collect(),
            people: Vec::new(),
        }
    }

    #[test]
    fn patterns_are_a_star_an_id_or_the_start_of_one() {
        for good in [
            "*",
            "light.*",
            "light.living_room_*",
            "media_player.tv",
            "sensor.a*",
        ] {
            assert_eq!(check_pattern(good), Ok(()), "{good}");
        }
        for bad in [
            "",
            "light",
            "light*",
            "*.tv",
            "light.Living*",
            "nothing.*",
            "light.a*b",
            "light.*.x",
            "**",
        ] {
            assert!(check_pattern(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_pattern_matches_what_it_says_and_nothing_more() {
        assert!(matches("*", "light.hall"));
        assert!(matches("light.*", "light.hall"));
        assert!(!matches("light.*", "switch.hall"));
        assert!(matches("light.living_room_*", "light.living_room_lamp"));
        assert!(!matches("light.living_room_*", "light.living_lamp"));
        assert!(matches("media_player.tv", "media_player.tv"));
        assert!(!matches("media_player.tv", "media_player.tv_2"));
        // A star with no kind before it is not a pattern, and reaches nothing.
        assert!(!matches("light*", "light.hall"));
    }

    #[test]
    fn what_a_page_may_control_it_may_read_and_not_the_other_way() {
        let board = dashboard(&["sensor.*"], &["light.hall"]);
        assert!(board.may_read("sensor.lux"));
        assert!(!board.may_control("sensor.lux"));
        assert!(board.may_read("light.hall"));
        assert!(board.may_control("light.hall"));
        assert!(!board.may_read("lock.front_door"));
        assert!(!dashboard(&[], &[]).may_read("light.hall"));
    }

    #[test]
    fn a_description_is_checked_as_a_whole() {
        assert_eq!(dashboard(&["light.*"], &[]).check(), Ok(()));
        let mut board = dashboard(&[], &[]);
        board.name = "  ".to_owned();
        assert!(board.check().is_err());
        let mut board = dashboard(&[], &[]);
        board.bridge = 2;
        assert!(board.check().expect_err("refused").contains("bridge"));
        let board = dashboard(&[], &["light"]);
        assert!(board.check().expect_err("refused").starts_with("`control`"));
    }

    #[test]
    fn the_description_is_read_from_toml_with_its_defaults() {
        let board: Dashboard = toml::from_str("name = \"Hall\"\nbridge = 1\n").expect("parses");
        assert_eq!(board.theme, Theme::Auto);
        assert!(board.entities.is_empty() && board.control.is_empty() && board.people.is_empty());
        assert!(toml::from_str::<Dashboard>("name = \"Hall\"\nbridge = 1\ncards = []\n").is_err());
        let board: Dashboard =
            toml::from_str("name = \"Hall\"\nbridge = 1\ntheme = \"dark\"\n").expect("parses");
        assert!(board.theme.dark(false));
        assert!(!Theme::Light.dark(true));
        assert!(Theme::Auto.dark(true));
    }

    #[test]
    fn unmatched_patterns_are_named() {
        let board = dashboard(&["light.*", "sensor.gone"], &["switch.*"]);
        assert_eq!(
            board.unmatched(&["light.hall", "switch.fan"]),
            vec!["sensor.gone"]
        );
    }

    #[test]
    fn a_page_needs_an_entry_and_only_its_own_paths() {
        let page = |paths: &[&str]| -> BTreeMap<String, String> {
            paths
                .iter()
                .map(|p| ((*p).to_owned(), String::new()))
                .collect()
        };
        assert_eq!(
            check_files(&page(&["index.html", "app.js", "img/a.svg"])),
            Ok(())
        );
        assert!(check_files(&page(&["app.js"])).is_err());
        assert!(check_files(&page(&["index.html", "../x.js"])).is_err());
        assert!(check_files(&page(&["index.html", ".hidden"])).is_err());
        assert!(check_files(&page(&["index.html", "dashboard.toml"])).is_err());
        let mut big = page(&["index.html"]);
        big.insert("index.html".to_owned(), "x".repeat(MOST_BYTES + 1));
        assert!(check_files(&big).is_err());
    }

    #[test]
    fn an_icon_is_path_data_and_nothing_else() {
        let mut board = dashboard(&["*"], &[]);
        board.icon = "M4 20h16M12 4v12 l-3.5e1,2 z".into();
        assert!(board.check().is_ok());
        for bad in ["<script>", "M4 4\" onload=\"x", "url(#a)", "M0 0;"] {
            board.icon = bad.into();
            assert!(board.check().is_err(), "{bad}");
        }
        board.icon = "M1 1".repeat(ICON_MAX);
        assert!(board.check().is_err());
    }

    #[test]
    fn a_description_is_optional_and_short() {
        let mut board = dashboard(&["*"], &[]);
        assert_eq!(board.check(), Ok(()));
        board.description = "x".repeat(DESCRIBED_MAX + 1);
        board.check().expect_err("refused");
        let read: Dashboard = toml::from_str("name = \"Hall\"\nbridge = 1\n").expect("read");
        assert_eq!(read.description, "");
    }
}

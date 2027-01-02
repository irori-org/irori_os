//! What the shell needs to run a dashboard's page (`docs/specs/dashboards.md` §6): which list
//! each bridge op is checked against, and the colours of each theme.

/// What a bridge op needs from the dashboard's lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    /// Nothing: `hello`, `home` (which is filtered instead) and `log`.
    Nothing,
    /// The entity named in `args.entity_id` must be one the page may read.
    Read,
    /// The entity named in `args.entity_id` must be one the page may control.
    Control,
    /// To be allowed to read every entity in the message's list, `entity_ids`.
    ReadEach,
    /// Not an op of bridge 1.
    Unknown,
}

/// What `op` needs.
pub fn needs(op: &str) -> Needs {
    match op {
        "hello" | "button" | "home" | "log" | "ask" | "settings" => Needs::Nothing,
        "history" | "summary" | "picture" => Needs::Read,
        "totals" => Needs::ReadEach,
        "command" => Needs::Control,
        _ => Needs::Unknown,
    }
}

/// The tokens that differ between the light and the dark theme, with their values in each.
/// The same values as the shell's stylesheet (`crates/irori-ui/index.html`): a dashboard drawn
/// dark gets the dark values even on a device that prefers light, which the shell's own computed
/// style can't give it.
pub const THEMED: &[(&str, &str, &str)] = &[
    ("--fg", "#1c1714", "#faf7f4"),
    ("--bg", "#faf7f4", "#1c1714"),
    ("--muted", "#6b625b", "#a89e96"),
    ("--line", "#e6dfd8", "#3a322d"),
    ("--card", "#fffdfb", "#241e1a"),
    ("--sunk", "#efe9e3", "#17120f"),
    ("--warn", "#a8560a", "#e8a05c"),
    ("--error", "#a8431f", "#e07a4d"),
];

/// The value of each themed token for `dark`.
pub fn themed(dark: bool) -> impl Iterator<Item = (&'static str, &'static str)> {
    THEMED
        .iter()
        .map(move |(name, light, darker)| (*name, if dark { *darker } else { *light }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_op_of_bridge_one_says_what_it_needs() {
        assert_eq!(needs("command"), Needs::Control);
        for read in ["history", "summary", "picture"] {
            assert_eq!(needs(read), Needs::Read, "{read}");
        }
        assert_eq!(needs("totals"), Needs::ReadEach);
        for free in ["hello", "home", "log", "settings"] {
            assert_eq!(needs(free), Needs::Nothing, "{free}");
        }
        // An extension page's ops are not a dashboard's.
        for other in ["rpc", "registry", "states", "add_devices", ""] {
            assert_eq!(needs(other), Needs::Unknown, "{other}");
        }
    }

    #[test]
    fn the_themes_are_the_stylesheets_own() {
        let sheet = include_str!("../../irori-ui/index.html");
        let light = sheet
            .split("@media (prefers-color-scheme: dark)")
            .next()
            .unwrap_or("");
        let dark_block = sheet
            .split("@media (prefers-color-scheme: dark) {")
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .unwrap_or("");
        for (name, light_value, dark_value) in THEMED {
            // `--fg` and `--bg` are written through `--ink` and `--paper` in the light theme.
            if !matches!(*name, "--fg" | "--bg") {
                assert!(
                    light.contains(&format!("{name}: {light_value}")),
                    "{name}: {light_value} is not the stylesheet's light value"
                );
            }
            if !matches!(*name, "--fg" | "--bg") {
                assert!(
                    dark_block.contains(&format!("{name}: {dark_value}")),
                    "{name}: {dark_value} is not the stylesheet's dark value"
                );
            }
        }
        assert!(light.contains("--ink: #1c1714") && light.contains("--paper: #faf7f4"));
        assert!(
            dark_block.contains("--fg: var(--paper)") && dark_block.contains("--bg: var(--ink)")
        );
        assert_eq!(
            themed(true).find(|(n, _)| *n == "--bg"),
            Some(("--bg", "#1c1714"))
        );
    }
}

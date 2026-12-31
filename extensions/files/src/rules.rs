//! What may be done with each path in the config folder.
//!
//! These rules read names only. [`crate::root`] applies them to the names it finds on disk, never
//! only to what the page typed, and also recognises the secrets file under another name.

use serde::Serialize;

/// The file that holds every password, key and token.
pub const SECRETS: &str = "secrets.toml";

/// The longest path, in parts.
const DEEPEST: usize = 16;

/// Files at the top of the config folder that control access to the home, its people and the
/// encryption of its backups. Irori keeps some of these settings out of its own page's reach
/// (`docs/specs/config.md` §3.5), so this page doesn't change them either.
const VIEW_ONLY: &[&str] = &["irori.toml", "users.toml", "backup.toml"];

/// Irori's other files at the top of the config folder. A missing one means "nothing said": the
/// home would lose its rooms, or its devices their names.
const IRORIS_OWN: &[&str] = &[
    "areas.toml",
    "floorplan.toml",
    "devices.toml",
    "entities.toml",
    "assistant.toml",
    "home.toml",
    "gone.toml",
    "handovers.toml",
];

/// Folders Irori and its extensions look for by name.
const IRORIS_FOLDERS: &[&str] = &["dashboards", "extensions", "flows"];

/// What may be done with a file or a folder, least first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Not shown at all.
    Hidden,
    /// Shown by name only.
    Locked,
    /// Read and downloaded.
    View,
    /// Changed as well, but not renamed or deleted.
    Edit,
    /// Anything.
    Full,
}

/// A name as a disk that ignores case compares it: `Secrets.toml` is `secrets.toml` there. By way
/// of capitals, so letters with two small forms (`ſ` and `s`) become the same one.
pub fn fold(name: &str) -> String {
    name.to_uppercase().to_lowercase()
}

/// Splits a path from the page into its parts. The empty path is the config folder itself.
pub fn parts(path: &str) -> Result<Vec<String>, String> {
    if path.is_empty() {
        return Ok(Vec::new());
    }
    let parts: Vec<String> = path.split('/').map(str::to_owned).collect();
    if parts.len() > DEEPEST {
        return Err(format!("a path can be at most {DEEPEST} folders deep"));
    }
    for part in &parts {
        if part.is_empty() || part == "." || part == ".." {
            return Err("this is not a path inside the config folder".to_owned());
        }
        if part.len() > 255 {
            return Err("a name can be at most 255 bytes long".to_owned());
        }
        if part.contains('\\') || part.chars().any(char::is_control) {
            return Err("a name can't contain \\ or control characters".to_owned());
        }
    }
    Ok(parts)
}

/// Whether `name` can be given to a new file or folder, beyond what [`parts`] requires.
pub fn new_name(name: &str) -> Result<(), String> {
    if name.trim() != name {
        return Err("a name can't start or end with a space".to_owned());
    }
    if name.starts_with('.') {
        return Err("a name can't start with a dot, because hidden files are not shown".to_owned());
    }
    if access(&[name.to_owned()], false) == Access::Hidden {
        return Err("this name is reserved for Irori's temporary files".to_owned());
    }
    Ok(())
}

/// Refuses a new file where Irori looks for a folder, and a new folder where it looks for a file:
/// with a folder called `areas.toml`, Irori could no longer save the rooms.
pub fn right_kind(parts: &[String], folder: bool) -> Result<(), String> {
    if access(parts, folder) == Access::Full && access(parts, !folder) != Access::Full {
        return Err(if folder {
            "Irori uses this name for a file, so a folder can't have it".to_owned()
        } else {
            "Irori uses this name for a folder, so a file can't have it".to_owned()
        });
    }
    Ok(())
}

/// Whether `parts` is where Automations looks for a flow.
pub fn is_flow(parts: &[String]) -> bool {
    let folded: Vec<String> = parts.iter().map(|part| fold(part)).collect();
    matches!(folded.as_slice(), [folder, name] if folder == "flows" && name.ends_with(".json"))
}

/// What the rules allow for `parts`, a path in the config folder.
pub fn access(parts: &[String], folder: bool) -> Access {
    let folded: Vec<String> = parts.iter().map(|part| fold(part)).collect();
    // A folder's rule holds for everything in it, so the strictest part decides.
    if folded
        .iter()
        .any(|part| part.starts_with('.') || part.ends_with(".writing"))
    {
        return Access::Hidden;
    }
    if folded.iter().any(|part| holds_secrets(part)) {
        return Access::Locked;
    }
    let names: Vec<&str> = folded.iter().map(String::as_str).collect();
    match names.as_slice() {
        [] => Access::Edit,
        [name] if folder && IRORIS_FOLDERS.contains(name) => Access::Edit,
        // A dashboard changed here would not be in the versions the Dashboards page keeps.
        ["dashboards", ..] => Access::View,
        [name] if !folder && VIEW_ONLY.contains(name) => Access::View,
        [name] if !folder && IRORIS_OWN.contains(name) => Access::Edit,
        // Removing an automation or an extension's settings is for their own pages, which also
        // take care of what depends on them.
        ["extensions", name] if !folder && name.ends_with(".toml") => Access::Edit,
        ["flows", name] if !folder && name.ends_with(".json") => Access::Edit,
        _ => Access::Full,
    }
}

/// Whether a file or folder of this name is taken to hold secrets: the secrets file, copies of it
/// (`secrets.toml.bak`, `my-secrets/`), and private keys.
fn holds_secrets(folded: &str) -> bool {
    folded.contains("secret")
        || folded.starts_with("id_rsa")
        || folded.starts_with("id_ed25519")
        || folded.starts_with("id_ecdsa")
        || [".key", ".pem", ".p12", ".pfx"]
            .iter()
            .any(|ending| folded.ends_with(ending))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(path: &str) -> Access {
        access(&parts(path).expect("a path"), false)
    }

    #[test]
    fn a_path_that_leaves_the_folder_is_refused() {
        for path in [
            "..",
            "../x",
            "a/../b",
            "/etc/passwd",
            "a//b",
            "a/",
            "./a",
            "a\\b",
            "a\0b",
            "a\nb",
        ] {
            assert!(parts(path).is_err(), "{path:?}");
        }
        assert!(parts(&"a/".repeat(20)).is_err());
        assert_eq!(parts("a/b c.txt").expect("a path"), ["a", "b c.txt"]);
        assert!(parts("").expect("the folder itself").is_empty());
    }

    #[test]
    fn secrets_are_locked_under_any_spelling_of_their_name() {
        for path in [
            "secrets.toml",
            "SECRETS.TOML",
            "Secrets.toml",
            "\u{17f}ecrets.toml",
            "secrets.toml.bak",
            "old/secrets (copy).toml",
            "secrets/notes.txt",
            "tls/home.key",
            "tls/HOME.PEM",
            "id_ed25519",
        ] {
            assert_eq!(of(path), Access::Locked, "{path}");
        }
    }

    #[test]
    fn hidden_and_temporary_files_are_not_there() {
        for path in [
            ".git/config",
            ".gitignore",
            "a/.env",
            "areas.toml.writing",
            "secrets.toml.writing",
        ] {
            assert_eq!(of(path), Access::Hidden, "{path}");
        }
    }

    #[test]
    fn each_of_iroris_files_has_its_rule() {
        for path in [
            "irori.toml",
            "Users.toml",
            "backup.toml",
            "dashboards/hall/index.html",
        ] {
            assert_eq!(of(path), Access::View, "{path}");
        }
        for path in [
            "areas.toml",
            "DEVICES.toml",
            "extensions/helpers.toml",
            "flows/hall.json",
        ] {
            assert_eq!(of(path), Access::Edit, "{path}");
        }
        for path in [
            "notes.txt",
            "old/areas.toml",
            "flows/readme.md",
            "old/irori.toml",
        ] {
            assert_eq!(of(path), Access::Full, "{path}");
        }
        for folder in ["flows", "Extensions", "dashboards"] {
            assert_eq!(access(&[folder.to_owned()], true), Access::Edit, "{folder}");
        }
        assert_eq!(access(&["notes".to_owned()], true), Access::Full);
        for (path, for_a_folder) in [
            ("areas.toml", false),
            ("Irori.toml", false),
            ("flows/hall.json", false),
            ("flows", true),
        ] {
            let parts = parts(path).expect("a path");
            assert!(right_kind(&parts, for_a_folder).is_ok(), "{path}");
            assert!(right_kind(&parts, !for_a_folder).is_err(), "{path}");
        }
        assert!(right_kind(&["notes".to_owned()], true).is_ok());
        assert_eq!(
            access(&["dashboards".into(), "hall".into()], true),
            Access::View
        );
    }
}

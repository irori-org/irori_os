//! Irori's own extensions as updates on Irori's device (`update.irori_mqtt`): which installed
//! official extensions have a newer version that fits this Irori, and installing one.
//!
//! They sit beside every device's firmware in the Devices page's list of updates, and an
//! automation can watch them like any other. Installing does what the Extensions page's Update
//! button does. An extension with full access to this machine is the exception: that is approved
//! by a person each time, so it only says here that an update is waiting.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use irori_core::{Core, ExtensionHost, ExtensionOverview, ExtensionStatus};
use irori_protocol::types::{ExtensionId, Version};

use crate::packages::Official;

/// The running core and host, for Irori's own device to read and update extensions through. Set
/// once, after the host starts; until then, and in a process that never sets it, the device has
/// no extension updates to show.
pub static RUNNING: OnceLock<(Core, ExtensionHost)> = OnceLock::new();

/// An installed official extension, as an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offered {
    pub id: ExtensionId,
    pub name: String,
    pub installed: String,
    pub latest: String,
    /// Whether to offer `latest` in place of `installed`.
    pub available: bool,
    /// Updating it is approved on the Extensions page, not sent from here.
    pub full_access: bool,
}

/// Whether to offer `offered` in place of `installed`: when it's newer, or when it's any other
/// version and the installed one doesn't start. The second covers an Irori put back to an older
/// release, whose extensions can be too new for it. A copy that's newer and runs is left alone:
/// the index may be out of date, or never read. The Extensions page has the same rule
/// (`outdated` in `irori-ui`).
fn update_available(installed: &Version, offered: &Version, failed: bool) -> bool {
    offered > installed || (failed && offered != installed)
}

/// The official extensions that are installed, each with the version it has and the one Update
/// would fetch. One whose manifest hasn't been read yet has no version to compare and
/// is left out until it has.
pub fn offered(
    catalog: &[Official],
    installed: &BTreeMap<ExtensionId, ExtensionOverview>,
) -> Vec<Offered> {
    catalog
        .iter()
        .filter_map(|item| {
            let overview = installed.get(&item.id)?;
            let info = overview.info.as_ref()?;
            let failed = matches!(overview.status, ExtensionStatus::Failed { .. });
            Some(Offered {
                id: item.id.clone(),
                name: item.name.to_string(),
                installed: info.version.to_string(),
                latest: item.version.to_string(),
                available: update_available(&info.version, &item.version, failed),
                full_access: item.full_access,
            })
        })
        .collect()
}

/// What's installed right now. Empty before the host is up.
pub fn offered_now() -> Vec<Offered> {
    RUNNING.get().map_or_else(Vec::new, |(core, _)| {
        offered(&crate::packages::offered(), &core.extensions())
    })
}

/// Replaces an installed official extension with the newest version that fits and starts it
/// again, as the Extensions page's Update does. Its devices, settings and data stay.
pub async fn update(id: &ExtensionId) -> Result<(), String> {
    crate::backup::schedule::before_update().await?;
    let (_, host) = RUNNING
        .get()
        .ok_or("Irori is still starting; try again in a moment")?;
    crate::extension_index::refresh_for_install().await;
    let item = crate::packages::offered_by_id(id)
        .ok_or_else(|| format!("`{id}` is not an official extension"))?;
    // What was fetched is what would run. If it asks for full access, a person approves that.
    crate::server::place_official(host.clone(), item, false, true)
        .await
        .map_err(|why| why.why())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_version_is_offered_only_when_the_installed_one_does_not_start() {
        let version = |text: &str| Version::try_from(text).expect("a version");
        let (old, new) = (version("0.9.0"), version("0.10.0"));
        assert!(update_available(&old, &new, false));
        assert!(!update_available(&new, &old, false));
        assert!(update_available(&new, &old, true));
        assert!(!update_available(&new, &new, false));
        assert!(!update_available(&new, &new, true));
    }

    #[test]
    fn only_installed_extensions_whose_manifest_was_read_are_offered() {
        let catalog = crate::packages::official();
        assert!(offered(&catalog, &BTreeMap::new()).is_empty());
        // Every catalog entry can be an update: its id is what the entity is made of (and its
        // version is a valid one, or the catalog wouldn't parse).
        for item in &catalog {
            assert!(
                irori_protocol::types::ObjectId::try_from(format!("irori_{}", item.id)).is_ok(),
                "{}",
                item.id
            );
        }
    }
}

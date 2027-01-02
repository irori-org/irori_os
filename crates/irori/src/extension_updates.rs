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
    pub needs_approval: bool,
}

/// Whether to offer `offered` in place of what is installed: when it's newer, or when it's any
/// other version and the installed one can't start. The second covers an Irori put back to an
/// older release, whose extensions can be too new for it. A copy that's newer and runs is left
/// alone: the index may be out of date, or never read.
pub fn update_available(installed: &ExtensionOverview, offered: &Version) -> bool {
    installed.info.as_ref().is_some_and(|info| {
        *offered > info.version || (cannot_start(installed) && *offered != info.version)
    })
}

/// Failed with no retry to come. One that crashed and is about to be started again isn't: an
/// older version is no answer to a crash that may pass.
fn cannot_start(installed: &ExtensionOverview) -> bool {
    matches!(
        installed.status,
        ExtensionStatus::Failed { retry_at: None, .. }
    )
}

/// Refuses an update that would put an older version in place of one that can start, whoever asks.
/// The same version again is allowed: it repairs a package. A package that only has the id of the
/// official or the listed extension always gives way to it: its version is what it calls itself.
pub fn not_older(
    packages: &std::path::Path,
    id: &ExtensionId,
    installed: &ExtensionOverview,
    offered: &Version,
) -> Result<(), String> {
    match &installed.info {
        Some(info)
            if *offered < info.version
                && !cannot_start(installed)
                && (crate::packages::is_official_install(packages, id)
                    || crate::packages::is_listed_install(packages, id)) =>
        {
            Err(format!(
                "`{id}` {} is installed, and the newest version available for this Irori is {offered}",
                info.version
            ))
        }
        _ => Ok(()),
    }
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
            Some(Offered {
                id: item.id.clone(),
                name: item.name.to_string(),
                installed: info.version.to_string(),
                latest: item.version.to_string(),
                available: update_available(overview, &item.version),
                needs_approval: item.needs_approval(),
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
    let (core, host) = RUNNING
        .get()
        .ok_or("Irori is still starting; try again in a moment")?;
    let installed = crate::server::Placing::Update(core.extensions().remove(id).map(Box::new));
    // What was fetched is what would run. If it asks for full access, a person approves that.
    crate::server::place_official(host.clone(), id.clone(), installed, false, None)
        .await
        .map_err(|why| why.why())
}

#[cfg(test)]
mod tests {
    use super::*;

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

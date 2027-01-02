//! The config directory, wired to the running core.
//!
//! `irori-config` reads and writes the files; `irori-core` holds what they mean. This joins the
//! two, and is the only place that knows both. Every change goes the same way round — write the
//! file, then tell the core — so a save that fails leaves the core agreeing with the disk rather
//! than showing a change that was never kept.

use std::sync::Arc;
use std::time::Duration;

use irori_config::{Problem, RecorderSection, ServerSettings, Store};
use irori_core::Core;
use std::collections::{BTreeMap, BTreeSet};

use irori_types::{
    DeviceId, EntityId, ExtensionId, ExtensionSettings, GoneDevice, Handover, HomeSettings,
    ProtocolId, Settings, SettingsKey, UniqueId, User, UserId,
};
use tokio::sync::Mutex;

/// How often the files are checked for outside edits. Two seconds is fast enough that editing a
/// file feels live, and slow enough that the cost is three `stat` calls.
const POLL: Duration = Duration::from_secs(2);

/// About how many events one step of adding devices publishes ([`Config::add_devices`]): a
/// quarter of what a listener can fall behind by.
const ADD_STEP_EVENTS: usize = Core::event_buffer() / 4;

/// How long a listener may go without reading before adding devices stops waiting for it.
const STALLED: Duration = Duration::from_millis(500);

/// The pause between steps once a listener has stopped reading, when how far behind the others
/// are can no longer be told. A step is a few hundred events, and this gives a listener that
/// reads, on a small machine too, the time to take them.
const PAUSE_ONCE_STALLED: Duration = Duration::from_millis(50);

/// Waits until the listeners have read all but a step's worth of what has been published, or
/// until none of them has read anything for [`STALLED`]. Answers whether they kept up.
async fn drained(core: &Core) -> bool {
    let mut waiting = core.events_waiting();
    let mut since = tokio::time::Instant::now();
    while waiting > ADD_STEP_EVENTS {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let now = core.events_waiting();
        if now < waiting {
            since = tokio::time::Instant::now();
        } else if since.elapsed() >= STALLED {
            tracing::warn!(
                waiting = now,
                "a listener is not reading; adding devices goes on"
            );
            return false;
        }
        waiting = now;
    }
    true
}

/// The config directory. Cheap to clone; all clones share one lock, so edits happen one at a
/// time and never interleave with a reload.
#[derive(Debug, Clone)]
pub struct Config(Arc<Mutex<Store>>);

/// What `[server]` said when the process started, so an edit can be told apart from what's in
/// force. Where Irori listens is read once. How long history is kept is not: that is applied
/// while Irori runs.
#[derive(Debug)]
struct Started {
    server: ServerSettings,
}

/// Why an edit couldn't be made. Not an I/O failure — that's an `anyhow::Error`.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An edit either couldn't be made, or couldn't be written down.
#[derive(Debug)]
pub enum EditError {
    Refused(Refused),
    Io(std::io::Error),
}

/// Whether the core may already have lost a device being forgotten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gone {
    Yes,
    No,
}

/// A secret tied to an ordinary setting (`x-irori-secret-for`), and that setting's schema
/// default, if it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tie {
    pub secret: String,
    pub setting: String,
    pub default: Option<serde_json::Value>,
}

impl Config {
    /// Reads the directory and tells the core what it says, before any protocol starts — so a
    /// device that arrives in the first second already has the name its owner gave it.
    ///
    /// A directory that isn't there, or files that don't parse, are logged and survived: Irori
    /// starting is not conditional on its config being perfect.
    pub fn open(store: Store, problems: &[Problem], core: &Core) -> Self {
        report(problems);
        // Absolute even when the directory doesn't exist yet: canonicalize needs it on disk,
        // and the log is how someone tells which relative `--config` they actually started.
        let path = std::path::absolute(store.dir()).unwrap_or_else(|_| store.dir().to_path_buf());
        tracing::info!(
            path = %path.display(),
            areas = store.settings().areas.len(),
            devices = store.settings().devices.len(),
            "config directory read"
        );
        core.apply_settings(store.settings());
        core.apply_extension_settings(store.extension_settings());
        core.apply_people(people_of(&store.users()));
        core.apply_owner_password(People::of(store.users(), &store.secrets()).owned());
        let disabled = store.irori().extensions.disabled;
        if !disabled.is_empty() {
            tracing::info!(extensions = ?disabled, "turned off in irori.toml");
        }
        core.apply_disabled_extensions(disabled);
        core.apply_home(store.home());
        if let Some(new) = store.irori().devices.new {
            tracing::warn!(
                new = %new,
                "irori.toml's [devices] new is no longer used: a device joins the home when \
                 you add it from + Add device"
            );
        }
        Self(Arc::new(Mutex::new(store)))
    }

    /// For tests: a directory read from scratch.
    #[cfg(test)]
    pub fn open_dir(dir: impl AsRef<std::path::Path>, core: &Core) -> Self {
        let mut store = Store::new(dir.as_ref());
        let problems = store.reload();
        Self::open(store, &problems, core)
    }

    /// Changes what the config says, writes it, and tells the core — in that order.
    ///
    /// The files are re-read first, so an edit always builds on what's on disk rather than on a
    /// copy that someone's text editor has since overtaken.
    pub async fn edit<T>(
        &self,
        core: &Core,
        change: impl FnOnce(&mut Settings) -> Result<T, Refused>,
    ) -> Result<T, EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());

        let mut settings = store.settings();
        let made = change(&mut settings).map_err(EditError::Refused)?;
        let written = store.save(&settings).map_err(EditError::Io)?;
        if !written.is_empty() {
            let files: Vec<&str> = written.iter().map(|file| file.name()).collect();
            tracing::info!(files = ?files, "config written");
        }
        core.apply_settings(settings);
        Ok(made)
    }

    /// Adds found devices to the home ("Add all"), each with how many entities it brings.
    ///
    /// `devices.toml` is written once, for all of them. The core is then told in steps: each
    /// device that joins publishes an event for itself and two for each of its entities, and a
    /// couple of hundred devices told at once would be thousands of events, more than a
    /// listener (the history, the event log, an automation engine) can fall behind by before it
    /// misses some. So each step is a few hundred events, and the next waits until the listeners
    /// have read most of the last. A listener that has stopped reading altogether doesn't hold
    /// the rest up for long: after a moment without progress, the rest go a short pause apart
    /// instead of waiting on it, so the listeners that do read still keep up.
    ///
    /// A step is cut between devices, never inside one, so a single device that brings more
    /// than about 380 entities is told in one go and can still outrun a listener by itself.
    ///
    /// The lock is held throughout, so the watch loop doesn't hand the core the whole file at
    /// once in the middle of it.
    pub async fn add_devices(
        &self,
        core: &Core,
        devices: &[(DeviceId, usize)],
    ) -> Result<(), EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());
        let before = store.settings();
        let mut settings = before.clone();
        for (id, _) in devices {
            settings.devices.entry(id.clone()).or_default().added = true;
        }
        let written = store.save(&settings).map_err(EditError::Io)?;
        if !written.is_empty() {
            let files: Vec<&str> = written.iter().map(|file| file.name()).collect();
            tracing::info!(files = ?files, "config written");
        }
        // The steps: the settings as they were, with one more batch of devices added each time.
        let mut step = before;
        let mut events = 0;
        // Once a listener has stopped reading, waiting for it again at every step would only
        // keep the lock (and the person) waiting half a second a step. The steps still go a
        // short pause apart, for the listeners that do read.
        let mut keeping_up = true;
        for (at, (id, entities)) in devices.iter().enumerate() {
            step.devices.entry(id.clone()).or_default().added = true;
            events += 1 + 2 * entities;
            let last = at + 1 == devices.len();
            if events >= ADD_STEP_EVENTS && !last {
                core.apply_settings(step.clone());
                events = 0;
                if keeping_up {
                    keeping_up = drained(core).await;
                } else {
                    tokio::time::sleep(PAUSE_ONCE_STALLED).await;
                }
            }
        }
        // The last step is the file as written, so the core ends up agreeing with the disk.
        core.apply_settings(settings);
        Ok(())
    }

    /// Removes a device from the home (`docs/specs/config.md` §3.2): everything Irori keeps of it
    /// leaves the config files — its row in `devices.toml`, its entities' rows in `entities.toml`,
    /// and its spot on the floorplan — and the core takes it out of the registry. The device
    /// itself isn't told anything: it goes back among what its protocol has found, so
    /// "+ Add device" lists it straight away and it can be added again like any new device.
    ///
    /// `secrets.toml` is left alone: which of an extension's secrets belongs to which device is
    /// the extension's business, and a key is what an encrypted device needs to be added back.
    ///
    /// Written down first, then forgotten, like every change here: the files and the core never
    /// disagree, so a save that fails leaves the core agreeing with the disk.
    pub async fn forget_device(&self, core: &Core, id: &DeviceId) -> Result<(), EditError> {
        // The rows its entities keep in `entities.toml`, keyed by protocol and unique id. Read
        // from the core, because the files say nothing about which entity belongs to which
        // device.
        let owned = core.device_entity_keys(id).unwrap_or_default();
        self.forget_rows(core, id, owned, Gone::No).await
    }

    /// The same for a device its protocol has just unpaired (`docs/specs/config.md` §3.2). By
    /// now the protocol has taken it out of the core itself, so `owned` — its entities, as
    /// they were — has to have been read before the unpair, and the core having no such device
    /// is how it should be rather than a refusal.
    pub async fn forget_unpaired(
        &self,
        core: &Core,
        id: &DeviceId,
        owned: Vec<(ProtocolId, UniqueId)>,
    ) -> Result<(), EditError> {
        self.forget_rows(core, id, owned, Gone::Yes).await
    }

    async fn forget_rows(
        &self,
        core: &Core,
        id: &DeviceId,
        owned: Vec<(ProtocolId, UniqueId)>,
        gone: Gone,
    ) -> Result<(), EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());

        let mut settings = store.settings();
        let mut owned: BTreeSet<SettingsKey> = owned
            .into_iter()
            .map(|(protocol, unique_id)| SettingsKey::new(protocol, unique_id))
            .collect();
        // Kept as gone, and now a person removes it: everything it had goes too, including
        // entities that haven't come back with it.
        let dropped: Vec<GoneDevice> = settings.gone.get(id).cloned().into_iter().collect();
        for gone in &dropped {
            owned.extend(gone_keys(gone));
        }
        // A device that is in the home is never one that stepped aside, so no handover is kept.
        forget(
            &mut settings,
            |device| device == id,
            |key| owned.contains(key),
        );
        let written = store.save(&settings).map_err(EditError::Io)?;
        if !written.is_empty() {
            let files: Vec<&str> = written.iter().map(|file| file.name()).collect();
            tracing::info!(files = ?files, "config written");
        }
        match (core.forget_device(id), gone) {
            (Ok(()), _) | (Err(_), Gone::Yes) => {}
            (Err(why), Gone::No) => return Err(EditError::Refused(Refused(why.to_string()))),
        }
        core.apply_settings(settings);
        forget_gone_history(core, &dropped);
        Ok(())
    }

    /// Writes down a device its protocol took away on its own (`gone.toml`,
    /// `docs/specs/config.md` §3.2). Its rows in the other files stay as they are: kept, so it
    /// comes back as it was.
    async fn keep_gone(
        &self,
        core: &Core,
        id: &DeviceId,
        gone: GoneDevice,
    ) -> Result<(), EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());
        // Back already: nothing to write down.
        if core.devices().iter().any(|device| &device.id == id) {
            return Ok(());
        }
        let mut settings = store.settings();
        settings.gone.insert(id.clone(), gone);
        store.save(&settings).map_err(EditError::Io)?;
        tracing::info!(device = %id, "its extension says it has gone; kept with its names, rooms and history");
        core.apply_settings(settings);
        Ok(())
    }

    /// Writes down the devices that came into the home with an entity already in it
    /// (`docs/specs/config.md` §3.2), so they are still in it after a restart.
    async fn keep_adopted(&self, core: &Core) {
        let mut store = self.0.lock().await;
        // Read under the lock: one a person has just removed isn't put back.
        let adopted = core.adopted_devices();
        if adopted.is_empty() {
            return;
        }
        report(&store.reload());
        let mut settings = store.settings();
        for id in &adopted {
            settings.devices.entry(id.clone()).or_default().added = true;
        }
        // One put on the floorplan by itself is there as its device now, so removing the device
        // takes it off the plan as for any other.
        let on: BTreeMap<EntityId, DeviceId> = core
            .entities()
            .into_iter()
            .filter_map(|entity| Some((entity.id, entity.device_id?)))
            .filter(|(_, device)| adopted.contains(device))
            .collect();
        place_as_devices(&mut settings.floorplan, &on);
        if let Err(error) = store.save(&settings) {
            tracing::warn!(%error, "could not write down devices of entities already in the home; trying again within the hour");
            return;
        }
        tracing::info!(
            devices = adopted.len(),
            "entities already in the home are on devices now; those are added"
        );
        core.apply_settings(settings);
    }

    /// A device kept as gone is back: it's no longer gone.
    async fn back(&self, core: &Core, id: &DeviceId) -> Result<(), EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());
        let mut settings = store.settings();
        if settings.gone.remove(id).is_none() {
            return Ok(());
        }
        store.save(&settings).map_err(EditError::Io)?;
        tracing::info!(device = %id, "a device that was gone is back");
        core.apply_settings(settings);
        Ok(())
    }

    /// Forgets the devices kept as gone that `which` picks, for good: their rows in every file
    /// and their history. One that is back in the home meanwhile is only no longer gone.
    /// Returns how many were forgotten.
    async fn forget_gone_where(
        &self,
        core: &Core,
        which: impl Fn(&DeviceId, &GoneDevice) -> bool,
    ) -> Result<usize, EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());
        let mut settings = store.settings();
        let picked: Vec<(DeviceId, GoneDevice)> = settings
            .gone
            .iter()
            .filter(|(id, gone)| which(id, gone))
            .map(|(id, gone)| (id.clone(), gone.clone()))
            .collect();
        if picked.is_empty() {
            return Ok(0);
        }
        let in_home: BTreeSet<DeviceId> = core.devices().into_iter().map(|d| d.id).collect();
        let (back, dropped): (Vec<_>, Vec<_>) =
            picked.into_iter().partition(|(id, _)| in_home.contains(id));
        let dropped_ids: BTreeSet<DeviceId> = dropped.iter().map(|(id, _)| id.clone()).collect();
        let keys: BTreeSet<SettingsKey> = dropped.iter().flat_map(|(_, g)| gone_keys(g)).collect();
        for (id, _) in &back {
            settings.gone.remove(id);
        }
        forget(
            &mut settings,
            |device| dropped_ids.contains(device),
            |key| keys.contains(key),
        );
        let written = store.save(&settings).map_err(EditError::Io)?;
        if !written.is_empty() {
            let files: Vec<&str> = written.iter().map(|file| file.name()).collect();
            tracing::info!(files = ?files, forgotten = ?dropped_ids, "config written");
        }
        core.apply_settings(settings);
        let dropped: Vec<GoneDevice> = dropped.into_iter().map(|(_, gone)| gone).collect();
        forget_gone_history(core, &dropped);
        Ok(dropped.len())
    }

    /// Forgets one device kept as gone, because a person said so (Remove on its card).
    /// `false` when no such device is kept.
    pub async fn forget_gone(&self, core: &Core, id: &DeviceId) -> Result<bool, EditError> {
        Ok(self.forget_gone_where(core, |gone, _| gone == id).await? > 0)
    }

    /// Forgets every device that has been gone for longer than [`irori_types::GONE_KEPT_DAYS`]
    /// at `now`.
    pub async fn expire_gone(
        &self,
        core: &Core,
        now: irori_types::Timestamp,
    ) -> Result<usize, EditError> {
        self.forget_gone_where(core, |_, gone| gone.expires() <= now)
            .await
    }

    /// Removes every device an extension brought in, for when the extension itself goes: the
    /// same as removing each of them, including the ones that aren't around right now. Without
    /// this, installing the extension again would put every device it ever had straight back in
    /// the home, because their `devices.toml` rows would still say they'd been added.
    ///
    /// Returns the handovers from one of its devices to a device of another extension: the
    /// history the first recorded while the second stood for it is to be kept as the second's.
    pub async fn forget_protocol(
        &self,
        core: &Core,
        protocol: &ProtocolId,
    ) -> Result<Vec<Handover>, EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());

        let mut settings = store.settings();
        let before = settings.clone();
        // The other extensions still installed: a device of theirs can have an id that starts
        // the same way (`zigbee_mqtt_…` against `zigbee`), and it's theirs, not this one's.
        let others: Vec<ProtocolId> = core
            .extensions()
            .keys()
            .filter_map(|id| ProtocolId::try_from(id.as_str()).ok())
            .filter(|other| other != protocol)
            .collect();
        let dropped: Vec<GoneDevice> = settings
            .gone
            .values()
            .filter(|gone| &gone.protocol == protocol)
            .cloned()
            .collect();
        settings.gone.retain(|_, gone| &gone.protocol != protocol);
        let kept = forget(
            &mut settings,
            |device| brought_in_by(device, protocol, &others),
            |key| &key.protocol == protocol,
        );
        if settings == before {
            return Ok(kept);
        }
        let written = store.save(&settings).map_err(EditError::Io)?;
        if !written.is_empty() {
            let files: Vec<&str> = written.iter().map(|file| file.name()).collect();
            tracing::info!(files = ?files, extension = %protocol, "config written");
        }
        core.apply_settings(settings);
        forget_gone_history(core, &dropped);
        Ok(kept)
    }

    /// One extension's `extensions/<id>.toml` as it currently stands.
    ///
    /// Only that file: secrets live in `secrets.toml` and are never read back out (§3.4). This is
    /// what lets the settings form open showing what is already configured, so changing one field
    /// doesn't mean retyping the rest — and so a required field it can't show isn't mistaken for
    /// one nobody has filled in.
    pub async fn extension_settings(
        &self,
        extension: &irori_types::ExtensionId,
    ) -> serde_json::Map<String, serde_json::Value> {
        let mut store = self.0.lock().await;
        report(&store.reload());
        store.extension_file(extension)
    }

    /// Which settings `secrets.toml` holds a value for, by extension: the keys only, never what
    /// they hold, so a form can say a password is saved without showing it. One read for every
    /// extension, so a page listing them all doesn't read the file once each.
    pub async fn secrets_set(
        &self,
    ) -> std::collections::BTreeMap<irori_types::ExtensionId, Vec<String>> {
        let mut store = self.0.lock().await;
        report(&store.reload());
        store
            .secrets()
            .tables()
            .iter()
            .map(|(extension, table)| {
                let keys = table
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(key, _)| key.clone())
                    .collect();
                (extension.clone(), keys)
            })
            .collect()
    }

    /// Changes one extension's `extensions/<id>.toml`, writes it, and tells the core — which
    /// restarts that extension with it.
    pub async fn edit_extension<T>(
        &self,
        core: &Core,
        extension: &irori_types::ExtensionId,
        change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> Result<T, Refused>,
    ) -> Result<T, EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());

        let mut file = store.extension_file(extension);
        let made = change(&mut file).map_err(EditError::Refused)?;
        if store
            .save_extension(extension, &file)
            .map_err(EditError::Io)?
        {
            tracing::info!(file = %format!("extensions/{extension}.toml"), "config written");
        }
        core.apply_extension_settings(store.extension_settings());
        Ok(made)
    }

    /// Changes `secrets.toml`, writes it, and tells the core — which restarts whichever extension
    /// the change was for. Same order and same re-read as [`Config::edit`].
    pub async fn edit_secrets<T>(
        &self,
        core: &Core,
        change: impl FnOnce(&mut ExtensionSettings) -> Result<T, Refused>,
    ) -> Result<T, EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());

        let mut secrets = store.secrets();
        let made = change(&mut secrets).map_err(EditError::Refused)?;
        if store.save_secrets(&secrets).map_err(EditError::Io)? {
            // Which file, never what's in it.
            tracing::info!(file = "secrets.toml", "config written");
        }
        core.apply_extension_settings(store.extension_settings());
        Ok(made)
    }

    /// Forgets the secrets an uninstalled extension was given. Whatever is installed under the
    /// same id later may be somebody else's package, and must not be handed them.
    ///
    /// Irori's own tables stay, whatever id was asked for: they hold everybody's passwords, the
    /// assistant's key and the backups' recovery key. A file with nothing to forget isn't
    /// rewritten, so what a person wrote in it stays as they wrote it. One that can't be read is
    /// an error: what it holds isn't known, and the secrets may still be in it.
    pub async fn forget_secrets(
        &self,
        core: &Core,
        extension: &irori_types::ExtensionId,
    ) -> Result<(), EditError> {
        if extension.is_reserved() {
            return Ok(());
        }
        let mut store = self.0.lock().await;
        let problems = store.reload();
        report(&problems);
        if let Some(problem) = problems.iter().find(|problem| problem.file == SECRETS) {
            return Err(EditError::Refused(Refused(format!(
                "`{extension}` is uninstalled, but its passwords may still be in {SECRETS}, which \
                 can't be read: {}. Correct the file and delete its [{extension}] table.",
                problem.reason
            ))));
        }

        let mut secrets = store.secrets();
        if !secrets.forget(extension) {
            return Ok(());
        }
        store.save_secrets(&secrets).map_err(EditError::Io)?;
        tracing::info!(file = "secrets.toml", %extension, "secrets of an uninstalled extension removed");
        core.apply_extension_settings(store.extension_settings());
        Ok(())
    }

    /// How long entity history is kept, as `irori.toml`'s `[recorder]` stands.
    pub async fn recorder(&self) -> RecorderSection {
        let mut store = self.0.lock().await;
        report(&store.reload());
        store.irori().recorder
    }

    /// Rewrites `[recorder]` and tells the running recorder. The rest of `irori.toml` is left
    /// as it was, comments included. A value that can't stand is refused with nothing written.
    pub async fn edit_recorder(
        &self,
        history: &crate::history::History,
        section: RecorderSection,
    ) -> Result<(), EditError> {
        section
            .check()
            .map_err(|error| EditError::Refused(Refused(error)))?;
        let retention = irori_recorder::Retention::new(section.retain_days, section.summary_days)
            .map_err(|error| EditError::Refused(Refused(error.to_string())))?;
        {
            let mut store = self.0.lock().await;
            report(&store.reload());
            if store.save_recorder(&section).map_err(EditError::Io)? {
                tracing::info!(file = "irori.toml", "config written");
            }
        }
        if !history.configure(retention) {
            return Err(EditError::Refused(Refused(
                "the recorder has stopped, so the new retention was saved but not applied"
                    .to_owned(),
            )));
        }
        Ok(())
    }

    /// Where the home is and its time zone, as `home.toml` stands.
    pub async fn home(&self) -> HomeSettings {
        let mut store = self.0.lock().await;
        report(&store.reload());
        store.home()
    }

    /// Changes `home.toml`, writes it, and tells the core, which tells the engines that fire
    /// by the clock. Same order and same re-read as [`Config::edit`].
    pub async fn edit_home<T>(
        &self,
        core: &Core,
        change: impl FnOnce(&mut HomeSettings) -> Result<T, Refused>,
    ) -> Result<T, EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());

        let mut home = store.home();
        let made = change(&mut home).map_err(EditError::Refused)?;
        if store.save_home(&home).map_err(EditError::Io)? {
            tracing::info!(file = "home.toml", "config written");
        }
        core.apply_home(home);
        Ok(made)
    }

    /// The people allowed in, each with the hash of their password if they have one. Read
    /// without touching the disk: this is asked on every request, and the watch loop and every
    /// edit keep it current.
    pub async fn people(&self) -> People {
        let store = self.0.lock().await;
        People::of(store.users(), &store.secrets())
    }

    /// Changes who is allowed in and what their passwords are, as one write: `users.toml` and
    /// the `[users]` table of `secrets.toml` together, so nobody is left in one without the
    /// other. What can't stand (nobody left to run the home) is refused with nothing written.
    pub async fn edit_people<T>(
        &self,
        core: &Core,
        change: impl FnOnce(&mut People) -> Result<T, Refused>,
    ) -> Result<T, EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());

        let mut people = People::of(store.users(), &store.secrets());
        let made = change(&mut people).map_err(EditError::Refused)?;
        irori_types::check_users(&people.users)
            .map_err(|e| EditError::Refused(Refused(e.to_string())))?;
        // A home that asks who is there has to have an owner who can answer. Otherwise the
        // first password, given to somebody who isn't one, would shut every owner out.
        let has = |user: &User| people.hashes.contains_key(&user.id);
        if people.users.iter().any(has)
            && !people
                .users
                .iter()
                .any(|user| user.role.runs_the_home() && has(user))
        {
            return Err(EditError::Refused(Refused(
                "an owner needs a password before anybody else has one: otherwise nobody \
                 could sign in to run the home"
                    .to_owned(),
            )));
        }
        let mut secrets = store.secrets();
        let table = users_table();
        // Rewritten whole, so a person who is gone takes their hash with them.
        secrets.remove(&table, &[PASSWORDS.to_owned()]);
        for user in &people.users {
            if let Some(hash) = people.hashes.get(&user.id) {
                secrets
                    .set(
                        &table,
                        &[PASSWORDS.to_owned(), user.id.to_string()],
                        hash.clone(),
                    )
                    .map_err(|e| EditError::Refused(Refused(e.to_string())))?;
            }
        }
        // A home with no passwords writes nothing secret: `secrets.toml` isn't made for it.
        if secrets == store.secrets() {
            if store.save_users(&people.users).map_err(EditError::Io)? {
                tracing::info!(file = "users.toml", "config written");
            }
        } else {
            store
                .save_users_and_secrets(&people.users, &secrets)
                .map_err(EditError::Io)?;
            // Which files, never what's in them.
            tracing::info!(files = "users.toml, secrets.toml", "config written");
        }
        core.apply_extension_settings(store.extension_settings());
        // Whoever keeps flows for a person has to hear that their rooms or role changed.
        core.apply_people(people_of(&people.users));
        core.apply_owner_password(people.owned());
        Ok(made)
    }

    /// The config directory, for files this type doesn't own (`assistant.toml`).
    pub async fn dir(&self) -> std::path::PathBuf {
        self.0.lock().await.dir().to_path_buf()
    }

    /// The assistant's API key, if one has been saved. Never for a response body.
    #[cfg(feature = "assist")]
    pub async fn assistant_key(&self) -> Option<String> {
        let mut store = self.0.lock().await;
        report(&store.reload());
        let Ok(id) = irori_types::ExtensionId::try_from("assistant") else {
            return None;
        };
        match store.secrets().of(&id).get("api_key") {
            Some(serde_json::Value::String(key)) if !key.is_empty() => Some(key.clone()),
            _ => None,
        }
    }

    /// Writes one extension's settings file and its secrets, then tells the core once.
    ///
    /// [`Self::edit_extension`] and [`Self::edit_secrets`] each tell the core, and the core
    /// restarts an extension whose settings changed. A form that sets both — Zigbee's serial
    /// port and its network key — must not restart between the two writes. The first start
    /// would see the port and no key, and Zigbee2MQTT would generate a network identity of its
    /// own before the key arrived.
    pub async fn edit_extension_with_secrets<T>(
        &self,
        core: &Core,
        extension: &irori_types::ExtensionId,
        change_file: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> Result<T, Refused>,
        secrets_to_set: &[(String, String)],
    ) -> Result<T, EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());

        let mut file = store.extension_file(extension);
        let made = change_file(&mut file).map_err(EditError::Refused)?;
        let mut secrets = store.secrets();
        for (key, text) in secrets_to_set {
            secrets
                .set(extension, std::slice::from_ref(key), text.clone())
                .map_err(|e| EditError::Refused(Refused(e.to_string())))?;
        }
        store
            .save_extension_and_secrets(extension, &file, &secrets)
            .map_err(EditError::Io)?;
        tracing::info!(
            files = %format!("extensions/{extension}.toml, secrets.toml"),
            "config written"
        );
        core.apply_extension_settings(store.extension_settings());
        Ok(made)
    }

    /// [`Self::edit_extension_with_secrets`] for a save that touches a setting a secret is tied
    /// to (`x-irori-secret-for`). A secret whose setting had a value and now has another is
    /// removed, unless this same save gives it a new value, so it is never handed to whatever the
    /// setting now points at. Compared under the lock, against what's on disk. A setting missing
    /// from the file has its schema's default, when it has one: the extension runs with that
    /// value, so the secret was meant for it.
    pub async fn edit_extension_clearing_tied_secrets(
        &self,
        core: &Core,
        extension: &irori_types::ExtensionId,
        change_file: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
        secrets_to_set: &[(String, String)],
        ties: &[Tie],
    ) -> Result<(), EditError> {
        let mut store = self.0.lock().await;
        report(&store.reload());

        let mut file = store.extension_file(extension);
        let before = file.clone();
        change_file(&mut file);
        let mut secrets = store.secrets();
        for tie in ties {
            let value = |file: &'_ serde_json::Map<String, serde_json::Value>| {
                file.get(&tie.setting).or(tie.default.as_ref()).cloned()
            };
            let was = value(&before);
            let changed = was.is_some() && was != value(&file);
            if changed && !secrets_to_set.iter().any(|(key, _)| *key == tie.secret) {
                secrets.remove(extension, std::slice::from_ref(&tie.secret));
            }
        }
        for (key, text) in secrets_to_set {
            secrets
                .set(extension, std::slice::from_ref(key), text.clone())
                .map_err(|e| EditError::Refused(Refused(e.to_string())))?;
        }
        store
            .save_extension_and_secrets(extension, &file, &secrets)
            .map_err(EditError::Io)?;
        tracing::info!(
            files = %format!("extensions/{extension}.toml, secrets.toml"),
            "config written"
        );
        core.apply_extension_settings(store.extension_settings());
        Ok(())
    }

    /// Follows the devices protocols remove (`docs/specs/config.md` §3.2). Runs until the
    /// process ends.
    ///
    /// One a person unpaired is forgotten, as `forget_device` does for one a person removed.
    /// One its protocol took away on its own — a network letting it go, another tool on an
    /// MQTT broker clearing its discovery — is written down in `gone.toml` and otherwise left
    /// as it is: names, room, floorplan spot and history stay, and if it comes back it's in the
    /// home again as it was. Once it has been gone [`irori_types::GONE_KEPT_DAYS`] days it is
    /// forgotten like a removed one.
    ///
    /// Subscribes when called, not when the returned task first runs: a device described in
    /// the first moments after start, before a spawned task had its turn, would otherwise be
    /// missed and stay listed as gone until the next hourly check.
    pub fn forget_retired(self, core: Core) -> impl std::future::Future<Output = ()> {
        let retired = core.retired();
        let events = core.subscribe();
        self.follow_retired(core, retired, events)
    }

    async fn follow_retired(
        self,
        core: Core,
        mut retired: tokio::sync::broadcast::Receiver<irori_core::Retired>,
        mut events: tokio::sync::broadcast::Receiver<irori_core::Event>,
    ) {
        use tokio::sync::broadcast::error::RecvError;
        let mut hourly = tokio::time::interval(GONE_CHECK);
        loop {
            tokio::select! {
                got = retired.recv() => match got {
                    Ok(irori_core::Retired { device, entities, gone: None }) => {
                        if let Err(e) = self.forget_unpaired(&core, &device, entities).await {
                            tracing::warn!(%device, error = ?e, "could not forget a retired device");
                        }
                    }
                    Ok(irori_core::Retired { device, gone: Some(gone), .. }) => {
                        // Not written down means it never expires: still nothing is lost.
                        if let Err(e) = self.keep_gone(&core, &device, gone).await {
                            tracing::warn!(%device, error = ?e, "could not write down a device that has gone");
                        }
                    }
                    Err(RecvError::Lagged(missed)) => {
                        tracing::warn!(missed, "missed devices their protocols retired");
                    }
                    Err(RecvError::Closed) => return,
                },
                got = events.recv() => match got {
                    Ok(irori_core::Event::DeviceAdded { device })
                        if core.gone_devices().contains_key(&device.id) =>
                    {
                        if let Err(e) = self.back(&core, &device.id).await {
                            tracing::warn!(device = %device.id, error = ?e, "could not note a device is back");
                        }
                    }
                    Ok(irori_core::Event::DeviceAdded { .. }) => self.keep_adopted(&core).await,
                    Ok(_) => {}
                    // A device back while this lagged is still gone on paper; the next check
                    // below sees it in the home and only clears the note.
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                },
                _ = hourly.tick() => {
                    self.keep_adopted(&core).await;
                    let in_home: BTreeSet<DeviceId> = core.devices().into_iter().map(|d| d.id).collect();
                    for id in core.gone_devices().into_keys().filter(|id| in_home.contains(id)) {
                        let _ = self.back(&core, &id).await;
                    }
                    match self.expire_gone(&core, core.now()).await {
                        Ok(0) => {}
                        Ok(forgotten) => tracing::info!(forgotten, "forgot devices gone for {} days", irori_types::GONE_KEPT_DAYS),
                        Err(e) => tracing::warn!(error = ?e, "could not forget devices gone too long"),
                    }
                }
            }
        }
    }

    pub async fn watch(
        self,
        core: Core,
        history: crate::history::History,
        audit: crate::audit::Audit,
    ) {
        let irori = self.0.lock().await.irori();
        let started = Started {
            server: irori.server,
        };
        let mut applied = irori.recorder;
        let mut warned_server: Option<ServerSettings> = None;
        loop {
            tokio::time::sleep(POLL).await;
            // The recorder is told after the lock is dropped. Summarizing can take a moment,
            // and an edit of some other file should not wait on it.
            let (recorder, server, audit_section) = {
                let mut store = self.0.lock().await;
                let problems = store.reload();
                report(&problems);
                // All of these publish nothing when nothing changed, so this is free on the
                // overwhelming majority of ticks.
                core.apply_settings(store.settings());
                core.apply_extension_settings(store.extension_settings());
                core.apply_people(people_of(&store.users()));
                core.apply_owner_password(People::of(store.users(), &store.secrets()).owned());
                let irori = store.irori();
                core.apply_disabled_extensions(irori.extensions.disabled.clone());
                core.apply_home(store.home());
                (
                    irori.recorder.clone(),
                    irori.server.clone(),
                    irori.audit.clone(),
                )
            };
            // Where Irori listens can't change under a running server. Say so, once per edit,
            // rather than leaving someone wondering why their change did nothing.
            if server != started.server && warned_server.as_ref() != Some(&server) {
                tracing::warn!(
                    "irori.toml's [server] settings changed; they take effect when Irori restarts"
                );
                warned_server = Some(server);
            }
            // Applying what is already applied does nothing, so this costs a comparison.
            audit.keep(crate::audit::Keep::from_settings(&audit_section, &recorder));
            if recorder != applied {
                // The file was parsed, so this is a retention the recorder can apply. Doing it
                // here as well as from the Settings page means an edit of the file itself
                // takes effect without a restart. Applying it twice is the same as once.
                match irori_recorder::Retention::new(recorder.retain_days, recorder.summary_days) {
                    Ok(retention) => {
                        if !history.configure(retention) {
                            tracing::warn!("the recorder has stopped; [recorder] was not applied");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "irori.toml's [recorder] was not applied");
                    }
                }
                applied = recorder;
            }
        }
    }
}

/// The people, as the core is told of them (`docs/specs/access.md` §4): who they are, whether
/// they run the home, and their rooms.
/// Makes the spots of the entities in `on` those of their devices. A device is on the plan once, so
/// any other spot of it is a copy.
fn place_as_devices(plan: &mut irori_types::Floorplan, on: &BTreeMap<EntityId, DeviceId>) {
    let spots = || plan.floors.values().flat_map(|level| &level.devices);
    let mut placed: BTreeSet<DeviceId> = spots()
        .filter(|spot| !spot.copy && spot.entity.is_none())
        .filter_map(|spot| spot.device.clone())
        .collect();
    for spot in plan
        .floors
        .values_mut()
        .flat_map(|level| &mut level.devices)
    {
        if let Some(device) = spot.entity.as_ref().and_then(|entity| on.get(entity)) {
            spot.device = Some(device.clone());
            spot.entity = None;
            spot.copy = spot.copy || !placed.insert(device.clone());
        }
    }
}

fn people_of(users: &[User]) -> Vec<irori_core::Person> {
    users
        .iter()
        .map(|user| irori_core::Person {
            id: user.id.clone(),
            name: user.name.as_str().to_owned(),
            owner: user.role.runs_the_home(),
            rooms: user.areas.clone(),
        })
        .collect()
}

/// The table of `secrets.toml` that people's password hashes are kept in.
const PASSWORDS: &str = "passwords";

/// The table of `secrets.toml` that people's passwords are kept in.
const USERS: &str = "users";

/// As a [`Problem`] names it.
const SECRETS: &str = "secrets.toml";

fn users_table() -> ExtensionId {
    ExtensionId::try_from(USERS).expect("a valid id")
}

/// Who is allowed in, and the hash of each one's password.
#[derive(Clone, Default)]
pub struct People {
    /// Ordered by id.
    pub users: Vec<User>,
    /// By user. A person with no entry has no password.
    pub hashes: std::collections::BTreeMap<UserId, String>,
}

/// Never the hashes: they are secrets, and this type ends up in logs through `AppState`.
impl std::fmt::Debug for People {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("People")
            .field("users", &self.users)
            .field("with_passwords", &self.hashes.len())
            .finish()
    }
}

impl People {
    fn of(users: Vec<User>, secrets: &ExtensionSettings) -> Self {
        let table = secrets.of(&users_table());
        let hashes = users
            .iter()
            .filter_map(|user| match &table[PASSWORDS][user.id.as_str()] {
                serde_json::Value::String(hash) if !hash.is_empty() => {
                    Some((user.id.clone(), hash.clone()))
                }
                _ => None,
            })
            .collect();
        Self { users, hashes }
    }

    pub fn user(&self, id: &UserId) -> Option<&User> {
        self.users.iter().find(|user| &user.id == id)
    }

    /// Whether an owner has a password: the home has somebody who can sign in to run it. Until
    /// it does, the welcome sets one up.
    pub fn owned(&self) -> bool {
        self.users
            .iter()
            .any(|user| user.role.runs_the_home() && self.hashes.contains_key(&user.id))
    }

    /// Whether anyone has a password, which is what makes Irori ask who is there
    /// (`docs/specs/config.md` §3.10).
    pub fn locked(&self) -> bool {
        !self.hashes.is_empty()
    }
}

/// How often devices kept as gone are checked for having been gone too long.
const GONE_CHECK: Duration = Duration::from_secs(60 * 60);

/// The `entities.toml` keys of what a gone device had.
fn gone_keys(gone: &GoneDevice) -> impl Iterator<Item = SettingsKey> + '_ {
    gone.entities
        .values()
        .map(|unique_id| SettingsKey::new(gone.protocol.clone(), unique_id.clone()))
}

/// Forgets the history of what these gone devices had, now that they're forgotten for good.
/// An entity back in the home under the same id keeps its own.
fn forget_gone_history(core: &Core, dropped: &[GoneDevice]) {
    let ids: Vec<irori_types::EntityId> = dropped
        .iter()
        .flat_map(|gone| gone.entities.keys().cloned())
        .collect();
    if ids.is_empty() {
        return;
    }
    core.release_kept(&ids);
    for id in &ids {
        if core.entity(id).is_none() {
            core.forget_history(id);
        }
    }
}

/// Takes the chosen devices and entities out of `settings`, and the devices off the floorplan.
/// Returns the handovers from a device that goes to one that stays: what the first recorded
/// while the second stood for it is the second's to keep (`docs/specs/config.md` §3.11).
fn forget(
    settings: &mut Settings,
    device: impl Fn(&DeviceId) -> bool,
    entity: impl Fn(&SettingsKey) -> bool,
) -> Vec<Handover> {
    let kept: Vec<Handover> = settings
        .handovers
        .iter()
        .filter(|(from, handover)| device(from) && !device(&handover.to))
        .map(|(_, handover)| handover.clone())
        .collect();
    settings.devices.retain(|id, _| !device(id));
    settings.entities.retain(|key, _| !entity(key));
    settings.gone.retain(|id, _| !device(id));
    // A handover from or to a device that is gone has nothing left to hand back: the one that
    // stepped aside is then a found device like any other.
    settings
        .handovers
        .retain(|from, handover| !device(from) && !device(&handover.to));
    for level in settings.floorplan.floors.values_mut() {
        level
            .devices
            .retain(|placed| !placed.device.as_ref().is_some_and(&device));
    }
    kept
}

/// Whether `device` came in through `protocol`: its id starts with the protocol's, the way
/// [`irori_core::device_id_for`] makes every id — which is what finds the rows of devices that
/// aren't around right now, and that the core has never heard of this time round.
///
/// Where another installed protocol's prefix also fits, and is longer, the device is that one's.
fn brought_in_by(device: &DeviceId, protocol: &ProtocolId, others: &[ProtocolId]) -> bool {
    let prefix = |protocol: &ProtocolId| {
        let probe = UniqueId::try_from("x").expect("a valid unique id");
        let made = irori_core::device_id_for(protocol, &probe);
        made.as_str().strip_suffix('x').unwrap_or("").to_owned()
    };
    let own = prefix(protocol);
    !own.is_empty()
        && device.as_str().starts_with(&own)
        && !others
            .iter()
            .map(prefix)
            .any(|other| other.len() > own.len() && device.as_str().starts_with(&other))
}

/// A file Irori couldn't read is worth saying loudly and repeatedly: it means someone's edit
/// isn't taking effect, and the only way they find out is the log.
fn report(problems: &[Problem]) {
    for problem in problems {
        tracing::error!(
            file = %problem.file,
            reason = %problem.reason,
            "config file ignored; the last good version is still in force"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use irori_core::SystemClock;
    use irori_types::{Area, DeviceSettings, EntitySettings, Name};

    use super::*;

    fn core() -> Core {
        Core::new(Arc::new(SystemClock))
    }

    fn area(id: &str, called: &str) -> Area {
        Area {
            id: id.parse().expect("a valid area id"),
            name: called.parse().expect("a valid name"),
            floor_id: None,
        }
    }

    #[tokio::test]
    async fn an_edit_is_written_down_and_reaches_the_core() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);

        config
            .edit(&core, |settings| {
                settings.areas.push(area("hall", "Hall"));
                Ok(())
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;

        assert_eq!(core.areas(), vec![area("hall", "Hall")]);
        let written = std::fs::read_to_string(dir.path().join("areas.toml"))?;
        assert!(written.contains("[areas.hall]"), "{written}");
        Ok(())
    }

    /// A refused edit changes neither the files nor the core.
    #[tokio::test]
    async fn a_refused_edit_leaves_everything_alone() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);

        let result: Result<(), _> = config
            .edit(&core, |settings| {
                settings.areas.push(area("hall", "Hall"));
                Err(Refused("no".to_owned()))
            })
            .await;

        assert!(matches!(result, Err(EditError::Refused(_))));
        assert!(core.areas().is_empty());
        assert!(!dir.path().join("areas.toml").exists());
        Ok(())
    }

    /// The reason the files are a supported way in: an edit made in a text editor reaches the
    /// running core, and an edit made through Irori builds on it rather than overwriting it.
    #[tokio::test]
    async fn an_edit_made_in_an_editor_is_picked_up_and_built_on() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);

        std::fs::write(
            dir.path().join("areas.toml"),
            "[areas.kitchen]\nname = \"Kitchen\"\n",
        )?;
        config
            .edit(&core, |settings| {
                settings.devices.insert(
                    "demo_living_room_lamp".parse().expect("a valid device id"),
                    DeviceSettings {
                        added: false,
                        name: Some("Reading lamp".parse::<Name>().expect("a valid name")),
                        description: None,
                        area: irori_types::Placement::Unsaid,
                    },
                );
                Ok(())
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;

        assert_eq!(
            core.areas(),
            vec![area("kitchen", "Kitchen")],
            "the hand-made room survived an edit that knew nothing about it"
        );
        Ok(())
    }

    /// The demo extension, running, with every device it brings in added — the way a person
    /// would from "+ Add device".
    async fn demo_home(config: &Config, core: &Core) -> anyhow::Result<irori_core::ExtensionHost> {
        let host = irori_core::ExtensionHost::start(
            core,
            vec![
                irori_protocol::builtin::<irori_protocol_demo::Demo>()
                    .map_err(anyhow::Error::msg)?,
            ],
            irori_core::Timing::default(),
        )
        .map_err(anyhow::Error::msg)?;
        for _ in 0..500 {
            if core.held_devices().len() >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            core.devices().is_empty(),
            "nothing joins the home on its own"
        );
        let found: Vec<DeviceId> = core.held_devices().into_iter().map(|d| d.id).collect();
        assert!(found.len() >= 3, "the demo devices were found");
        config
            .edit(core, |settings| {
                for id in &found {
                    settings.devices.entry(id.clone()).or_default().added = true;
                }
                Ok(())
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        for _ in 0..500 {
            if core.devices().len() == found.len() && !core.entities().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(host)
    }

    /// `[devices] new` is from when a found device could join on its own. An `irori.toml` that
    /// still says it loads, and asking before adding stays on whatever it says.
    #[tokio::test]
    async fn an_old_new_devices_setting_no_longer_adds_anything() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let core = core();
        std::fs::write(dir.path().join("irori.toml"), "[devices]\nnew = \"add\"\n")?;
        let _config = Config::open_dir(dir.path(), &core);
        assert!(core.settings().ask_before_adding);
        Ok(())
    }

    /// Removing a device writes it out of the config files and out of the home — the device, its
    /// entities, everything said about either, and its spot on the floorplan — and it's listed
    /// as found again at once, to be added back if wanted.
    #[tokio::test]
    async fn removing_a_device_reaches_the_files_and_the_core_and_finds_it_again()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);
        let host = demo_home(&config, &core).await?;
        let Some(device) = core.devices().first().cloned() else {
            anyhow::bail!("no demo device in the home");
        };
        let id = device.id.clone();
        let neighbours = core.devices().len() - 1;
        let first = core
            .entities()
            .into_iter()
            .find(|entity| entity.device_id.as_ref() == Some(&id))
            .expect("the device has entities");
        let key = SettingsKey::new(first.protocol, first.unique_id);

        config
            .edit(&core, |settings| {
                let said = settings.devices.entry(id.clone()).or_default();
                said.name = Some("Shared".parse::<Name>().expect("a valid name"));
                settings.entities.insert(
                    key.clone(),
                    EntitySettings {
                        name: Some("Reading light".parse::<Name>().expect("a valid name")),
                    },
                );
                settings.floorplan = irori_types::Floorplan {
                    floors: [(
                        "ground".parse().expect("a valid floor id"),
                        irori_types::Level {
                            devices: vec![irori_types::PlacedDevice::new(
                                id.clone(),
                                irori_types::Point { x: 10, y: 20 },
                            )],
                            ..Default::default()
                        },
                    )]
                    .into(),
                };
                Ok(())
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;

        config
            .forget_device(&core, &id)
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;

        assert!(
            !core.devices().iter().any(|d| d.id == id),
            "out of the home"
        );
        assert!(
            !core
                .entities()
                .iter()
                .any(|e| e.device_id.as_ref() == Some(&id)),
            "its entities went with it"
        );
        assert_eq!(core.devices().len(), neighbours, "its neighbours stayed");
        let found = core.held_devices();
        assert!(
            found
                .iter()
                .any(|d| d.id == id && d.name.as_str() != "Shared"),
            "found again straight away, under its own name: {found:?}"
        );
        let devices = std::fs::read_to_string(dir.path().join("devices.toml"))?;
        assert!(!devices.contains(&id.to_string()), "{devices}");
        let entities = std::fs::read_to_string(dir.path().join("entities.toml"))?;
        assert!(!entities.contains(&key.to_string()), "{entities}");
        assert!(
            core.floorplan()
                .floors
                .values()
                .all(|level| level.devices.is_empty()),
            "off the floorplan"
        );

        host.shutdown().await;
        Ok(())
    }

    /// Two entities on the plan that turn out to be on one device: it is drawn once, and its other
    /// spot is a copy. Otherwise the plan would be refused, and nothing written down.
    #[test]
    fn two_spots_that_become_one_device_are_it_and_a_copy() {
        let device: DeviceId = "demo_box".parse().expect("valid");
        let spot = |entity: &str| {
            let point = irori_types::Point { x: 10, y: 20 };
            let mut spot = irori_types::PlacedDevice::new(device.clone(), point);
            spot.device = None;
            spot.entity = Some(entity.parse().expect("valid"));
            spot
        };
        let level = |entity| irori_types::Level {
            devices: vec![spot(entity)],
            ..Default::default()
        };
        let mut plan = irori_types::Floorplan {
            floors: [
                ("ground".parse().expect("valid"), level("light.a")),
                ("upstairs".parse().expect("valid"), level("light.b")),
            ]
            .into(),
        };
        let on = ["light.a", "light.b"]
            .map(|entity| (entity.parse().expect("valid"), device.clone()))
            .into();
        place_as_devices(&mut plan, &on);
        plan.check().expect("a plan that can be saved");
        let copies: Vec<bool> = plan
            .floors
            .values()
            .flat_map(|level| level.devices.iter().map(|spot| spot.copy))
            .collect();
        assert_eq!(copies, [false, true]);
    }

    /// Hands its context to the test that started it.
    struct Calendars;
    static CALENDARS: std::sync::Mutex<
        Option<tokio::sync::oneshot::Sender<irori_protocol::ProtocolContext>>,
    > = std::sync::Mutex::new(None);

    impl irori_protocol::Protocol for Calendars {
        type Config = NoSettings;
        const MANIFEST: &'static str = r#"
            [extension]
            id = "calendars"
            name = "Calendars"
            version = "0.1.0"
            irori = ">=0.0.0"

            [[contributes.protocol]]
            iot_class = "local_push"
            entity_kinds = ["calendar"]
        "#;
        async fn run(
            _: NoSettings,
            ctx: irori_protocol::ProtocolContext,
        ) -> Result<(), irori_protocol::ProtocolError> {
            let waiting = CALENDARS.lock().expect("not poisoned").take();
            if let Some(waiting) = waiting {
                let _ = waiting.send(ctx);
            }
            std::future::pending().await
        }
    }

    #[derive(serde::Deserialize, schemars::JsonSchema)]
    struct NoSettings {}

    async fn calendars(
        core: &Core,
    ) -> anyhow::Result<(irori_core::ExtensionHost, irori_protocol::ProtocolContext)> {
        let (sender, ctx) = tokio::sync::oneshot::channel();
        *CALENDARS.lock().expect("not poisoned") = Some(sender);
        let host = irori_core::ExtensionHost::start(
            core,
            vec![irori_protocol::builtin::<Calendars>().map_err(anyhow::Error::msg)?],
            irori_core::Timing::default(),
        )
        .map_err(anyhow::Error::msg)?;
        Ok((host, ctx.await?))
    }

    /// An entity that was in the home on no device, and whose protocol now gives it one, stays:
    /// the device is written down as added, its spot on the floorplan is the device's, and it can
    /// be removed like any other, for good.
    #[tokio::test]
    async fn an_entity_in_the_home_that_gets_a_device_stays_and_can_be_removed()
    -> anyhow::Result<()> {
        use irori_types::{DeviceDescription, EntityDescription};
        let dir = tempfile::tempdir()?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);
        tokio::spawn(config.clone().forget_retired(core.clone()));
        let (host, ctx) = calendars(&core).await?;
        let uid = |id: &str| UniqueId::try_from(id).expect("valid");
        let name = |name: &str| name.parse::<Name>().expect("valid");
        let calendar = |id: &str| {
            EntityDescription::new(
                uid(id),
                serde_json::from_value(serde_json::json!({ "kind": "calendar" })).expect("valid"),
            )
        };
        ctx.describe_entity(calendar("family").with_name(Some(name("Family"))))
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let before = core.entities().first().cloned().expect("in the home");
        config
            .edit(&core, |settings| {
                let mut placed = irori_types::PlacedDevice::new(
                    "x".parse().expect("valid"),
                    irori_types::Point { x: 10, y: 20 },
                );
                placed.device = None;
                placed.entity = Some(before.id.clone());
                settings.floorplan = irori_types::Floorplan {
                    floors: [(
                        "ground".parse().expect("valid"),
                        irori_types::Level {
                            devices: vec![placed],
                            ..Default::default()
                        },
                    )]
                    .into(),
                };
                Ok(())
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;

        for id in ["family", "work"] {
            ctx.describe_device(DeviceDescription::new(
                uid(&format!("entity-{id}")),
                name(id),
            ))
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
            ctx.describe_entity(
                calendar(id).with_device_unique_id(Some(uid(&format!("entity-{id}")))),
            )
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        let now = core.entities();
        assert_eq!(now.len(), 1, "the new one waits: {now:?}");
        assert_eq!(now[0].id, before.id);
        let device = now[0].device_id.clone().expect("on its device");
        assert_eq!(core.held_devices().len(), 1);

        let file = dir.path().join("devices.toml");
        for _ in 0..200 {
            if core.adopted_devices().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let written = std::fs::read_to_string(&file)?;
        assert!(written.contains(device.as_str()), "{written}");
        let spots = |core: &Core| -> Vec<_> {
            core.floorplan()
                .floors
                .into_values()
                .flat_map(|level| level.devices)
                .collect()
        };
        assert_eq!(spots(&core)[0].device.as_ref(), Some(&device));
        assert_eq!(spots(&core)[0].entity, None);

        config
            .forget_device(&core, &device)
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert!(core.entities().is_empty() && spots(&core).is_empty());
        assert_eq!(core.held_devices().len(), 2, "both can be added again");
        assert!(!std::fs::read_to_string(&file)?.contains(device.as_str()));
        host.shutdown().await;
        Ok(())
    }

    /// Uninstalling an extension removes every device it brought in — including one that isn't
    /// around right now — so installing it again starts with nothing in the home. Other
    /// extensions' devices are left alone.
    /// A device of another installed protocol whose id starts like this one's stays.
    #[test]
    fn a_longer_protocol_keeps_its_own_devices() {
        let demo: ProtocolId = "demo".parse().expect("valid");
        let extra: ProtocolId = "demo_extra".parse().expect("valid");
        let lamp: DeviceId = "demo_extra_lamp".parse().expect("valid");
        assert!(brought_in_by(&lamp, &demo, &[]), "nobody else claims it");
        assert!(!brought_in_by(&lamp, &demo, std::slice::from_ref(&extra)));
        assert!(brought_in_by(&lamp, &extra, &[demo]));
    }

    #[tokio::test]
    async fn forgetting_a_protocol_forgets_every_device_it_brought_in() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("devices.toml"),
            "[devices.demo_living_room_lamp]\nadded = true\n\n\
             [devices.demo_unplugged]\nname = \"Away\"\nadded = true\n\n\
             [devices.demonic_1]\nadded = true\n\n\
             [devices.esphome_00_11]\nadded = true\n",
        )?;
        std::fs::write(
            dir.path().join("entities.toml"),
            "[entities.\"demo/lamp-light\"]\nname = \"Lamp\"\n\n\
             [entities.\"esphome/00:11-light\"]\nname = \"Other\"\n",
        )?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);

        config
            .forget_protocol(&core, &"demo".parse().expect("a valid protocol id"))
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;

        let devices = std::fs::read_to_string(dir.path().join("devices.toml"))?;
        assert!(!devices.contains("demo_living_room_lamp"), "{devices}");
        assert!(!devices.contains("demo_unplugged"), "{devices}");
        assert!(
            devices.contains("demonic_1"),
            "another protocol's: {devices}"
        );
        assert!(devices.contains("esphome_00_11"), "{devices}");
        let entities = std::fs::read_to_string(dir.path().join("entities.toml"))?;
        assert!(!entities.contains("demo/lamp-light"), "{entities}");
        assert!(entities.contains("esphome/00:11-light"), "{entities}");
        Ok(())
    }

    /// Uninstalling a bridge after handing its devices over is how a move to Irori's own
    /// extensions ends: the handover goes, and what it lent the device that took over is handed
    /// back to be kept as that one's history. One to a device that also goes is just dropped.
    #[tokio::test]
    async fn forgetting_a_protocol_returns_the_handovers_whose_history_stays() -> anyhow::Result<()>
    {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("devices.toml"),
            "[devices.esphome_00_11]\nadded = true\n",
        )?;
        std::fs::write(
            dir.path().join("handovers.toml"),
            "[handovers.demo_plug]\nto = \"esphome_00_11\"\nat = \"2026-12-01T00:00:00Z\"\n\
             entities = { \"switch.demo_plug\" = \"switch.esphome_plug\" }\n\n\
             [handovers.demo_lamp]\nto = \"demo_lamp_too\"\nat = \"2026-12-01T00:00:00Z\"\n",
        )?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);

        let kept = config
            .forget_protocol(&core, &"demo".parse().expect("a valid protocol id"))
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;

        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(kept[0].to.as_str(), "esphome_00_11");
        assert_eq!(
            kept[0].entities.get(&"switch.demo_plug".parse()?),
            Some(&"switch.esphome_plug".parse()?)
        );
        let written = std::fs::read_to_string(dir.path().join("handovers.toml"))?;
        assert!(!written.contains("[handovers."), "{written}");
        Ok(())
    }

    /// Answering a secret must write only `secrets.toml`. Starting from the joined view would
    /// copy `extensions/<id>.toml` into it, and the secret would then win on every reload.
    #[tokio::test]
    async fn answering_a_secret_does_not_copy_the_extension_file_into_secrets() -> anyhow::Result<()>
    {
        let dir = tempfile::tempdir()?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);
        let helpers: irori_types::ExtensionId = "helpers".parse().expect("valid");

        config
            .edit_extension(&core, &helpers, |file| {
                file.insert(
                    "toggles".into(),
                    serde_json::json!({"guests": {"name": "Guests"}}),
                );
                Ok(())
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        config
            .edit_secrets(&core, |secrets| {
                secrets
                    .set(&helpers, &["token".into()], "s3cret".into())
                    .map_err(|e| Refused(e.to_string()))
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;

        let secrets = std::fs::read_to_string(dir.path().join("secrets.toml"))?;
        assert!(secrets.contains("token"), "{secrets}");
        assert!(
            !secrets.contains("toggles"),
            "non-secret settings landed in secrets.toml:\n{secrets}"
        );
        let extension = std::fs::read_to_string(dir.path().join("extensions/helpers.toml"))?;
        assert!(extension.contains("toggles"), "{extension}");
        Ok(())
    }

    /// Uninstalling forgets that extension's secrets and nobody else's. Irori's own tables stay
    /// even when an id names one.
    #[tokio::test]
    async fn forgetting_secrets_leaves_other_tables_and_iroris_own() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("secrets.toml");
        let text = "# by hand\n[lamp]\npassword = \"lamp-secret\"\n\n\
                    [lamp_two]\npassword = \"two-secret\"\n\n\
                    [assistant]\napi_key = \"model-secret\"\n\n\
                    [backup]\nkey = \"backup-secret\"\n\n\
                    [users.passwords]\nsam = \"hash-secret\"\n";
        std::fs::write(&path, text)?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);
        let forget = async |id: &str| {
            config
                .forget_secrets(&core, &id.parse().expect("a valid id"))
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))
        };

        for id in ["users", "assistant", "backup", "never_installed"] {
            forget(id).await?;
            assert_eq!(std::fs::read_to_string(&path)?, text, "{id}");
        }

        forget("lamp").await?;
        let left = std::fs::read_to_string(&path)?;
        assert!(!left.contains("lamp-secret"), "{left}");
        for kept in ["two-secret", "model-secret", "backup-secret", "hash-secret"] {
            assert!(left.contains(kept), "{kept}: {left}");
        }
        Ok(())
    }

    /// A file that can't be read says nothing about what's in it: that isn't "nothing to forget",
    /// whether it was broken from the start or while Irori ran, and it's left as it is.
    #[tokio::test]
    async fn secrets_that_cannot_be_read_are_not_said_to_be_forgotten() -> anyhow::Result<()> {
        let good = "[lamp]\npassword = \"lamp-secret\"\n";
        let broken = "[lamp]\npassword = \"lamp-secret\"\n[other\n";
        for before in [good, broken] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("secrets.toml");
            std::fs::write(&path, before)?;
            let core = core();
            let config = Config::open_dir(dir.path(), &core);
            std::fs::write(&path, broken)?;

            let Err(EditError::Refused(why)) = config.forget_secrets(&core, &"lamp".parse()?).await
            else {
                anyhow::bail!("a broken file must be an error");
            };
            let why = why.to_string();
            assert!(why.contains("secrets.toml"), "{why}");
            assert!(!why.contains("lamp-secret"), "{why}");
            assert_eq!(std::fs::read_to_string(&path)?, broken);

            std::fs::write(&path, good)?;
            config
                .forget_secrets(&core, &"lamp".parse()?)
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
            assert!(!std::fs::read_to_string(&path)?.contains("lamp-secret"));
        }
        Ok(())
    }

    /// A form that sets a plain field and a secret is one update. Two edits would restart the
    /// extension after the plain field and before the secret, which is how Zigbee2MQTT would
    /// invent a network key of its own.
    #[tokio::test]
    async fn a_setting_and_a_secret_are_written_together() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);
        let helpers: irori_types::ExtensionId = "helpers".parse().expect("valid");

        config
            .edit_extension_with_secrets(
                &core,
                &helpers,
                |file| {
                    file.insert("serial_port".into(), serde_json::json!("/dev/ttyUSB0"));
                    Ok(())
                },
                &[(
                    "network_key".into(),
                    "00112233445566778899aabbccddeeff".into(),
                )],
            )
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;

        let extension = std::fs::read_to_string(dir.path().join("extensions/helpers.toml"))?;
        assert!(extension.contains("serial_port"), "{extension}");
        assert!(
            !extension.contains("network_key"),
            "the secret must stay out of the settings file:\n{extension}"
        );
        let secrets = std::fs::read_to_string(dir.path().join("secrets.toml"))?;
        assert!(secrets.contains("network_key"), "{secrets}");
        assert!(
            !secrets.contains("serial_port"),
            "the plain setting must stay out of secrets.toml:\n{secrets}"
        );
        Ok(())
    }

    /// The secrets write can fail after the settings file is already in place (a rename onto a
    /// `secrets.toml` that is somehow not a file). The settings file has to be the old one
    /// again, or the next reload restarts Zigbee with the new port and no key.
    #[tokio::test]
    async fn a_failed_secret_write_puts_the_settings_file_back() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let core = core();
        let config = Config::open_dir(dir.path(), &core);
        let helpers: irori_types::ExtensionId = "helpers".parse().expect("valid");

        config
            .edit_extension(&core, &helpers, |file| {
                file.insert("serial_port".into(), serde_json::json!("/dev/ttyUSB0"));
                Ok(())
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        // A directory where the file should be: the rename of the new secrets file fails.
        std::fs::create_dir(dir.path().join("secrets.toml"))?;

        let failed = config
            .edit_extension_with_secrets(
                &core,
                &helpers,
                |file| {
                    file.insert("serial_port".into(), serde_json::json!("/dev/ttyACM0"));
                    Ok(())
                },
                &[(
                    "network_key".into(),
                    "00112233445566778899aabbccddeeff".into(),
                )],
            )
            .await;
        assert!(failed.is_err(), "the secrets write has to fail");

        let extension = std::fs::read_to_string(dir.path().join("extensions/helpers.toml"))?;
        assert!(
            extension.contains("/dev/ttyUSB0"),
            "the previous settings must still be the file:\n{extension}"
        );
        assert!(
            !extension.contains("/dev/ttyACM0"),
            "the new settings must not be left behind without the secret:\n{extension}"
        );
        Ok(())
    }
}

//! Commands over this machine's Bluetooth: which ones can go that way, and how each is carried
//! out. SwitchBot's cloud is the other way, and is tried only when the device surely did nothing:
//! a command that may have been carried out is never sent twice.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use irori_protocol::ServiceError;
use irori_types::{ContextId, Service};
use tokio::sync::{OwnedMutexGuard, mpsc};
use tokio::time::Instant;

use crate::ble::control::{self, Fault, Limits, LockAction, LockKey, LockModel, Order, Session};
use crate::ble::link::Connector;
use crate::cloud::Listed;
use crate::model::{Bolt, Family};
use crate::{Done, Timing};

/// How long a lock's bolt is followed after a command. Its motor needs a few seconds.
const FOLLOW_FOR: Duration = Duration::from_secs(12);

/// One device's turns: a command waits for the one before it.
#[derive(Debug, Default)]
pub struct Turns {
    now: Arc<tokio::sync::Mutex<()>>,
    waiting: AtomicUsize,
}

impl Turns {
    /// Waits for this command's turn, until `by`.
    pub async fn take(&self, by: Instant) -> Result<OwnedMutexGuard<()>, ServiceError> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let turn = tokio::time::timeout_at(by, Arc::clone(&self.now).lock_owned()).await;
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        turn.map_err(|_| {
            ServiceError::unavailable(
                "The device is still carrying out an earlier command. Try again.",
            )
        })
    }

    /// Whether another command is waiting for its turn.
    pub fn wanted(&self) -> bool {
        self.waiting.load(Ordering::SeqCst) > 0
    }
}

#[derive(Debug)]
pub struct Nearby {
    connector: Option<Arc<dyn Connector>>,
    keys: BTreeMap<String, Result<LockKey, String>>,
    turns: Mutex<BTreeMap<String, Arc<Turns>>>,
}

/// A command ready to go over Bluetooth.
#[derive(Debug)]
pub struct Direct {
    connector: Arc<dyn Connector>,
    mac: String,
    order: Order,
    turns: Arc<Turns>,
}

/// What came of it.
pub enum Outcome {
    /// The device accepted it.
    Done(Follow),
    /// It didn't work, and must not be tried another way.
    Failed(ServiceError),
    /// The device did nothing, and why. The turn is still this command's.
    TryCloud(String, OwnedMutexGuard<()>),
}

impl Nearby {
    pub fn new(
        connector: Option<Arc<dyn Connector>>,
        keys: BTreeMap<String, Result<LockKey, String>>,
    ) -> Self {
        Self {
            connector,
            keys,
            turns: Mutex::default(),
        }
    }

    /// Uses these lock keys from now on.
    pub fn use_keys(&mut self, keys: BTreeMap<String, Result<LockKey, String>>) {
        self.keys = keys;
    }

    /// Whether there is a usable key for the lock `id`.
    pub fn has_key(&self, id: &str) -> bool {
        matches!(self.keys.get(id), Some(Ok(_)))
    }

    /// Waits until every Bluetooth connection is closed.
    pub async fn closed(&self) {
        if let Some(connector) = &self.connector {
            connector.closed().await;
        }
    }

    /// The command as it goes over Bluetooth, or `None` when it has to go through the cloud.
    /// `cloud` is whether it can.
    pub fn order(
        &self,
        device: &Listed,
        key: &str,
        service: &Service,
        cloud: bool,
    ) -> Option<Direct> {
        let connector = Arc::clone(self.connector.as_ref()?);
        let order = match (Family::of(&device.device_type)?, key, service) {
            (Family::Lock { .. }, "main", service) => {
                let action = match service {
                    Service::LockLock(_) => LockAction::Lock,
                    Service::LockUnlock(_) => LockAction::Unlock,
                    // Over Bluetooth, a lock whose app settings don't say it has a latch only
                    // unlocks. The cloud has a command of its own for the latch.
                    Service::LockOpen(_) if !cloud => LockAction::Open,
                    _ => return None,
                };
                Order::Lock {
                    model: LockModel::of(&device.device_type)?,
                    key: self.keys.get(&device.id)?.as_ref().ok()?.clone(),
                    action,
                }
            }
            (Family::Bot, "press", Service::ButtonPress) => Order::bot(0),
            (Family::Bot, "switch", Service::SwitchTurnOn) => Order::bot(1),
            (Family::Bot, "switch", Service::SwitchTurnOff) => Order::bot(2),
            (Family::Curtain, "main", Service::CoverOpen) => Order::curtain(0),
            (Family::Curtain, "main", Service::CoverClose) => Order::curtain(100),
            (Family::Curtain, "main", Service::CoverStop) => Order::curtain_stop(),
            (Family::Curtain, "main", Service::CoverSetPosition(to)) => {
                Order::curtain(100 - to.position.min(100))
            }
            _ => return None,
        };
        Some(Direct {
            connector,
            mac: device.id.clone(),
            order,
            turns: self.turns(&device.id),
        })
    }

    fn turns(&self, id: &str) -> Arc<Turns> {
        let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(turns.entry(id.to_owned()).or_default())
    }

    /// The turns a command through the cloud waits for, when others to the same device can go
    /// over Bluetooth: without them the later one could arrive first.
    pub fn queue(&self, id: &str, family: Family) -> Option<Arc<Turns>> {
        (self.connector.is_some() && over_bluetooth(family)).then(|| self.turns(id))
    }

    /// Why a device can't be commanded with no account, and what to do about it.
    pub fn why_not(&self, device: &Listed, family: Family, near: bool) -> String {
        const CLOUD: &str = "sign in to SwitchBot in the extension's settings";
        if !over_bluetooth(family) {
            return format!("Irori controls this device through SwitchBot's cloud: {CLOUD}");
        }
        if self.connector.is_none() {
            return format!("Turn on Bluetooth on this machine and in the settings, or {CLOUD}");
        }
        if matches!(family, Family::Lock { .. }) {
            match self.keys.get(&device.id) {
                None => {
                    return "Irori needs this lock's key: sign in to SwitchBot in the extension's settings, and Irori gets it from your account".into();
                }
                Some(Err(why)) => return format!("The lock's key cannot be used. {why}"),
                Some(Ok(_)) => {}
            }
        }
        if near {
            format!("Irori cannot do this over Bluetooth: {CLOUD}")
        } else {
            format!(
                "The device is out of range of this machine's Bluetooth. Move it closer, or {CLOUD}"
            )
        }
    }
}

/// Whether Irori knows any command of these devices over Bluetooth.
fn over_bluetooth(family: Family) -> bool {
    matches!(family, Family::Lock { .. } | Family::Bot | Family::Curtain)
}

impl Direct {
    /// Carries the command out. `cloud` is whether the cloud can be tried after it.
    pub async fn carry_out(self, timing: Timing, cloud: bool) -> Outcome {
        let send_by = Instant::now()
            + if cloud {
                timing.connect
            } else {
                timing.connect_only
            };
        let turn = match self.turns.take(send_by).await {
            Ok(turn) => turn,
            Err(error) => return Outcome::Failed(error),
        };
        let limits = Limits {
            send_by,
            answer: timing.answer,
        };
        let target = match &self.order {
            Order::Lock { action, .. } if *action == LockAction::Lock => Bolt::Locked,
            _ => Bolt::Unlocked,
        };
        match control::carry_out(self.connector.as_ref(), &self.mac, self.order, limits).await {
            Ok(session) => Outcome::Done(Follow {
                session,
                target,
                turns: self.turns,
                _turn: turn,
            }),
            Err(Fault::NotDone(why)) => Outcome::TryCloud(why, turn),
            Err(Fault::Unknown) => Outcome::Failed(ServiceError::failed(
                "The device did not confirm the command. Check its state before you try again.",
            )),
        }
    }
}

/// After a command was accepted: a lock's connection, kept open to see its bolt arrive.
pub struct Follow {
    session: Option<Session>,
    target: Bolt,
    turns: Arc<Turns>,
    _turn: OwnedMutexGuard<()>,
}

impl Follow {
    /// Asks the lock where its bolt is until it's where it was sent, it jams, the time is up, or
    /// another command is waiting. Ends at once when the extension does (`done` is closed).
    pub(crate) async fn watch(
        mut self,
        id: &str,
        caused_by: &ContextId,
        done: &mpsc::Sender<Done>,
        timing: Timing,
    ) {
        let Some(session) = &mut self.session else {
            return;
        };
        let until = Instant::now() + FOLLOW_FOR;
        while Instant::now() < until {
            // Asked at once, then after each wait: a command that waits gets its turn in between.
            let read = tokio::select! {
                read = tokio::time::timeout(timing.answer, session.read()) => read,
                () = done.closed() => return,
            };
            let Ok(Ok(reading)) = read else {
                return;
            };
            let bolt = reading.bolt;
            let _ = done
                .send(Done::Followed {
                    id: id.to_owned(),
                    reading: Box::new(reading),
                    caused_by: caused_by.clone(),
                })
                .await;
            if bolt == Some(self.target) || bolt == Some(Bolt::Jammed) {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep(timing.follow) => {}
                () = done.closed() => return,
            }
            if self.turns.wanted() {
                return;
            }
        }
    }
}

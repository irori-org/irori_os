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
struct Turns {
    now: Arc<tokio::sync::Mutex<()>>,
    waiting: AtomicUsize,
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
        let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
        Some(Direct {
            connector,
            mac: device.id.clone(),
            order,
            turns: Arc::clone(turns.entry(device.id.clone()).or_default()),
        })
    }

    /// Why a device can't be commanded with no account, and what to do about it.
    pub fn why_not(&self, device: &Listed, family: Family, near: bool) -> String {
        const CLOUD: &str = "enter the SwitchBot token and secret key in the extension's settings";
        let direct = matches!(family, Family::Lock { .. } | Family::Bot | Family::Curtain);
        if !direct {
            return format!("Irori controls this device through SwitchBot's cloud: {CLOUD}");
        }
        if self.connector.is_none() {
            return format!("Turn on Bluetooth on this machine and in the settings, or {CLOUD}");
        }
        if matches!(family, Family::Lock { .. }) {
            match self.keys.get(&device.id) {
                None => {
                    return format!(
                        "Enter the lock's key ({}) in the extension's settings, or {CLOUD}",
                        device.id
                    );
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

impl Direct {
    /// Carries the command out. `cloud` is whether the cloud can be tried after it.
    pub async fn carry_out(self, timing: Timing, cloud: bool) -> Outcome {
        let send_by = Instant::now()
            + if cloud {
                timing.connect
            } else {
                timing.connect_only
            };
        self.turns.waiting.fetch_add(1, Ordering::SeqCst);
        let turn = tokio::time::timeout_at(send_by, Arc::clone(&self.turns.now).lock_owned()).await;
        self.turns.waiting.fetch_sub(1, Ordering::SeqCst);
        let Ok(turn) = turn else {
            return Outcome::Failed(ServiceError::unavailable(
                "The device is still carrying out an earlier command. Try again.",
            ));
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
    /// another command is waiting.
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
            let Ok(Ok(reading)) = tokio::time::timeout(timing.answer, session.read()).await else {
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
            tokio::time::sleep(timing.follow).await;
            if self.turns.waiting.load(Ordering::SeqCst) > 0 {
                return;
            }
        }
    }
}

//! One station: finding a way to it, logging in, reading it and changing its settings, for as
//! long as the extension runs.

use std::sync::Arc;

use irori_protocol::{Asker, IncomingCall, ServiceError};
use irori_types::ContextId;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::Timing;
use crate::key::KeyTable;
use crate::link::{Link, Route};
use crate::map::Change;
use crate::model::Readings;
use crate::session::{LoginError, Refusal, Session};
use crate::settings::{Serial, UserId};
use crate::wire::{APP, CLOCK, MAIN, Packet, RADIO, whole};

/// What every login needs.
#[derive(Debug)]
pub struct Login {
    pub table: KeyTable,
    pub user: UserId,
}

/// A way the station was heard.
#[derive(Debug, Clone)]
pub struct Heard {
    pub route: Route,
    pub rssi: Option<i32>,
    pub at: Instant,
}

/// A command for a station.
#[derive(Debug)]
pub struct Command {
    pub change: Change,
    pub call: IncomingCall,
    /// When it arrived. Its caller is told that it failed some seconds after that.
    pub at: Instant,
}

/// What a station's task says.
#[derive(Debug)]
pub enum Said {
    /// Logged in. `proxy` is the way it went.
    Connected { proxy: Option<String> },
    Readings {
        readings: Readings,
        caused_by: Option<ContextId>,
    },
    /// Not connected. It tries again on its own.
    Lost(String),
    /// Refused in a way that trying again won't change.
    Refused(Refusal),
}

/// What it runs with.
#[derive(Debug)]
pub struct Station {
    pub serial: Serial,
    pub login: Arc<Login>,
    pub asker: Asker,
    pub zone: TimeZone,
    pub timing: Timing,
    /// The ways to it, best first.
    pub routes: watch::Receiver<Vec<Heard>>,
    pub commands: mpsc::Receiver<Command>,
    pub out: mpsc::Sender<(Serial, Said)>,
}

/// A change sent and not yet seen in the readings.
#[derive(Debug)]
struct Pending {
    change: Change,
    context: ContextId,
    /// `None` once answered.
    call: Option<IncomingCall>,
    until: Instant,
}

/// Why a session ended.
enum Ended {
    Stopping,
    Lost(String),
}

const LOST: &str = "not connected to the power station";

impl Station {
    /// Runs until the station leaves the home or the extension stops, which is when `commands`
    /// closes.
    pub async fn run(mut self) {
        let mut wait = self.timing.retry;
        let mut tries = 0;
        loop {
            let Some(route) = self.way(tries).await else {
                return;
            };
            tries += 1;
            let (login, asker, serial) =
                (self.login.clone(), self.asker.clone(), self.serial.clone());
            let trying = route.clone();
            let opening = async move {
                let link = Link::open(&route, &asker).await.map_err(LoginError::Link)?;
                let session = Session::open(link, login.table, &login.user, &serial).await?;
                Ok((session, route))
            };
            let why = match self.refusing(opening).await {
                None => return trying.abandon(&self.asker).await,
                Some(Ok((mut session, route))) => {
                    let proxy = route.proxy().map(str::to_owned);
                    if !self.say(Said::Connected { proxy }).await {
                        session.close().await;
                        return;
                    }
                    let began = Instant::now();
                    let ended = self.serve(&mut session).await;
                    // Said before closing, which can take a while when the way is gone.
                    if let Ended::Lost(why) = &ended {
                        self.say(Said::Lost(why.clone())).await;
                    }
                    session.close().await;
                    if began.elapsed() >= self.timing.steady {
                        (wait, tries) = (self.timing.retry, 0);
                    }
                    match ended {
                        Ended::Stopping => return,
                        Ended::Lost(why) => why,
                    }
                }
                Some(Err(LoginError::Refused(refusal))) if refusal.lasts() => {
                    self.say(Said::Refused(refusal)).await;
                    // Signing in again starts it anew.
                    self.refusing(std::future::pending::<()>()).await;
                    return;
                }
                Some(Err(error)) => error.to_string(),
            };
            tracing::info!("power station …{}: {why}", self.serial.short());
            if !self.say(Said::Lost(why)).await {
                return;
            }
            if self.refusing(tokio::time::sleep(wait)).await.is_none() {
                return;
            }
            wait = (wait * 2).min(self.timing.longest_retry);
        }
    }

    async fn say(&self, said: Said) -> bool {
        self.out.send((self.serial.clone(), said)).await.is_ok()
    }

    /// Waits for a way to the station: the best heard lately, or after a failure the next one.
    /// `None` when stopping.
    async fn way(&mut self, tries: usize) -> Option<Route> {
        loop {
            let since = self.timing.heard;
            let chosen = {
                let routes = self.routes.borrow_and_update();
                let near: Vec<&Heard> = routes
                    .iter()
                    .filter(|heard| heard.at.elapsed() < since)
                    .collect();
                (!near.is_empty()).then(|| near[tries % near.len()].route.clone())
            };
            if chosen.is_some() {
                return chosen;
            }
            tokio::select! {
                changed = self.routes.changed() => changed.ok()?,
                command = self.commands.recv() => refuse(command?),
            }
        }
    }

    /// Runs `work`, refusing commands meanwhile. `None` when stopping.
    async fn refusing<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                done = &mut work => return Some(done),
                command = self.commands.recv() => refuse(command?),
            }
        }
    }

    async fn serve(&mut self, session: &mut Session) -> Ended {
        let mut readings = Readings::default();
        let mut pending: Vec<Pending> = Vec::new();
        let mut clock_told: Option<Instant> = None;
        let mut heard = Instant::now();
        let out = self.out.clone();
        // Nothing is read during a send, so what came meanwhile is read before anything is late.
        let mut caught_up = heard;
        let ended = loop {
            let due = pending
                .iter()
                .map(|waiting| waiting.until)
                .fold(heard + self.timing.silent, Instant::min)
                .max(caught_up);
            tokio::select! {
                biased;
                packet = session.receive() => {
                    let packet = match packet {
                        Ok(packet) => packet,
                        Err(why) => break Ended::Lost(why),
                    };
                    heard = Instant::now();
                    if packet.is(MAIN, 0xFE, 0x15) {
                        let changed = readings.update(&packet.payload);
                        let caused_by = settle(&mut pending, &readings);
                        if changed || caused_by.is_some() {
                            let said = Said::Readings { readings: readings.clone(), caused_by };
                            if !self.say(said).await {
                                break Ended::Stopping;
                            }
                        }
                    } else if packet.is(RADIO, 0x01, 0x52)
                        && packet.payload.is_empty()
                        && clock_told.is_none_or(|at| at.elapsed() >= self.timing.clock)
                    {
                        // Without the time, a station doesn't send its settings.
                        clock_told = Some(Instant::now());
                        let sent = async {
                            for packet in clock((self.timing.now)(), &self.zone) {
                                session.send(&packet).await?;
                            }
                            Ok(())
                        };
                        // Sending can take a while; stopping doesn't wait for it.
                        tokio::select! {
                            sent = sent => if let Err(why) = sent {
                                break Ended::Lost(why);
                            },
                            () = out.closed() => break Ended::Stopping,
                        }
                        caught_up = Instant::now() + self.timing.catch_up;
                    }
                }
                command = self.commands.recv() => {
                    let Some(Command { change, call, at }) = command else {
                        break Ended::Stopping;
                    };
                    // It waited for others to be sent. Its caller may be told by now that it
                    // failed, and must not see it happen after that.
                    if at.elapsed() >= self.timing.fresh {
                        call.reply(Err(ServiceError::unavailable(
                            "not sent: the power station was busy with earlier commands",
                        )));
                        continue;
                    }
                    if let Err(why) = change.check(&readings) {
                        call.reply(Err(ServiceError::failed(why)));
                        continue;
                    }
                    let packet = change.packet().protobuf();
                    let until = at + self.timing.confirm;
                    // A write that takes longer ends the connection, and the write with it: it
                    // must not arrive after its caller was told that it failed.
                    let sent = tokio::select! {
                        sent = tokio::time::timeout_at(until, session.send(&packet)) => sent
                            .unwrap_or_else(|_| {
                                Err("the power station did not respond in time".to_owned())
                            }),
                        () = out.closed() => {
                            call.reply(Err(ServiceError::unavailable("Irori is stopping")));
                            break Ended::Stopping;
                        }
                    };
                    if let Err(why) = sent {
                        call.reply(Err(ServiceError::failed(format!(
                            "the command may not have reached the power station: {why}"
                        ))));
                        break Ended::Lost(why);
                    }
                    caught_up = Instant::now() + self.timing.catch_up;
                    // A newer value of the same setting is what the station will report.
                    for older in pending.extract_if(.., |older| older.change.same_setting(change)) {
                        if let Some(call) = older.call {
                            call.reply(Err(ServiceError::failed("replaced by a newer command")));
                        }
                    }
                    if change.is_in(&readings) {
                        call.reply(Ok(()));
                        continue;
                    }
                    pending.push(Pending {
                        change,
                        context: call.call.context.id.clone(),
                        call: Some(call),
                        until,
                    });
                }
                () = tokio::time::sleep_until(due) => {
                    let now = Instant::now();
                    for late in pending.extract_if(.., |waiting| waiting.until <= now) {
                        if let Some(call) = late.call {
                            call.reply(Err(ServiceError::failed(
                                "the power station did not confirm the change",
                            )));
                        }
                    }
                    if heard.elapsed() >= self.timing.silent {
                        break Ended::Lost("the power station stopped sending".to_owned());
                    }
                }
            }
        };
        for waiting in pending {
            if let Some(call) = waiting.call {
                call.reply(Err(ServiceError::failed(
                    "the connection was lost before the power station confirmed the change",
                )));
            }
        }
        ended
    }
}

fn refuse(command: Command) {
    command.call.reply(Err(ServiceError::unavailable(LOST)));
}

/// Answers the calls whose change the station now reports, and returns whose doing it was.
fn settle(pending: &mut Vec<Pending>, readings: &Readings) -> Option<ContextId> {
    let mut caused_by = None;
    for done in pending.extract_if(.., |waiting| waiting.change.is_in(readings)) {
        if let Some(call) = done.call {
            call.reply(Ok(()));
        }
        caused_by = Some(done.context);
    }
    caused_by
}

/// The answers to a station that asks for the time: for its clock, and with the home's distance
/// from UTC, in hours and hundredths of an hour.
fn clock(now: Timestamp, zone: &TimeZone) -> [Vec<u8>; 3] {
    let seconds = u32::try_from(now.as_second()).unwrap_or(0);
    let offset = zone.to_offset(now).seconds();
    let mut local = seconds.to_le_bytes().to_vec();
    local.push((offset / 3600) as i8 as u8);
    local.push((offset % 3600 * 100 / 3600) as i8 as u8);
    [
        Packet::new(APP, CLOCK, 0x01, 0x55, whole(1, seconds)).protobuf(),
        Packet::new(APP, RADIO, 0x01, 0x52, local.clone()).plain(),
        Packet::new(APP, RADIO, 0x01, 0x53, local).plain(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_is_told_with_the_distance_from_utc() {
        let now = Timestamp::from_second(0x6000_0000).expect("a time");
        for (zone, says) in [
            ("Asia/Tokyo", [9, 0]),
            ("Asia/Kolkata", [5, 50]),
            ("America/St_Johns", [-3i8 as u8, -50i8 as u8]),
        ] {
            let zone = TimeZone::get(zone).expect("a zone");
            let [utc, local, check] = clock(now, &zone);
            let utc = Packet::decode(&utc).expect("reads");
            assert_eq!((utc.to, utc.payload[0]), (CLOCK, 0x08));
            let local = Packet::decode(&local).expect("reads");
            assert_eq!(local.payload[..4], [0, 0, 0, 0x60]);
            assert_eq!(local.payload[4..], says);
            assert_eq!(Packet::decode(&check).map(|p| p.id), Some(0x53));
        }
    }
}

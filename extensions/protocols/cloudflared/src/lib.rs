//! Opens Irori from the internet through a Cloudflare Tunnel.
//!
//! Cloudflare's own `cloudflared` does the work: it connects out to Cloudflare, which passes on
//! what visitors of the person's domain ask, so no port is opened on the router. This extension
//! gets it ([`install`]), runs it for as long as the extension runs ([`tunnel`]), and says whether
//! it's connected and which public address leads to Irori ([`route`]).
//!
//! That it never runs without an owner password is not decided here: the manifest says `expose`,
//! and the core starts such an extension only while an owner has one, and stops it when none does
//! (`docs/specs/extensions.md` §7).

mod install;
mod route;
pub mod settings;
mod tunnel;

#[cfg(all(test, unix))]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use irori_protocol::{Health, Incoming, Protocol, ProtocolContext, ProtocolError, ServiceError};
use irori_types::{
    BinarySensorCapabilities, BinarySensorClass, BinarySensorState, Capabilities,
    DeviceDescription, EntityDescription, Name, SensorCapabilities, SensorState, SensorValue,
    SensorValueType, State, StateReport, UniqueId,
};

use crate::settings::Settings;
use crate::tunnel::{Asker, Report};

/// The Cloudflare Tunnel protocol.
#[derive(Debug)]
pub struct CloudflareTunnel;

/// Where the core says Irori itself is, for an extension whose manifest says `expose`.
const IRORI_URL: &str = "IRORI_URL";

impl Protocol for CloudflareTunnel {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let token = settings.token().map_err(ProtocolError::new)?;
        let irori = std::env::var(IRORI_URL)
            .map_err(|_| ProtocolError::new("Irori did not say which address it listens on"))?;
        // The package's own directory, which the core starts every extension in.
        let dir = std::env::current_dir()?;
        describe(&ctx).await?;
        if !install::installed(&dir).await {
            ctx.set_health(Health::Degraded(
                "Downloading cloudflared from Cloudflare (about 40 MB, one time)".into(),
            ))
            .await;
            tokio::select! {
                () = ctx.stopped() => return Ok(()),
                installed = install::install(&dir) => installed.map_err(ProtocolError::new)?,
            }
        }
        let status = tunnel::free_address()?;
        let run = Run {
            program: install::program(&dir),
            dir,
            status,
            irori,
            ask_every: Duration::from_secs(5),
        };
        drive(run, &token, ctx).await
    }
}

/// What a run needs to know, apart from the token. Tests put a stand-in for `cloudflared` here.
#[derive(Debug, Clone)]
pub(crate) struct Run {
    pub program: PathBuf,
    pub dir: PathBuf,
    /// Where `cloudflared` is told to answer how it's doing.
    pub status: std::net::SocketAddr,
    /// Where Irori is, such as `http://127.0.0.1:8480`.
    pub irori: String,
    pub ask_every: Duration,
}

/// What a person is told: the two entities, and what is wrong.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Told {
    connected: bool,
    addresses: Option<String>,
    trouble: Option<String>,
}

fn tell(report: Report, irori: &str) -> Told {
    if !report.connected {
        return Told {
            trouble: Some(
                "Not connected to Cloudflare, so Irori cannot be opened from the internet now. \
                 The log of this extension says why"
                    .into(),
            ),
            ..Told::default()
        };
    }
    let (addresses, trouble) = match report.routes.map(|routes| route::public(&routes, irori)) {
        Some(Ok(addresses)) => (Some(addresses.join(", ")), None),
        Some(Err(why)) => (None, Some(why)),
        // Connected a moment ago; Cloudflare hasn't sent the tunnel's settings yet.
        None => (None, None),
    };
    Told {
        connected: true,
        addresses,
        trouble,
    }
}

pub(crate) async fn drive(
    run: Run,
    token: &irori_cloud::Secret,
    mut ctx: ProtocolContext,
) -> Result<(), ProtocolError> {
    let asker = Asker::new(run.status).map_err(ProtocolError::new)?;
    let mut running = tunnel::start(&run.program, Path::new(&run.dir), token, run.status)
        .map_err(ProtocolError::new)?;
    ctx.set_health(Health::Degraded("Connecting to Cloudflare".into()))
        .await;
    report(&ctx, &Told::default());
    let mut told: Option<Told> = None;
    let mut ever_connected = false;
    // Often at first, so a person who just saved the token sees it connect.
    let mut wait = run.ask_every.min(Duration::from_secs(1));
    let started = tokio::time::Instant::now();
    loop {
        tokio::select! {
            incoming = ctx.next() => match incoming {
                None => {
                    // The way in is closed here, not when the process gets round to it.
                    let _ = running.child.kill().await;
                    return Ok(());
                }
                Some(Incoming::Call(call)) => call.reply(Err(ServiceError::failed(
                    "the tunnel is turned on and off with its extension",
                ))),
                // It declares no actions, pictures or questions; what comes is dropped, which
                // answers it.
                Some(_) => {}
            },
            exit = running.child.wait() => {
                let exit = exit.map_or_else(|e| e.to_string(), |status| status.to_string());
                report(&ctx, &Told::default());
                let why = running.drain_logs().await;
                return Err(ProtocolError::new(match why {
                    Some(why) => format!("cloudflared stopped ({exit}): {why}"),
                    None => format!("cloudflared stopped ({exit})"),
                }));
            }
            now = async {
                tokio::time::sleep(wait).await;
                asker.ask().await
            } => {
                let now = tell(now, &run.irori);
                ever_connected |= now.connected;
                if ever_connected || started.elapsed() >= Duration::from_secs(30) {
                    wait = run.ask_every;
                } else if !now.connected {
                    // Still on its way up: "Connecting" stands.
                    continue;
                }
                if told.as_ref() == Some(&now) {
                    continue;
                }
                ctx.set_health(match &now.trouble {
                    Some(why) => Health::Degraded(why.clone()),
                    None => Health::Running,
                })
                .await;
                report(&ctx, &now);
                told = Some(now);
            }
        }
    }
}

const DEVICE: &str = "tunnel";
const CONNECTED: &str = "tunnel-connected";
const ADDRESS: &str = "tunnel-address";

fn id(text: &str) -> Result<UniqueId, ProtocolError> {
    Ok(UniqueId::try_from(text)?)
}

async fn describe(ctx: &ProtocolContext) -> Result<(), ProtocolError> {
    ctx.describe_device(DeviceDescription {
        unique_id: id(DEVICE)?,
        name: Name::try_from("Cloudflare Tunnel")?,
        manufacturer: Some("Cloudflare".into()),
        model: Some("cloudflared".into()),
        sw_version: Some(install::VERSION.into()),
        hw_version: None,
        serial_number: None,
        suggested_area: None,
        via_device_unique_id: None,
        connections: Vec::new(),
    })
    .await?;
    let connected = Capabilities::BinarySensor(BinarySensorCapabilities {
        device_class: Some(BinarySensorClass::Connectivity),
    });
    let address = Capabilities::Sensor(SensorCapabilities {
        value_type: SensorValueType::Text,
        device_class: None,
        unit: None,
        state_class: None,
        options: Vec::new(),
    });
    for (unique_id, name, capabilities) in [
        (CONNECTED, "Connected", connected),
        (ADDRESS, "Public address", address),
    ] {
        ctx.describe_entity(EntityDescription {
            unique_id: id(unique_id)?,
            name: Some(Name::try_from(name)?),
            device_unique_id: Some(id(DEVICE)?),
            suggested_object_id: None,
            capabilities,
            entity_category: None,
            description: None,
            table: None,
            room_of: None,
        })
        .await?;
    }
    Ok(())
}

fn report(ctx: &ProtocolContext, told: &Told) {
    let address = told.addresses.clone().map(|address| {
        State::Sensor(SensorState {
            value: SensorValue::Text(address),
        })
    });
    let connected = State::BinarySensor(BinarySensorState { on: told.connected });
    for (unique_id, state) in [(CONNECTED, Some(connected)), (ADDRESS, address)] {
        let Ok(unique_id) = UniqueId::try_from(unique_id) else {
            continue;
        };
        ctx.report_state(StateReport {
            unique_id,
            state,
            attributes: BTreeMap::new(),
            caused_by: None,
            replayed: false,
        });
    }
}

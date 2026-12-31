//! The smallest useful extension: one lamp, kept in memory.

use irori_protocol::types::{
    Capabilities, DeviceDescription, EntityDescription, IdError, LightCapabilities, LightState,
    Name, Service, State, StateReport, UniqueId,
};
use irori_protocol::{Protocol, ProtocolContext, ProtocolError, ServiceError};

/// Settings, read from the extension's config file.
#[derive(Debug, Clone, Default, serde::Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct Config {
    /// Whether the lamp starts switched on.
    starts_on: bool,
}

struct Lamp;

impl Protocol for Lamp {
    type Config = Config;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");

    async fn run(config: Config, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let lamp = id("lamp")?;
        let device = DeviceDescription::new(
            lamp.clone(),
            Name::try_from("Lamp".to_owned()).map_err(invalid)?,
        )
        .with_sw_version(Some(irori_types::VERSION.to_owned()));
        ctx.describe_device(device).await.map_err(refused)?;
        let light = EntityDescription::new(
            id("lamp-light")?,
            Capabilities::Light(LightCapabilities::default()),
        )
        .with_device_unique_id(Some(lamp));
        ctx.describe_entity(light).await.map_err(refused)?;
        ctx.report_state(report(config.starts_on)?);

        while let Some(incoming) = ctx.next_call().await {
            let on = match &incoming.call.service {
                Service::LightTurnOn(_) => true,
                Service::LightTurnOff => false,
                _ => {
                    incoming.reply(Err(ServiceError::failed("the lamp only turns on and off")));
                    continue;
                }
            };
            let caused_by = Some(incoming.call.context.id.clone());
            incoming.reply(Ok(()));
            ctx.report_state(report(on)?.with_caused_by(caused_by));
        }
        Ok(())
    }
}

fn report(on: bool) -> Result<StateReport, ProtocolError> {
    Ok(StateReport::new(
        id("lamp-light")?,
        Some(State::Light(LightState {
            on,
            brightness: None,
            color_mode: None,
            color_temp_kelvin: None,
            rgb: None,
        })),
    ))
}

fn id(text: &str) -> Result<UniqueId, ProtocolError> {
    UniqueId::try_from(text.to_owned()).map_err(invalid)
}

fn invalid(error: IdError) -> ProtocolError {
    ProtocolError::new(error.to_string())
}

fn refused(error: irori_protocol::Rejected) -> ProtocolError {
    ProtocolError::new(error.to_string())
}

#[tokio::main]
async fn main() {
    if let Err(error) = irori_protocol::serve::<Lamp>().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

//! For a forecast service: where the home is, asked of the core now and then, and one device
//! whose entities are told to the core only when they change.

use std::collections::BTreeMap;

use irori_protocol::{AvailabilityTarget, Health, ProtocolContext, Rejected};
use irori_types::{
    Availability, DeviceDescription, EntityDescription, State, StateReport, UniqueId,
};

use crate::Spot;

/// Where the home is, as last heard. Nothing says when it changes, so it's asked again.
#[derive(Debug)]
pub struct Whereabouts {
    spot: Result<Spot, String>,
    /// How many looks go by on one answer, once there is a location.
    every: u32,
    looks: u32,
}

impl Whereabouts {
    pub fn new(every: u32) -> Self {
        Self {
            spot: Err(String::new()),
            every,
            looks: 0,
        }
    }

    /// The home's place, or what the owner has to do for there to be one.
    pub async fn look(&mut self, ctx: &ProtocolContext) -> Result<Spot, String> {
        if self.spot.is_err() || self.looks >= self.every {
            self.looks = 0;
            match ctx.place().await {
                Ok(home) => self.spot = Spot::of(&home).map_err(str::to_owned),
                // The one it has still stands.
                Err(_) if self.spot.is_ok() => {}
                Err(why) => self.spot = Err(why.to_string()),
            }
        }
        self.looks += 1;
        self.spot.clone()
    }
}

/// One device and what the core has been told of it.
#[derive(Debug)]
pub struct Shown {
    device: DeviceDescription,
    entities: Vec<EntityDescription>,
    described: bool,
    available: Option<bool>,
    states: BTreeMap<UniqueId, Option<State>>,
    health: Option<Health>,
}

impl Shown {
    pub fn new(device: DeviceDescription, entities: Vec<EntityDescription>) -> Self {
        Self {
            device,
            entities,
            described: false,
            available: None,
            states: BTreeMap::new(),
            health: None,
        }
    }

    /// Describes the device the first time, and says what is new.
    pub async fn show(
        &mut self,
        ctx: &ProtocolContext,
        states: impl IntoIterator<Item = (UniqueId, Option<State>)>,
    ) -> Result<(), Rejected> {
        if !self.described {
            ctx.describe_device(self.device.clone()).await?;
            for entity in &self.entities {
                ctx.describe_entity(entity.clone()).await?;
            }
            self.described = true;
        }
        for (unique_id, state) in states {
            if self.states.get(&unique_id) == Some(&state) {
                continue;
            }
            ctx.report_state(StateReport {
                unique_id: unique_id.clone(),
                state: state.clone(),
                attributes: BTreeMap::new(),
                caused_by: None,
                replayed: false,
            });
            self.states.insert(unique_id, state);
        }
        self.available(ctx, true).await
    }

    /// What was shown no longer holds. A device never shown isn't made for this.
    pub async fn hide(&mut self, ctx: &ProtocolContext) -> Result<(), Rejected> {
        if self.described {
            self.available(ctx, false).await?;
        }
        Ok(())
    }

    async fn available(&mut self, ctx: &ProtocolContext, available: bool) -> Result<(), Rejected> {
        if self.available != Some(available) {
            ctx.set_availability(
                AvailabilityTarget::Device(self.device.unique_id.clone()),
                if available {
                    Availability::Available
                } else {
                    Availability::Unavailable
                },
            )
            .await?;
            self.available = Some(available);
        }
        Ok(())
    }

    pub async fn health(&mut self, ctx: &ProtocolContext, health: Health) {
        if self.health.as_ref() != Some(&health) {
            ctx.set_health(health.clone()).await;
            self.health = Some(health);
        }
    }
}

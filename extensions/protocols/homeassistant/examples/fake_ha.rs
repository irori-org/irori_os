//! A fake Home Assistant for the load gate (`dev/ha-load`): a home of `--devices` devices with
//! `--per-device` entities each, whose sensors change `--rate` times a second in all.
//!
//! ```text
//! cargo run -p irori-protocol-homeassistant --features fake --example fake_ha -- \
//!     --port 18123 --devices 200 --per-device 10 --rate 300 --token load-token
//! ```
//!
//! `--not-admin` makes the token a non-administrator's, to see what an Irori says about it.
//! `--automations` adds eight automations, seven on the first device, and three scripts. Four
//! automations can be brought over as flows: a plain one, one with a choice, a template condition
//! and a wait on a template, one that runs a script, and one that repeats steps and runs a script
//! with a value. One can't yet (a template trigger), one names a light Home Assistant has but
//! Irori doesn't, and one is written in YAML without an `id`. The eighth, in YAML too, turns off a
//! whole room's lights, for the warning about a flow and an automation on the same device (issue
//! #224). Two of the scripts can be brought over; the third acts on a whole area.
//!
//! Prints `listening <url>` once it serves, then once a second how many changes it has sent.
//!
//! `--twin` adds a Zigbee plug in the kitchen (IEEE address `0x00158d0001a2b3c4`), with a switch,
//! a power sensor and a signal sensor: the same plug Irori's own MQTT extension reaches through
//! Zigbee2MQTT, for trying a handover (`docs/specs/config.md` §3.11) by hand.
//!
//! `--alone` adds a calendar, a to-do list and a helper that are on no device.
//!
//! `--energy` adds an electricity meter that counts energy, and `--statistics-days <n>` says how
//! long ago Home Assistant began keeping statistics, for trying their import by hand.

use std::time::Duration;

use irori_protocol_homeassistant::fake::{FakeHa, World};
use serde_json::json;

fn arg(name: &str, default: u64) -> u64 {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn text_arg(name: &str, default: &str) -> String {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| default.to_owned())
}

/// What Home Assistant often has on no device.
fn alone(world: &mut World) {
    world
        .entity(
            "alone-calendar",
            "calendar.family",
            None,
            "off",
            json!({ "friendly_name": "Family calendar" }),
        )
        .named("Family calendar")
        .entity(
            "alone-list",
            "todo.shopping",
            None,
            "2",
            json!({ "friendly_name": "Shopping list", "supported_features": 15 }),
        )
        .named("Shopping list")
        .entity(
            "alone-helper",
            "input_boolean.guests",
            None,
            "off",
            json!({ "friendly_name": "Guests staying" }),
        )
        .named("Guests staying");
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let port = u16::try_from(arg("--port", 0)).unwrap_or(0);
    let devices = usize::try_from(arg("--devices", 200)).unwrap_or(200);
    let per_device = usize::try_from(arg("--per-device", 10)).unwrap_or(10);
    let rate = arg("--rate", 300);
    let token = text_arg("--token", "load-token");
    let mut world = World::home(&token, devices, per_device);
    // `--not-admin`: the token's user can sign in but not read the registries.
    world.admin = !std::env::args().any(|a| a == "--not-admin");
    if std::env::args().any(|a| a == "--automations") && devices > 0 {
        automations(&mut world);
    }
    if std::env::args().any(|a| a == "--alone") {
        alone(&mut world);
    }
    if std::env::args().any(|a| a == "--energy") {
        energy(&mut world);
    }
    let statistics_days = arg("--statistics-days", 0);
    if statistics_days > 0
        && let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
    {
        world.statistics_since = Some(now.as_secs_f64() - statistics_days as f64 * 86_400.0);
    }
    if std::env::args().any(|a| a == "--twin") {
        twin(&mut world);
    }
    let sensors: Vec<String> = world
        .states
        .keys()
        .filter(|id| id.starts_with("sensor."))
        .cloned()
        .collect();
    let fake = FakeHa::start_on(world, port).await?;
    println!("listening {}", fake.url);
    // Ten bursts a second, `rate / 10` sensors each, chosen by a fixed sequence.
    let per_tick = usize::try_from(rate / 10).unwrap_or(0);
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut sent: u64 = 0;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut ticks: u64 = 0;
    loop {
        tick.tick().await;
        ticks += 1;
        if !sensors.is_empty() {
            for _ in 0..per_tick {
                // Two draws: one number for both would tie each sensor to one value whenever
                // the count of sensors is a multiple of the values' range.
                let pick = usize::try_from(next(&mut seed) % sensors.len() as u64).unwrap_or(0);
                let value = format!("{:.1}", (next(&mut seed) % 400) as f64 / 10.0);
                fake.set_state(&sensors[pick], &value, json!({}));
                sent += 1;
            }
        }
        if ticks.is_multiple_of(10) {
            println!("sent {sent} connections {}", fake.connections());
        }
    }
}

/// An electricity meter: what came in from the grid and what went out, in kWh.
fn energy(world: &mut World) {
    world.device(json!({
        "id": "meter",
        "name": "Electricity meter",
        "manufacturer": "Fake",
        "model": "Meter",
        "area_id": "kitchen",
    }));
    for (id, name) in [("import", "Grid import"), ("export", "Grid export")] {
        world
            .entity(
                &format!("meter-{id}"),
                &format!("sensor.grid_{id}"),
                Some("meter"),
                "4821.3",
                json!({
                    "device_class": "energy",
                    "unit_of_measurement": "kWh",
                    "state_class": "total_increasing",
                }),
            )
            .named(name);
    }
}

/// A Zigbee plug in the kitchen, as Home Assistant's ZHA would have it.
fn twin(world: &mut World) {
    world.device(json!({
        "id": "kitchenplug",
        "name": "Kitchen plug",
        "manufacturer": "TuYa",
        "model": "TS011F",
        "area_id": "kitchen",
        "connections": [["zigbee", "00:15:8d:00:01:a2:b3:c4"]],
    }));
    world
        .entity(
            "twin1",
            "switch.kitchen_plug",
            Some("kitchenplug"),
            "on",
            json!({}),
        )
        .entity(
            "twin2",
            "sensor.kitchen_plug_power",
            Some("kitchenplug"),
            "12.5",
            json!({
                "device_class": "power",
                "unit_of_measurement": "W",
                "state_class": "measurement",
            }),
        )
        .named("Power")
        .entity(
            "twin3",
            "sensor.kitchen_plug_rssi",
            Some("kitchenplug"),
            "-61",
            json!({
                "device_class": "signal_strength",
                "unit_of_measurement": "dBm",
            }),
        )
        .named("Signal strength");
}

/// Seven automations and three scripts on the first device's light and motion sensor, and one
/// automation on a whole room.
fn automations(world: &mut World) {
    world
        .automation(
            "automation.hall_light_on_motion",
            "Hall light on motion",
            true,
            Some("1700000000001"),
            json!({
                "id": "1700000000001",
                "alias": "Hall light on motion",
                "mode": "restart",
                "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.d0_motion", "to": "on" }],
                "conditions": [{ "condition": "sun", "after": "sunset" }],
                "actions": [
                    { "action": "light.turn_on", "target": { "entity_id": "light.d0" } },
                    { "delay": { "minutes": 5 } },
                    { "action": "light.turn_off", "target": { "entity_id": "light.d0" } }
                ]
            }),
        )
        .automation(
            "automation.warm_evening",
            "Warm evening",
            true,
            Some("1700000000002"),
            json!({
                "id": "1700000000002",
                "alias": "Warm evening",
                "triggers": [{ "trigger": "template", "value_template": "{{ states('sensor.d0_temperature_2') | float > 25 }}" }],
                "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.d0" }, "data": { "brightness_pct": 40 } }]
            }),
        )
        .automation(
            "automation.evening_or_night",
            "Evening or night light",
            true,
            Some("1700000000003"),
            json!({
                "id": "1700000000003",
                "alias": "Evening or night light",
                "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.d0_motion", "to": "on" }],
                "conditions": "{{ states('sensor.d0_temperature_2') | float < 30 }}",
                "actions": [
                    { "choose": [
                        { "conditions": "{{ now().hour >= 22 }}",
                          "sequence": [{ "action": "light.turn_on", "target": { "entity_id": "light.d0" }, "data": { "brightness_pct": 10 } }] },
                    ],
                      "default": [{ "action": "light.turn_on", "target": { "entity_id": "light.d0" }, "data": { "brightness_pct": 80 } }] },
                    { "wait_template": "{{ is_state('binary_sensor.d0_motion', 'off') }}", "timeout": "00:15:00" },
                    { "action": "light.turn_off", "target": { "entity_id": "light.d0" } }
                ]
            }),
        )
        .automation(
            "automation.morning_announcement",
            "Morning announcement",
            true,
            Some("1700000000004"),
            json!({
                "id": "1700000000004",
                "alias": "Morning announcement",
                "triggers": [{ "trigger": "time", "at": "07:30:00" }],
                "actions": [{ "action": "script.turn_on", "target": { "entity_id": "script.announce" } }]
            }),
        )
        .automation(
            "automation.porch_light",
            "Porch light at sunset",
            true,
            Some("1700000000005"),
            json!({
                "id": "1700000000005",
                "alias": "Porch light at sunset",
                "triggers": [{ "trigger": "sun", "event": "sunset" }],
                "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.porch" } }]
            }),
        )
        .automation(
            "automation.motion_alert",
            "Motion alert",
            true,
            Some("1700000000006"),
            json!({
                "id": "1700000000006",
                "alias": "Motion alert",
                "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.d0_motion", "to": "on" }],
                "actions": [
                    { "action": "script.blink", "data": { "times": 2, "level": 60 } },
                    { "repeat": {
                        "until": "{{ is_state('binary_sensor.d0_motion', 'off') or repeat.index >= 5 }}",
                        "sequence": [
                            { "action": "light.toggle", "target": { "entity_id": "light.d0" } },
                            { "delay": 2 },
                        ],
                    } },
                ]
            }),
        )
        .script(
            "script.announce",
            "announce",
            "Announce",
            json!({
                "alias": "Announce",
                "sequence": [
                    { "action": "light.turn_on", "target": { "entity_id": "light.d0" } },
                    { "delay": 1 },
                    { "action": "light.turn_off", "target": { "entity_id": "light.d0" } },
                ]
            }),
        )
        .script(
            "script.blink",
            "blink",
            "Blink",
            json!({
                "alias": "Blink",
                "fields": {
                    "times": { "name": "Times", "selector": { "number": { "min": 1, "max": 10 } } },
                    "level": { "name": "Level", "selector": { "number": { "min": 1, "max": 100 } } },
                },
                "sequence": [
                    { "repeat": { "count": "{{ times | default(3) }}", "sequence": [
                        { "action": "light.turn_on", "target": { "entity_id": "light.d0" }, "data": { "brightness_pct": "{{ level }}" } },
                        { "delay": 1 },
                        { "action": "light.turn_off", "target": { "entity_id": "light.d0" } },
                        { "delay": 1 },
                    ] } },
                ]
            }),
        )
        .script(
            "script.all_off",
            "all_off",
            "Everything off",
            json!({
                "alias": "Everything off",
                "sequence": [{ "action": "light.turn_off", "target": { "area_id": "kitchen" } }]
            }),
        )
        .automation(
            "automation.from_yaml",
            "Written in YAML",
            false,
            None,
            json!({}),
        )
        .automation(
            "automation.everything_off",
            "Lights off at midnight",
            true,
            None,
            json!({
                "alias": "Lights off at midnight",
                "triggers": [{ "trigger": "time", "at": "00:00:00" }],
                "actions": [{ "action": "light.turn_off", "target": { "area_id": "kitchen" } }]
            }),
        );
}

/// The next number of a xorshift sequence.
fn next(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

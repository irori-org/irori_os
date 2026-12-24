//! What the solar forecast can be told, in `extensions/forecast_solar.toml`: the panels. Where
//! they are is the home's own location (`home.toml`).

use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, try_from = "Raw")]
#[schemars(with = "Raw")]
pub struct Settings {
    /// One or two, in the order they were written.
    pub arrays: Vec<Array>,
}

/// Panels that face one way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Array {
    /// Degrees from horizontal.
    pub tilt: u16,
    /// Where the panels face, degrees clockwise from north.
    pub direction: u16,
    /// kWp.
    pub peak_power: f64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "Settings")]
struct Raw {
    /// Angle between the panels and the ground in degrees: 0 is flat, 90 is vertical.
    #[schemars(title = "Tilt (°)", range(max = 90))]
    tilt: u16,
    /// Compass direction the panels face in degrees: 0 is north, 90 east, 180 south, 270 west.
    #[schemars(title = "Direction (°)", range(max = 360))]
    direction: u16,
    /// Total rated power of the panels in kWp.
    #[schemars(title = "Peak power (kWp)", range(min = 0.01, max = 1000.0))]
    peak_power: f64,
    /// Tilt of a second array that faces another direction. Set all three fields or none.
    #[serde(default)]
    #[schemars(
        title = "Tilt (°)",
        range(max = 90),
        extend("x-irori-group" = "Second array")
    )]
    second_tilt: Option<u16>,
    /// Compass direction the second array faces.
    #[serde(default)]
    #[schemars(
        title = "Direction (°)",
        range(max = 360),
        extend("x-irori-group" = "Second array")
    )]
    second_direction: Option<u16>,
    /// Total rated power of the second array in kWp.
    #[serde(default)]
    #[schemars(
        title = "Peak power (kWp)",
        range(min = 0.01, max = 1000.0),
        extend("x-irori-group" = "Second array")
    )]
    second_peak_power: Option<f64>,
}

impl TryFrom<Raw> for Settings {
    type Error = &'static str;

    fn try_from(raw: Raw) -> Result<Self, Self::Error> {
        let mut arrays = vec![Array::new(raw.tilt, raw.direction, raw.peak_power)?];
        match (raw.second_tilt, raw.second_direction, raw.second_peak_power) {
            (None, None, None) => {}
            (Some(tilt), Some(direction), Some(peak_power)) => {
                arrays.push(Array::new(tilt, direction, peak_power)?);
            }
            _ => return Err("the second array needs its tilt, direction and peak power"),
        }
        Ok(Self { arrays })
    }
}

impl Array {
    fn new(tilt: u16, direction: u16, peak_power: f64) -> Result<Self, &'static str> {
        if tilt > 90 {
            return Err("a tilt is between 0 and 90 degrees");
        }
        if direction > 360 {
            return Err("a direction is between 0 and 360 degrees");
        }
        if !(0.01..=1000.0).contains(&peak_power) {
            return Err("a peak power is between 0.01 and 1000 kWp");
        }
        Ok(Self {
            tilt,
            direction,
            peak_power,
        })
    }

    /// As Forecast.Solar counts it: 0 is south, -90 east, 90 west.
    pub fn azimuth(&self) -> i32 {
        let azimuth = i32::from(self.direction) - 180;
        if azimuth == 180 { -180 } else { azimuth }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(json: serde_json::Value) -> Result<Vec<Array>, String> {
        serde_json::from_value::<Settings>(json)
            .map(|settings| settings.arrays)
            .map_err(|error| error.to_string())
    }

    #[test]
    fn one_array_or_two_whole_ones() {
        let one = json!({ "tilt": 37, "direction": 180, "peak_power": 5.67 });
        assert_eq!(read(one).expect("fine").len(), 1);
        let two = json!({ "tilt": 10, "direction": 90, "peak_power": 2,
            "second_tilt": 10, "second_direction": 270, "second_peak_power": 2 });
        assert_eq!(read(two).expect("fine").len(), 2);
        let half = json!({ "tilt": 10, "direction": 90, "peak_power": 2, "second_tilt": 10 });
        assert!(
            read(half)
                .expect_err("half an array")
                .contains("second array")
        );
        for bad in [
            json!({ "tilt": 91, "direction": 90, "peak_power": 2 }),
            json!({ "tilt": 10, "direction": 361, "peak_power": 2 }),
            json!({ "tilt": 10, "direction": 90, "peak_power": 0 }),
            json!({ "direction": 90, "peak_power": 2 }),
        ] {
            assert!(read(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_compass_direction_is_turned_into_forecast_solars() {
        for (direction, azimuth) in [(0, -180), (90, -90), (180, 0), (270, 90), (360, -180)] {
            let array = Array::new(10, direction, 1.0).expect("fine");
            assert_eq!(array.azimuth(), azimuth, "{direction}");
        }
    }
}

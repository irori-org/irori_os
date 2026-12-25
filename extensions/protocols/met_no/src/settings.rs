//! What the weather extension can be told, in `extensions/met_no.toml`. The location is the
//! home's own (`home.toml`), so there is nothing to fill in.

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// Height of the home above sea level in metres, -500 to 9000. Makes temperatures more
    /// accurate in hilly terrain. If omitted, MET Norway estimates it from the location.
    #[serde(default, deserialize_with = "altitude")]
    #[schemars(title = "Altitude (m)", range(min = -500, max = 9000))]
    pub altitude: Option<i32>,
}

fn altitude<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i32>, D::Error> {
    match Option::<i32>::deserialize(deserializer)? {
        Some(metres) if !(-500..=9000).contains(&metres) => Err(serde::de::Error::custom(
            "altitude is between -500 and 9000 metres",
        )),
        altitude => Ok(altitude),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_altitude_is_optional_and_on_the_earth() {
        let read = |json| serde_json::from_value::<Settings>(json).map(|s| s.altitude);
        assert_eq!(read(serde_json::json!({})).expect("none"), None);
        assert_eq!(
            read(serde_json::json!({ "altitude": 90 })).expect("fine"),
            Some(90)
        );
        assert!(read(serde_json::json!({ "altitude": 90_000 })).is_err());
    }
}

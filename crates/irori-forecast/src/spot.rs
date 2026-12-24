//! Where a forecast is for, and when "today" is there. For services that answer for a place on
//! the map rather than for an account.

use irori_types::HomeSettings;
use jiff::{Timestamp, ToSpan, tz::TimeZone};

/// The home's place, as much of it as a forecast service is told: the coordinates rounded to two
/// decimals, about a kilometre. A forecast's own grid is coarser, and the exact location is
/// somebody's address. The coordinates never print.
#[derive(Clone, PartialEq)]
pub struct Spot {
    latitude: f64,
    longitude: f64,
    pub zone: TimeZone,
}

/// Seconds since 1970, from the first moment of a day up to (not including) that of the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Day {
    /// `2026-06-10`.
    pub date: jiff::civil::Date,
    pub start: i64,
    pub end: i64,
}

impl Spot {
    /// `Err` says what the owner has to set first.
    pub fn of(home: &HomeSettings) -> Result<Self, &'static str> {
        const UNSET: &str = "The location of the home is not set. Set it in Settings, under \
                             Location and time zone.";
        const NO_ZONE: &str = "The time zone of the home is not set or not known. Set it in \
                               Settings, under Location and time zone.";
        let location = home.location.as_ref().ok_or(UNSET)?;
        let zone = home
            .time_zone
            .as_ref()
            .and_then(|zone| TimeZone::get(zone.as_str()).ok())
            .ok_or(NO_ZONE)?;
        // Adding zero turns -0.0 into 0.0.
        let round = |degrees: f64| (degrees * 100.0).round() / 100.0 + 0.0;
        Ok(Self {
            latitude: round(location.latitude),
            longitude: round(location.longitude),
            zone,
        })
    }

    /// `60.10`, for a request.
    pub fn latitude(&self) -> String {
        format!("{:.2}", self.latitude)
    }

    /// `9.58`, for a request.
    pub fn longitude(&self) -> String {
        format!("{:.2}", self.longitude)
    }

    /// Today and tomorrow at the home. Not always 24 hours each: clocks change.
    pub fn days(&self, now: i64) -> Option<[Day; 2]> {
        let today = Timestamp::from_second(now)
            .ok()?
            .to_zoned(self.zone.clone())
            .date();
        let tomorrow = today.checked_add(1.day()).ok()?;
        let after = today.checked_add(2.days()).ok()?;
        let starts = |date: jiff::civil::Date| {
            Some(
                date.to_zoned(self.zone.clone())
                    .ok()?
                    .timestamp()
                    .as_second(),
            )
        };
        let (first, second, third) = (starts(today)?, starts(tomorrow)?, starts(after)?);
        Some([
            Day {
                date: today,
                start: first,
                end: second,
            },
            Day {
                date: tomorrow,
                start: second,
                end: third,
            },
        ])
    }
}

impl std::fmt::Debug for Spot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Spot(…)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use irori_types::Location;

    fn home(latitude: f64, longitude: f64, zone: &str) -> HomeSettings {
        HomeSettings {
            time_zone: Some(zone.try_into().expect("a zone")),
            location: Some(Location::new(latitude, longitude, None).expect("a location")),
        }
    }

    #[test]
    fn a_service_is_told_the_place_to_a_kilometre_and_it_never_prints() {
        let spot = Spot::of(&home(60.123_45, -0.001_2, "Europe/Oslo")).expect("a spot");
        assert_eq!(
            (spot.latitude().as_str(), spot.longitude().as_str()),
            ("60.12", "0.00")
        );
        assert!(!format!("{spot:?}").contains("60"));
    }

    #[test]
    fn it_says_what_is_missing() {
        assert!(
            Spot::of(&HomeSettings::default())
                .expect_err("nothing set")
                .contains("location of the home")
        );
        let mut home = home(60.1, 9.58, "Europe/Oslo");
        home.time_zone = None;
        assert!(Spot::of(&home).expect_err("no zone").contains("time zone"));
    }

    #[test]
    fn a_day_is_the_homes_own_even_when_the_clocks_change() {
        let spot = Spot::of(&home(60.1, 9.58, "Europe/Oslo")).expect("a spot");
        // 2026-03-28T23:30Z is already the 29th in Oslo, the day its clocks go forward.
        let now: Timestamp = "2026-03-28T23:30:00Z".parse().expect("a time");
        let [today, tomorrow] = spot.days(now.as_second()).expect("days");
        assert_eq!(today.date.to_string(), "2026-03-29");
        assert_eq!(today.end - today.start, 23 * 3600);
        assert_eq!(tomorrow.end - tomorrow.start, 24 * 3600);
        assert_eq!(today.end, tomorrow.start);
    }
}

//! MET Norway's Locationforecast answer, cut down to what Irori keeps of it, and what a day adds
//! up to.
//!
//! The answer is a list of moments: hourly for the first two or three days, then every six hours.
//! Each has the weather at that moment and, for the hours after it, the rain and a symbol. It
//! begins at the current hour, so the hours of today that have passed are kept from earlier
//! answers ([`merge`]); otherwise "rain today" would shrink towards nothing by the evening.

use irori_types::{WeatherCondition, WeatherState};
use serde::{Deserialize, Serialize};

use irori_forecast::Day;

const HOUR: i64 = 3600;

/// How far ahead is kept, in seconds: all of tomorrow, and a day more in case MET Norway can't be
/// reached for a while.
const KEPT_AHEAD: i64 = 72 * HOUR;

/// The most steps read of an answer, which has about 90.
const MOST_STEPS: usize = 500;

/// One moment of the forecast and the stretch after it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// Seconds since 1970.
    pub at: i64,
    /// How long the stretch is, in seconds, up to the next step. Zero for the last.
    pub lasts: i64,
    /// Rain in the stretch, and snow as the water it melts to, mm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rain: Option<f64>,
    /// The highest and lowest temperature in the stretch, for steps of six hours, °C.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub high: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<WeatherCondition>,
    /// The weather at the moment itself.
    pub now: Details,
}

/// The names MET Norway gives them. All optional: they vary by region and by how far ahead.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Details {
    #[serde(skip_serializing_if = "Option::is_none")]
    air_temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    apparent_air_temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dew_point_temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relative_humidity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    air_pressure_at_sea_level: Option<f64>,
    /// m/s.
    #[serde(skip_serializing_if = "Option::is_none")]
    wind_speed: Option<f64>,
    /// m/s.
    #[serde(skip_serializing_if = "Option::is_none")]
    wind_speed_of_gust: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wind_from_direction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cloud_area_fraction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ultraviolet_index_clear_sky: Option<f64>,
}

#[derive(Deserialize)]
struct Answer {
    properties: Properties,
}

#[derive(Deserialize)]
struct Properties {
    timeseries: Vec<Moment>,
}

#[derive(Deserialize)]
struct Moment {
    time: jiff::Timestamp,
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    instant: Instant,
    next_1_hours: Option<Stretch>,
    next_6_hours: Option<Stretch>,
}

#[derive(Deserialize)]
struct Instant {
    #[serde(default)]
    details: Details,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Stretch {
    summary: Summary,
    details: Totals,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Summary {
    symbol_code: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Totals {
    precipitation_amount: Option<f64>,
    air_temperature_max: Option<f64>,
    air_temperature_min: Option<f64>,
}

/// Reads an answer. `None` for one that isn't a forecast, or has nothing in it.
pub fn read(body: &[u8], now: i64) -> Option<Vec<Step>> {
    let answer: Answer = serde_json::from_slice(body).ok()?;
    let mut moments = answer.properties.timeseries;
    moments.truncate(MOST_STEPS);
    moments.sort_by_key(|moment| moment.time);
    let times: Vec<i64> = moments.iter().map(|m| m.time.as_second()).collect();
    let steps: Vec<Step> = moments
        .into_iter()
        .enumerate()
        .map(|(i, moment)| {
            let at = times[i];
            let gap = times.get(i + 1).map_or(0, |next| next - at);
            step(at, gap, moment.data)
        })
        .take_while(|step| step.at < now + KEPT_AHEAD)
        .collect();
    (!steps.is_empty()).then_some(steps)
}

/// The stretch after a moment is the shortest one MET Norway gives, cut off where the next step
/// begins: the six hours it gives beside an hour are the same rain again.
fn step(at: i64, gap: i64, data: Data) -> Step {
    let (whole, stretch) = match (data.next_1_hours, data.next_6_hours) {
        (Some(hour), _) if gap <= HOUR => (HOUR, hour),
        (_, Some(six)) => (6 * HOUR, six),
        (Some(hour), None) => (HOUR, hour),
        (None, None) => (gap, Stretch::default()),
    };
    let lasts = gap.min(whole);
    Step {
        at,
        lasts,
        rain: stretch
            .details
            .precipitation_amount
            .map(|rain| part(rain, lasts, whole)),
        high: stretch
            .details
            .air_temperature_max
            .filter(|_| lasts == whole),
        low: stretch
            .details
            .air_temperature_min
            .filter(|_| lasts == whole),
        condition: stretch.summary.symbol_code.as_deref().and_then(condition),
        now: data.instant.details,
    }
}

/// How much of an amount falls in `some` seconds of its `whole`, taken as even.
fn part(amount: f64, some: i64, whole: i64) -> f64 {
    if whole <= 0 {
        0.0
    } else {
        amount * some as f64 / whole as f64
    }
}

/// A new answer, with the part of today it no longer covers kept from the last one.
pub fn merge(old: Vec<Step>, new: Vec<Step>, today: i64) -> Vec<Step> {
    let Some(first) = new.first().map(|step| step.at) else {
        return old;
    };
    old.into_iter()
        .filter(|step| step.at < first && step.at + step.lasts.max(1) > today)
        .map(|mut step| {
            let lasts = step.lasts.min(first - step.at);
            step.rain = step.rain.map(|rain| part(rain, lasts, step.lasts));
            if lasts < step.lasts {
                step.high = None;
                step.low = None;
            }
            step.lasts = lasts;
            step
        })
        .chain(new)
        .collect()
}

/// What a day comes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Totals24 {
    pub high: f64,
    pub low: f64,
    pub rain: f64,
}

/// What `day` comes to, or `None` when the forecast doesn't reach from `now` (or the start of the
/// day) to its end. Hours of today before the first answer Irori had are left out: nobody has
/// told it what they were.
pub fn day(steps: &[Step], day: Day, now: i64) -> Option<Totals24> {
    let needed = day.start.max(now);
    let mut covered = 0;
    let mut rain = 0.0;
    let mut high = f64::NEG_INFINITY;
    let mut low = f64::INFINITY;
    for step in steps {
        let (from, to) = (step.at.max(day.start), (step.at + step.lasts).min(day.end));
        if let Some(amount) = step.rain
            && from < to
        {
            rain += part(amount, to - from, step.lasts);
            covered += (to - from.max(needed)).max(0);
        }
        if (day.start..day.end).contains(&step.at) {
            let within = step.at + step.lasts <= day.end;
            for value in [
                step.now.air_temperature,
                step.high.filter(|_| within),
                step.low.filter(|_| within),
            ]
            .into_iter()
            .flatten()
            {
                high = high.max(value);
                low = low.min(value);
            }
        }
    }
    (covered >= day.end - needed && high.is_finite() && low.is_finite()).then(|| Totals24 {
        high: tenth(high),
        low: tenth(low),
        rain: tenth(rain),
    })
}

/// The weather at `now`, as the forecast had it for this hour.
pub fn current(steps: &[Step], now: i64) -> Option<WeatherState> {
    let step = steps
        .iter()
        .rev()
        .find(|step| step.at <= now && now < step.at + step.lasts)?;
    let details = &step.now;
    let mut weather = WeatherState::of(step.condition?);
    let percent = |value: Option<f64>| value.map(|value| tenth(value.clamp(0.0, 100.0)));
    let km_h = |value: Option<f64>| value.map(|value| tenth(value.max(0.0) * 3.6));
    weather.temperature = details.air_temperature.map(tenth);
    weather.apparent_temperature = details.apparent_air_temperature.map(tenth);
    weather.dew_point = details.dew_point_temperature.map(tenth);
    weather.humidity = percent(details.relative_humidity);
    weather.pressure = details.air_pressure_at_sea_level.map(tenth);
    weather.wind_speed = km_h(details.wind_speed);
    weather.wind_gust_speed = km_h(details.wind_speed_of_gust);
    weather.wind_bearing = details
        .wind_from_direction
        .map(|degrees| tenth(degrees.clamp(0.0, 360.0)));
    weather.cloud_coverage = percent(details.cloud_area_fraction);
    weather.uv_index = details
        .ultraviolet_index_clear_sky
        .map(|index| tenth(index.max(0.0)));
    // A number out of this world would have the whole state refused: the condition still holds.
    if weather.validate().is_err() {
        return Some(WeatherState::of(weather.condition));
    }
    Some(weather)
}

fn tenth(value: f64) -> f64 {
    // Adding zero turns -0.0 into 0.0.
    (value * 10.0).round() / 10.0 + 0.0
}

/// MET Norway's symbol as a condition: `lightrainshowers_day` is `rainy`. `None` for a symbol it
/// didn't have when this was written.
fn condition(symbol: &str) -> Option<WeatherCondition> {
    let (sky, light) = symbol.split_once('_').unwrap_or((symbol, "day"));
    Some(match sky {
        "clearsky" | "fair" if light == "day" => WeatherCondition::Sunny,
        "clearsky" | "fair" => WeatherCondition::ClearNight,
        "partlycloudy" => WeatherCondition::PartlyCloudy,
        "cloudy" => WeatherCondition::Cloudy,
        "fog" => WeatherCondition::Fog,
        // Sleet and snow with thunder have no condition of their own: what falls says more.
        _ if sky.contains("sleet") => WeatherCondition::SnowyRainy,
        _ if sky.contains("snow") => WeatherCondition::Snowy,
        _ if sky.contains("rain") && sky.contains("thunder") => WeatherCondition::LightningRainy,
        _ if sky.contains("heavyrain") => WeatherCondition::Pouring,
        _ if sky.contains("rain") => WeatherCondition::Rainy,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// Midnight, 2026-06-10 UTC.
    const MIDNIGHT: i64 = 1_781_049_600;

    fn day_at(start: i64) -> Day {
        Day {
            date: jiff::civil::date(2026, 6, 10),
            start,
            end: start + 24 * HOUR,
        }
    }

    fn time(at: i64) -> String {
        jiff::Timestamp::from_second(at)
            .expect("a time")
            .to_string()
    }

    fn hourly(at: i64, temperature: f64, rain: f64) -> Value {
        json!({ "time": time(at), "data": {
            "instant": { "details": { "air_temperature": temperature } },
            "next_1_hours": { "summary": { "symbol_code": "lightrain" },
                "details": { "precipitation_amount": rain } },
            // The same rain again, and five hours more.
            "next_6_hours": { "summary": { "symbol_code": "rain" },
                "details": { "precipitation_amount": 6.0, "air_temperature_max": 40.0 } }
        }})
    }

    fn six(at: i64, temperature: f64, high: f64, low: f64, rain: f64) -> Value {
        json!({ "time": time(at), "data": {
            "instant": { "details": { "air_temperature": temperature } },
            "next_6_hours": { "summary": { "symbol_code": "rain" }, "details": {
                "precipitation_amount": rain,
                "air_temperature_max": high, "air_temperature_min": low } }
        }})
    }

    fn answer(steps: Vec<Value>, now: i64) -> Vec<Step> {
        let body = json!({ "type": "Feature", "properties": { "timeseries": steps } });
        read(body.to_string().as_bytes(), now).expect("a forecast")
    }

    #[test]
    fn an_hours_rain_is_not_counted_again_in_the_six_hours_beside_it() {
        let steps = answer(
            (0..=24)
                .map(|h| hourly(MIDNIGHT + h * HOUR, 10.0 + (h % 12) as f64, 0.1))
                .collect(),
            MIDNIGHT,
        );
        assert_eq!(
            day(&steps, day_at(MIDNIGHT), MIDNIGHT),
            Some(Totals24 {
                high: 21.0,
                low: 10.0,
                rain: 2.4
            })
        );
    }

    #[test]
    fn six_hour_steps_are_split_at_midnight() {
        // Steps at 21:00, 03:00, … : half of the first falls in the day before.
        let steps = answer(
            (0..=5)
                .map(|i| six(MIDNIGHT - 3 * HOUR + i * 6 * HOUR, 10.0, 15.0, 5.0, 6.0))
                .collect(),
            MIDNIGHT - 3 * HOUR,
        );
        let total = day(&steps, day_at(MIDNIGHT), MIDNIGHT).expect("covered");
        assert_eq!((total.rain, total.high, total.low), (24.0, 15.0, 5.0));
    }

    #[test]
    fn hours_that_have_passed_stay_in_todays_total() {
        let morning = answer(
            (0..=48)
                .map(|h| hourly(MIDNIGHT + h * HOUR, 20.0, 1.0))
                .collect(),
            MIDNIGHT,
        );
        // At noon the forecast is dry and cooler from now on.
        let noon = MIDNIGHT + 12 * HOUR;
        let update = answer(
            (0..=48)
                .map(|h| hourly(noon + h * HOUR, 12.0, 0.0))
                .collect(),
            noon,
        );
        let steps = merge(morning, update.clone(), MIDNIGHT);
        let total = day(&steps, day_at(MIDNIGHT), noon + 60).expect("covered");
        assert_eq!((total.rain, total.high, total.low), (12.0, 20.0, 12.0));

        // Irori started at noon: the morning isn't known, and isn't made up.
        let total = day(&update, day_at(MIDNIGHT), noon + 60).expect("covered from now");
        assert_eq!((total.rain, total.high), (0.0, 12.0));

        // Yesterday is dropped once it's over.
        let tomorrow = MIDNIGHT + 24 * HOUR;
        let next = answer(vec![hourly(tomorrow, 1.0, 0.0)], tomorrow);
        let steps = merge(steps, next, tomorrow);
        assert_eq!(steps.first().map(|step| step.at), Some(tomorrow));
    }

    #[test]
    fn a_day_the_forecast_does_not_reach_the_end_of_is_not_known() {
        let steps = answer(
            (0..=30)
                .map(|h| hourly(MIDNIGHT + h * HOUR, 20.0, 0.0))
                .collect(),
            MIDNIGHT,
        );
        assert!(day(&steps, day_at(MIDNIGHT), MIDNIGHT).is_some());
        assert_eq!(day(&steps, day_at(MIDNIGHT + 24 * HOUR), MIDNIGHT), None);
        assert_eq!(current(&steps, MIDNIGHT + 31 * HOUR), None);
    }

    #[test]
    fn the_weather_now_is_in_iroris_units() {
        let body = json!({ "properties": { "timeseries": [
            { "time": time(MIDNIGHT), "data": {
                "instant": { "details": {
                    "air_temperature": 20.72, "relative_humidity": 100.4, "wind_speed": 2.5,
                    "wind_speed_of_gust": 6.6, "wind_from_direction": 151.8,
                    "air_pressure_at_sea_level": 1020.5, "cloud_area_fraction": 58.0,
                    "dew_point_temperature": 9.5, "ultraviolet_index_clear_sky": 4.7,
                    "apparent_air_temperature": 19.0, "something_new": 1 } },
                "next_1_hours": { "summary": { "symbol_code": "partlycloudy_day" },
                    "details": { "precipitation_amount": 0.0 } } } },
            hourly(MIDNIGHT + HOUR, 1.0, 0.0),
        ]}});
        let steps = read(body.to_string().as_bytes(), MIDNIGHT).expect("a forecast");
        let now = current(&steps, MIDNIGHT + 1800).expect("known");
        assert_eq!(now.condition, WeatherCondition::PartlyCloudy);
        assert_eq!(now.temperature, Some(20.7));
        assert_eq!(now.wind_speed, Some(9.0));
        assert_eq!(now.wind_gust_speed, Some(23.8));
        assert_eq!(now.humidity, Some(100.0));
        assert_eq!(now.pressure, Some(1020.5));
        assert_eq!(now.uv_index, Some(4.7));
    }

    #[test]
    fn a_strange_symbol_loses_the_condition_and_not_the_forecast() {
        let mut odd = hourly(MIDNIGHT, 20.0, 1.0);
        odd["data"]["next_1_hours"]["summary"]["symbol_code"] = json!("raining_frogs");
        // It has "rain" in it, so it's rain; this one has nothing Irori knows.
        assert_eq!(condition("raining_frogs"), Some(WeatherCondition::Rainy));
        odd["data"]["next_1_hours"]["summary"]["symbol_code"] = json!("aurora_night");
        let steps = answer(vec![odd, hourly(MIDNIGHT + HOUR, 20.0, 0.0)], MIDNIGHT);
        assert_eq!(current(&steps, MIDNIGHT), None);
        assert_eq!(steps[0].rain, Some(1.0));
    }

    #[test]
    fn symbols_are_read_as_conditions() {
        use WeatherCondition as C;
        for (symbol, expected) in [
            ("clearsky_day", C::Sunny),
            ("fair_night", C::ClearNight),
            ("clearsky_polartwilight", C::ClearNight),
            ("cloudy", C::Cloudy),
            ("lightrainshowers_day", C::Rainy),
            ("heavyrainshowers_night", C::Pouring),
            ("rainandthunder", C::LightningRainy),
            ("heavyrainshowersandthunder_day", C::LightningRainy),
            ("lightssleetshowersandthunder_day", C::SnowyRainy),
            ("heavysnow", C::Snowy),
            ("snowshowersandthunder_night", C::Snowy),
            ("fog", C::Fog),
        ] {
            assert_eq!(condition(symbol), Some(expected), "{symbol}");
        }
    }

    #[test]
    fn what_is_not_a_forecast_is_refused() {
        for body in ["", "[]", "{}", r#"{"properties":{"timeseries":[]}}"#] {
            assert_eq!(read(body.as_bytes(), MIDNIGHT), None, "{body}");
        }
    }
}

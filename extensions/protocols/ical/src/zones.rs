//! The time zones a calendar names. Most name them as the world does (`Europe/Oslo`); Outlook
//! and Exchange use Windows' own names, and some programs put a path in front.

use std::sync::LazyLock;

use jiff::tz::{TimeZone, TimeZoneDatabase};

use crate::feed::Line;

/// The zones this program carries.
static CARRIED: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);

/// The zone with exactly this name: the machine's, which is kept up to date, or the one carried
/// here. A machine can have a list and still lack some: Debian and Ubuntu leave out older names
/// such as `Europe/Kiev`, and `jiff` alone looks at the carried ones only where there is no list.
pub fn known(name: &str) -> Option<TimeZone> {
    known_to(jiff::tz::db(), name)
}

fn known_to(machine: &TimeZoneDatabase, name: &str) -> Option<TimeZone> {
    machine.get(name).or_else(|_| CARRIED.get(name)).ok()
}

/// The zone called `name`, if it's one there is.
pub fn named(name: &str) -> Option<TimeZone> {
    let name = name.trim().trim_matches('"');
    if let Some(zone) = known(name) {
        return Some(zone);
    }
    if let Some((_, iana)) = WINDOWS
        .iter()
        .find(|(windows, _)| windows.eq_ignore_ascii_case(name))
    {
        return known(iana);
    }
    // `/freeassociation.sourceforge.net/Europe/Oslo`, `/citadel.org/20210210_1/Asia/Tokyo`.
    let mut rest = name;
    while let Some((_, after)) = rest.split_once('/') {
        if let Some(zone) = known(after).filter(|_| after.contains('/')) {
            return Some(zone);
        }
        rest = after;
    }
    None
}

/// What a file's own `VTIMEZONE` says about a zone.
#[derive(Default)]
pub struct Definition {
    name: String,
    /// What it really is (`X-LIC-LOCATION`).
    located: Option<String>,
    parts: Vec<Part>,
}

/// One of its `STANDARD` and `DAYLIGHT` parts: an offset, and when the clocks change to it.
#[derive(Default)]
struct Part {
    daylight: bool,
    start: String,
    /// Seconds east of UTC.
    offset: Option<i32>,
    rule: Option<String>,
    /// It gives single dates beside its start.
    dates: bool,
}

impl Definition {
    /// Takes in one line, from inside the part called `inside`.
    pub fn take(&mut self, line: &Line<'_>, inside: &str) {
        let value = line.value.trim();
        match (inside, line.name.as_str()) {
            ("VTIMEZONE", "TZID") => value.trim_matches('"').clone_into(&mut self.name),
            ("VTIMEZONE", "X-LIC-LOCATION") => self.located = Some(value.to_owned()),
            ("VTIMEZONE", "BEGIN") => self.parts.push(Part {
                daylight: value.eq_ignore_ascii_case("DAYLIGHT"),
                ..Part::default()
            }),
            ("STANDARD" | "DAYLIGHT", name) => {
                let Some(part) = self.parts.last_mut() else {
                    return;
                };
                match name {
                    "DTSTART" => value.clone_into(&mut part.start),
                    "TZOFFSETTO" => part.offset = offset(value),
                    "RRULE" => part.rule = Some(value.to_ascii_uppercase()),
                    "RDATE" => part.dates = true,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Its name, and the zone it is. `None` when that can't be told.
    pub fn finish(self) -> (String, Option<TimeZone>) {
        let zone = self
            .located
            .as_deref()
            .and_then(named)
            .or_else(|| self.by_offsets());
        (self.name, zone)
    }

    /// The zone its offsets make: one all year, or two that change on the same days each year.
    /// Changes that are listed year by year are not guessed from.
    fn by_offsets(&self) -> Option<TimeZone> {
        let first = self.parts.first()?.offset?;
        if self.parts.iter().all(|part| part.offset == Some(first)) {
            return TimeZone::posix(&format!("STD{}", posix_offset(first))).ok();
        }
        // Rules that ended are from years gone by.
        let still = |daylight: bool| {
            let mut parts = self.parts.iter().filter(|part| {
                part.daylight == daylight
                    && part
                        .rule
                        .as_ref()
                        .is_some_and(|rule| !rule.contains("UNTIL=") && !rule.contains("COUNT="))
            });
            parts.next().filter(|_| parts.next().is_none())
        };
        let (standard, daylight) = (still(false)?, still(true)?);
        TimeZone::posix(&format!(
            "STD{}DST{},{},{}",
            posix_offset(standard.offset?),
            posix_offset(daylight.offset?),
            daylight.change()?,
            standard.change()?,
        ))
        .ok()
    }
}

impl Part {
    /// When the clocks change to it each year, as POSIX writes it: `M10.5.0/03:00:00` for the
    /// last Sunday of October at three. Both count the time of day in the offset before.
    fn change(&self) -> Option<String> {
        let (mut month, mut day) = (None, None);
        for part in self
            .rule
            .as_ref()?
            .split(';')
            .filter(|part| !part.is_empty())
        {
            match part.split_once('=')? {
                ("FREQ", "YEARLY") | ("INTERVAL", "1") | ("WKST", _) => {}
                ("BYMONTH", value) => month = Some(value.parse::<u8>().ok()?),
                ("BYDAY", value) => day = Some(value),
                _ => return None,
            }
        }
        let (month, day) = (month?, day?);
        let (which, weekday) = day.split_at_checked(day.len().checked_sub(2)?)?;
        let week = match which.trim_start_matches('+') {
            "-1" => 5,
            which => which
                .parse::<u8>()
                .ok()
                .filter(|week| (1..=4).contains(week))?,
        };
        let weekday = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"]
            .iter()
            .position(|one| *one == weekday)?;
        let time = self.start.split_once(['T', 't'])?.1;
        let (hour, minute, second) = (time.get(..2)?, time.get(2..4)?, time.get(4..6)?);
        Some(format!(
            "M{month}.{week}.{weekday}/{hour}:{minute}:{second}"
        ))
    }
}

/// `+0900` or `-033000`, in seconds east of UTC.
fn offset(text: &str) -> Option<i32> {
    let (sign, digits) = match text.split_at_checked(1)? {
        ("-", digits) => (-1, digits),
        ("+", digits) => (1, digits),
        _ => (1, text),
    };
    if !matches!(digits.len(), 4 | 6) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number: i32 = format!("{digits:0<6}").parse().ok()?;
    let (hours, minutes, seconds) = (number / 10_000, number / 100 % 100, number % 100);
    Some(sign * (hours * 3600 + minutes * 60 + seconds))
}

/// Seconds east of UTC as POSIX writes them: counted to the west.
fn posix_offset(east: i32) -> String {
    let (sign, most) = (if east > 0 { '-' } else { '+' }, east.abs());
    format!(
        "{sign}{}:{:02}:{:02}",
        most / 3600,
        most / 60 % 60,
        most % 60
    )
}

/// Windows' names for the zones, each with its main city, from Unicode CLDR's `windowsZones`.
const WINDOWS: &[(&str, &str)] = &[
    ("Dateline Standard Time", "Etc/GMT+12"),
    ("UTC-11", "Etc/GMT+11"),
    ("Aleutian Standard Time", "America/Adak"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("Marquesas Standard Time", "Pacific/Marquesas"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("UTC-09", "Etc/GMT+9"),
    ("UTC-08", "Etc/GMT+8"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Pacific Standard Time (Mexico)", "America/Tijuana"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("Mountain Standard Time", "America/Denver"),
    ("Mountain Standard Time (Mexico)", "America/Mazatlan"),
    ("Yukon Standard Time", "America/Whitehorse"),
    ("Central Standard Time", "America/Chicago"),
    ("Central America Standard Time", "America/Guatemala"),
    ("Easter Island Standard Time", "Pacific/Easter"),
    ("Central Standard Time (Mexico)", "America/Mexico_City"),
    ("Canada Central Standard Time", "America/Regina"),
    ("SA Pacific Standard Time", "America/Bogota"),
    ("Eastern Standard Time", "America/New_York"),
    ("Eastern Standard Time (Mexico)", "America/Cancun"),
    ("Haiti Standard Time", "America/Port-au-Prince"),
    ("US Eastern Standard Time", "America/Indiana/Indianapolis"),
    ("Cuba Standard Time", "America/Havana"),
    ("Turks And Caicos Standard Time", "America/Grand_Turk"),
    ("Venezuela Standard Time", "America/Caracas"),
    ("Paraguay Standard Time", "America/Asuncion"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("SA Western Standard Time", "America/La_Paz"),
    ("Central Brazilian Standard Time", "America/Cuiaba"),
    ("Pacific SA Standard Time", "America/Santiago"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("Tocantins Standard Time", "America/Araguaina"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("Argentina Standard Time", "America/Argentina/Buenos_Aires"),
    ("SA Eastern Standard Time", "America/Cayenne"),
    ("Montevideo Standard Time", "America/Montevideo"),
    ("Magallanes Standard Time", "America/Punta_Arenas"),
    ("Saint Pierre Standard Time", "America/Miquelon"),
    ("Bahia Standard Time", "America/Bahia"),
    ("UTC-02", "Etc/GMT+2"),
    ("Mid-Atlantic Standard Time", "Etc/GMT+2"),
    ("Greenland Standard Time", "America/Nuuk"),
    ("Azores Standard Time", "Atlantic/Azores"),
    ("Cape Verde Standard Time", "Atlantic/Cape_Verde"),
    ("UTC", "Etc/UTC"),
    ("Coordinated Universal Time", "Etc/UTC"),
    ("tzone://Microsoft/Utc", "Etc/UTC"),
    ("GMT Standard Time", "Europe/London"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("Sao Tome Standard Time", "Africa/Sao_Tome"),
    ("Morocco Standard Time", "Africa/Casablanca"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("Romance Standard Time", "Europe/Paris"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("Namibia Standard Time", "Africa/Windhoek"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("FLE Standard Time", "Europe/Kiev"),
    ("Middle East Standard Time", "Asia/Beirut"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("Jordan Standard Time", "Asia/Amman"),
    ("Syria Standard Time", "Asia/Damascus"),
    ("West Bank Standard Time", "Asia/Hebron"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("South Sudan Standard Time", "Africa/Juba"),
    ("Sudan Standard Time", "Africa/Khartoum"),
    ("Libya Standard Time", "Africa/Tripoli"),
    ("Kaliningrad Standard Time", "Europe/Kaliningrad"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("Arabic Standard Time", "Asia/Baghdad"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("Belarus Standard Time", "Europe/Minsk"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("E. Africa Standard Time", "Africa/Nairobi"),
    ("Volgograd Standard Time", "Europe/Volgograd"),
    ("Iran Standard Time", "Asia/Tehran"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Astrakhan Standard Time", "Europe/Astrakhan"),
    ("Russia Time Zone 3", "Europe/Samara"),
    ("Saratov Standard Time", "Europe/Saratov"),
    ("Azerbaijan Standard Time", "Asia/Baku"),
    ("Georgian Standard Time", "Asia/Tbilisi"),
    ("Caucasus Standard Time", "Asia/Yerevan"),
    ("Mauritius Standard Time", "Indian/Mauritius"),
    ("Afghanistan Standard Time", "Asia/Kabul"),
    ("West Asia Standard Time", "Asia/Tashkent"),
    ("Ekaterinburg Standard Time", "Asia/Yekaterinburg"),
    ("Pakistan Standard Time", "Asia/Karachi"),
    ("Qyzylorda Standard Time", "Asia/Qyzylorda"),
    ("India Standard Time", "Asia/Kolkata"),
    ("Sri Lanka Standard Time", "Asia/Colombo"),
    ("Nepal Standard Time", "Asia/Kathmandu"),
    ("Central Asia Standard Time", "Asia/Bishkek"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("Omsk Standard Time", "Asia/Omsk"),
    ("Myanmar Standard Time", "Asia/Yangon"),
    ("SE Asia Standard Time", "Asia/Bangkok"),
    ("Altai Standard Time", "Asia/Barnaul"),
    ("W. Mongolia Standard Time", "Asia/Hovd"),
    ("Tomsk Standard Time", "Asia/Tomsk"),
    ("N. Central Asia Standard Time", "Asia/Novosibirsk"),
    ("North Asia Standard Time", "Asia/Krasnoyarsk"),
    ("China Standard Time", "Asia/Shanghai"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("W. Australia Standard Time", "Australia/Perth"),
    ("North Asia East Standard Time", "Asia/Irkutsk"),
    ("Ulaanbaatar Standard Time", "Asia/Ulaanbaatar"),
    ("Aus Central W. Standard Time", "Australia/Eucla"),
    ("Transbaikal Standard Time", "Asia/Chita"),
    ("North Korea Standard Time", "Asia/Pyongyang"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Yakutsk Standard Time", "Asia/Yakutsk"),
    ("Cen. Australia Standard Time", "Australia/Adelaide"),
    ("AUS Central Standard Time", "Australia/Darwin"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("Tasmania Standard Time", "Australia/Hobart"),
    ("West Pacific Standard Time", "Pacific/Port_Moresby"),
    ("Vladivostok Standard Time", "Asia/Vladivostok"),
    ("Lord Howe Standard Time", "Australia/Lord_Howe"),
    ("Bougainville Standard Time", "Pacific/Bougainville"),
    ("Russia Time Zone 10", "Asia/Srednekolymsk"),
    ("Magadan Standard Time", "Asia/Magadan"),
    ("Norfolk Standard Time", "Pacific/Norfolk"),
    ("Sakhalin Standard Time", "Asia/Sakhalin"),
    ("Central Pacific Standard Time", "Pacific/Guadalcanal"),
    ("Russia Time Zone 11", "Asia/Kamchatka"),
    ("Kamchatka Standard Time", "Asia/Kamchatka"),
    ("UTC+12", "Etc/GMT-12"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("Fiji Standard Time", "Pacific/Fiji"),
    ("Chatham Islands Standard Time", "Pacific/Chatham"),
    ("UTC+13", "Etc/GMT-13"),
    ("Tonga Standard Time", "Pacific/Tongatapu"),
    ("Samoa Standard Time", "Pacific/Apia"),
    ("Line Islands Standard Time", "Pacific/Kiritimati"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones_are_known_by_every_name_calendars_use() {
        for (name, is) in [
            ("Europe/Oslo", "Europe/Oslo"),
            ("\"Tokyo Standard Time\"", "Asia/Tokyo"),
            ("Omsk Standard Time", "Asia/Omsk"),
            (
                "/freeassociation.sourceforge.net/Europe/Oslo",
                "Europe/Oslo",
            ),
            (
                "/citadel.org/20210210_1/America/Argentina/Buenos_Aires",
                "America/Argentina/Buenos_Aires",
            ),
        ] {
            let zone = named(name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(zone.iana_name(), Some(is));
        }
        assert!(named("Customized Time Zone").is_none());
    }

    #[test]
    fn every_windows_name_leads_to_a_zone() {
        for (windows, iana) in WINDOWS {
            assert!(known(iana).is_some(), "{windows}: {iana}");
            // Also where the machine lacks the name.
            let without = known_to(&TimeZoneDatabase::none(), iana);
            assert!(without.is_some(), "{windows}: {iana} is not carried");
        }
    }
}

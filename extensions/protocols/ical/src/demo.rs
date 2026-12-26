//! The made-up calendars of the browser demo (`demo/README.md`).

use std::sync::Arc;
use std::time::Duration;

use irori_protocol::host;
use jiff::Timestamp;
use serde_json::json;

use crate::{Timing, tests};

#[path = "../../../../demo/capture.rs"]
mod capture;

/// 2026-11-20 08:00 in Brussels, a Friday.
const MORNING: i64 = 1_795_158_000;

/// Every event comes back each week, so there is always a next one. The demo works out which is
/// on for the visitor's own time, from the same list (`AGENDA` in `demo/history.js`).
const FAMILY: &str = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1\r\nSUMMARY:Film night\r\n\
    DTSTART;TZID=Europe/Brussels:20261120T200000\r\nDTEND;TZID=Europe/Brussels:20261120T220000\r\n\
    RRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
const WASTE: &str = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:2\r\nSUMMARY:General waste\r\n\
    DTSTART;VALUE=DATE:20261120\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\n\
    BEGIN:VEVENT\r\nUID:3\r\nSUMMARY:Recycling\r\n\
    DTSTART;VALUE=DATE:20261124\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let (base, server) = tests::stand_in().await;
    tests::page(&server, "/family.ics", 200, "", FAMILY);
    tests::page(&server, "/waste.ics", 200, "", WASTE);
    let settings = serde_json::from_value(json!({
        "calendars": ["Family", "Waste collection"],
        "links": {
            "Family": format!("{base}/family.ics"),
            "Waste collection": format!("{base}/waste.ics"),
        },
    }))
    .expect("settings");
    let timing = Timing {
        look: Duration::from_millis(50),
        zone_every: 300,
        work_most: Duration::from_secs(10),
        now: Arc::new(|| Timestamp::from_second(MORNING).expect("a moment")),
    };
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(settings, ctx, timing));
    capture::save("ical", host, &[]).await;
    running.abort();
}

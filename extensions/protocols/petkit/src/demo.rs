//! The pretend feeder and litter box of the browser demo (`demo/README.md`).

use std::time::Duration;

use irori_cloud::Secret;
use irori_protocol::host;
use serde_json::json;

use crate::Timing;
use crate::cloud::Cloud;
use crate::fake::{Answer, Fake};
use crate::settings::{Account, Settings};

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let cloud = Fake::start().await;
    cloud.with(|state| {
        state.groups = json!([{ "groupId": 1, "name": "Home", "deviceList": [
            { "deviceId": 10001, "deviceName": "Cat feeder", "deviceType": "FeederMini" },
            { "deviceId": 20001, "deviceName": "Litter box", "deviceType": "t4" }
        ]}]);
        let feeder = json!({
            "id": 10001, "name": "Cat feeder", "firmware": 1.406,
            "state": {
                "pim": 1, "food": 1, "desiccantLeftDays": 21, "errorCode": "",
                "wifi": { "rsq": -58 },
                "feedState": { "realAmountTotal": 20, "planAmountTotal": 40 }
            }
        });
        let litter = json!({
            "id": 20001, "name": "Litter box", "firmware": 1.652,
            "state": {
                "pim": 1, "sandPercent": 64, "sandWeight": 7300, "sandLack": false,
                "boxFull": false, "usedTimes": 4, "deodorantLeftDays": 30, "wifi": { "rsq": -53 }
            }
        });
        state.details.insert("10001".into(), Answer::Ok(feeder));
        state.details.insert("20001".into(), Answer::Ok(litter));
    });
    let account = || Account {
        email: "cat@example.com".into(),
        password: Secret::from("made up".to_owned()),
        region: "JP".into(),
        time_zone: jiff::tz::TimeZone::UTC,
        time_zone_name: "UTC".into(),
    };
    let settings = Settings {
        email: Some(account().email),
        password: Some(account().password),
        region: Some(account().region),
        time_zone: Some(account().time_zone_name),
        daily_calls: 3_000,
    };
    let client = crate::cloud::http_client("irori-petkit-demo").expect("a client");
    let account = Cloud::new(client, cloud.passport.clone(), account()).trusting("127.0.0.1");
    let timing = Timing {
        recheck: Duration::from_millis(50),
        relist: Duration::from_secs(3600),
        min_gap: Duration::from_millis(20),
        per_device: Duration::ZERO,
        sign_in_gap: Duration::ZERO,
        contested: Duration::from_secs(3600),
        now: || 1_792_843_200,
    };
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(settings, ctx, Some(account), timing));
    capture::save("petkit", host, &[]).await;
    running.abort();
}

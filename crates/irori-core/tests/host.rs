//! The extension host end to end: protocols started, fed into the core, called, supervised.
//! Time is paused, so waits of seconds or minutes run instantly.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use irori_core::{
    CallError, Command, Core, Event, ExtensionHost, ExtensionStatus, NotRemoved, SystemClock,
    Timing,
};
use irori_protocol::types::{
    Availability, Capabilities, Context, ContextId, DeviceDescription, EntityDescription, EntityId,
    ExtensionId, LightCapabilities, LightState, LightTurnOn, Name, Origin, Service, State,
    StateReport, UniqueId, UserId, Version,
};
use irori_protocol::{
    Filled, Health, NoSettings, Protocol, ProtocolContext, ProtocolError, builtin,
};

fn uid(s: &str) -> UniqueId {
    UniqueId::try_from(s).expect("valid")
}

/// The lamp's entity id under the extension that described it: ids are made from the device's
/// id, which is the protocol and its handle for the device (ROADMAP D36).
fn lamp_id(protocol: &str) -> EntityId {
    EntityId::try_from(format!("light.{protocol}_lamp")).expect("valid")
}

async fn describe_lamp(ctx: &ProtocolContext) -> Result<(), ProtocolError> {
    ctx.describe_device(DeviceDescription::new(uid("lamp"), Name::try_from("Lamp")?))
        .await?;
    ctx.describe_entity(
        EntityDescription::new(
            uid("lamp-light"),
            Capabilities::Light(LightCapabilities {
                brightness: true,
                color_temp_kelvin: None,
                rgb: false,
            }),
        )
        .with_device_unique_id(Some(uid("lamp"))),
    )
    .await?;
    Ok(())
}

fn light(on: bool, brightness: Option<u8>, caused_by: Option<ContextId>) -> StateReport {
    StateReport::new(
        uid("lamp-light"),
        Some(State::Light(LightState {
            on,
            brightness,
            color_mode: None,
            color_temp_kelvin: None,
            rgb: None,
        })),
    )
    .with_caused_by(caused_by)
}

/// Someone using the UI.
fn user_context() -> Context {
    Context {
        id: ContextId::try_from("01K5B2Q9A1B2C3D4E5F6G7H8J9").expect("valid"),
        parent_id: None,
        origin: Origin::User {
            user_id: UserId::try_from("nico").expect("valid"),
        },
    }
}

/// Polls until `check` passes, letting paused time advance.
async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn status(core: &Core, id: &str) -> Option<ExtensionStatus> {
    core.extensions()
        .get(&ExtensionId::try_from(id).expect("valid"))
        .map(|overview| overview.status.clone())
}

fn start(core: &Core, builtin: irori_protocol::Builtin) -> ExtensionHost {
    ExtensionHost::start(core, vec![builtin], Timing::default()).expect("unique ids")
}

// --- A well-behaved lamp ------------------------------------------------------------------

struct Lamp;
impl Protocol for Lamp {
    type Config = NoSettings;
    const MANIFEST: &'static str = LAMP_MANIFEST;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        describe_lamp(&ctx).await?;
        ctx.report_state(light(true, Some(100), None));
        while let Some(incoming) = ctx.next_call().await {
            let caused_by = Some(incoming.call.context.id.clone());
            let on = matches!(incoming.call.service, Service::LightTurnOn(_));
            incoming.reply(Ok(()));
            ctx.report_state(light(on, Some(100), caused_by));
        }
        // On the way out: the core must still take this in.
        ctx.report_state(light(false, Some(7), None));
        Ok(())
    }
}
const LAMP_MANIFEST: &str = r#"
    [extension]
    id = "lamp"
    name = "Lamp"
    version = "0.1.0"
    irori = ">=0.0.0"

    [[contributes.protocol]]
    iot_class = "local_push"
    entity_kinds = ["light"]
"#;

#[tokio::test(start_paused = true)]
async fn devices_appear_and_commands_round_trip_with_their_context() {
    let core = Core::new(Arc::new(SystemClock));
    let mut events = core.subscribe();
    let host = start(&core, builtin::<Lamp>().expect("valid"));

    eventually("the lamp reports it is on", || {
        core.state(&lamp_id("lamp"))
            .and_then(|s| s.state)
            .is_some_and(|s| matches!(s, State::Light(LightState { on: true, .. })))
    })
    .await;
    assert_eq!(status(&core, "lamp"), Some(ExtensionStatus::Running));
    assert_eq!(core.devices().len(), 1);

    let context = user_context();
    core.call_service(&lamp_id("lamp"), Command::toggle(), context.clone())
        .await
        .expect("toggle works");
    eventually("the lamp reports it is off", || {
        core.state(&lamp_id("lamp"))
            .and_then(|s| s.state)
            .is_some_and(|s| matches!(s, State::Light(LightState { on: false, .. })))
    })
    .await;
    // The change points back to the person who asked.
    let state = core.state(&lamp_id("lamp")).expect("state");
    assert_eq!(state.context.parent_id, Some(context.id));

    let mut saw_call = false;
    while let Ok(event) = events.try_recv() {
        saw_call |= matches!(event, Event::ServiceCalled { .. });
    }
    assert!(saw_call, "a ServiceCalled event was published");

    let err = core
        .call_service(
            &lamp_id("lamp"),
            Command::with(
                "turn_on",
                &LightTurnOn {
                    rgb: Some([1, 2, 3]),
                    ..LightTurnOn::default()
                },
            ),
            user_context(),
        )
        .await
        .expect_err("no rgb");
    assert!(matches!(err, CallError::NotSupported(_)), "{err}");

    host.shutdown().await;
    assert_eq!(status(&core, "lamp"), Some(ExtensionStatus::Disabled));
    let state = core.state(&lamp_id("lamp")).expect("kept");
    assert_eq!(state.availability, Availability::Unavailable);
    // What it reported while shutting down was applied, and survives going offline.
    assert_eq!(
        state.state,
        Some(State::Light(LightState {
            on: false,
            brightness: Some(7),
            color_mode: None,
            color_temp_kelvin: None,
            rgb: None,
        }))
    );
}

/// A lamp like a real one: it accepts the command at once, but its new value only arrives a
/// moment later.
struct SlowLamp;
impl Protocol for SlowLamp {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "slow_lamp"
        name = "Slow lamp"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        describe_lamp(&ctx).await?;
        ctx.report_state(light(true, None, None));
        while let Some(incoming) = ctx.next_call().await {
            let caused_by = Some(incoming.call.context.id.clone());
            let on = matches!(incoming.call.service, Service::LightTurnOn(_));
            incoming.reply(Ok(()));
            tokio::time::sleep(Duration::from_millis(200)).await;
            ctx.report_state(light(on, None, caused_by));
        }
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn two_toggles_at_once_cancel_each_other_out() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<SlowLamp>().expect("valid"));
    let on = || {
        core.state(&lamp_id("slow_lamp"))
            .and_then(|s| s.state)
            .is_some_and(|s| matches!(s, State::Light(LightState { on: true, .. })))
    };
    eventually("the lamp is on", on).await;

    // Two people press toggle at the same moment, before the lamp has confirmed the first:
    // off, then on again.
    let lamp = lamp_id("slow_lamp");
    let (first, second) = tokio::join!(
        core.call_service(&lamp, Command::toggle(), user_context()),
        core.call_service(&lamp, Command::toggle(), user_context()),
    );
    first.expect("first toggle");
    second.expect("second toggle");

    // Both confirmations land, and the lamp ends up as it started.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(on(), "two toggles should cancel out");
    host.shutdown().await;
}

/// A lamp whose commands always fail, counting what it was asked to do.
static TURN_OFFS: AtomicUsize = AtomicUsize::new(0);

struct BrokenLamp;
impl Protocol for BrokenLamp {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "broken_lamp"
        name = "Broken lamp"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        describe_lamp(&ctx).await?;
        ctx.report_state(light(true, None, None));
        while let Some(incoming) = ctx.next_call().await {
            if matches!(incoming.call.service, Service::LightTurnOff) {
                TURN_OFFS.fetch_add(1, Ordering::SeqCst);
            }
            incoming.reply(Err(irori_protocol::ServiceError::unavailable(
                "the lamp is unplugged",
            )));
        }
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_command_doesnt_change_what_the_core_thinks() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<BrokenLamp>().expect("valid"));
    eventually("the lamp is on", || {
        core.state(&lamp_id("broken_lamp"))
            .and_then(|s| s.state)
            .is_some_and(|s| matches!(s, State::Light(LightState { on: true, .. })))
    })
    .await;

    // Both toggles see a lamp that's still on, so both try to turn it off.
    for _ in 0..2 {
        let err = core
            .call_service(&lamp_id("broken_lamp"), Command::toggle(), user_context())
            .await
            .expect_err("the lamp is unplugged");
        assert!(matches!(err, CallError::Unavailable(_)), "{err}");
    }
    assert_eq!(TURN_OFFS.load(Ordering::SeqCst), 2);
    host.shutdown().await;
}

// --- Crashes and restarts -----------------------------------------------------------------

static CRASHY_RUNS: AtomicUsize = AtomicUsize::new(0);

struct Crashy;
impl Protocol for Crashy {
    type Config = NoSettings;
    const MANIFEST: &'static str = CRASHY_MANIFEST;
    async fn run(_: NoSettings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        describe_lamp(&ctx).await?;
        ctx.report_state(light(true, None, None));
        let run = CRASHY_RUNS.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        if run < 3 {
            panic!("boom {run}");
        }
        let mut ctx = ctx;
        ctx.stopped().await;
        Ok(())
    }
}
const CRASHY_MANIFEST: &str = r#"
    [extension]
    id = "crashy"
    name = "Crashy"
    version = "0.1.0"
    irori = ">=0.0.0"

    [[contributes.protocol]]
    iot_class = "local_push"
    entity_kinds = ["light"]
"#;

#[tokio::test(start_paused = true)]
async fn a_crashing_protocol_is_restarted_with_growing_delays() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Crashy>().expect("valid"));

    eventually("first crash", || {
        matches!(
            status(&core, "crashy"),
            Some(ExtensionStatus::Failed { .. })
        )
    })
    .await;
    match status(&core, "crashy") {
        Some(ExtensionStatus::Failed { reason, retry_at }) => {
            assert_eq!(reason, "crashed: boom 0");
            assert!(retry_at.is_some());
        }
        other => panic!("expected failed, got {other:?}"),
    }
    assert_eq!(
        core.state(&lamp_id("crashy")).expect("kept").availability,
        Availability::Unavailable
    );

    let started = tokio::time::Instant::now();
    eventually("it keeps running after three crashes", || {
        CRASHY_RUNS.load(Ordering::SeqCst) == 4
            && status(&core, "crashy") == Some(ExtensionStatus::Running)
    })
    .await;
    // Waits of 1 s, 2 s, and 4 s between the four runs (plus 0.1 s per run).
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_secs(6) && waited < Duration::from_secs(8),
        "{waited:?}"
    );
    eventually("available again", || {
        core.state(&lamp_id("crashy"))
            .is_some_and(|s| s.availability == Availability::Available)
    })
    .await;

    host.shutdown().await;
}

static EAGER_STARTS: AtomicUsize = AtomicUsize::new(0);

/// Panics before it even returns its future.
struct PanicsOnStart;
impl Protocol for PanicsOnStart {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "eager"
        name = "Eager"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
    "#;
    #[allow(clippy::manual_async_fn)]
    fn run(
        _: NoSettings,
        _: ProtocolContext,
    ) -> impl std::future::Future<Output = Result<(), ProtocolError>> + Send {
        EAGER_STARTS.fetch_add(1, Ordering::SeqCst);
        panic!("bad wiring");
        #[allow(unreachable_code)]
        async {
            Ok(())
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_panic_while_starting_is_a_crash_that_gets_retried() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<PanicsOnStart>().expect("valid"));
    eventually("failed with a retry", || {
        matches!(
            status(&core, "eager"),
            Some(ExtensionStatus::Failed { ref reason, retry_at: Some(_) })
                if reason == "crashed while starting: bad wiring"
        )
    })
    .await;
    eventually("tried again", || EAGER_STARTS.load(Ordering::SeqCst) >= 2).await;
    host.shutdown().await;
    assert_eq!(status(&core, "eager"), Some(ExtensionStatus::Disabled));
}

// --- Stopping -----------------------------------------------------------------------------

struct Stubborn;
impl Protocol for Stubborn {
    type Config = NoSettings;
    const MANIFEST: &'static str = STUBBORN_MANIFEST;
    async fn run(_: NoSettings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let _keep = ctx;
        // Ignores the request to stop.
        std::future::pending::<()>().await;
        Ok(())
    }
}
const STUBBORN_MANIFEST: &str = r#"
    [extension]
    id = "stubborn"
    name = "Stubborn"
    version = "0.1.0"
    irori = ">=0.0.0"

    [[contributes.protocol]]
    iot_class = "local_push"
    entity_kinds = ["light"]
"#;

#[tokio::test(start_paused = true)]
async fn a_protocol_that_ignores_stop_is_cancelled_after_the_grace_period() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Stubborn>().expect("valid"));
    eventually("running", || {
        status(&core, "stubborn") == Some(ExtensionStatus::Running)
    })
    .await;
    let started = tokio::time::Instant::now();
    host.shutdown().await;
    assert_eq!(started.elapsed(), Duration::from_secs(5));
    assert_eq!(status(&core, "stubborn"), Some(ExtensionStatus::Disabled));
}

// --- Calls that never come back, health, versions -----------------------------------------

struct Silent;
impl Protocol for Silent {
    type Config = NoSettings;
    const MANIFEST: &'static str = SILENT_MANIFEST;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        describe_lamp(&ctx).await?;
        ctx.set_health(Health::Degraded("1 of 1 lamps is sulking".into()))
            .await;
        let mut held = Vec::new();
        while let Some(incoming) = ctx.next_call().await {
            held.push(incoming); // never replies
        }
        Ok(())
    }
}
const SILENT_MANIFEST: &str = r#"
    [extension]
    id = "silent"
    name = "Silent"
    version = "0.1.0"
    irori = ">=0.0.0"

    [[contributes.protocol]]
    iot_class = "local_push"
    entity_kinds = ["light"]
"#;

#[tokio::test(start_paused = true)]
async fn calls_time_out_and_health_is_shown() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Silent>().expect("valid"));
    eventually("degraded", || {
        matches!(
            status(&core, "silent"),
            Some(ExtensionStatus::Degraded { .. })
        )
    })
    .await;

    let started = tokio::time::Instant::now();
    // Two calls on the same entity: the second queues behind the first, and the ten seconds
    // cover the wait as well, rather than ten seconds each.
    let lamp = lamp_id("silent");
    let (first, second) = tokio::join!(
        core.call_service(&lamp, Command::turn_off(), user_context()),
        core.call_service(&lamp, Command::turn_off(), user_context()),
    );
    assert_eq!(first.expect_err("no answer"), CallError::Timeout);
    assert_eq!(second.expect_err("no answer"), CallError::Timeout);
    assert_eq!(started.elapsed(), Duration::from_secs(10));
    host.shutdown().await;

    let err = core
        .call_service(&lamp_id("silent"), Command::turn_off(), user_context())
        .await
        .expect_err("stopped");
    assert!(matches!(err, CallError::NotRunning(_)), "{err}");
}

// --- Actions that take text and take their time ------------------------------------------

/// Holds a plain press forever; answers a pairing a while later, if the code is right.
struct Pairer;
impl Protocol for Pairer {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "pairer"
        name = "Pairer"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]

        [[contributes.protocol.actions]]
        id = "press"
        label = "Press"

        [[contributes.protocol.actions]]
        id = "pair"
        label = "Pair"
        answer_within_seconds = 60

        [[contributes.protocol.actions.ways]]
        id = "code"
        label = "With a code"
        fields = [{ id = "code", label = "Code" }]
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        ctx.set_available_actions(vec!["press".into(), "pair".into()])
            .await;
        let mut held = Vec::new();
        while let Some(incoming) = ctx.next_action().await {
            if incoming.action_id == "pair" {
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    let answer = match incoming.field("code") {
                        Some("1234") => Ok(()),
                        other => Err(format!("wrong code {other:?}")),
                    };
                    incoming.reply(answer);
                });
            } else {
                held.push(incoming); // never replies
            }
        }
        Ok(())
    }
}

fn code(code: &str) -> Filled {
    Filled {
        way: Some("code".into()),
        fields: [("code".to_owned(), code.to_owned())].into(),
    }
}

#[tokio::test(start_paused = true)]
async fn an_action_gets_its_text_and_as_long_as_it_says_it_takes() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Pairer>().expect("valid"));
    let pairer = ExtensionId::try_from("pairer").expect("valid");
    eventually("actions offered", || {
        core.extensions()
            .get(&pairer)
            .is_some_and(|overview| overview.available_actions.len() == 2)
    })
    .await;

    let started = tokio::time::Instant::now();
    let pressed = core.call_action(&pairer, "press", Filled::default()).await;
    assert_eq!(pressed, Err(irori_core::CallActionError::Timeout));
    assert_eq!(started.elapsed(), irori_core::SERVICE_CALL_TIMEOUT);

    // Thirty seconds is past the usual ten, and within the sixty this action asked for.
    let started = tokio::time::Instant::now();
    let paired = core.call_action(&pairer, "pair", code("1234")).await;
    assert_eq!(paired, Ok(irori_protocol::ActionAnswer::default()));
    assert_eq!(started.elapsed(), Duration::from_secs(30));

    let wrong = core.call_action(&pairer, "pair", code("9999")).await;
    assert_eq!(
        wrong,
        Err(irori_core::CallActionError::Failed(
            "wrong code Some(\"9999\")".into()
        ))
    );
    host.shutdown().await;
}

struct FromTheFuture;
impl Protocol for FromTheFuture {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "future"
        name = "Future"
        version = "0.1.0"
        irori = ">=9.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
    "#;
    async fn run(_: NoSettings, _: ProtocolContext) -> Result<(), ProtocolError> {
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn incompatible_extensions_fail_without_retrying() {
    let core = Core::with_version(
        Arc::new(SystemClock),
        Version::try_from("0.1.0").expect("valid"),
    );
    let host = start(&core, builtin::<FromTheFuture>().expect("valid"));
    eventually("failed", || status(&core, "future").is_some()).await;
    assert_eq!(
        status(&core, "future"),
        Some(ExtensionStatus::Failed {
            reason: "requires Irori >=9.0.0, this is 0.1.0".into(),
            retry_at: None,
        })
    );
    host.shutdown().await;
}

// --- Lost reports are counted ------------------------------------------------------------

struct Confused;
impl Protocol for Confused {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "confused"
        name = "Confused"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        // Reports for an entity it never described.
        ctx.report_state(light(true, None, None));
        ctx.stopped().await;
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn rejected_reports_are_counted_per_extension() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Confused>().expect("valid"));
    let id = ExtensionId::try_from("confused").expect("valid");
    eventually("the rejection is counted", || {
        core.extensions()
            .get(&id)
            .is_some_and(|overview| overview.rejected_reports == 1)
    })
    .await;
    let json = serde_json::to_value(&core.extensions()[&id]).expect("serializes");
    assert_eq!(json["state"], "running");
    assert_eq!(json["rejected_reports"], 1);
    assert_eq!(json["dropped_reports"], 0);
    host.shutdown().await;
}

#[tokio::test]
async fn unrepresentable_timings_are_refused() {
    let core = Core::new(Arc::new(SystemClock));
    let huge = Timing {
        max_retry: Duration::MAX,
        ..Timing::default()
    };
    let err = ExtensionHost::start(&core, vec![], huge).expect_err("too long");
    assert_eq!(err, "timing: max_retry must be at most 24 hours");
    let zero = Timing {
        first_retry: Duration::ZERO,
        ..Timing::default()
    };
    assert!(ExtensionHost::start(&core, vec![], zero).is_err());
}

/// A ping must go out more often than a process may stay quiet, or one that answers every ping
/// would still be taken for hung between two of them.
#[tokio::test]
async fn pings_must_come_more_often_than_the_quiet_allowed() {
    let core = Core::new(Arc::new(SystemClock));
    let refused = "timing: ping_every must be above zero and below quiet_for";
    let quiet_for = Timing::default().quiet_for;
    for ping_every in [
        Duration::ZERO,
        quiet_for,
        quiet_for + Duration::from_secs(1),
    ] {
        let timing = Timing {
            ping_every,
            ..Timing::default()
        };
        let err = ExtensionHost::start(&core, vec![], timing).expect_err("refused");
        assert_eq!(err, refused, "ping_every {ping_every:?}");
    }
    let just_below = Timing {
        ping_every: quiet_for - Duration::from_millis(1),
        ..Timing::default()
    };
    let host = ExtensionHost::start(&core, vec![], just_below).expect("allowed");
    host.shutdown().await;
}

/// A package left on disk from before an extension became a builtin (helpers, D45) must not
/// crash the next start: the id collision is between old state and new code, not a bug to
/// refuse to boot over.
#[tokio::test]
async fn a_stale_package_sharing_a_builtins_id_is_skipped_not_fatal() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let stale = packages_dir.path().join("lamp");
    std::fs::create_dir_all(&stale).expect("made the stale package dir");
    std::fs::write(stale.join("irori-extension.toml"), LAMP_MANIFEST).expect("wrote the manifest");

    let host = ExtensionHost::start_with_packages(
        &core,
        vec![builtin::<Lamp>().expect("valid")],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("a stale package on disk must not fail startup");

    eventually(
        "the builtin runs despite the stale package sharing its id",
        || status(&core, "lamp") == Some(ExtensionStatus::Running),
    )
    .await;

    host.shutdown().await;
}

/// A package whose own manifest is broken — not sharing anyone's id — still needs to say so on
/// the Extensions page, rather than looking like it was never installed at all.
#[tokio::test]
async fn a_broken_packages_own_manifest_reports_failed_not_missing() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let broken = packages_dir.path().join("broken");
    std::fs::create_dir_all(&broken).expect("made the package dir");
    std::fs::write(
        broken.join("irori-extension.toml"),
        "this is not valid toml{{{",
    )
    .expect("wrote a broken manifest");

    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("a broken package on disk must not fail startup");

    let id = ExtensionId::try_from("broken").expect("valid");
    eventually(
        "the broken package is reported failed, not silently absent",
        || {
            matches!(
                status(&core, "broken"),
                Some(ExtensionStatus::Failed { .. })
            )
        },
    )
    .await;
    let overview = core.extensions().get(&id).cloned().expect("present");
    assert!(
        matches!(&overview.status, ExtensionStatus::Failed { reason, .. } if !reason.is_empty()),
        "{overview:?}"
    );

    host.shutdown().await;
}

/// An extension that dies saying why must have that reason on its card, not `exited exit status:
/// 1` (ROADMAP D47). The extension's own last line is the only account of what went wrong, and
/// before its stderr was piped it went to Irori's output where nothing could show it.
#[tokio::test]
async fn a_failures_reason_is_what_the_extension_itself_said() {
    use std::os::unix::fs::PermissionsExt;

    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let package = packages_dir.path().join("loud");
    std::fs::create_dir_all(package.join("bin")).expect("made the package dir");
    std::fs::write(
        package.join("irori-extension.toml"),
        r#"
            [extension]
            id = "loud"
            name = "Loud"
            version = "0.1.0"
            irori = ">=0.0.0"

            [[contributes.protocol]]
            iot_class = "local_push"
            entity_kinds = ["light"]
            run = { command = "bin/prog" }
        "#,
    )
    .expect("wrote the manifest");
    let program = package.join("bin/prog");
    std::fs::write(
        &program,
        "#!/bin/sh\necho \"could not open /dev/ttyUSB0: No such file or directory\" >&2\nexit 1\n",
    )
    .expect("wrote the program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("made it executable");

    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");

    let id = ExtensionId::try_from("loud").expect("valid");
    eventually("the extension's own words reach its status", || {
        matches!(
            status(&core, "loud"),
            Some(ExtensionStatus::Failed { reason, .. })
                if reason.contains("No such file or directory")
        )
    })
    .await;
    // And the whole of what it said is readable, for when one line isn't enough.
    assert!(
        core.log(&id)
            .iter()
            .any(|line| line.contains("could not open /dev/ttyUSB0")),
        "{:?}",
        core.log(&id)
    );

    host.shutdown().await;
}

/// A dying process usually goes on logging routine things after the thing that actually went
/// wrong — and an extension logging in colour writes escape sequences the page would show as
/// text. Neither belongs in the one line a card has room for.
#[tokio::test]
async fn a_reason_skips_routine_chatter_and_carries_no_terminal_codes() {
    use std::os::unix::fs::PermissionsExt;

    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let package = packages_dir.path().join("chatty");
    std::fs::create_dir_all(package.join("bin")).expect("made the package dir");
    std::fs::write(
        package.join("irori-extension.toml"),
        r#"
            [extension]
            id = "chatty"
            name = "Chatty"
            version = "0.1.0"
            irori = ">=0.0.0"

            [[contributes.protocol]]
            iot_class = "local_push"
            entity_kinds = ["light"]
            run = { command = "bin/prog" }
        "#,
    )
    .expect("wrote the manifest");
    let program = package.join("bin/prog");
    // The real complaint, in colour, then two lines of unwinding noise after it.
    std::fs::write(
        &program,
        "#!/bin/sh
         printf '\\033[31mno dongle at /dev/ttyUSB0\\033[0m\\n' >&2
         echo 'INFO  disconnected: connection closed by peer' >&2
         echo 'INFO  shutting down' >&2
         exit 1
",
    )
    .expect("wrote the program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("made it executable");

    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");

    eventually(
        "the reason is the complaint, not the noise after it",
        || {
            matches!(
                status(&core, "chatty"),
                Some(ExtensionStatus::Failed { reason, .. }) if reason.contains("no dongle")
            )
        },
    )
    .await;
    let Some(ExtensionStatus::Failed { reason, .. }) = status(&core, "chatty") else {
        panic!("failed");
    };
    assert!(!reason.contains("disconnected"), "{reason}");
    assert!(
        !reason.contains('\u{1b}'),
        "terminal codes reached the page: {reason:?}"
    );

    host.shutdown().await;
}

/// A manifest that's fine on its own but names a `config_schema` that isn't there (or isn't
/// valid JSON) mustn't start with settings quietly unchecked and its form quietly hidden — it's
/// rejected the same way a manifest missing `run.command` already is. `run.command` here never
/// actually has to run: the schema is loaded, and this package rejected, before anything would
/// spawn it.
#[tokio::test]
async fn a_package_naming_a_missing_config_schema_reports_failed_naming_it() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let broken = packages_dir.path().join("brokenschema");
    std::fs::create_dir_all(&broken).expect("made the package dir");
    std::fs::write(
        broken.join("irori-extension.toml"),
        r#"
            [extension]
            id = "brokenschema"
            name = "Broken Schema"
            version = "0.1.0"
            irori = ">=0.0.0"
            config_schema = "config.schema.json"

            [[contributes.protocol]]
            iot_class = "local_push"
            entity_kinds = ["light"]
            run = { command = "bin/never-actually-run" }
        "#,
    )
    .expect("wrote the manifest");
    // Deliberately not written: `load_config_schema` should fail before `run.command` matters.

    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("a broken package on disk must not fail startup");

    eventually(
        "the missing schema is reported failed, naming the path",
        || {
            matches!(
                status(&core, "brokenschema"),
                Some(ExtensionStatus::Failed { reason, .. }) if reason.contains("config.schema.json")
            )
        },
    )
    .await;

    host.shutdown().await;
}

#[test]
fn duplicate_extension_ids_are_refused() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let core = Core::new(Arc::new(SystemClock));
        let err = ExtensionHost::start(
            &core,
            vec![
                builtin::<Lamp>().expect("valid"),
                builtin::<Lamp>().expect("valid"),
            ],
            Timing::default(),
        )
        .expect_err("same id twice");
        assert_eq!(err, "two extensions share the id `lamp`");
    });
}

// --- Settings, and what's waiting ----------------------------------------------------------

/// Records every set of settings it was started with, and says what it's waiting for.
struct Keyed;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeyedSettings {
    #[serde(default)]
    key: Option<String>,
}

static STARTED_WITH: std::sync::Mutex<Vec<Option<String>>> = std::sync::Mutex::new(Vec::new());

impl Protocol for Keyed {
    type Config = KeyedSettings;
    const MANIFEST: &'static str = KEYED_MANIFEST;
    async fn run(settings: KeyedSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        STARTED_WITH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(settings.key.clone());
        if settings.key.is_none() {
            ctx.set_waiting(vec![irori_protocol::types::Waiting {
                unique_id: uid("locked"),
                name: Name::try_from("Locked box")?,
                reason: "it wants a key".into(),
                secret: Some(irori_protocol::types::SecretRequest {
                    path: vec!["key".into()],
                    label: "Key".into(),
                    hint: None,
                    username: None,
                }),
                link: None,
                copy: None,
                step: None,
                action: None,
                later: None,
                alternative: false,
                unavailable: None,
            }])
            .await;
        }
        ctx.stopped().await;
        Ok(())
    }
}
const KEYED_MANIFEST: &str = r#"
    [extension]
    id = "keyed"
    name = "Keyed"
    version = "0.1.0"
    irori = ">=0.0.0"

    [[contributes.protocol]]
    iot_class = "local_push"
    entity_kinds = ["light"]
"#;

fn keyed_settings(
    extension: &str,
    table: serde_json::Value,
) -> irori_protocol::types::ExtensionSettings {
    let serde_json::Value::Object(table) = table else {
        panic!("a table");
    };
    irori_protocol::types::ExtensionSettings::new(
        [(ExtensionId::try_from(extension).expect("valid"), table)].into(),
    )
}

fn waiting(core: &Core) -> usize {
    core.extensions()
        .get(&ExtensionId::try_from("keyed").expect("valid"))
        .map_or(0, |overview| overview.waiting.len())
}

fn started_with() -> Vec<Option<String>> {
    STARTED_WITH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// The whole path a key takes: an extension says what it's waiting for, a key arrives in its
/// settings, and it's restarted with the key and stops waiting — without anyone restarting Irori.
/// A change to some other extension's settings doesn't disturb it.
///
/// One test rather than several because the recorder is shared, process-wide state.
#[tokio::test(start_paused = true)]
async fn new_settings_restart_only_their_own_extension_and_what_was_waiting_clears() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Keyed>().expect("valid"));

    eventually(
        "it starts with no key and says what it is waiting for",
        || started_with() == [None] && waiting(&core) == 1,
    )
    .await;

    // Another extension's settings: no reason to restart this one.
    core.apply_extension_settings(keyed_settings("demo", serde_json::json!({"x": "y"})));
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        started_with(),
        [None],
        "restarted over somebody else's settings"
    );

    core.apply_extension_settings(keyed_settings("keyed", serde_json::json!({"key": "k"})));
    eventually("it is restarted with the key and stops waiting", || {
        started_with() == [None, Some("k".into())]
            && waiting(&core) == 0
            && status(&core, "keyed") == Some(ExtensionStatus::Running)
    })
    .await;

    // Settings it can't accept: failed, not retried in a loop — and not given up on either.
    core.apply_extension_settings(keyed_settings("keyed", serde_json::json!({"nope": 1})));
    eventually("bad settings fail it", || {
        matches!(
            status(&core, "keyed"),
            Some(ExtensionStatus::Failed { retry_at: None, .. })
        )
    })
    .await;
    core.apply_extension_settings(keyed_settings("keyed", serde_json::json!({"key": "k2"})));
    eventually("fixing them starts it again", || {
        started_with().last() == Some(&Some("k2".into()))
            && status(&core, "keyed") == Some(ExtensionStatus::Running)
    })
    .await;

    host.shutdown().await;
    assert_eq!(waiting(&core), 0);
}

/// Has something Irori has no entity kind for, and says so.
struct Partial;

impl Protocol for Partial {
    type Config = NoSettings;
    const MANIFEST: &'static str = PARTIAL_MANIFEST;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        ctx.set_unmodeled(vec![irori_protocol::types::Unmodeled {
            device_unique_id: Some(uid("fan-box")),
            platform: "fan".parse()?,
            name: Some(Name::try_from("Ceiling fan")?),
            reason: None,
        }])
        .await;
        ctx.stopped().await;
        Ok(())
    }
}
const PARTIAL_MANIFEST: &str = r#"
    [extension]
    id = "partial"
    name = "Partial"
    version = "0.1.0"
    irori = ">=0.0.0"

    [[contributes.protocol]]
    iot_class = "local_push"
    entity_kinds = ["switch"]
"#;

/// What a protocol can't model is shown on it while it runs, and goes when it stops: a list from
/// a stopped protocol is out of date, like what it was waiting for.
#[tokio::test(start_paused = true)]
async fn what_a_protocol_cant_model_is_listed_while_it_runs() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Partial>().expect("valid"));
    let unmodeled = |core: &Core| {
        core.extensions()
            .get(&ExtensionId::try_from("partial").expect("valid"))
            .map(|overview| overview.unmodeled.clone())
            .unwrap_or_default()
    };
    eventually("the fan is listed", || {
        unmodeled(&core)
            .first()
            .is_some_and(|entry| entry.platform.as_str() == "fan")
    })
    .await;
    host.shutdown().await;
    assert!(unmodeled(&core).is_empty());
}

/// Needs a setting to exist at all: its `Config` has a field with no default, so its own
/// deserialization would fail if it were ever started without one.
struct Needy;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NeedySettings {
    #[allow(dead_code)]
    port: String,
}

static NEEDY_RUNS: AtomicUsize = AtomicUsize::new(0);

impl Protocol for Needy {
    type Config = NeedySettings;
    const MANIFEST: &'static str = NEEDY_MANIFEST;
    async fn run(_: NeedySettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        NEEDY_RUNS.fetch_add(1, Ordering::SeqCst);
        ctx.stopped().await;
        Ok(())
    }
}
const NEEDY_MANIFEST: &str = r#"
    [extension]
    id = "needy"
    name = "Needy"
    version = "0.1.0"
    irori = ">=0.0.0"

    [[contributes.protocol]]
    iot_class = "local_push"
    entity_kinds = ["light"]
"#;

/// A required setting that isn't set is a person's job, not a crash: the extension is never
/// started, so it never fails and never retries — it waits, saying which setting it wants, and
/// starts as soon as that arrives.
#[tokio::test(start_paused = true)]
async fn an_extension_missing_a_required_setting_waits_for_it_instead_of_crash_looping() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Needy>().expect("valid"));

    eventually("it says which setting it needs", || {
        status(&core, "needy")
            == Some(ExtensionStatus::NeedsSetup {
                missing: vec!["port".to_owned()],
            })
    })
    .await;
    // Long enough for several rounds of retry backoff, had it been retrying at all.
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(
        NEEDY_RUNS.load(Ordering::SeqCst),
        0,
        "started without the setting it cannot run without"
    );

    core.apply_extension_settings(keyed_settings(
        "needy",
        serde_json::json!({"port": "/dev/ttyUSB0"}),
    ));
    eventually("the setting arriving starts it", || {
        status(&core, "needy") == Some(ExtensionStatus::Running)
    })
    .await;
    assert_eq!(NEEDY_RUNS.load(Ordering::SeqCst), 1);

    host.shutdown().await;
}

static RETRY_RUNS: AtomicUsize = AtomicUsize::new(0);

/// Crashes until it has a token, so a settings change during the retry wait can be seen.
struct CrashUntilKeyed;
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CrashUntilKeyedSettings {
    #[serde(default)]
    key: Option<String>,
}
impl Protocol for CrashUntilKeyed {
    type Config = CrashUntilKeyedSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "crash_until_keyed"
        name = "Crash until keyed"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
    "#;
    async fn run(
        settings: CrashUntilKeyedSettings,
        mut ctx: ProtocolContext,
    ) -> Result<(), ProtocolError> {
        RETRY_RUNS.fetch_add(1, Ordering::SeqCst);
        if settings.key.is_none() {
            panic!("no key");
        }
        ctx.stopped().await;
        Ok(())
    }
}

/// Changing settings during the crash backoff must restart now, not after the current delay
/// (`docs/specs/protocols.md` §3 step 6).
#[tokio::test(start_paused = true)]
async fn a_settings_change_during_retry_restarts_without_waiting_out_the_delay() {
    let core = Core::new(Arc::new(SystemClock));
    let host = ExtensionHost::start(
        &core,
        vec![builtin::<CrashUntilKeyed>().expect("valid")],
        Timing {
            first_retry: Duration::from_secs(300),
            max_retry: Duration::from_secs(300),
            healthy_after: Duration::from_secs(600),
            stop_grace: Duration::from_secs(1),
            ..Timing::default()
        },
    )
    .expect("unique ids");

    eventually("crashed", || {
        RETRY_RUNS.load(Ordering::SeqCst) >= 1
            && matches!(
                status(&core, "crash_until_keyed"),
                Some(ExtensionStatus::Failed {
                    retry_at: Some(_),
                    ..
                })
            )
    })
    .await;
    let after_crash = RETRY_RUNS.load(Ordering::SeqCst);

    core.apply_extension_settings(keyed_settings(
        "crash_until_keyed",
        serde_json::json!({"key": "k"}),
    ));
    let started = tokio::time::Instant::now();
    eventually("restarted with the key", || {
        RETRY_RUNS.load(Ordering::SeqCst) > after_crash
            && status(&core, "crash_until_keyed") == Some(ExtensionStatus::Running)
    })
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "waited out the backoff: {:?}",
        started.elapsed()
    );

    host.shutdown().await;
}

/// Turning an extension off stops it and says so; turning it back on starts it again with its
/// devices. Neither counts as a failure, and turning off one leaves the others alone.
#[tokio::test(start_paused = true)]
async fn an_extension_can_be_turned_off_and_on_while_irori_runs() {
    let core = Core::new(Arc::new(SystemClock));
    let host = ExtensionHost::start(
        &core,
        vec![builtin::<Lamp>().expect("valid")],
        Timing::default(),
    )
    .expect("unique ids");
    eventually("the lamp is on", || core.state(&lamp_id("lamp")).is_some()).await;

    core.apply_disabled_extensions([ExtensionId::try_from("lamp").expect("valid")].into());
    eventually("turned off", || {
        status(&core, "lamp") == Some(ExtensionStatus::Disabled)
            && core
                .state(&lamp_id("lamp"))
                .is_some_and(|state| state.availability == Availability::Unavailable)
    })
    .await;

    core.apply_disabled_extensions(Default::default());
    eventually("turned back on, and its lamp with it", || {
        status(&core, "lamp") == Some(ExtensionStatus::Running)
            && core
                .state(&lamp_id("lamp"))
                .is_some_and(|state| state.availability == Availability::Available)
    })
    .await;
    host.shutdown().await;
}

/// An extension named in `irori.toml` never starts at all.
#[tokio::test(start_paused = true)]
async fn an_extension_turned_off_from_the_start_never_starts() {
    let core = Core::new(Arc::new(SystemClock));
    core.apply_disabled_extensions([ExtensionId::try_from("lamp").expect("valid")].into());
    let host = start(&core, builtin::<Lamp>().expect("valid"));
    eventually("disabled", || {
        status(&core, "lamp") == Some(ExtensionStatus::Disabled)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert!(core.devices().is_empty(), "it described devices anyway");
    host.shutdown().await;
}

// --- Stored values ----------------------------------------------------------------------------

/// Counts its own starts in storage, and tries a value that's too big.
struct Counter;

static COUNTED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
static TOO_BIG: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

impl Protocol for Counter {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "counter"
        name = "Counter"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["switch"]
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let starts = ctx
            .load("starts")
            .await?
            .and_then(|value| value.as_u64())
            .unwrap_or(0)
            + 1;
        ctx.store("starts", serde_json::json!(starts)).await?;
        COUNTED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(starts);
        let huge = serde_json::json!("x".repeat(irori_protocol::MAX_STORED_VALUE));
        let refused = ctx.store("huge", huge).await.err().map(|e| e.to_string());
        *TOO_BIG
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = refused;
        ctx.stopped().await;
        Ok(())
    }
}

/// A stored value is there when the protocol starts again; one over the limit is refused
/// with a reason rather than silently cut.
#[tokio::test(start_paused = true)]
async fn stored_values_outlast_a_restart_and_have_a_size_limit() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Counter>().expect("valid"));
    let counted = || {
        COUNTED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    };
    eventually("started once", || counted() == [1]).await;

    core.apply_disabled_extensions([ExtensionId::try_from("counter").expect("valid")].into());
    eventually("stopped", || {
        status(&core, "counter") == Some(ExtensionStatus::Disabled)
    })
    .await;
    core.apply_disabled_extensions(Default::default());
    eventually("started again, remembering", || counted() == [1, 2]).await;

    let refused = TOO_BIG
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .expect("the oversized value was refused");
    assert!(refused.contains("at most"), "{refused}");
    host.shutdown().await;
}

/// Updating swaps the package and starts the new one. What the old package had fetched for
/// itself (Zigbee's Node.js and Zigbee2MQTT sit in its package directory) comes along, and a
/// plain install of something that's already there is still refused.
#[cfg(unix)]
#[tokio::test]
async fn updating_replaces_the_package_and_keeps_what_it_fetched_for_itself() {
    use std::os::unix::fs::PermissionsExt;

    fn write_package(dir: &std::path::Path, version: &str, says: &str) {
        std::fs::create_dir_all(dir.join("bin")).expect("made the package dir");
        std::fs::write(
            dir.join("irori-extension.toml"),
            format!(
                r#"
                    [extension]
                    id = "loud"
                    name = "Loud"
                    version = "{version}"
                    irori = ">=0.0.0"

                    [[contributes.protocol]]
                    iot_class = "local_push"
                    entity_kinds = ["light"]
                    run = {{ command = "bin/prog" }}
                "#
            ),
        )
        .expect("wrote the manifest");
        let program = dir.join("bin/prog");
        std::fs::write(
            &program,
            format!("#!/bin/sh\necho \"{says}\" >&2\nexit 1\n"),
        )
        .expect("wrote the program");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("made it executable");
    }

    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let package = packages_dir.path().join("loud");
    write_package(&package, "0.1.0", "this is the old one");
    std::fs::create_dir_all(package.join("runtime")).expect("made its own folder");
    std::fs::write(package.join("runtime/node"), "fetched").expect("wrote what it fetched");

    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");
    eventually("the old one runs", || {
        matches!(
            status(&core, "loud"),
            Some(ExtensionStatus::Failed { reason, .. }) if reason.contains("the old one")
        )
    })
    .await;

    let stage = packages_dir.path().join("download-1");
    write_package(&stage, "0.2.0", "this is the new one");
    assert!(
        host.install_package(stage.clone())
            .is_err_and(|why| why.contains("already")),
        "a plain install does not replace what is there"
    );

    let id = host
        .update_package(stage.clone(), true)
        .await
        .expect("updates");
    assert_eq!(id.as_str(), "loud");
    eventually("the new one runs", || {
        matches!(
            status(&core, "loud"),
            Some(ExtensionStatus::Failed { reason, .. }) if reason.contains("the new one")
        )
    })
    .await;
    let manifest =
        std::fs::read_to_string(package.join("irori-extension.toml")).expect("has a manifest");
    assert!(manifest.contains("0.2.0"), "{manifest}");
    assert_eq!(
        std::fs::read_to_string(package.join("runtime/node")).expect("still there"),
        "fetched"
    );
    let left: Vec<_> = std::fs::read_dir(packages_dir.path())
        .expect("readable")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(left, vec![std::ffi::OsString::from("loud")], "{left:?}");

    // Told not to carry anything over, it leaves what somebody else's package fetched behind.
    let stage = packages_dir.path().join("download-2");
    write_package(&stage, "0.3.0", "this is the official one");
    host.update_package(stage, false).await.expect("updates");
    assert!(package.join("bin/prog").is_file());
    assert!(!package.join("runtime").exists());
    assert!(!package.join(".irori-not-carried").exists());
    assert_eq!(
        std::fs::read_dir(packages_dir.path())
            .expect("readable")
            .count(),
        1,
        "the replaced package is deleted"
    );

    host.shutdown().await;
}

const INBOUND_MANIFEST: &str = r#"
    [extension]
    id = "bridge"
    name = "Bridge"
    version = "0.1.0"
    irori = ">=0.0.0"
    inbound = true

    [[contributes.protocol]]
    iot_class = "local_push"
    entity_kinds = ["light"]
"#;

/// The two ends a program holds, and the link it hands to Irori.
fn inbound_link() -> (
    tokio::sync::mpsc::Sender<irori_protocol::FromExt>,
    tokio::sync::mpsc::Receiver<irori_protocol::ToExt>,
    irori_core::InboundLink,
) {
    let (to_host, incoming) = tokio::sync::mpsc::channel(64);
    let (outgoing, from_host) = tokio::sync::mpsc::channel(64);
    (
        to_host,
        from_host,
        irori_core::InboundLink { incoming, outgoing },
    )
}

fn write_manifest(dir: &std::path::Path, manifest: &str) {
    std::fs::create_dir_all(dir).expect("made the package dir");
    std::fs::write(dir.join("irori-extension.toml"), manifest).expect("wrote the manifest");
}

/// A program Irori does not start dials in, describes a device, and a second program is refused
/// while the first is still connected (`docs/specs/api.md` §6).
#[tokio::test]
async fn an_inbound_program_connects_and_describes_its_device() {
    use irori_protocol::{FromExt, ToExt};

    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    write_manifest(&packages_dir.path().join("bridge"), INBOUND_MANIFEST);
    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");
    let id = ExtensionId::try_from("bridge").expect("valid");
    eventually("the extension is waiting for its program", || {
        matches!(
            status(&core, "bridge"),
            Some(ExtensionStatus::Waiting { .. })
        )
    })
    .await;

    let (to_host, mut from_host, link) = inbound_link();
    host.offer_inbound(&id, link).expect("the door is open");
    let hello = from_host.recv().await.expect("hello");
    assert!(matches!(hello, ToExt::Hello { .. }), "{hello:?}");

    to_host
        .send(FromExt::DescribeDevice {
            id: 1,
            device: DeviceDescription::new(uid("lamp"), Name::try_from("Lamp").expect("valid")),
        })
        .await
        .expect("the host is listening");
    let reply = from_host.recv().await.expect("the describe was answered");
    match reply {
        ToExt::Reply { id, error } => {
            assert_eq!(id, 1);
            assert!(error.is_none(), "{error:?}");
        }
        other => panic!("expected a reply, got {other:?}"),
    }
    assert_eq!(status(&core, "bridge"), Some(ExtensionStatus::Running));
    assert!(
        core.devices()
            .iter()
            .any(|device| device.name.as_str() == "Lamp"),
        "the described lamp should be in the home: {:?}",
        core.devices()
    );

    let (_to_host, _from_host, again) = inbound_link();
    let busy = host
        .offer_inbound(&id, again)
        .expect_err("one program at a time");
    assert!(busy.contains("already connected"), "{busy}");

    host.shutdown().await;
}

/// Offering a connection is refused unless that extension is installed and waiting to connect.
#[tokio::test]
async fn an_offer_is_refused_unless_the_extension_is_waiting() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    // A package Irori starts itself. It has no `run`, so it never becomes a process; the
    // manifest is still what an offer is checked against.
    write_manifest(&packages_dir.path().join("lamp"), LAMP_MANIFEST);
    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");

    let lamp = ExtensionId::try_from("lamp").expect("valid");
    let (_to_host, _from_host, link) = inbound_link();
    let started = host.offer_inbound(&lamp, link).expect_err("not inbound");
    assert!(started.contains("started by Irori"), "{started}");

    let missing = ExtensionId::try_from("missing").expect("valid");
    let (_to_host, _from_host, link) = inbound_link();
    let absent = host
        .offer_inbound(&missing, link)
        .expect_err("not installed");
    assert!(
        absent.contains("there is no extension `missing` waiting to connect"),
        "{absent}"
    );

    host.shutdown().await;
}

/// One package is worked on by one thing at a time: a second Install, or an Uninstall while
/// it's being installed, is told what's underway. The claim ends when it's dropped.
#[tokio::test]
async fn a_package_being_installed_is_claimed_until_the_work_ends() {
    use irori_core::PackageWork;

    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");
    let lamp = ExtensionId::try_from("lamp").expect("valid");
    let other = ExtensionId::try_from("other").expect("valid");

    let claim = host
        .claim(&lamp, PackageWork::Installing)
        .expect("nothing else is underway");
    assert_eq!(
        host.work(),
        BTreeMap::from([(lamp.clone(), PackageWork::Installing)])
    );
    let again = host
        .claim(&lamp, PackageWork::Uninstalling)
        .expect_err("already installing");
    assert_eq!(again.work, PackageWork::Installing);
    assert!(
        again.to_string().contains("`lamp` is already installing"),
        "{again}"
    );
    // Another extension isn't held up by it.
    let other_claim = host
        .claim(&other, PackageWork::Updating)
        .expect("a different package");
    drop(other_claim);

    drop(claim);
    assert!(host.work().is_empty());
    let _claim = host
        .claim(&lamp, PackageWork::Uninstalling)
        .expect("free once the install is over");

    // Every stage is a new folder, made as it's handed out, so two at once never share one.
    let first = host.new_stage().expect("a stage");
    assert!(first.is_dir());
    let second = host.new_stage().expect("another");
    assert_ne!(second, first);
    assert!(second.is_dir());
    host.shutdown().await;
}

/// An extension is given the table of `secrets.toml` with its id, so one can't have an id whose
/// table is Irori's own: not when it's installed, and not when it's on disk already.
#[tokio::test]
async fn a_package_with_a_reserved_id_is_neither_installed_nor_started() {
    for reserved in ExtensionId::RESERVED {
        let core = Core::new(Arc::new(SystemClock));
        let packages_dir = tempfile::tempdir().expect("temp dir");
        let dir = packages_dir.path().to_path_buf();
        let manifest = LAMP_MANIFEST.replace("\"lamp\"", &format!("\"{reserved}\""));
        assert!(manifest.contains(&format!("\"{reserved}\"")));
        write_manifest(&dir.join(reserved), &manifest);
        let host =
            ExtensionHost::start_with_packages(&core, vec![], Timing::default(), dir.clone())
                .expect("starts");
        assert!(
            matches!(
                status(&core, reserved),
                Some(ExtensionStatus::Failed { reason, retry_at: None })
                    if reason.contains("reserved")
            ),
            "{reserved} is not started"
        );

        let id = ExtensionId::try_from(reserved).expect("valid");
        host.uninstall(&id, false, false)
            .await
            .expect("can be removed");
        let stage = host.new_stage().expect("a stage");
        write_manifest(&stage, &manifest);
        let refused = host.install_package(stage).expect_err("refused");
        assert!(refused.contains("reserved"), "{refused}");
        assert!(!dir.join(reserved).exists());
        host.shutdown().await;
    }
}

/// What the manifest `keeps` outlives an uninstall, and nothing else does; without `keep`, that
/// goes too.
#[tokio::test]
async fn uninstalling_keeps_only_what_the_manifest_says() {
    use irori_protocol::Storage as _;
    let core = Core::new(Arc::new(SystemClock));
    let storage = Arc::new(irori_protocol::MemoryStorage::default());
    core.use_storage(storage.clone());
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let dir = packages_dir.path().to_path_buf();
    let host = ExtensionHost::start_with_packages(&core, vec![], Timing::default(), dir.clone())
        .expect("starts");
    let car = ExtensionId::try_from("car").expect("valid");
    let other = ExtensionId::try_from("other").expect("valid");
    let value = serde_json::json!("x");
    let kept_of = |id: &ExtensionId| storage.keys(id, "").expect("listed");
    for (keep, left) in [(true, vec!["private_key".to_owned()]), (false, vec![])] {
        write_manifest(
            &dir.join("car"),
            r#"
            [extension]
            id = "car"
            name = "Car"
            version = "0.1.0"
            irori = ">=0.0.0"

            [[contributes.protocol]]
            iot_class = "cloud_polling"
            entity_kinds = ["switch"]
            run = { command = "bin/none" }
            keeps = [{ key = "private_key", label = "The private key" }]
            "#,
        );
        for key in ["private_key", "tokens"] {
            storage.store(&car, key, Some(&value)).expect("stored");
            storage.store(&other, key, Some(&value)).expect("stored");
        }
        host.uninstall(&car, false, keep)
            .await
            .expect("uninstalled");
        assert_eq!(kept_of(&car), left);
        assert_eq!(kept_of(&other).len(), 2, "another extension's stay");
    }
    host.shutdown().await;
}

/// An old version an update kept (it couldn't carry everything over) is that extension's too:
/// uninstalling deletes it, so the next start doesn't put back what was just uninstalled.
/// Another extension's old version, and one that can't be read, aren't touched.
#[tokio::test]
async fn uninstalling_deletes_the_old_versions_an_update_kept() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let dir = packages_dir.path().to_path_buf();
    let host = ExtensionHost::start_with_packages(&core, vec![], Timing::default(), dir.clone())
        .expect("starts");
    // As an update that couldn't move everything would leave it, after the start's cleanup.
    write_manifest(&dir.join("lamp"), LAMP_MANIFEST);
    write_manifest(&dir.join("download-1.old"), LAMP_MANIFEST);
    write_manifest(&dir.join("download-2.old"), INBOUND_MANIFEST);
    std::fs::create_dir_all(dir.join("download-3.old")).expect("made it");
    std::fs::write(
        dir.join("download-3.old/irori-extension.toml"),
        "not a manifest",
    )
    .expect("written");

    host.uninstall(&ExtensionId::try_from("lamp").expect("valid"), false, true)
        .await
        .expect("uninstalled");

    let mut left: Vec<String> = std::fs::read_dir(&dir)
        .expect("reads")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    left.sort();
    assert_eq!(left, ["download-2.old", "download-3.old"]);
    host.shutdown().await;

    // And the next start has no lamp to put back.
    let again = ExtensionHost::start_with_packages(&core, vec![], Timing::default(), dir.clone())
        .expect("starts again");
    assert!(!dir.join("lamp").exists());
    again.shutdown().await;
}

/// Irori stopping in the middle of an install leaves its download behind, and in the middle of
/// an update it can leave the old package moved aside with nothing in its place. The next start
/// deletes the one and puts the other back.
#[tokio::test]
async fn what_a_stopped_install_left_is_cleared_and_a_stopped_update_is_undone() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let dir = packages_dir.path();
    // A download that never got installed.
    write_manifest(&dir.join("download-1"), LAMP_MANIFEST);
    // An update that moved the old package aside and stopped before the new one took its place.
    write_manifest(&dir.join("download-2.old"), INBOUND_MANIFEST);
    // An update that finished, but stopped before deleting the old package.
    write_manifest(&dir.join("lamp"), LAMP_MANIFEST);
    write_manifest(&dir.join("download-3.old"), LAMP_MANIFEST);
    // An update that put the new package in place and stopped while carrying over what the old
    // one had fetched for itself: the rest is carried over, then the old one goes.
    let other = LAMP_MANIFEST
        .replace(r#"id = "lamp""#, r#"id = "other""#)
        .replace(r#"name = "Lamp""#, r#"name = "Other""#);
    write_manifest(&dir.join("other"), &other);
    write_manifest(&dir.join("download-4.old"), &other);
    std::fs::create_dir_all(dir.join("download-4.old/node/bin")).expect("made it");
    std::fs::write(dir.join("download-4.old/node/bin/node"), "#!").expect("written");
    // The same, for an update that was to carry nothing over: the old one goes, all of it.
    let fake = LAMP_MANIFEST
        .replace(r#"id = "lamp""#, r#"id = "fake""#)
        .replace(r#"name = "Lamp""#, r#"name = "Fake""#);
    write_manifest(&dir.join("fake"), &fake);
    write_manifest(&dir.join("download-6.old"), &fake);
    std::fs::write(dir.join("download-6.old/.irori-not-carried"), "").expect("written");
    std::fs::create_dir_all(dir.join("download-6.old/node")).expect("made it");
    // One whose deletion stopped halfway is only a stale download.
    write_manifest(&dir.join("download-7.gone"), &fake);
    // One that can't be read could be the only copy of a package: it stays.
    std::fs::create_dir_all(dir.join("download-5.old")).expect("made it");
    std::fs::write(
        dir.join("download-5.old/irori-extension.toml"),
        "not a manifest",
    )
    .expect("written");
    // Not Irori's to touch.
    std::fs::create_dir_all(dir.join("notes")).expect("made it");

    let host = ExtensionHost::start_with_packages(&core, vec![], Timing::default(), dir.into())
        .expect("starts");

    let mut left: Vec<String> = std::fs::read_dir(dir)
        .expect("reads")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    left.sort();
    assert_eq!(
        left,
        ["bridge", "download-5.old", "fake", "lamp", "notes", "other"]
    );
    assert!(
        !dir.join("fake/node").exists(),
        "nothing of a package that was not to be carried over"
    );
    assert!(
        dir.join("other/node/bin/node").is_file(),
        "what the old version had fetched is carried over"
    );
    assert!(
        dir.join("bridge/irori-extension.toml").is_file(),
        "the old package is back where it lives"
    );
    host.shutdown().await;
}

// --- History hears about a removal without the event bus ------------------------------------

/// Remembers which entities it was told to forget.
#[derive(Debug, Default)]
struct Forgets(std::sync::Mutex<Vec<EntityId>>);
impl irori_core::HistorySource for Forgets {
    fn changes(
        &self,
        _: &EntityId,
        _: irori_protocol::types::Timestamp,
    ) -> Vec<irori_protocol::types::EntityState> {
        Vec::new()
    }

    fn began(&self, _: &EntityId, _: bool) -> Option<irori_protocol::types::Timestamp> {
        None
    }

    fn forget(&self, entity_id: &EntityId) {
        self.0.lock().expect("not poisoned").push(entity_id.clone());
    }
}

#[tokio::test(start_paused = true)]
async fn removing_a_device_tells_history_directly() {
    let core = Core::new(Arc::new(SystemClock));
    let history = Arc::new(Forgets::default());
    core.use_history(history.clone());
    let _host = start(&core, builtin::<Lamp>().expect("valid"));
    eventually("the lamp is in the home", || {
        core.entity(&lamp_id("lamp")).is_some()
    })
    .await;
    // Nothing listens on the event bus: a history task that fell behind would miss the removal.
    let device = core.devices()[0].id.clone();
    core.forget_device(&device)
        .expect("the lamp can be removed");
    assert!(core.entity(&lamp_id("lamp")).is_none());
    assert_eq!(
        *history.0.lock().expect("not poisoned"),
        vec![lamp_id("lamp")],
        "history was told the lamp's entity left, without reading the bus"
    );
}

/// A message longer than one read — a camera's picture, a network map — must arrive whole even
/// when a call lands while it is half read (issue #91). Reading a line isn't safe to interrupt:
/// before each extension had a reader of its own, the call won the host's `select!`, the half
/// read so far was thrown away, the rest didn't parse, and the extension was restarted as if it
/// had failed.
#[tokio::test]
async fn a_long_message_interrupted_by_a_call_still_arrives_whole() {
    use irori_protocol::FromExt;
    use irori_protocol::types::AttributeKey;
    use std::os::unix::fs::PermissionsExt;

    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let package = packages_dir.path().join("lamp");
    std::fs::create_dir_all(package.join("bin")).expect("made the package dir");
    std::fs::write(
        package.join("irori-extension.toml"),
        r#"
            [extension]
            id = "lamp"
            name = "Lamp"
            version = "0.1.0"
            irori = ">=0.0.0"

            [[contributes.protocol]]
            iot_class = "local_push"
            entity_kinds = ["light"]
            run = { command = "bin/prog" }
        "#,
    )
    .expect("wrote the manifest");

    // What the extension says, written by the same types the host reads it with.
    let line = |message: &FromExt| serde_json::to_string(message).expect("serializes") + "\n";
    let head = line(&FromExt::DescribeDevice {
        id: 1,
        device: DeviceDescription::new(uid("lamp"), Name::try_from("Lamp").expect("valid")),
    }) + &line(&FromExt::DescribeEntity {
        id: 2,
        entity: EntityDescription::new(
            uid("lamp-light"),
            Capabilities::Light(LightCapabilities {
                brightness: true,
                color_temp_kelvin: None,
                rgb: false,
            }),
        )
        .with_device_unique_id(Some(uid("lamp"))),
    });
    const BLOB: usize = 1_000_000;
    let mut big = light(true, Some(100), None);
    big.attributes.insert(
        AttributeKey::try_from("blob").expect("valid"),
        serde_json::Value::String("x".repeat(BLOB)),
    );
    let big = line(&FromExt::StateReport { report: big });
    let (first_half, second_half) = big.split_at(big.len() / 2);
    let dir = packages_dir.path();
    std::fs::write(dir.join("head.jsonl"), head).expect("wrote");
    std::fs::write(dir.join("first.part"), first_half).expect("wrote");
    std::fs::write(dir.join("second.part"), second_half).expect("wrote");

    // Counts its starts, describes the lamp, and sends the first half of the big line. It says
    // so in a file, then holds the second half back until a call reaches it: the call always
    // lands while the line is half read. Then it stays up until it's told to stop.
    let program = package.join("bin/prog");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\n\
             echo started >> '{dir}/starts'\n\
             read hello\n\
             cat '{dir}/head.jsonl'\n\
             cat '{dir}/first.part'\n\
             touch '{dir}/half'\n\
             while read line; do case \"$line\" in *'\"service_call\"'*) break;; esac; done\n\
             cat '{dir}/second.part'\n\
             while read line; do case \"$line\" in *'\"stop\"'*) exit 0;; esac; done\n",
            dir = dir.display()
        ),
    )
    .expect("wrote the program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("made it executable");

    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");

    let lamp = lamp_id("lamp");
    eventually("the lamp is described", || core.entity(&lamp).is_some()).await;
    // The pipe holds far less than half the line, so the host has read most of the first half.
    eventually("the first half is sent", || dir.join("half").exists()).await;
    {
        let (core, lamp) = (core.clone(), lamp.clone());
        // Never answered by this extension; only its arrival matters.
        tokio::spawn(async move {
            let _ = core
                .call_service(&lamp, Command::toggle(), user_context())
                .await;
        });
    }

    let blob = AttributeKey::try_from("blob").expect("valid");
    let arrived = || {
        core.state(&lamp)
            .and_then(|state| state.attributes.get(&blob).cloned())
            .is_some_and(|value| value.as_str().is_some_and(|s| s.len() == BLOB))
    };
    let starts = || {
        std::fs::read_to_string(dir.join("starts"))
            .expect("read the starts")
            .lines()
            .count()
    };
    eventually(
        "the long message arrives, or the extension restarts",
        || arrived() || starts() > 1,
    )
    .await;
    assert_eq!(
        starts(),
        1,
        "the extension was restarted: {:?}",
        status(&core, "lamp")
    );
    assert!(arrived(), "the long message arrived whole");

    host.shutdown().await;
}

/// Pings fast enough for a test: a process that says nothing for 400 ms is hung.
fn quick_pings() -> Timing {
    Timing {
        ping_every: Duration::from_millis(100),
        quiet_for: Duration::from_millis(400),
        ..Timing::default()
    }
}

/// A process that said it answers pings and then stops answering is ended, reported and
/// restarted, not left "running" with stale values (issue #98).
#[tokio::test]
async fn a_process_that_stops_answering_pings_is_restarted() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let dir = packages_dir.path();
    let starts = dir.join("starts");
    // Says it answers pings, then hangs: it neither reads nor writes again.
    script_package(
        dir,
        "hangs",
        &format!(
            "#!/bin/sh
echo started >> '{}'
read hello
echo '{{\"type\":\"pong\"}}'
sleep 1000
",
            starts.display()
        ),
    );
    let host = ExtensionHost::start_with_packages(&core, vec![], quick_pings(), dir.to_path_buf())
        .expect("starts");

    eventually("it is reported as stopped answering", || {
        matches!(
            status(&core, "hangs"),
            Some(ExtensionStatus::Failed { reason, .. }) if reason.contains("stopped answering")
        )
    })
    .await;
    eventually("it is restarted", || pids_in(&starts).len() >= 2).await;

    host.shutdown().await;
}

/// An extension that never said it answers pings, one built before them or written without
/// them, is never pinged and never taken for hung, however quiet it is.
#[tokio::test]
async fn a_process_that_never_said_it_answers_pings_is_left_alone() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let dir = packages_dir.path();
    let heard = dir.join("heard");
    script_package(
        dir,
        "quiet",
        &format!(
            "#!/bin/sh
while read line; do echo \"$line\" >> '{}'; done
",
            heard.display()
        ),
    );
    let host = ExtensionHost::start_with_packages(&core, vec![], quick_pings(), dir.to_path_buf())
        .expect("starts");

    eventually("it is running", || {
        status(&core, "quiet") == Some(ExtensionStatus::Running)
    })
    .await;
    // "Running" means its hello is in the pipe, not that the shell has started and read it: the
    // quiet windows are counted from when it has.
    eventually("it read its hello", || !pids_in(&heard).is_empty()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(status(&core, "quiet"), Some(ExtensionStatus::Running));
    let heard = pids_in(&heard);
    assert_eq!(heard.len(), 1, "only its hello: {heard:?}");
    assert!(heard[0].contains("\"pings\":true"), "it was offered pings");

    host.shutdown().await;
}

/// A package `lamp` that reports, as fast as the shell can, a light whose state flips each time:
/// every report is a change for an engine subscribed to states to hear about. Each report
/// carries 1 KB of padding, so the changes fill an engine's pipe quickly.
fn flooding_lamp(dir: &std::path::Path) {
    use irori_protocol::FromExt;
    use irori_protocol::types::AttributeKey;

    let line = |message: &FromExt| serde_json::to_string(message).expect("serializes") + "\n";
    let head = line(&FromExt::DescribeDevice {
        id: 1,
        device: DeviceDescription::new(uid("lamp"), Name::try_from("Lamp").expect("valid")),
    }) + &line(&FromExt::DescribeEntity {
        id: 2,
        entity: EntityDescription::new(
            uid("lamp-light"),
            Capabilities::Light(LightCapabilities {
                brightness: true,
                color_temp_kelvin: None,
                rgb: false,
            }),
        )
        .with_device_unique_id(Some(uid("lamp"))),
    });
    let report = |on: bool| {
        let mut report = light(on, Some(100), None);
        report.attributes.insert(
            AttributeKey::try_from("padding").expect("valid"),
            serde_json::Value::String("x".repeat(1_000)),
        );
        line(&FromExt::StateReport { report })
    };
    std::fs::write(dir.join("head.jsonl"), head).expect("wrote");
    std::fs::write(dir.join("on.jsonl"), report(true)).expect("wrote");
    std::fs::write(dir.join("off.jsonl"), report(false)).expect("wrote");
    script_package(
        dir,
        "lamp",
        &format!(
            "#!/bin/sh
read hello
cat '{dir}/head.jsonl'
while true; do cat '{dir}/on.jsonl' '{dir}/off.jsonl'; done
",
            dir = dir.display()
        ),
    );
}

/// An engine package `engine` allowed to hear the home's events, whose program is the shell
/// `script`. `dir/subscribe.jsonl` holds the line that subscribes it to state changes.
fn engine_package(dir: &std::path::Path, script: &str) {
    use irori_protocol::FromExt;
    use std::os::unix::fs::PermissionsExt;

    let subscribe = serde_json::to_string(&FromExt::Subscribe {
        id: 1,
        states: true,
        registry: false,
    })
    .expect("serializes")
        + "\n";
    std::fs::write(dir.join("subscribe.jsonl"), subscribe).expect("wrote");
    let package = dir.join("engine");
    std::fs::create_dir_all(package.join("bin")).expect("made the package dir");
    std::fs::write(
        package.join("irori-extension.toml"),
        r#"
            [extension]
            id = "engine"
            name = "Engine"
            version = "0.1.0"
            irori = ">=0.0.0"

            [[contributes.automation]]
            run = { command = "bin/prog" }

            [permissions]
            api = ["events:read"]
        "#,
    )
    .expect("wrote the manifest");
    let program = package.join("bin/prog");
    std::fs::write(&program, script).expect("wrote the program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("made it executable");
}

/// An engine that said it answers pings, subscribed to state changes and then hung, is still
/// restarted while the changes keep coming. Once its pipe is full, the next change written to it
/// would wait for good, and the ping that would notice the hang would never get its turn.
#[tokio::test]
async fn a_hung_engine_with_a_full_pipe_is_restarted() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let dir = packages_dir.path();
    flooding_lamp(dir);

    // The engine: says it answers pings, subscribes to state changes, then hangs. It never
    // reads or writes again.
    let starts = dir.join("starts");
    engine_package(
        dir,
        &format!(
            "#!/bin/sh
echo started >> '{starts}'
read hello
echo '{{\"type\":\"pong\"}}'
cat '{dir}/subscribe.jsonl'
sleep 1000
",
            starts = starts.display(),
            dir = dir.display()
        ),
    );

    let host = ExtensionHost::start_with_packages(&core, vec![], quick_pings(), dir.to_path_buf())
        .expect("starts");

    eventually("the engine is restarted", || pids_in(&starts).len() >= 2).await;

    host.shutdown().await;
}

/// A healthy engine stays up while the home's changes come faster than it reads them. Changes
/// always waiting to go out must not keep its pings from going out or its answers from being
/// heard: it would look silent, and the next write to its full pipe would end it as hung.
#[tokio::test]
async fn a_healthy_engine_under_a_flood_of_changes_stays_up() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let dir = packages_dir.path();
    flooding_lamp(dir);

    // The engine reads every line, one at a time as a shell does, so it's slower than the lamp
    // and its pipe stays full. It answers every ping, noting how many lines it had read by then.
    let starts = dir.join("starts");
    let pongs = dir.join("pongs");
    engine_package(
        dir,
        &format!(
            "#!/bin/sh
echo started >> '{starts}'
read hello
echo '{{\"type\":\"pong\"}}'
cat '{dir}/subscribe.jsonl'
n=0
while read line; do
  n=$((n + 1))
  case \"$line\" in *'\"type\":\"ping\"'*) echo $n >> '{pongs}'; echo '{{\"type\":\"pong\"}}';; esac
done
",
            starts = starts.display(),
            pongs = pongs.display(),
            dir = dir.display()
        ),
    );
    // Slower than `quick_pings`. The engine answers a ping only once it has read the changes
    // queued ahead of it, a byte at a time, and pings go out only every other tick: its answers
    // come about 500 ms apart here, under load too. Five seconds leaves ten times that for a
    // slower or busier machine; this test is about the host, not the shell's speed.
    let timing = Timing {
        ping_every: Duration::from_millis(250),
        quiet_for: Duration::from_secs(5),
        ..Timing::default()
    };
    let host = ExtensionHost::start_with_packages(&core, vec![], timing, dir.to_path_buf())
        .expect("starts");

    eventually("it is running", || {
        status(&core, "engine") == Some(ExtensionStatus::Running)
    })
    .await;
    // Two quiet windows of flood, answering pings all the while: a host that left the answers
    // unread would end it after the first. Watched all along, so a restart's reason is caught
    // before it's replaced.
    let watched = std::time::Instant::now();
    let mut ended = None;
    eventually(
        "two quiet windows, pinged and heard under the flood",
        || {
            if let Some(ExtensionStatus::Failed { reason, .. }) = status(&core, "engine") {
                ended.get_or_insert(reason);
            }
            let windows = watched.elapsed() >= 2 * timing.quiet_for && pids_in(&pongs).len() >= 3;
            windows || pids_in(&starts).len() > 1
        },
    )
    .await;
    assert_eq!(
        pids_in(&starts).len(),
        1,
        "started once, never restarted: {ended:?}"
    );
    assert_eq!(ended, None, "never ended");
    assert_eq!(status(&core, "engine"), Some(ExtensionStatus::Running));
    // The flood was real: between its first and last answer it read changes too, more of them
    // than pings. Counted against its own answers, not a fixed number, so a slow machine that
    // gets through fewer lines doesn't fail a host that did its part.
    let read: Vec<usize> = pids_in(&pongs)
        .iter()
        .map(|n| n.parse().expect("a count"))
        .collect();
    assert!(
        read[read.len() - 1] - read[0] >= 2 * (read.len() - 1),
        "it was kept busy: {read:?}"
    );

    host.shutdown().await;
}

/// An extension that answers its pings stays up, and is pinged while it's quiet.
#[tokio::test]
async fn a_process_that_answers_pings_stays_up() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let dir = packages_dir.path();
    let pings = dir.join("pings");
    let starts = dir.join("starts");
    script_package(
        dir,
        "answers",
        &format!(
            "#!/bin/sh
echo $$ >> '{}'
read hello
echo '{{\"type\":\"pong\"}}'
\
             while read line; do case \"$line\" in *'\"ping\"'*) \
             echo ping >> '{}'; echo '{{\"type\":\"pong\"}}';; esac; done
",
            starts.display(),
            pings.display()
        ),
    );
    let timing = quick_pings();
    let host = ExtensionHost::start_with_packages(&core, vec![], timing, dir.to_path_buf())
        .expect("starts");

    eventually("it is running", || {
        status(&core, "answers") == Some(ExtensionStatus::Running)
    })
    .await;
    // Wait for pings, not a fixed time: enough of them to span more than one quiet window,
    // so a host that ended a process that answers would have done it by now.
    let enough = (timing.quiet_for.as_millis() / timing.ping_every.as_millis()) as usize + 2;
    eventually("pinged while quiet", || pids_in(&pings).len() >= enough).await;
    assert_eq!(status(&core, "answers"), Some(ExtensionStatus::Running));
    assert_eq!(pids_in(&starts).len(), 1, "started once, never restarted");

    host.shutdown().await;
}

/// A package whose program is the shell `script`, under `packages_dir/<id>`.
fn script_package(packages_dir: &std::path::Path, id: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt;

    let package = packages_dir.join(id);
    std::fs::create_dir_all(package.join("bin")).expect("made the package dir");
    std::fs::write(
        package.join("irori-extension.toml"),
        format!(
            r#"
            [extension]
            id = "{id}"
            name = "Script"
            version = "0.1.0"
            irori = ">=0.0.0"

            [[contributes.protocol]]
            iot_class = "local_push"
            entity_kinds = ["light"]
            run = {{ command = "bin/prog" }}
            "#
        ),
    )
    .expect("wrote the manifest");
    let program = package.join("bin/prog");
    std::fs::write(&program, script).expect("wrote the program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("made it executable");
}

/// The pids a script wrote to `file`, one a line.
fn pids_in(file: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Whether a process with this pid is still running. A killed child whose parent died is
/// reaped by init a moment later, so callers wait for this to turn false. Asked directly: a slim
/// Debian has no `kill` program.
fn running(pid: &str) -> bool {
    pid.parse()
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
}

/// An extension that won't stop is killed when its grace runs out, and so is everything it
/// started: a Zigbee2MQTT left running keeps the dongle the next start needs (issue #101).
#[tokio::test]
async fn a_killed_extension_takes_what_it_started_with_it() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let pids = packages_dir.path().join("pids");
    // Starts a long-running child, then ignores everything, `stop` included.
    script_package(
        packages_dir.path(),
        "stubborn",
        &format!(
            "#!/bin/sh\nsleep 1000 &\necho $! >> '{}'\nwhile read line; do :; done\n",
            pids.display()
        ),
    );
    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing {
            stop_grace: Duration::from_millis(200),
            ..Timing::default()
        },
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");

    eventually("the child is started", || pids_in(&pids).len() == 1).await;
    let child = pids_in(&pids).remove(0);
    assert!(running(&child), "the child runs while the extension does");

    host.shutdown().await;
    eventually("the child is gone", || !running(&child)).await;
}

/// One that makes Irori reachable from the internet runs only while an owner has a password:
/// nothing of it is started before, and the way in is closed when the password goes.
#[tokio::test]
async fn an_extension_that_exposes_irori_runs_only_while_an_owner_has_a_password() {
    let core = Core::new(Arc::new(SystemClock));
    core.use_local_url("http://127.0.0.1:8480".to_owned());
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let pids = packages_dir.path().join("pids");
    let url = packages_dir.path().join("url");
    script_package(
        packages_dir.path(),
        "tunnel",
        &format!(
            "#!/bin/sh\necho \"$IRORI_URL\" > '{}'\nsleep 1000 &\necho $! >> '{}'\n\
             while read line; do case \"$line\" in *stop*) exit 0;; esac; done\n",
            url.display(),
            pids.display()
        ),
    );
    let manifest = packages_dir.path().join("tunnel/irori-extension.toml");
    let said = std::fs::read_to_string(&manifest).expect("the manifest");
    std::fs::write(&manifest, format!("{said}\n[permissions]\nexpose = true\n"))
        .expect("wrote the manifest");
    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing {
            stop_grace: Duration::from_millis(200),
            ..Timing::default()
        },
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");
    let waits = || matches!(status(&core, "tunnel"), Some(ExtensionStatus::Waiting { reason }) if reason.contains("password"));

    eventually("it waits for an owner", waits).await;
    assert!(pids_in(&pids).is_empty(), "nothing was started");
    assert!(!core.exposed());

    core.apply_owner_password(true);
    eventually("it started", || pids_in(&pids).len() == 1).await;
    eventually("it is known to be running", || core.exposed()).await;
    let told = std::fs::read_to_string(&url).expect("the address");
    assert_eq!(told.trim(), "http://127.0.0.1:8480");
    let child = pids_in(&pids).remove(0);
    assert!(running(&child));

    core.apply_owner_password(false);
    eventually("it waits again", waits).await;
    eventually("what it started is gone", || !running(&child)).await;
    assert!(!core.exposed());

    core.apply_owner_password(true);
    eventually("it started again", || pids_in(&pids).len() == 2).await;
    let id = ExtensionId::try_from("tunnel").expect("valid");
    core.apply_disabled_extensions([id].into());
    let child = pids_in(&pids).remove(1);
    eventually("turned off, it is gone too", || !running(&child)).await;
    assert_eq!(status(&core, "tunnel"), Some(ExtensionStatus::Disabled));
    host.shutdown().await;
}

/// An extension that dies by itself leaves what it started running, holding what the restarted
/// extension needs. The group goes before the restart (issue #101).
#[tokio::test]
async fn an_extension_that_exits_leaves_nothing_running_behind() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let pids = packages_dir.path().join("pids");
    // Starts a long-running child, then crashes. Restarted, it does the same.
    script_package(
        packages_dir.path(),
        "crashy",
        &format!(
            "#!/bin/sh\nsleep 1000 &\necho $! >> '{}'\nexit 1\n",
            pids.display()
        ),
    );
    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");

    eventually("the extension crashed once", || !pids_in(&pids).is_empty()).await;
    let child = pids_in(&pids).remove(0);
    eventually("the crashed extension's child is gone", || !running(&child)).await;

    host.shutdown().await;
    for child in pids_in(&pids) {
        eventually("every child is gone", || !running(&child)).await;
    }
}

static ROOMY_RUNS: AtomicUsize = AtomicUsize::new(0);

/// Proposes a room on its first run and then crashes; every run after that proposes nothing.
struct Roomy;

impl Protocol for Roomy {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "roomy"
        name = "Roomy"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        if ROOMY_RUNS.fetch_add(1, Ordering::SeqCst) == 0 {
            ctx.suggest_layout(irori_protocol::types::SuggestedLayout {
                floors: Vec::new(),
                areas: vec![irori_protocol::types::SuggestedArea {
                    name: Name::try_from("Kitchen")?,
                    floor: None,
                }],
            })
            .await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            panic!("boom");
        }
        ctx.stopped().await;
        Ok(())
    }
}

/// A proposal goes when the protocol crashes, as when it stops: the run that comes back after
/// says nothing about rooms, so a Kitchen still on show would be one nobody is proposing.
#[tokio::test(start_paused = true)]
async fn a_proposal_goes_when_its_protocol_crashes() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Roomy>().expect("valid"));
    let proposed = |core: &Core| {
        core.extensions()
            .get(&ExtensionId::try_from("roomy").expect("valid"))
            .and_then(|overview| overview.suggested_layout.clone())
    };

    eventually("it proposes a Kitchen", || proposed(&core).is_some()).await;
    eventually("it crashes and is running again", || {
        ROOMY_RUNS.load(Ordering::SeqCst) == 2
            && status(&core, "roomy") == Some(ExtensionStatus::Running)
    })
    .await;
    assert_eq!(proposed(&core), None);

    host.shutdown().await;
}

/// The same for an extension that runs as its own program, as a bridge to another home system
/// does: what it proposed goes when the program exits.
#[tokio::test]
async fn a_programs_proposal_goes_when_it_exits() {
    use std::os::unix::fs::PermissionsExt;

    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let package = packages_dir.path().join("rooms");
    std::fs::create_dir_all(package.join("bin")).expect("made the package dir");
    std::fs::write(
        package.join("irori-extension.toml"),
        r#"
            [extension]
            id = "rooms"
            name = "Rooms"
            version = "0.1.0"
            irori = ">=0.0.0"

            [[contributes.protocol]]
            iot_class = "local_push"
            entity_kinds = ["light"]
            run = { command = "bin/prog" }
        "#,
    )
    .expect("wrote the manifest");
    let program = package.join("bin/prog");
    // Proposes a Kitchen, stays long enough for it to be seen, then gives up.
    std::fs::write(
        &program,
        "#!/bin/sh
         read hello
         echo '{\"type\":\"suggest_layout\",\"areas\":[{\"name\":\"Kitchen\"}]}'
         sleep 1
         echo 'the other home went away' >&2
         exit 1
",
    )
    .expect("wrote the program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("made it executable");

    let host = ExtensionHost::start_with_packages(
        &core,
        vec![],
        Timing::default(),
        packages_dir.path().to_path_buf(),
    )
    .expect("starts");
    let proposed = |core: &Core| {
        core.extensions()
            .get(&ExtensionId::try_from("rooms").expect("valid"))
            .and_then(|overview| overview.suggested_layout.clone())
    };

    eventually("it proposes a Kitchen", || proposed(&core).is_some()).await;
    eventually("it exits, and the Kitchen goes with it", || {
        matches!(status(&core, "rooms"), Some(ExtensionStatus::Failed { .. }))
            && proposed(&core).is_none()
    })
    .await;

    host.shutdown().await;
}

// --- History from before Irori, lent by a bridge (`docs/specs/protocols.md` §5.7) --------------

/// How many times a lender was asked for its history.
static LENT: AtomicUsize = AtomicUsize::new(0);

/// A lamp whose protocol keeps the lamp's history from before Irori, as a bridge does.
struct Lender;
impl Protocol for Lender {
    type Config = NoSettings;
    const MANIFEST: &'static str = LENDER_MANIFEST;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        describe_lamp(&ctx).await?;
        ctx.report_state(light(true, Some(100), None));
        while let Some(incoming) = ctx.next().await {
            match incoming {
                irori_protocol::Incoming::History(asked) => {
                    LENT.fetch_add(1, Ordering::SeqCst);
                    let until = asked.until;
                    let at = |minutes: i64| {
                        irori_protocol::types::Timestamp::from_jiff(
                            until.as_jiff() - jiff::SignedDuration::from_mins(minutes),
                        )
                    };
                    let lit = |on: bool| {
                        Some(State::Light(LightState {
                            on,
                            brightness: Some(100),
                            color_mode: None,
                            color_temp_kelvin: None,
                            rgb: None,
                        }))
                    };
                    let change = |at, state| irori_protocol::PastChange {
                        at,
                        availability: Availability::Available,
                        state,
                    };
                    let past = irori_protocol::Past {
                        changes: vec![
                            // Out of order, as a system may send them.
                            change(at(60), lit(true)),
                            change(at(180), lit(false)),
                            // Not a light's value: left out.
                            change(
                                at(120),
                                Some(State::Switch(irori_protocol::types::SwitchState {
                                    on: true,
                                })),
                            ),
                            // Where Irori's own record has it: left out.
                            change(until, lit(false)),
                        ],
                        hours: Vec::new(),
                    };
                    asked.reply(Ok(past));
                }
                irori_protocol::Incoming::Call(call) => call.reply(Ok(())),
                _ => {}
            }
        }
        Ok(())
    }
}
const LENDER_MANIFEST: &str = r#"
    [extension]
    id = "lender"
    name = "Lender"
    version = "0.1.0"
    irori = ">=0.0.0"

    [[contributes.protocol]]
    iot_class = "local_push"
    entity_kinds = ["light"]
    history = true
"#;

/// A history whose own record of every entity begins an hour ago, counting how often it's asked.
#[derive(Debug, Default)]
struct BeganAnHourAgo(AtomicUsize);
impl irori_core::HistorySource for BeganAnHourAgo {
    fn changes(
        &self,
        _: &EntityId,
        _: irori_protocol::types::Timestamp,
    ) -> Vec<irori_protocol::types::EntityState> {
        Vec::new()
    }

    fn began(&self, _: &EntityId, _: bool) -> Option<irori_protocol::types::Timestamp> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Some(irori_protocol::types::Timestamp::from_jiff(
            jiff::Timestamp::now() - jiff::SignedDuration::from_hours(1),
        ))
    }

    fn forget(&self, _: &EntityId) {}
}

fn soon() -> tokio::time::Instant {
    tokio::time::Instant::now() + irori_core::PAST_TIMEOUT
}

fn a_day_ago() -> irori_protocol::types::Timestamp {
    irori_protocol::types::Timestamp::from_jiff(
        jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24),
    )
}

#[tokio::test(start_paused = true)]
async fn a_bridge_lends_history_from_before_irori_once() {
    let core = Core::new(Arc::new(SystemClock));
    let history = Arc::new(BeganAnHourAgo::default());
    core.use_history(history.clone());
    let _host = start(&core, builtin::<Lender>().expect("valid"));
    let lamp = lamp_id("lender");
    eventually("the lamp is in the home", || core.state(&lamp).is_some()).await;
    assert!(core.lends_history(&lamp));

    let lent = core
        .past_changes(&lamp, a_day_ago(), soon())
        .await
        .expect("the bridge's history");
    let ons: Vec<bool> = lent
        .states
        .iter()
        .map(|state| matches!(state.state, Some(State::Light(LightState { on: true, .. }))))
        .collect();
    // Oldest first, only a light's values, and only before Irori's own record began.
    assert_eq!(ons, [false, true]);
    assert!(
        lent.states
            .iter()
            .all(|state| state.last_updated < lent.borrowed.until)
    );
    assert_eq!(lent.borrowed.from, "Lender");
    assert_eq!(LENT.load(Ordering::SeqCst), 1);

    // Asked again: answered from memory, and where Irori's record begins isn't looked up again.
    let again = core
        .past_changes(&lamp, a_day_ago(), soon())
        .await
        .expect("kept");
    let when = |states: &[irori_protocol::types::EntityState]| {
        states
            .iter()
            .map(|state| state.last_updated)
            .collect::<Vec<_>>()
    };
    assert_eq!(when(&again.states), when(&lent.states));
    assert_eq!(LENT.load(Ordering::SeqCst), 1);
    assert_eq!(history.0.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_protocol_that_keeps_no_history_is_never_asked() {
    let core = Core::new(Arc::new(SystemClock));
    let history = Arc::new(BeganAnHourAgo::default());
    core.use_history(history.clone());
    let _host = start(&core, builtin::<Lamp>().expect("valid"));
    let lamp = lamp_id("lamp");
    eventually("the lamp is in the home", || core.state(&lamp).is_some()).await;

    assert!(!core.lends_history(&lamp));
    assert!(
        core.past_changes(&lamp, a_day_ago(), soon())
            .await
            .is_none()
    );
    assert!(core.past_hours(&lamp, a_day_ago()).await.is_none());
    // Not even Irori's own history was asked where it begins: a native home does no extra work.
    assert_eq!(history.0.load(Ordering::SeqCst), 0);
}

/// How many times the silent lender was asked.
static ASKED_SILENTLY: AtomicUsize = AtomicUsize::new(0);

/// Three lights whose protocol says it keeps their history, and never answers when asked: a
/// bridged system that hangs.
struct SilentLender;
impl Protocol for SilentLender {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "silent"
        name = "Silent"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
        history = true
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        for n in ["one", "two", "three"] {
            ctx.describe_entity(
                EntityDescription::new(
                    uid(n),
                    Capabilities::Light(LightCapabilities {
                        brightness: true,
                        color_temp_kelvin: None,
                        rgb: false,
                    }),
                )
                .with_name(Some(Name::try_from(n)?)),
            )
            .await?;
        }
        // Held, not answered and not dropped.
        let mut held = Vec::new();
        while let Some(incoming) = ctx.next().await {
            if let irori_protocol::Incoming::History(asked) = incoming {
                ASKED_SILENTLY.fetch_add(1, Ordering::SeqCst);
                held.push(asked);
            }
        }
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn a_bridge_that_hangs_costs_one_wait_and_one_question() {
    let core = Core::new(Arc::new(SystemClock));
    core.use_history(Arc::new(BeganAnHourAgo::default()));
    let _host = start(&core, builtin::<SilentLender>().expect("valid"));
    let lights = || -> Vec<EntityId> {
        core.entities()
            .into_iter()
            .filter(|entity| entity.protocol.as_str() == "silent")
            .map(|entity| entity.id)
            .collect()
    };
    eventually("the lights are in the home", || lights().len() == 3).await;
    let lights = lights();
    assert!(lights.iter().all(|light| core.lends_history(light)));

    // Irori's own were cut to the newest: nothing is borrowed, and nothing asked.
    let joined = core
        .with_past_changes(&lights[0], a_day_ago(), Vec::new(), true, soon())
        .await;
    assert!(joined.borrowed.is_none() && joined.cut);
    assert_eq!(ASKED_SILENTLY.load(Ordering::SeqCst), 0);

    // One question about all three, as an engine's: one wait, and nothing asked once it's over.
    let began = tokio::time::Instant::now();
    let deadline = soon();
    for light in &lights {
        let joined = core
            .with_past_changes(light, a_day_ago(), Vec::new(), false, deadline)
            .await;
        assert!(joined.borrowed.is_none());
    }
    assert_eq!(began.elapsed(), irori_core::PAST_TIMEOUT);
    assert_eq!(ASKED_SILENTLY.load(Ordering::SeqCst), 1);
}

// --- A bridge that answers one other extension (`docs/specs/protocols.md` §5.5) ------------

struct Bridge;
impl Protocol for Bridge {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "bridge"
        name = "Bridge"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
        answers = ["automations"]
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        while let Some(incoming) = ctx.next().await {
            if let irori_protocol::Incoming::Ask(ask) = incoming {
                let answer = serde_json::json!({ "from": ask.from, "method": ask.method });
                ask.reply(Ok(answer));
            }
        }
        Ok(())
    }
}

/// Only the extension a protocol's manifest names may ask it; the core says who asked.
#[tokio::test(start_paused = true)]
async fn a_protocol_answers_only_the_extensions_it_names() {
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Bridge>().expect("a builtin"));
    eventually("the bridge running", || {
        status(&core, "bridge") == Some(ExtensionStatus::Running)
    })
    .await;
    let id = |s: &str| ExtensionId::try_from(s).expect("valid");

    let answer = core
        .ask_extension(
            &id("automations"),
            &id("bridge"),
            "list".into(),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(
        answer,
        Ok(serde_json::json!({ "from": "automations", "method": "list" }))
    );
    let refused = core
        .ask_extension(
            &id("someone"),
            &id("bridge"),
            "list".into(),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(
        refused,
        Err("`bridge` does not accept requests from `someone`".to_owned())
    );
    let nobody = core
        .ask_extension(
            &id("automations"),
            &id("lamp"),
            "list".into(),
            serde_json::json!({}),
        )
        .await;
    assert!(nobody.is_err());
    host.shutdown().await;
}

/// A built-in protocol asking another: it's the one asked that decides, by its `answers`.
struct Asking;
impl Protocol for Asking {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "automations"
        name = "Asking"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let asker = ctx.asker();
        let bridge = ExtensionId::try_from("bridge").expect("valid");
        let answer = asker.ask(&bridge, "list", serde_json::json!({})).await;
        // Said through its health, the one thing a test can read back from it.
        let said = match answer {
            Ok(value) if value["from"] == "automations" => "answered".to_owned(),
            other => format!("{other:?}"),
        };
        ctx.set_health(Health::Degraded(said)).await;
        while ctx.next().await.is_some() {}
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn a_protocol_asks_another_protocol_that_answers_it() {
    let core = Core::new(Arc::new(SystemClock));
    let host = ExtensionHost::start(
        &core,
        vec![
            builtin::<Bridge>().expect("a builtin"),
            builtin::<Asking>().expect("a builtin"),
        ],
        Timing::default(),
    )
    .expect("starts");
    eventually("the asker got its answer", || {
        status(&core, "automations")
            == Some(ExtensionStatus::Degraded {
                reason: "answered".into(),
            })
    })
    .await;
    host.shutdown().await;
}

/// A protocol running as its own process asks over the wire: `ask_extension` out, and the
/// core's `answer` with the same id back.
#[tokio::test]
async fn a_process_protocol_asks_another_extension_over_the_wire() {
    let core = Core::new(Arc::new(SystemClock));
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let dir = packages_dir.path();
    let answered = dir.join("answered");
    // `bridge` answers only `automations`, so the process takes that id.
    script_package(
        dir,
        "automations",
        &format!(
            r#"#!/bin/sh
read hello
echo '{{"type":"ask_extension","id":7,"extension":"bridge","method":"list","params":{{}}}}'
while read line; do
  case "$line" in *'"answer"'*) echo "$line" > '{}' ;; esac
done
"#,
            answered.display()
        ),
    );
    let host = ExtensionHost::start_with_packages(
        &core,
        vec![builtin::<Bridge>().expect("a builtin")],
        Timing::default(),
        dir.to_path_buf(),
    )
    .expect("starts");
    eventually("the process got its answer", || {
        std::fs::read_to_string(&answered).is_ok_and(|line| !line.is_empty())
    })
    .await;
    let line: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&answered).expect("written")).expect("json");
    assert_eq!(line["id"], 7);
    assert_eq!(
        line["value"],
        serde_json::json!({ "from": "automations", "method": "list" })
    );
    host.shutdown().await;
}

/// A protocol running as its own process learns where the home is with `get_registry`, and only
/// when its manifest asks for `registry:read` (`docs/specs/protocols.md` §3).
#[tokio::test]
async fn a_process_protocol_reads_where_the_home_is_within_its_scope() {
    let core = Core::new(Arc::new(SystemClock));
    core.apply_home(irori_types::HomeSettings {
        time_zone: Some("Europe/Oslo".try_into().expect("a zone")),
        location: Some(irori_types::Location::new(60.1, 9.58, None).expect("a location")),
    });
    let packages_dir = tempfile::tempdir().expect("temp dir");
    let dir = packages_dir.path();
    for id in ["asks", "nosy"] {
        script_package(
            dir,
            id,
            &format!(
                r#"#!/bin/sh
read hello
echo '{{"type":"get_registry","id":7}}'
while read line; do
  case "$line" in *'"answer"'*) echo "$line" > '{}' ;; esac
done
"#,
                dir.join(format!("{id}.answered")).display()
            ),
        );
    }
    let manifest = dir.join("asks/irori-extension.toml");
    let text = std::fs::read_to_string(&manifest).expect("written");
    std::fs::write(
        &manifest,
        format!("{text}\n[permissions]\napi = [\"registry:read\"]\n"),
    )
    .expect("written");
    let host =
        ExtensionHost::start_with_packages(&core, Vec::new(), Timing::default(), dir.to_path_buf())
            .expect("starts");
    let answer = |id: &str| {
        std::fs::read_to_string(dir.join(format!("{id}.answered")))
            .ok()
            .and_then(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
    };
    eventually("both were answered", || {
        answer("asks").is_some() && answer("nosy").is_some()
    })
    .await;
    assert_eq!(
        answer("asks").expect("answered")["value"]["place"],
        serde_json::json!({ "time_zone": "Europe/Oslo", "latitude": 60.1, "longitude": 9.58 })
    );
    let nosy = answer("nosy").expect("answered");
    assert!(nosy.get("value").is_none(), "{nosy}");
    assert_eq!(
        nosy["error"],
        "this extension did not request registry:read"
    );
    host.shutdown().await;
}

// --- A protocol that tidies up before it's removed (`docs/specs/protocols.md` §5.6) --------

/// Whether [`Tidy`] can undo what it changed: it can't while this is set.
static CANT_TIDY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// How many times [`Tidy`] was asked.
static TIDIED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Tidy;
impl Protocol for Tidy {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "tidy"
        name = "Tidy"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
        tidies_up = true
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        use std::sync::atomic::Ordering;
        while let Some(incoming) = ctx.next().await {
            if let irori_protocol::Incoming::Removing(removing) = incoming {
                TIDIED.fetch_add(1, Ordering::SeqCst);
                if CANT_TIDY.load(Ordering::SeqCst) {
                    removing.reply(Err("the other system is away".into()));
                } else {
                    removing.reply(Ok(()));
                }
            }
        }
        Ok(())
    }
}

/// An extension whose manifest says `tidies_up` is asked before it's removed, and stays
/// installed and running when it can't tidy up, unless the owner removes it anyway; one that
/// doesn't say `tidies_up` is never asked.
#[tokio::test(start_paused = true)]
async fn an_extension_that_tidies_up_is_asked_before_it_goes() {
    use std::sync::atomic::Ordering;
    let core = Core::new(Arc::new(SystemClock));
    let host = start(&core, builtin::<Tidy>().expect("a builtin"));
    eventually("tidy running", || {
        status(&core, "tidy") == Some(ExtensionStatus::Running)
    })
    .await;
    let id = ExtensionId::try_from("tidy").expect("valid");

    let refused = host.uninstall(&id, false, true).await;
    assert_eq!(
        refused,
        Err(NotRemoved::NotUndone("the other system is away".to_owned()))
    );
    assert_eq!(TIDIED.load(Ordering::SeqCst), 1);
    assert_eq!(status(&core, "tidy"), Some(ExtensionStatus::Running));

    // The owner chose to remove it anyway: it's still asked, in case it can now, and then it
    // goes whatever it answers.
    host.uninstall(&id, true, true)
        .await
        .expect("removed anyway");
    assert_eq!(TIDIED.load(Ordering::SeqCst), 2);
    assert_eq!(status(&core, "tidy"), None);

    // One that doesn't say `tidies_up` is never asked: nothing to wait for.
    assert_eq!(
        core.tidy_up(&ExtensionId::try_from("bridge").expect("valid"))
            .await,
        Ok(())
    );
    host.shutdown().await;
}

/// A lamp's bridge, which kept the lamp's history from before Irori: it was on an hour before
/// Irori's own record of it begins.
struct KeptBridge;
impl Protocol for KeptBridge {
    type Config = NoSettings;
    const MANIFEST: &'static str = r#"
        [extension]
        id = "kept"
        name = "Kept"
        version = "0.1.0"
        irori = ">=0.0.0"

        [[contributes.protocol]]
        iot_class = "local_push"
        entity_kinds = ["light"]
        history = true
    "#;
    async fn run(_: NoSettings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        describe_lamp(&ctx).await?;
        ctx.report_state(light(true, Some(100), None));
        while let Some(incoming) = ctx.next().await {
            if let irori_protocol::Incoming::History(asked) = incoming {
                assert_eq!(asked.unique_id, uid("lamp-light"), "asked for its own lamp");
                let at = irori_protocol::types::Timestamp::from_jiff(
                    asked.until.as_jiff() - jiff::SignedDuration::from_mins(60),
                );
                asked.reply(Ok(irori_protocol::Past {
                    changes: vec![irori_protocol::PastChange {
                        at,
                        availability: Availability::Available,
                        state: Some(State::Light(LightState {
                            on: true,
                            brightness: Some(100),
                            color_mode: None,
                            color_temp_kelvin: None,
                            rgb: None,
                        })),
                    }],
                    hours: Vec::new(),
                }));
            }
        }
        Ok(())
    }
}

/// Handed over from a bridge to an extension that keeps no history, a device's history from
/// before Irori is still the bridge's to lend: the device is the same, whichever way it's reached.
#[tokio::test(start_paused = true)]
async fn a_device_handed_over_still_borrows_what_its_bridge_kept() {
    let core = Core::new(Arc::new(SystemClock));
    core.use_history(Arc::new(BeganAnHourAgo::default()));
    let _host = ExtensionHost::start(
        &core,
        vec![
            builtin::<KeptBridge>().expect("valid"),
            builtin::<Lamp>().expect("valid"),
        ],
        Timing::default(),
    )
    .expect("unique ids");
    let (bridged, native) = (lamp_id("kept"), lamp_id("lamp"));
    eventually("both lamps are in the home", || {
        core.state(&bridged).is_some() && core.state(&native).is_some()
    })
    .await;
    assert!(
        !core.lends_history(&native),
        "its own extension keeps nothing"
    );

    // As a real home: only what was added is in it, and the native lamp was.
    let mut settings = irori_protocol::types::Settings {
        ask_before_adding: true,
        ..Default::default()
    };
    settings.devices.insert(
        "lamp_lamp".parse().expect("valid"),
        irori_protocol::types::DeviceSettings {
            added: true,
            ..Default::default()
        },
    );
    settings.handovers.insert(
        "kept_lamp".parse().expect("valid"),
        irori_protocol::types::Handover {
            to: "lamp_lamp".parse().expect("valid"),
            entities: [(bridged.clone(), native.clone())].into(),
            at: core.now(),
            since: None,
            unique_ids: [(bridged.clone(), uid("lamp-light"))].into(),
        },
    );
    core.apply_settings(settings);
    eventually("the bridged lamp stepped aside", || {
        core.state(&bridged).is_none()
    })
    .await;

    assert!(core.lends_history(&native));
    let lent = core
        .past_changes(&native, a_day_ago(), soon())
        .await
        .expect("the bridge's history");
    assert_eq!(lent.states.len(), 1, "{lent:?}");
    assert_eq!(lent.states[0].entity_id, native);
    assert_eq!(lent.borrowed.from, "Kept");
}

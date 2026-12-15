//! Golden fixtures: every example in `fixtures/types/` is checked against the Rust types and
//! the generated JSON Schemas. See `fixtures/README.md`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use irori_types::{
    Area, Device, DeviceDescription, Entity, EntityDescription, EntityState, ExtensionManifest,
    Floor, Floorplan, ServiceCall, StateReport,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/types")
}

/// Fixture documents: `.json`, or `.toml` for files people write by hand (extension manifests).
fn fixture_files(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json" || e == "toml"))
        .collect();
    files.sort();
    Ok(files)
}

/// Reads a fixture into the JSON data model, and deserializes it the way Irori will: JSON
/// straight from the text, TOML through the same JSON value the schema checks.
fn load<T: DeserializeOwned>(
    path: &Path,
) -> anyhow::Result<(serde_json::Value, Result<T, String>)> {
    let text = std::fs::read_to_string(path)?;
    if path.extension().is_some_and(|e| e == "toml") {
        let json: serde_json::Value =
            toml::from_str(&text).with_context(|| format!("{}: not valid TOML", path.display()))?;
        let value = serde_json::from_value(json.clone()).map_err(|e| e.to_string());
        Ok((json, value))
    } else {
        let json: serde_json::Value = serde_json::from_str(&text)?;
        let value = serde_json::from_str(&text).map_err(|e| e.to_string());
        Ok((json, value))
    }
}

fn check<T>(name: &str) -> anyhow::Result<()>
where
    T: DeserializeOwned + Serialize + PartialEq + std::fmt::Debug,
{
    let doc = irori_types::schemas()
        .into_iter()
        .find(|d| d.name == name)
        .with_context(|| format!("no schema named {name}"))?;
    let validator = jsonschema::draft202012::new(doc.schema.as_value())
        .map_err(|e| anyhow::anyhow!("schema {name} is not a valid JSON Schema: {e}"))?;

    let dir = fixtures_dir().join(name);
    let valid = fixture_files(&dir.join("valid"))?;
    let invalid = fixture_files(&dir.join("invalid"))?;
    ensure!(!valid.is_empty(), "{name}: no valid fixtures");
    ensure!(!invalid.is_empty(), "{name}: no invalid fixtures");

    for path in &valid {
        let (json, value) = load::<T>(path)?;
        let what = path.display();

        if let Some(e) = validator.iter_errors(&json).next() {
            bail!(
                "{what}: rejected by the JSON Schema: {e} at {}",
                e.instance_path()
            );
        }
        let value = value.map_err(|e| anyhow::anyhow!("{what}: rejected by Rust: {e}"))?;

        // What Irori writes must be readable back, and must itself pass the schema.
        let written = serde_json::to_value(&value)?;
        ensure!(
            validator.is_valid(&written),
            "{what}: serialized form fails the schema: {written}"
        );
        let reread: T = serde_json::from_value(written)?;
        ensure!(reread == value, "{what}: does not round-trip");
    }

    for path in &invalid {
        let (json, value) = load::<T>(path)?;
        let what = path.display();
        let expected_path = path.with_extension("error.txt");
        let expected = std::fs::read_to_string(&expected_path)
            .with_context(|| format!("{what}: missing {}", expected_path.display()))?;
        let expected = expected.trim();

        match value {
            Ok(v) => bail!("{what}: accepted by Rust, but it is in invalid/: {v:?}"),
            Err(e) => ensure!(
                e.contains(expected),
                "{what}: error {e:?} does not contain {expected:?}"
            ),
        }

        let schema_allows = path
            .file_stem()
            .is_some_and(|stem| stem.to_string_lossy().ends_with(".schema-allows"));
        match (validator.is_valid(&json), schema_allows) {
            (true, false) => bail!(
                "{what}: accepted by the JSON Schema. If the schema cannot express this rule, add `.schema-allows` before the extension"
            ),
            (false, true) => bail!(
                "{what}: the JSON Schema now rejects this; drop `.schema-allows` from the file name"
            ),
            _ => {}
        }
    }
    Ok(())
}

#[test]
fn floors() -> anyhow::Result<()> {
    check::<Floor>("floor")
}

#[test]
fn areas() -> anyhow::Result<()> {
    check::<Area>("area")
}

#[test]
fn floorplans() -> anyhow::Result<()> {
    check::<Floorplan>("floorplan")
}

#[test]
fn homes() -> anyhow::Result<()> {
    check::<irori_types::HomeSettings>("home")
}

#[test]
fn users() -> anyhow::Result<()> {
    check::<irori_types::User>("user")
}

#[test]
fn devices() -> anyhow::Result<()> {
    check::<Device>("device")
}

#[test]
fn entities() -> anyhow::Result<()> {
    check::<Entity>("entity")
}

#[test]
fn entity_states() -> anyhow::Result<()> {
    check::<EntityState>("entity-state")
}

#[test]
fn extension_manifests() -> anyhow::Result<()> {
    check::<ExtensionManifest>("extension-manifest")
}

#[test]
fn device_descriptions() -> anyhow::Result<()> {
    check::<DeviceDescription>("device-description")
}

#[test]
fn entity_descriptions() -> anyhow::Result<()> {
    check::<EntityDescription>("entity-description")
}

#[test]
fn state_reports() -> anyhow::Result<()> {
    check::<StateReport>("state-report")
}

#[test]
fn service_calls() -> anyhow::Result<()> {
    check::<ServiceCall>("service-call")
}

/// Contribution kinds this version doesn't implement are kept, and named in warnings.
#[test]
fn manifest_warnings_name_ignored_contributions() -> anyhow::Result<()> {
    let dir = fixtures_dir().join("extension-manifest/valid");
    let (_, manifest) = load::<ExtensionManifest>(&dir.join("future_kinds_are_ignored.toml"))?;
    let manifest = manifest.map_err(anyhow::Error::msg)?;
    assert_eq!(
        manifest.warnings(),
        [
            "extension `home_overview`: `contributes.dashboard` is not supported by this version of Irori yet; ignoring it",
            "extension `home_overview`: `contributes.theme` is not a contribution kind this version of Irori knows; ignoring it",
        ]
    );
    assert_eq!(
        manifest.protocol_id().map(String::from).as_deref(),
        Some("home_overview")
    );

    let (_, builtin) = load::<ExtensionManifest>(&dir.join("esphome_builtin.toml"))?;
    let builtin = builtin.map_err(anyhow::Error::msg)?;
    assert!(builtin.warnings().is_empty());
    assert!(!builtin.permissions.full_access());

    let (_, terminal) = load::<ExtensionManifest>(&dir.join("terminal_app_full_access.toml"))?;
    let terminal = terminal.map_err(anyhow::Error::msg)?;
    assert!(terminal.permissions.full_access());
    assert_eq!(terminal.protocol_id(), None);
    assert!(terminal.warnings().is_empty());
    assert_eq!(terminal.run_command(), None);

    // An engine: no protocol, one process, and a page in the sidebar. Nothing ignored.
    let (_, engine) = load::<ExtensionManifest>(&dir.join("automations_engine_with_app.toml"))?;
    let engine = engine.map_err(anyhow::Error::msg)?;
    assert!(engine.warnings().is_empty());
    assert!(engine.is_engine());
    assert_eq!(engine.protocol_id(), None);
    assert_eq!(
        engine.run_command().map(|run| run.command.as_str()),
        Some("bin/irori-ext-automations")
    );
    assert_eq!(
        engine.app().map(|app| app.entry.as_str()),
        Some("app/index.html")
    );
    Ok(())
}

/// The plan's schema and the rules `Floorplan::check` enforces have to agree — and where they
/// can't, the disagreement has to be deliberate and written down.
///
/// They are two statements of the same contract: one for editors and generators, one for the
/// config reader. Where the schema is looser than the code, a document passes validation and is
/// then refused on load, which is the worst of both. So every rule is listed here with whether
/// the schema can express it, and the test checks both halves — that the code refuses it, and
/// that the schema's answer is the one claimed. A rule that gains or loses a schema constraint
/// fails here until this list is updated.
///
/// This lives in a test rather than in `fixtures/types/floorplan/invalid/` because that harness
/// asks `serde` to do the refusing, and these documents are well-formed — it is
/// [`irori_types::Floorplan::check`] that turns them down, not deserialization.
#[test]
fn the_plans_schema_refuses_what_the_plan_refuses() -> anyhow::Result<()> {
    let doc = irori_types::schemas()
        .into_iter()
        .find(|doc| doc.name == "floorplan")
        .context("no floorplan schema")?;
    let validator = jsonschema::draft202012::new(doc.schema.as_value())
        .map_err(|e| anyhow::anyhow!("the floorplan schema is not a valid JSON Schema: {e}"))?;

    /// Whether JSON Schema can say this rule, or only Rust can.
    #[derive(Clone, Copy, PartialEq)]
    enum Says {
        Both,
        /// The schema lets it through on purpose: the rule compares two fields, and JSON Schema
        /// has no way to say "no wider than the wall it is in".
        OnlyRust,
    }

    let floor = |level: serde_json::Value| serde_json::json!({"floors": {"ground": level}});
    let cases = [
        (
            "a wall with no thickness",
            Says::Both,
            floor(serde_json::json!({"walls": [
                {"from": [0, 0], "to": [400, 0], "thickness": 0}
            ]})),
        ),
        (
            "a door with no width",
            Says::Both,
            floor(serde_json::json!({"walls": [
                {"from": [0, 0], "to": [400, 0],
                 "openings": [{"kind": "door", "at": 200, "width": 0}]}
            ]})),
        ),
        (
            "a room with two corners",
            Says::Both,
            floor(serde_json::json!({"areas": [
                {"area": "kitchen", "points": [[0, 0], [400, 0]]}
            ]})),
        ),
        (
            "a device facing more than a full turn",
            Says::Both,
            floor(serde_json::json!({"devices": [
                {"device": "demo_mmwave", "at": [0, 0], "facing": 400}
            ]})),
        ),
        (
            "a field of view too narrow to be one",
            Says::Both,
            floor(serde_json::json!({"devices": [
                {"device": "demo_mmwave", "at": [0, 0], "facing": 90, "field_of_view": 5}
            ]})),
        ),
        (
            "a wall that starts and ends in the same place",
            Says::OnlyRust,
            floor(serde_json::json!({"walls": [{"from": [7, 7], "to": [7, 7]}]})),
        ),
        (
            "a door hanging off the end of its wall",
            Says::OnlyRust,
            floor(serde_json::json!({"walls": [
                {"from": [0, 0], "to": [100, 0],
                 "openings": [{"kind": "door", "at": 90, "width": 80}]}
            ]})),
        ),
        (
            "the same device drawn on two floors",
            Says::OnlyRust,
            serde_json::json!({"floors": {
                "ground": {"devices": [{"device": "demo_lamp", "at": [0, 0]}]},
                "upstairs": {"devices": [{"device": "demo_lamp", "at": [0, 0]}]}
            }}),
        ),
        (
            "the same room drawn twice on one floor",
            Says::OnlyRust,
            floor(serde_json::json!({"areas": [
                {"area": "kitchen", "points": [[0, 0], [400, 0], [400, 300]]},
                {"area": "kitchen", "points": [[0, 0], [400, 0], [400, 300]]}
            ]})),
        ),
    ];

    for (what, says, document) in cases {
        let plan: irori_types::Floorplan = serde_json::from_value(document.clone())
            .with_context(|| format!("{what}: it is well-formed, only wrong"))?;
        ensure!(plan.check().is_err(), "{what}: the plan accepted it");
        match says {
            Says::Both => ensure!(
                !validator.is_valid(&document),
                "{what}: the schema accepts what the plan refuses. If JSON Schema really cannot \
                 say this rule, move the case to `Says::OnlyRust` and say why"
            ),
            Says::OnlyRust => ensure!(
                validator.is_valid(&document),
                "{what}: the schema now catches this too — move the case to `Says::Both`"
            ),
        }
    }
    Ok(())
}

/// Every schema has a fixtures folder, and every fixtures folder has a schema.
#[test]
fn every_schema_has_fixtures() -> anyhow::Result<()> {
    let mut expected: Vec<String> = irori_types::schemas()
        .iter()
        .map(|d| d.name.to_owned())
        .collect();
    expected.sort();
    let mut folders: Vec<String> = std::fs::read_dir(fixtures_dir())?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    folders.sort();
    for name in &expected {
        ensure!(
            folders.contains(name),
            "schema {name} has no fixtures/types/{name}/ folder"
        );
    }
    Ok(())
}

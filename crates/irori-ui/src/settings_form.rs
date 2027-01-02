//! A settings form generated from an extension's own JSON Schema (`config_schema`) — the gear
//! icon on its Extensions card. Generic on purpose: this page doesn't know MQTT or Zigbee from
//! any other extension, the same way `crate::waiting` doesn't know what a secret is for.
//!
//! A field opens showing what's already saved, so changing one setting never means retyping the
//! others — and a required field that's already set doesn't look unfilled. Secrets are the
//! exception: they never travel back from the server, so a password field always opens blank and,
//! left alone, keeps whatever it already had. Only fields the user actually touched are sent on submit — a field left exactly as it
//! started (blank, or at its schema default) is omitted, so saving one field never resets the
//! others back to their defaults. A saved field that was emptied is sent as `null`, which takes it
//! out of the settings again.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api;
use crate::settings_entity::{EntityList, EntitySelect, RowsField, Wanted};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub key: String,
    pub label: String,
    /// The schema's own `description` — for a Rust extension, the doc comment on the settings
    /// field, which is where the person who wrote it already explained what it's for.
    help: Option<String>,
    pub kind: FieldKind,
    default: Option<String>,
    required: bool,
    /// Its place among the others: the schema's `x-irori-order`, lowest first. Those without one
    /// come after, by their key.
    order: u64,
    /// Whether this belongs under "Advanced" rather than in the form's own body; see `advanced`.
    advanced: bool,
    /// The section it's drawn in with the others that name the same one: the schema's
    /// `x-irori-group` ("Wi-Fi"). On the settings page a section starts folded.
    group: Option<String>,
    /// The schema marks this `"format": "serial-port"` — offered as a live-updated list of
    /// what's actually plugged into the machine running Irori, alongside the plain text box a
    /// device path always was (which stays typeable: a `tcp://` adapter address, say, is never
    /// something this list would find).
    serial_port: bool,
    /// The schema marks this `"format": "hex"`, like a Thread network's dataset: checked here,
    /// so a bad paste is caught before it's saved and the extension can't start with it.
    hex: bool,
    /// The schema's `x-irori-warn`: what to say while the value starts with something.
    warning: Option<Warning>,
    /// A secret's `x-irori-secret-for`: the setting it belongs to. The server clears the secret
    /// when that setting changes, so the form says so.
    secret_for: Option<String>,
    /// Shown in an empty text box: the schema's first `examples` entry, or for a list how to
    /// separate its entries.
    pub placeholder: Option<String>,
}

/// What a secret tied to a setting needs saying, if anything: the setting's label, what it opened
/// as and what it says now, and whether a value is saved and whether one has been typed.
fn tied_secret_notice(
    label: &str,
    setting: &str,
    opened: &str,
    now: &str,
    saved: bool,
    typed: bool,
) -> Option<String> {
    if typed || now.trim().is_empty() {
        return None;
    }
    if saved && opened.trim() != now.trim() {
        Some(format!(
            "\"{setting}\" changed, so the saved {label} is cleared on save and is not sent to the new value. Enter it again."
        ))
    } else if !saved && !opened.trim().is_empty() {
        Some(format!("Enter the {label} again for this {setting}."))
    } else {
        None
    }
}

/// Whether a blank field stops the form being saved. A saved secret never shows its value, so
/// blank means "keep it".
fn blank_blocks_save(required: bool, is_secret: bool, saved: bool, text: &str) -> bool {
    required && text.trim().is_empty() && !(is_secret && saved)
}

/// Whether emptying a field takes its saved value out. A secret left blank keeps what was saved,
/// and so does a choice put back to "Leave as it is".
fn clears(kind: &FieldKind, saved: bool) -> bool {
    saved && !matches!(kind, FieldKind::Secret | FieldKind::Choice(_))
}

/// A plain warning beside a text field, shown only while its value starts with `starts_with`
/// (ignoring case and leading spaces): an `http://` address, say. Not while it starts with one of
/// `except_starts_with`: an `http://` address on this machine, where nothing crosses the network.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Warning {
    starts_with: String,
    except_starts_with: Vec<String>,
    text: String,
}

impl Warning {
    fn of(field_schema: &serde_json::Value) -> Option<Self> {
        let warn = field_schema.get(WARN)?;
        Some(Self {
            starts_with: warn.get("starts_with")?.as_str()?.to_ascii_lowercase(),
            except_starts_with: warn
                .get("except_starts_with")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_ascii_lowercase)
                .collect(),
            text: warn.get("text")?.as_str()?.to_owned(),
        })
    }

    fn applies_to(&self, value: &str) -> bool {
        let value = value.trim_start().to_ascii_lowercase();
        value.starts_with(&self.starts_with)
            && !self
                .except_starts_with
                .iter()
                .any(|except| value.starts_with(except))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldKind {
    Bool,
    /// Schema `type: "integer"` — parsed and sent as a whole number, not `Number`'s `f64`: a
    /// port or channel field's Rust type (`u16`, `u8`, …) refuses a JSON float, even one with a
    /// trailing `.0`.
    Integer,
    Number,
    Text,
    Secret,
    /// A fixed set of values, from the schema's `enum` — a list to pick from, not a text box
    /// where a typo becomes a settings error nobody can read.
    Choice(Vec<String>),
    /// A list of strings (`type: "array"` of strings), such as `known_hosts`: one text box,
    /// entries separated by commas, sent as a JSON array.
    List,
    /// `"format": "date"`: a day, as `2027-01-31`.
    Date,
    /// `"format": "entity"`: one entity of the home, chosen from a list.
    Entity(Wanted),
    /// A list of those. Its text is a JSON array of entity ids.
    Entities(Wanted),
    /// A list of flat objects: rows, each with these fields. Its text is a JSON array with each
    /// cell as text.
    Rows(Vec<Field>),
}

/// The schema keyword that puts a field in a section with others: `"x-irori-group": "Wi-Fi"`.
const GROUP: &str = "x-irori-group";
const ORDER: &str = "x-irori-order";
const WARN: &str = "x-irori-warn";
const SECRET_FOR: &str = "x-irori-secret-for";

/// One row of a form: the field, what's in it, whether it was changed, and whether it has a value
/// saved (for a secret, which never comes back, whether one is saved at all).
#[derive(Debug, Clone)]
struct Row {
    field: Field,
    value: RwSignal<String>,
    touched: RwSignal<bool>,
    /// A signal, since saving from the add-device form saves it without the form being made again.
    saved: RwSignal<bool>,
    /// For a secret tied to a setting: that setting's label, its value now, and what it opened as.
    tied: Option<(String, RwSignal<String>, String)>,
}

impl Row {
    /// What's saved, else the schema's default, else blank. A field that shows what it already
    /// holds is the difference between editing settings and re-entering them.
    fn new(
        field: Field,
        current: &serde_json::Map<String, serde_json::Value>,
        secrets_set: &[String],
    ) -> Self {
        let saved = if field.kind == FieldKind::Secret {
            secrets_set.contains(&field.key)
        } else {
            current
                .get(&field.key)
                .is_some_and(|value| !value.is_null() && value != &serde_json::Value::Bool(false))
        };
        let initial = current_value(current, &field)
            .or_else(|| field.default.clone())
            .unwrap_or_default();
        Self {
            field,
            value: RwSignal::new(initial),
            touched: RwSignal::new(false),
            saved: RwSignal::new(saved),
            tied: None,
        }
    }

    fn view(&self) -> AnyView {
        field_row(
            self.field.clone(),
            self.value,
            self.touched,
            self.saved,
            self.tied.clone(),
        )
        .into_any()
    }
}

/// How a section starts out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opening {
    /// Folded: the settings page, where a person looks for the one section they came for.
    Folded,
    /// Open while nothing in it is saved: a form that asks for exactly these fields (adding a
    /// device over Bluetooth asks for the Wi-Fi network).
    UntilSaved,
}

/// Rows in order, then each section's in a fold of its own, in the order they first appear.
fn rows_view(rows: &[Row], opening: Opening) -> impl IntoView + use<> {
    let mut sections: Vec<(String, Vec<Row>)> = Vec::new();
    for row in rows {
        if let Some(name) = &row.field.group {
            match sections.iter_mut().find(|(section, _)| section == name) {
                Some((_, members)) => members.push(row.clone()),
                None => sections.push((name.clone(), vec![row.clone()])),
            }
        }
    }
    view! {
        {rows
            .iter()
            .filter(|row| row.field.group.is_none())
            .map(Row::view)
            .collect_view()}
        {sections
            .into_iter()
            .map(|(name, members)| group_view(name, members, opening))
            .collect_view()}
    }
}

/// One section: what to turn on first, then what to type, then its secrets ("Wi-Fi network",
/// then its password). Folded, it says in a word what it holds.
fn group_view(name: String, mut members: Vec<Row>, opening: Opening) -> impl IntoView {
    // An order the schema gives stands.
    if members.iter().all(|row| row.field.order == u64::MAX) {
        members.sort_by_key(|row| match row.field.kind {
            FieldKind::Bool => 0,
            FieldKind::Secret => 2,
            _ => 1,
        });
    }
    let set = members.iter().any(|row| row.saved.get_untracked());
    let open = RwSignal::new(opening == Opening::UntilSaved && !set);
    let status = {
        let members = members.clone();
        move || {
            let words = group_status(&members);
            let quiet = words == "Not set" || words == "Off";
            view! { <span class:set=!quiet>{words}</span> }
        }
    };
    let body = view! {
        <div class="settings-group-body">{members.iter().map(Row::view).collect_view()}</div>
    }
    .into_any();
    view! {
        <div class="settings-group">
            {crate::fold::fold(
                None,
                crate::fold::Head {
                    icon: None,
                    title: view! { {name} }.into_any(),
                    state: Some(status.into_any()),
                    actions: None,
                },
                open.into(),
                move || open.update(|open| *open = !*open),
                body,
            )}
        </div>
    }
}

/// A section's state in a word, as its rows now stand: a switch says On or Off, otherwise the
/// first thing typed in it, else that a secret is saved.
fn group_status(members: &[Row]) -> String {
    // A switch among chosen entities is a detail of one of them, not what the section is about.
    let chosen = |row: &Row| {
        matches!(
            row.field.kind,
            FieldKind::Entity(_) | FieldKind::Entities(_) | FieldKind::Rows(_)
        )
    };
    let switch = members
        .iter()
        .find(|row| row.field.kind == FieldKind::Bool)
        .filter(|_| !members.iter().any(chosen));
    if let Some(switch) = switch {
        return if switch.value.get() == "true" {
            "On"
        } else {
            "Off"
        }
        .to_owned();
    }
    let typed = members.iter().find_map(|row| {
        let text = row.value.get();
        (row.field.kind != FieldKind::Secret && !text.trim().is_empty()).then_some(text)
    });
    if let Some(text) = typed {
        // An entity's id or a list of them says little in a word.
        let several = members.iter().any(|row| {
            matches!(
                row.field.kind,
                FieldKind::Entity(_) | FieldKind::Entities(_)
            )
        });
        let rows = members
            .iter()
            .any(|row| matches!(row.field.kind, FieldKind::Rows(_)));
        return if several || rows {
            "Set".to_owned()
        } else {
            text
        };
    }
    let secrets = || {
        members
            .iter()
            .filter(|row| row.field.kind == FieldKind::Secret)
    };
    if secrets().any(|row| !row.value.get().is_empty()) {
        return "Entered".to_owned();
    }
    if secrets().any(|row| row.saved.get()) {
        return "Saved".to_owned();
    }
    "Not set".to_owned()
}

/// One field per schema property, required ones first, then in the order the schema gives.
fn fields_from_schema(schema: &serde_json::Value) -> Vec<Field> {
    fields_from_schema_in(schema, schema)
}

/// The same for an object inside `root`, which is where a `$ref` in it is looked up.
fn fields_from_schema_in(schema: &serde_json::Value, root: &serde_json::Value) -> Vec<Field> {
    let Some(properties) = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
    else {
        return Vec::new();
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(serde_json::Value::as_array)
        .map(|items| items.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    let mut fields: Vec<Field> = properties
        .iter()
        .map(|(key, field_schema)| {
            let kind = classify(field_schema, root);
            Field {
                // The schema's own `title` when it has one ("Wi-Fi network"), else the key.
                label: field_schema
                    .get("title")
                    .and_then(serde_json::Value::as_str)
                    .map_or_else(|| label_from_key(key), str::to_owned),
                help: help_text(field_schema),
                // A secret is never folded away, however optional the schema says it is: a
                // credential is usually the reason someone opened this form at all.
                advanced: kind != FieldKind::Secret && advanced(field_schema),
                group: field_schema
                    .get(GROUP)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                default: default_value(field_schema),
                warning: Warning::of(field_schema),
                secret_for: field_schema
                    .get(SECRET_FOR)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                required: required.contains(&key.as_str()),
                order: field_schema
                    .get(ORDER)
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(u64::MAX),
                placeholder: placeholder(field_schema, &kind),
                serial_port: field_schema
                    .get("format")
                    .and_then(serde_json::Value::as_str)
                    == Some("serial-port"),
                hex: field_schema
                    .get("format")
                    .and_then(serde_json::Value::as_str)
                    == Some("hex"),
                kind,
                key: key.clone(),
            }
        })
        .collect();
    fields.sort_by(|a, b| (!a.required, a.order, &a.key).cmp(&(!b.required, b.order, &b.key)));
    fields
}

/// Whether a field belongs under "Advanced": one that accepts `null`, which in schemars' output
/// means an `Option<T>` with no default — the extension works without it and decides for itself
/// what to do when it's unset. Anything else is either required or has a default worth showing.
///
/// This is what keeps a form's first screen to the handful of settings that actually need
/// answering: for Zigbee, the dongle's port and kind, rather than the PAN id and which
/// Zigbee2MQTT release to pin.
fn advanced(field_schema: &serde_json::Value) -> bool {
    let nullable = |value: &serde_json::Value| match value.get("type") {
        Some(serde_json::Value::String(name)) => name == "null",
        Some(serde_json::Value::Array(names)) => names
            .iter()
            .filter_map(serde_json::Value::as_str)
            .any(|name| name == "null"),
        _ => false,
    };
    if nullable(field_schema) {
        return true;
    }
    ["anyOf", "oneOf"].into_iter().any(|combinator| {
        field_schema
            .get(combinator)
            .and_then(serde_json::Value::as_array)
            .is_some_and(|branches| branches.iter().any(nullable))
    })
}

/// A schema `description` as one line: doc comments wrap, and the wrapping isn't meaningful.
fn help_text(field_schema: &serde_json::Value) -> Option<String> {
    let text = field_schema.get("description")?.as_str()?;
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!joined.is_empty()).then_some(joined)
}

/// A piece of the guide at the top of a form.
#[derive(Debug, Clone, PartialEq)]
enum GuidePiece {
    Text(String),
    /// Written `<https://…>` in the schema. Nothing else becomes a link, so an example address
    /// in the prose stays an example.
    Link(String),
}

/// The schema's own top-level `description`, as paragraphs: what someone new has to do before
/// they can fill the form in. A blank line separates paragraphs; other wrapping means nothing.
fn guide_from_schema(schema: &serde_json::Value) -> Vec<Vec<GuidePiece>> {
    let Some(text) = schema.get("description").and_then(|text| text.as_str()) else {
        return Vec::new();
    };
    text.split("\n\n")
        .map(|paragraph| paragraph.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|paragraph| !paragraph.is_empty())
        .map(|paragraph| {
            let mut pieces = Vec::new();
            let mut rest = paragraph.as_str();
            while let Some(start) = rest.find("<https://")
                && let Some(length) = rest[start..].find('>')
            {
                if start > 0 {
                    pieces.push(GuidePiece::Text(rest[..start].to_owned()));
                }
                pieces.push(GuidePiece::Link(rest[start + 1..start + length].to_owned()));
                rest = &rest[start + length + 1..];
            }
            if !rest.is_empty() {
                pieces.push(GuidePiece::Text(rest.to_owned()));
            }
            pieces
        })
        .collect()
}

fn guide_view(paragraphs: Vec<Vec<GuidePiece>>) -> impl IntoView {
    (!paragraphs.is_empty()).then(|| {
        let paragraphs = paragraphs
            .into_iter()
            .map(|pieces| {
                let pieces = pieces
                    .into_iter()
                    .map(|piece| match piece {
                        GuidePiece::Text(text) => text.into_any(),
                        GuidePiece::Link(url) => view! {
                            <a href=url.clone() target="_blank" rel="noopener noreferrer">{url.clone()}</a>
                        }
                        .into_any(),
                    })
                    .collect_view();
                view! { <p>{pieces}</p> }
            })
            .collect_view();
        view! { <div class="settings-intro">{paragraphs}</div> }
    })
}

fn label_from_key(key: &str) -> String {
    let mut label = key.replace('_', " ");
    if let Some(first) = label.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    label
}

/// Whether a settings schema has any secret (`writeOnly`) field: an account's token, say.
pub fn has_secrets(schema: &serde_json::Value) -> bool {
    schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|fields| {
            fields
                .values()
                .any(|field| matches!(classify(field, schema), FieldKind::Secret))
        })
}

/// Resolves `$ref`/`anyOf`'s non-null branch to find the real type — schemars' shape for
/// `Option<Secret>` is `{"anyOf": [{"$ref": "#/$defs/Secret"}, {"type": "null"}]}`.
fn classify(field_schema: &serde_json::Value, root: &serde_json::Value) -> FieldKind {
    if let Some(resolved) = resolve_ref(field_schema, root) {
        return classify(resolved, root);
    }
    if field_schema
        .get("writeOnly")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        return FieldKind::Secret;
    }
    if let Some(choices) = field_schema
        .get("enum")
        .and_then(serde_json::Value::as_array)
    {
        let choices: Vec<String> = choices
            .iter()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect();
        if !choices.is_empty() {
            return FieldKind::Choice(choices);
        }
    }
    for combinator in ["anyOf", "oneOf"] {
        if let Some(branches) = field_schema
            .get(combinator)
            .and_then(serde_json::Value::as_array)
        {
            for branch in branches {
                if branch.get("type").and_then(serde_json::Value::as_str) == Some("null") {
                    continue;
                }
                return classify(branch, root);
            }
        }
    }
    let format = |schema: &serde_json::Value, name: &str| {
        schema.get("format").and_then(serde_json::Value::as_str) == Some(name)
    };
    if format(field_schema, "entity") {
        return FieldKind::Entity(Wanted::of(field_schema));
    }
    if format(field_schema, "date") {
        return FieldKind::Date;
    }
    if let Some(items) = field_schema.get("items") {
        let items = resolve_ref(items, root).unwrap_or(items);
        if format(items, "entity") {
            return FieldKind::Entities(Wanted::of(items));
        }
        // Rows of plain values. Anything deeper has no form here, as before.
        if items.get("properties").is_some() {
            let mut columns = fields_from_schema_in(items, root);
            columns.sort_by(|a, b| (a.order, &a.key).cmp(&(b.order, &b.key)));
            let flat = columns.iter().all(|column| {
                !matches!(
                    column.kind,
                    FieldKind::List
                        | FieldKind::Entities(_)
                        | FieldKind::Rows(_)
                        | FieldKind::Secret
                )
            });
            if flat {
                return FieldKind::Rows(columns);
            }
        }
    }
    if is_string_list(field_schema) {
        return FieldKind::List;
    }
    let type_name = match field_schema.get("type") {
        Some(serde_json::Value::String(s)) => Some(s.as_str()),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(serde_json::Value::as_str)
            .find(|t| *t != "null"),
        _ => None,
    };
    match type_name {
        Some("boolean") => FieldKind::Bool,
        Some("integer") => FieldKind::Integer,
        Some("number") => FieldKind::Number,
        _ => FieldKind::Text,
    }
}

/// `type: "array"` (or `["array", "null"]`) whose items are strings.
fn is_string_list(field_schema: &serde_json::Value) -> bool {
    let is_array = match field_schema.get("type") {
        Some(serde_json::Value::String(s)) => s == "array",
        Some(serde_json::Value::Array(items)) => items.iter().any(|t| t == "array"),
        _ => false,
    };
    is_array
        && field_schema
            .get("items")
            .and_then(|items| items.get("type"))
            .and_then(serde_json::Value::as_str)
            == Some("string")
}

/// The text an empty box shows: the schema's first example, a list's entries joined by commas.
fn placeholder(field_schema: &serde_json::Value, kind: &FieldKind) -> Option<String> {
    let example = field_schema
        .get("examples")
        .and_then(serde_json::Value::as_array)
        .and_then(|examples| examples.first())
        .and_then(|example| match example {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            serde_json::Value::Array(items) => Some(join_list(items)),
            _ => None,
        });
    match (example, kind) {
        (Some(example), FieldKind::List) => Some(format!("Comma-separated, e.g. {example}")),
        (Some(example), _) => Some(format!("e.g. {example}")),
        (None, FieldKind::List) => Some("Comma-separated".to_owned()),
        (None, _) => None,
    }
}

/// A list's strings as one line: `a, b, c`.
fn join_list(items: &[serde_json::Value]) -> String {
    items
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn resolve_ref<'a>(
    field_schema: &serde_json::Value,
    root: &'a serde_json::Value,
) -> Option<&'a serde_json::Value> {
    let reference = field_schema.get("$ref")?.as_str()?;
    reference
        .strip_prefix("#/$defs/")
        .and_then(|name| root.get("$defs")?.get(name))
}

/// What a row sends, from its text: `parse_field`, after a hex field is checked and the spaces
/// and line breaks a paste brings with it are taken out.
fn parse_row(field: &Field, text: &str) -> Result<serde_json::Value, String> {
    if field.hex {
        let hex: String = text.split_whitespace().collect();
        if !hex.len().is_multiple_of(2) || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("should be hex: pairs of 0-9 and a-f, like 0e08000000…".to_owned());
        }
        return parse_field(&field.kind, &hex);
    }
    parse_field(&field.kind, text)
}

/// Parses one field's raw text into the JSON value to submit — honoring the schema's
/// integer/number distinction, since a schema `"type": "integer"` field (a port, a channel) has
/// a Rust settings type like `u16`/`u8` that refuses a JSON float, even one with a trailing
/// `.0`: `Integer` parses and emits a whole number, not `Number`'s `f64`.
fn parse_field(kind: &FieldKind, text: &str) -> Result<serde_json::Value, String> {
    match kind {
        FieldKind::Bool => Ok(serde_json::Value::Bool(text == "true")),
        FieldKind::Integer => text
            .trim()
            .parse::<i64>()
            .map(|n| serde_json::json!(n))
            .map_err(|_| "needs a whole number".to_owned()),
        FieldKind::Number => text
            .trim()
            .parse::<f64>()
            .map(|n| serde_json::json!(n))
            .map_err(|_| "needs a number".to_owned()),
        FieldKind::Text
        | FieldKind::Secret
        | FieldKind::Choice(_)
        | FieldKind::Date
        | FieldKind::Entity(_) => Ok(serde_json::Value::String(text.to_owned())),
        FieldKind::Entities(_) => {
            serde_json::from_str(text).map_err(|_| "could not be read".to_owned())
        }
        FieldKind::Rows(columns) => parse_rows(columns, text),
        // Commas or line breaks separate entries; blanks between them are dropped.
        FieldKind::List => Ok(serde_json::Value::Array(
            text.split([',', '\n'])
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(|entry| serde_json::Value::String(entry.to_owned()))
                .collect(),
        )),
    }
}

/// Rows as they are sent: each cell as its column's type, and a blank one left out. A row with
/// nothing in it is dropped.
fn parse_rows(columns: &[Field], text: &str) -> Result<serde_json::Value, String> {
    let mut rows = Vec::new();
    for (n, cells) in crate::settings_entity::rows_in(text).iter().enumerate() {
        if cells.is_empty() {
            continue;
        }
        let mut row = serde_json::Map::new();
        for column in columns {
            match cells.get(&column.key) {
                Some(text) => {
                    let value = parse_row(column, text)
                        .map_err(|why| format!("row {}: \"{}\" {why}", n + 1, column.label))?;
                    row.insert(column.key.clone(), value);
                }
                None if column.required => {
                    return Err(format!("row {}: \"{}\" is required", n + 1, column.label));
                }
                None => {}
            }
        }
        rows.push(serde_json::Value::Object(row));
    }
    Ok(serde_json::Value::Array(rows))
}

fn default_value(field_schema: &serde_json::Value) -> Option<String> {
    match field_schema.get("default")? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(items) => Some(join_list(items)),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// One saved setting as the form's own text, or `None` when it isn't set.
///
/// A secret is never here — the server doesn't send them back — so a password field stays blank
/// and untouched, which still means "leave it as it is" on save.
fn current_value(
    current: &serde_json::Map<String, serde_json::Value>,
    field: &Field,
) -> Option<String> {
    if field.kind == FieldKind::Secret {
        return None;
    }
    match current.get(&field.key)? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Array(items) => match &field.kind {
            FieldKind::List => Some(join_list(items)),
            FieldKind::Entities(_) if !items.is_empty() => serde_json::to_string(items).ok(),
            FieldKind::Rows(_) => Some(crate::settings_entity::rows_as_text(items)),
            _ => None,
        },
        // Null is how a setting says "unset"; anything else has no text box shape.
        _ => None,
    }
}

/// Some of an extension's settings as rows in a form that isn't the settings form: an action's
/// way that changes them on the way through, like Matter's Bluetooth and Wi-Fi for a new device.
/// Drawn and read the same as the settings form's own rows, prefilled the same way.
#[derive(Debug, Clone)]
pub struct SettingRows(Vec<Row>);

impl SettingRows {
    /// A row for each of `keys` the schema has, in the order given. `secrets_set`: the secrets
    /// that have a value saved, by name.
    pub fn new(
        schema: &serde_json::Value,
        current: &serde_json::Map<String, serde_json::Value>,
        secrets_set: &[String],
        keys: &[String],
    ) -> Self {
        let mut fields = fields_from_schema(schema);
        let rows = keys
            .iter()
            .filter_map(|key| {
                let at = fields.iter().position(|field| &field.key == key)?;
                Some(Row::new(fields.remove(at), current, secrets_set))
            })
            .collect();
        Self(rows)
    }

    /// The rows for `keys`, in that order, in their sections.
    pub fn view(&self, keys: &[String]) -> impl IntoView + use<> {
        let rows: Vec<Row> = keys
            .iter()
            .filter_map(|key| self.0.iter().find(|row| &row.field.key == key))
            .cloned()
            .collect();
        rows_view(&rows, Opening::UntilSaved)
    }

    /// What was changed among `keys`, ready to send; a changed row that's blank is left out, as
    /// in the settings form. Says which row is wrong when one doesn't parse.
    pub fn changed(
        &self,
        keys: &[String],
    ) -> Result<serde_json::Map<String, serde_json::Value>, String> {
        let mut changed = serde_json::Map::new();
        for Row {
            field,
            value,
            touched,
            ..
        } in &self.0
        {
            if !keys.contains(&field.key) || !touched.get_untracked() {
                continue;
            }
            let text = value.get_untracked();
            if text.trim().is_empty() {
                continue;
            }
            let parsed =
                parse_row(field, &text).map_err(|why| format!("\"{}\" {why}", field.label))?;
            changed.insert(field.key.clone(), parsed);
        }
        Ok(changed)
    }

    /// After they were saved: nothing is changed any more, what was filled in is saved, and a
    /// secret goes back to blank, which keeps what was saved.
    pub fn saved(&self) {
        for Row {
            field,
            value,
            touched,
            saved,
            ..
        } in &self.0
        {
            if touched.get_untracked() && !value.get_untracked().trim().is_empty() {
                saved.set(true);
            }
            touched.set(false);
            if field.kind == FieldKind::Secret {
                value.set(String::new());
            }
        }
    }
}

/// A form generated from `schema`; `on_close` fires after a successful save, and on Cancel.
#[component]
pub fn SettingsForm(
    id: String,
    schema: serde_json::Value,
    /// What the extension is configured with now, secrets excluded — see `current_value`.
    current: serde_json::Map<String, serde_json::Value>,
    /// The secrets that have a value saved, by name only.
    #[prop(optional)]
    secrets_set: Vec<String>,
    #[prop(into)] on_close: Callback<()>,
    /// What a save does instead of `on_close`, where the form is one step of more.
    #[prop(optional, into)]
    on_saved: Option<Callback<()>>,
    /// Leaves out the guide at its top, for someone who is set up already.
    #[prop(optional)]
    no_guide: bool,
) -> impl IntoView {
    let guide = if no_guide {
        Vec::new()
    } else {
        guide_from_schema(&schema)
    };
    let mut rows: Vec<Row> = fields_from_schema(&schema)
        .into_iter()
        .map(|field| Row::new(field, &current, &secrets_set))
        .collect();
    let ties: Vec<Option<(String, RwSignal<String>, String)>> = rows
        .iter()
        .map(|row| {
            let setting = row.field.secret_for.as_ref()?;
            let tied = rows.iter().find(|other| other.field.key == *setting)?;
            Some((
                tied.field.label.clone(),
                tied.value,
                tied.value.get_untracked(),
            ))
        })
        .collect();
    for (row, tie) in rows.iter_mut().zip(ties) {
        row.tied = tie;
    }
    let saving = RwSignal::new(false);
    let trouble = RwSignal::new(None::<String>);

    let submit = {
        let rows = rows.clone();
        move |ev: leptos::ev::SubmitEvent| {
            ev.prevent_default();
            // Checked before anything is sent, and regardless of `touched`: a required field
            // left blank must refuse the save, not silently omit the key and report success —
            // the extension would stay unconfigured with no sign anything went wrong.
            for Row {
                field,
                value,
                saved,
                ..
            } in &rows
            {
                let is_secret = field.kind == FieldKind::Secret;
                if blank_blocks_save(
                    field.required,
                    is_secret,
                    saved.get_untracked(),
                    &value.get_untracked(),
                ) {
                    trouble.set(Some(format!("\"{}\" is required", field.label)));
                    return;
                }
            }
            let mut body = serde_json::Map::new();
            for Row {
                field,
                value,
                touched,
                saved,
                ..
            } in &rows
            {
                if !touched.get_untracked() {
                    continue;
                }
                let text = value.get_untracked();
                if text.trim().is_empty() {
                    if clears(&field.kind, saved.get_untracked()) {
                        body.insert(field.key.clone(), serde_json::Value::Null);
                    }
                    continue;
                }
                let parsed = match parse_row(field, &text) {
                    Ok(value) => value,
                    Err(why) => {
                        trouble.set(Some(format!("\"{}\" {why}", field.label)));
                        return;
                    }
                };
                body.insert(field.key.clone(), parsed);
            }
            let id = id.clone();
            saving.set(true);
            spawn_local(async move {
                match api::set_extension_settings(&id, &body).await {
                    Ok(()) => {
                        trouble.set(None);
                        saving.set(false);
                        on_saved.unwrap_or(on_close).run(());
                        return;
                    }
                    Err(why) => trouble.set(Some(why)),
                }
                saving.set(false);
            });
        }
    };

    // A field in a section is drawn in it, however optional: the section is what folds it.
    let (plain, folded): (Vec<Row>, Vec<Row>) = rows
        .clone()
        .into_iter()
        .partition(|row| row.field.group.is_some() || !row.field.advanced);

    view! {
        <form class="settings-form" on:submit=submit>
            {guide_view(guide)}
            {move || trouble.get().map(|why| view! { <p class="banner">{why}</p> })}
            {rows_view(&plain, Opening::Folded)}
            // Settings the extension is happy to decide for itself, out of the way of the ones
            // that actually need answering — a Zigbee dongle's port has to be given; which
            // Zigbee2MQTT release to pin to is a thing almost nobody ever sets.
            {(!folded.is_empty())
                .then(|| {
                    let open = RwSignal::new(false);
                    let body = view! {
                        <div class="settings-group-body">
                            <p class="muted small">
                                "All fields have default values. Leave a field blank to use its "
                                "default."
                            </p>
                            {folded.iter().map(Row::view).collect_view()}
                        </div>
                    }
                    .into_any();
                    view! {
                        <div class="settings-group settings-advanced">
                            {crate::fold::fold(
                                None,
                                crate::fold::Head {
                                    icon: None,
                                    title: view! { "Advanced" }.into_any(),
                                    state: None,
                                    actions: None,
                                },
                                open.into(),
                                move || open.update(|open| *open = !*open),
                                body,
                            )}
                        </div>
                    }
                })}
            <div class="settings-form-actions">
                <button type="submit" class="add" disabled=move || saving.get()>
                    {move || if saving.get() { "Saving…" } else { "Save" }}
                </button>
                <button type="button" on:click=move |_| on_close.run(())>
                    "Cancel"
                </button>
            </div>
        </form>
    }
}

/// What the schema says this field is for, under its own input — a line of prose rather than a
/// `title=` tooltip, which a phone has no way to show at all.
fn help(field: &Field) -> Option<impl IntoView + use<>> {
    field
        .help
        .clone()
        .map(|text| view! { <span class="settings-help">{text}</span> })
}

fn field_row(
    field: Field,
    value: RwSignal<String>,
    touched: RwSignal<bool>,
    saved: RwSignal<bool>,
    tied: Option<(String, RwSignal<String>, String)>,
) -> impl IntoView {
    let label = field.label.clone();
    let required = field
        .required
        .then(|| view! { <span class="settings-required">"Required"</span> });
    let note = help(&field);
    match field.kind.clone() {
        FieldKind::Bool => {
            // Irori's own switch, not the browser's checkbox. A button, so inside a form it
            // has to say it isn't the one that submits it. Its label flips it too, as a
            // checkbox's would; its help doesn't, so selecting that text leaves it alone.
            let flip = move || {
                value.update(|on| *on = if on == "true" { "false" } else { "true" }.to_owned());
                touched.set(true);
            };
            let name = label.clone();
            view! {
                <div class="settings-field settings-field-toggle">
                    <span class="settings-toggle-words">
                        <span class="settings-toggle-label" on:click=move |_| flip()>
                            {label}{required}
                        </span>
                        {note}
                    </span>
                    <button
                        type="button"
                        class="toggle"
                        aria-label=name
                        aria-pressed=move || (value.get() == "true").to_string()
                        on:click=move |_| flip()
                    >
                        <span class="knob"></span>
                    </button>
                </div>
            }
            .into_any()
        }
        FieldKind::Secret => {
            let own_label = label.clone();
            let notice = move || {
                let (setting, now, opened) = tied.clone()?;
                let text = tied_secret_notice(
                    &own_label,
                    &setting,
                    &opened,
                    &now.get(),
                    saved.get(),
                    !value.get().trim().is_empty(),
                )?;
                Some(view! { <span class="settings-warning" role="status">{text}</span> })
            };
            view! {
                <label class="settings-field">
                    <span>{label}{required}</span>
                    <input
                        type="password"
                        autocomplete="off"
                        spellcheck="false"
                        placeholder=move || saved.get().then_some("Saved. Leave blank to keep it.")
                        prop:value=value
                        on:input:target=move |ev| {
                            value.set(ev.target().value());
                            touched.set(true);
                        }
                    />
                    {notice}
                    {note}
                </label>
            }
            .into_any()
        }
        FieldKind::Integer => view! {
            <label class="settings-field">
                <span>{label}{required}</span>
                <input
                    type="number"
                    step="1"
                    prop:value=value
                    on:input:target=move |ev| {
                        value.set(ev.target().value());
                        touched.set(true);
                    }
                />
                {note}
            </label>
        }
        .into_any(),
        FieldKind::Number => view! {
            <label class="settings-field">
                <span>{label}{required}</span>
                <input
                    type="number"
                    step="any"
                    prop:value=value
                    on:input:target=move |ev| {
                        value.set(ev.target().value());
                        touched.set(true);
                    }
                />
                {note}
            </label>
        }
        .into_any(),
        FieldKind::Choice(choices) => {
            // Nothing picked yet means "don't send this key at all", so the extension's own
            // default stands — which is not the same as the first value in the list. A required
            // field has no such button: nothing is pressed until one of the real choices is.
            let required_field = field.required;
            let mut options = Vec::new();
            if !required_field {
                options.push((String::new(), "Leave as it is".to_owned()));
            }
            options.extend(choices.into_iter().map(|choice| (choice.clone(), choice)));
            let group = label.clone();
            view! {
                <div class="settings-field">
                    <span>{label}{required}</span>
                    {crate::choices::choices(
                        group,
                        options,
                        move || {
                            let current = value.get();
                            if current.is_empty() {
                                (!required_field).then(String::new)
                            } else {
                                Some(current)
                            }
                        },
                        || false,
                        move |picked| {
                            value.set(picked);
                            touched.set(true);
                        },
                    )}
                    {note}
                </div>
            }
            .into_any()
        }
        FieldKind::Date => view! {
            <label class="settings-field">
                <span>{label}{required}</span>
                <input
                    type="date"
                    prop:value=value
                    on:input:target=move |ev| {
                        value.set(ev.target().value());
                        touched.set(true);
                    }
                />
                {note}
            </label>
        }
        .into_any(),
        FieldKind::Entity(wanted) => view! {
            <label class="settings-field">
                <span>{label.clone()}{required}</span>
                <EntitySelect
                    wanted=wanted
                    name=label
                    value=value
                    on_pick=move |picked| {
                        value.set(picked);
                        touched.set(true);
                    }
                />
                {note}
            </label>
        }
        .into_any(),
        FieldKind::Entities(wanted) => view! {
            <div class="settings-field">
                <span>{label.clone()}{required}</span>
                <EntityList name=label wanted=wanted value=value touched=touched />
                {note}
            </div>
        }
        .into_any(),
        FieldKind::Rows(columns) => view! {
            <div class="settings-field">
                <span>{label.clone()}{required}</span>
                {note}
                <RowsField name=label columns=columns value=value touched=touched />
            </div>
        }
        .into_any(),
        FieldKind::Text if field.serial_port => view! {
            <SerialPortField label=label required=required value=value touched=touched note=note key=field.key.clone() />
        }
        .into_any(),
        FieldKind::Text | FieldKind::List => {
            let placeholder = field.placeholder.clone().unwrap_or_default();
            let warning = field.warning.clone();
            let warned = move || {
                let warning = warning.clone()?;
                value.with(|text| warning.applies_to(text)).then(|| {
                    view! { <span class="settings-warning" role="status">{warning.text}</span> }
                })
            };
            view! {
                <label class="settings-field">
                    <span>{label}{required}</span>
                    <input
                        type="text"
                        placeholder=placeholder
                        prop:value=value
                        on:input:target=move |ev| {
                            value.set(ev.target().value());
                            touched.set(true);
                        }
                    />
                    {warned}
                    {note}
                </label>
            }
            .into_any()
        }
    }
}

/// A text field for a `serial_port`-formatted setting: the plain text box every `Text` field
/// gets, plus a `<datalist>` of what's actually plugged into the machine running Irori right
/// now, refreshed every couple of seconds so plugging the dongle in while this form is open
/// updates the suggestions without reopening it. Still a text box underneath — nothing here
/// stops typing a path (or a `tcp://` address) the list doesn't happen to show.
#[component]
fn SerialPortField(
    label: String,
    required: Option<impl IntoView + 'static>,
    value: RwSignal<String>,
    touched: RwSignal<bool>,
    note: Option<impl IntoView + 'static>,
    key: String,
) -> impl IntoView {
    let ports = RwSignal::new(Vec::<String>::new());
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let stop = stop.clone();
        spawn_local(async move {
            loop {
                if let Ok(found) = api::fetch_serial_ports().await {
                    ports.set(found);
                }
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                gloo_timers::future::sleep(std::time::Duration::from_secs(2)).await;
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
            }
        });
    }
    on_cleanup(move || stop.store(true, std::sync::atomic::Ordering::Relaxed));

    // Unique per field, in case a schema ever has more than one serial-port field open at once.
    let list_id = format!("serial-ports-{key}");
    view! {
        <label class="settings-field">
            <span>{label}{required}</span>
            <input
                type="text"
                list=list_id.clone()
                prop:value=value
                on:input:target=move |ev| {
                    value.set(ev.target().value());
                    touched.set(true);
                }
            />
            <datalist id=list_id>
                {move || {
                    ports
                        .get()
                        .into_iter()
                        .map(|port| view! { <option value=port></option> })
                        .collect_view()
                }}
            </datalist>
            {note}
        </label>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Entities, a list of them, a date and rows each get a field of their own, in the schema's
    /// order, and what is saved comes back as it was sent.
    #[test]
    fn entities_and_rows_are_read_shown_and_sent() {
        let schema = serde_json::json!({
            "$defs": {"Price": {
                "type": "object", "required": ["kind", "price"],
                "properties": {
                    "price": {"type": "number", "x-irori-order": 2},
                    "kind": {"enum": ["import", "export"], "x-irori-order": 1},
                    "from": {"type": "string", "format": "date", "x-irori-order": 3},
                    "start": {"type": "integer", "x-irori-order": 4},
                },
            }},
            "properties": {
                "a_list": {"type": "array", "x-irori-order": 3,
                    "items": {"type": "string", "format": "entity"}},
                "b_one": {"type": "string", "format": "entity", "x-irori-order": 2},
                "c_rows": {"type": "array", "x-irori-order": 1, "items": {"$ref": "#/$defs/Price"}},
                "deep": {"type": "array", "items": {"properties": {"x": {"type": "array",
                    "items": {"type": "string"}}}}},
            },
        });
        let fields = fields_from_schema(&schema);
        let keys: Vec<&str> = fields.iter().map(|field| field.key.as_str()).collect();
        assert_eq!(keys, ["c_rows", "b_one", "a_list", "deep"]);
        assert!(matches!(fields[1].kind, FieldKind::Entity(_)));
        assert!(matches!(fields[2].kind, FieldKind::Entities(_)));
        assert_eq!(fields[3].kind, FieldKind::Text, "no form for lists in rows");
        let FieldKind::Rows(columns) = &fields[0].kind else {
            panic!("rows, not {:?}", fields[0].kind);
        };
        let keys: Vec<&str> = columns.iter().map(|column| column.key.as_str()).collect();
        assert_eq!(keys, ["kind", "price", "from", "start"]);

        let saved = serde_json::json!({
            "a_list": ["sensor.a", "sensor.b"],
            "c_rows": [{"kind": "import", "price": 36.5, "from": "2026-01-01", "start": 23},
                       {"kind": "export", "price": 16.0}],
        });
        let current = saved.as_object().cloned().unwrap_or_default();
        for field in [&fields[0], &fields[2]] {
            let text = current_value(&current, field).expect("it is saved");
            assert_eq!(parse_row(field, &text).as_ref(), Ok(&saved[&field.key]));
        }
        let wrong = |text: &str| parse_row(&fields[0], text).expect_err("refused");
        assert_eq!(
            wrong(r#"[{"kind": "import"}]"#),
            "row 1: \"Price\" is required"
        );
        assert_eq!(
            wrong(r#"[{}, {"kind": "import", "price": "x"}]"#),
            "row 2: \"Price\" needs a number"
        );
    }

    #[test]
    fn emptying_a_saved_field_clears_it_but_not_a_secret_or_a_choice() {
        assert!(clears(&FieldKind::Text, true));
        assert!(clears(&FieldKind::Entity(Wanted::default()), true));
        assert!(!clears(&FieldKind::Text, false));
        assert!(!clears(&FieldKind::Secret, true));
        assert!(!clears(&FieldKind::Choice(Vec::new()), true));
    }

    #[test]
    fn the_schemas_description_is_the_forms_guide_and_only_marked_addresses_are_links() {
        let schema = serde_json::json!({
            "description": "Go to <https://example.com/start>, then\nsign in.\n\nUse https://tesla.example.com."
        });
        assert_eq!(
            guide_from_schema(&schema),
            vec![
                vec![
                    GuidePiece::Text("Go to ".into()),
                    GuidePiece::Link("https://example.com/start".into()),
                    GuidePiece::Text(", then sign in.".into()),
                ],
                vec![GuidePiece::Text("Use https://tesla.example.com.".into())],
            ]
        );
        assert!(guide_from_schema(&serde_json::json!({})).is_empty());
    }

    /// The regression this guards: with a required field the form couldn't show, every later
    /// edit was refused for leaving it blank — changing only the adapter meant retyping the
    /// serial port from memory.
    #[test]
    fn a_saved_value_fills_the_field_in_and_a_secret_still_doesnt() {
        let schema = serde_json::json!({
            "properties": {
                "serial_port": {"type": "string"},
                "broker_port": {"type": "integer", "default": 17883},
                "network_key": {"anyOf": [{"$ref": "#/$defs/Secret"}, {"type": "null"}]},
            },
            "required": ["serial_port"],
            "$defs": {"Secret": {"type": "string", "writeOnly": true}},
        });
        let current = serde_json::json!({
            "serial_port": "/dev/ttyUSB0",
            "broker_port": 18000,
            "network_key": "should never have been sent, and is ignored anyway",
        });
        let serde_json::Value::Object(current) = current else {
            panic!("an object");
        };
        let fields = fields_from_schema(&schema);
        let of = |key: &str| {
            let field = fields.iter().find(|f| f.key == key).expect("present");
            current_value(&current, field)
        };
        assert_eq!(of("serial_port").as_deref(), Some("/dev/ttyUSB0"));
        // What's saved beats the schema's default.
        assert_eq!(of("broker_port").as_deref(), Some("18000"));
        assert_eq!(of("network_key"), None, "a secret is never shown");
    }

    #[test]
    fn required_fields_sort_before_optional_ones_alphabetically_within_each_group() {
        let schema = serde_json::json!({
            "properties": {
                "zebra": {"type": "string"},
                "apple": {"type": "string"},
                "host": {"type": "string"},
            },
            "required": ["zebra", "host"],
        });
        let fields = fields_from_schema(&schema);
        let keys: Vec<&str> = fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, vec!["host", "zebra", "apple"]);
    }

    #[test]
    fn an_optional_secret_classifies_through_its_ref_and_anyof_null_branch() {
        // schemars' own shape for `Option<Secret>`.
        let schema = serde_json::json!({
            "properties": {
                "password": {
                    "anyOf": [{"$ref": "#/$defs/Secret"}, {"type": "null"}],
                },
            },
            "$defs": {
                "Secret": {"type": "string", "writeOnly": true},
            },
        });
        let fields = fields_from_schema(&schema);
        assert_eq!(fields[0].kind, FieldKind::Secret);
    }

    #[test]
    fn an_enum_becomes_a_list_to_pick_from_not_a_text_box() {
        // schemars' own shape for a fieldless enum, behind the `$ref` it generates for it.
        let schema = serde_json::json!({
            "properties": {
                "adapter": {"$ref": "#/$defs/Adapter"},
            },
            "$defs": {
                "Adapter": {"type": "string", "enum": ["ember", "zstack"]},
            },
        });
        let fields = fields_from_schema(&schema);
        assert_eq!(
            fields[0].kind,
            FieldKind::Choice(vec!["ember".to_owned(), "zstack".to_owned()])
        );
    }

    #[test]
    fn a_saved_secret_left_blank_does_not_stop_the_form() {
        assert!(!blank_blocks_save(true, true, true, ""));
        assert!(blank_blocks_save(true, true, false, ""));
        assert!(blank_blocks_save(true, false, true, " "));
        assert!(!blank_blocks_save(false, true, false, ""));
        assert!(!blank_blocks_save(true, false, false, "x"));
    }

    #[test]
    fn a_tied_secret_says_when_it_needs_entering_again() {
        let notice = |opened, now, saved, typed| {
            tied_secret_notice("Access token", "Address", opened, now, saved, typed)
        };
        let changed = notice("http://a", "http://b", true, false).expect("said");
        assert!(
            changed.contains("cleared") && changed.contains("Enter it again"),
            "{changed}"
        );
        // Same address, a new token typed, or a first setup: nothing to say.
        assert_eq!(notice("http://a", "http://a", true, false), None);
        assert_eq!(notice("http://a", "http://b", true, true), None);
        assert_eq!(notice("", "http://a", false, false), None);
        // Reopened after the address changed: the address is saved and the token is gone.
        let again = notice("http://b", "http://b", false, false).expect("said");
        assert!(again.contains("again"), "{again}");
    }

    #[test]
    fn a_warning_shows_only_while_the_value_starts_as_it_says() {
        let schema = serde_json::json!({
            "properties": {
                "url": {
                    "type": "string",
                    "x-irori-warn": { "starts_with": "http://", "text": "Not encrypted." },
                },
                "name": { "type": "string" },
            },
        });
        let fields = fields_from_schema(&schema);
        let by_key = |key: &str| fields.iter().find(|f| f.key == key).expect("present");
        assert_eq!(by_key("name").warning, None);
        let warning = by_key("url").warning.clone().expect("a warning");
        assert_eq!(warning.text, "Not encrypted.");
        assert!(warning.applies_to("http://homeassistant.local:8123"));
        assert!(warning.applies_to("  HTTP://192.168.1.20"));
        assert!(!warning.applies_to("https://homeassistant.local:8123"));
        assert!(!warning.applies_to(""));
    }

    #[test]
    fn a_warning_leaves_out_what_its_exceptions_start_with() {
        let schema = serde_json::json!({
            "properties": {
                "url": {
                    "type": "string",
                    "x-irori-warn": {
                        "starts_with": "http://",
                        "except_starts_with": ["http://127.", "http://localhost"],
                        "text": "Not encrypted.",
                    },
                },
            },
        });
        let fields = fields_from_schema(&schema);
        let warning = fields[0].warning.clone().expect("a warning");
        assert!(warning.applies_to("http://192.168.1.20:8123"));
        assert!(!warning.applies_to("http://127.0.0.1:8123"));
        assert!(!warning.applies_to(" HTTP://LOCALHOST:8123"));
        assert!(!warning.applies_to("https://192.168.1.20:8123"));
    }

    #[test]
    fn a_fields_doc_comment_becomes_its_help_text_on_one_line() {
        let schema = serde_json::json!({
            "properties": {
                "serial_port": {
                    "type": "string",
                    "description": "The dongle's serial device,\ne.g. `/dev/ttyUSB0`.",
                },
                "port": {"type": "integer"},
            },
        });
        let fields = fields_from_schema(&schema);
        let by_key = |key: &str| fields.iter().find(|f| f.key == key).expect("present");
        assert_eq!(
            by_key("serial_port").help.as_deref(),
            Some("The dongle's serial device, e.g. `/dev/ttyUSB0`.")
        );
        assert_eq!(by_key("port").help, None);
    }

    #[test]
    fn only_settings_the_extension_can_do_without_are_folded_away() {
        let schema = serde_json::json!({
            "properties": {
                "serial_port": {"type": "string"},
                "broker_port": {"type": "integer", "default": 17883},
                "channel": {"type": ["integer", "null"]},
                // Optional, but a credential: a person opening this form is often here for it.
                "network_key": {
                    "anyOf": [{"$ref": "#/$defs/Secret"}, {"type": "null"}],
                },
            },
            "required": ["serial_port"],
            "$defs": {"Secret": {"type": "string", "writeOnly": true}},
        });
        let fields = fields_from_schema(&schema);
        let folded: Vec<&str> = fields
            .iter()
            .filter(|field| field.advanced)
            .map(|field| field.key.as_str())
            .collect();
        assert_eq!(folded, vec!["channel"]);
    }

    #[test]
    fn a_default_prefills_but_a_missing_one_starts_blank() {
        let schema = serde_json::json!({
            "properties": {
                "port": {"type": "integer", "default": 1883},
                "host": {"type": "string"},
            },
        });
        let fields = fields_from_schema(&schema);
        let by_key = |key: &str| fields.iter().find(|f| f.key == key).expect("present");
        assert_eq!(by_key("port").default.as_deref(), Some("1883"));
        assert_eq!(by_key("host").default, None);
    }

    #[test]
    fn integer_and_number_schema_types_classify_differently() {
        let schema = serde_json::json!({
            "properties": {
                "port": {"type": "integer"},
                "latitude": {"type": "number"},
            },
        });
        let fields = fields_from_schema(&schema);
        let by_key = |key: &str| fields.iter().find(|f| f.key == key).expect("present");
        assert_eq!(by_key("port").kind, FieldKind::Integer);
        assert_eq!(by_key("latitude").kind, FieldKind::Number);
    }

    /// The bug this guards: an integer field parsed and re-serialized through `f64` turns
    /// `17883` into `17883.0`, which a Rust settings field typed `u16` (a port, say) refuses to
    /// deserialize — so the save looks like it worked and the setting never actually applies.
    #[test]
    fn an_integer_field_is_sent_as_a_whole_number_not_a_float() {
        let value = parse_field(&FieldKind::Integer, "17883").expect("a valid integer");
        assert_eq!(value, serde_json::json!(17883));
        assert!(
            !value.to_string().contains('.'),
            "must serialize as a JSON integer, not a float: {value}"
        );
    }

    #[test]
    fn a_number_field_still_accepts_a_fractional_value() {
        let value = parse_field(&FieldKind::Number, "1.5").expect("a valid number");
        assert_eq!(value, serde_json::json!(1.5));
    }

    #[test]
    fn an_integer_field_given_a_fraction_is_a_named_error_not_silent_truncation() {
        let error = parse_field(&FieldKind::Integer, "17.5").expect_err("not a whole number");
        assert_eq!(error, "needs a whole number");
    }

    #[test]
    fn a_blank_or_non_numeric_field_is_a_named_error() {
        assert!(parse_field(&FieldKind::Integer, "abc").is_err());
        assert!(parse_field(&FieldKind::Number, "abc").is_err());
    }

    #[test]
    fn a_saved_secret_counts_as_filled_when_required() {
        let schema = serde_json::json!({
            "type": "object",
            "required": ["client_id", "client_secret"],
            "properties": {
                "client_id": { "type": "string" },
                "client_secret": { "$ref": "#/$defs/Secret" }
            },
            "$defs": { "Secret": { "type": "string", "writeOnly": true } }
        });
        let fields = fields_from_schema(&schema);
        let field = |key: &str| {
            fields
                .iter()
                .find(|field| field.key == key)
                .expect("a field")
        };
        let secret = field("client_secret");
        assert_eq!(secret.kind, FieldKind::Secret);
        assert!(secret.required);
        let blank = |field: &Field, text: &str, saved: bool| {
            blank_blocks_save(field.required, field.kind == FieldKind::Secret, saved, text)
        };
        assert!(blank(secret, "", false), "nothing saved yet");
        assert!(!blank(secret, "", true), "blank keeps the saved one");
        assert!(!blank(secret, "new", false));
        let id = field("client_id");
        assert!(
            blank(id, " ", true),
            "only a secret is kept by leaving it blank"
        );
    }

    #[test]
    fn a_secret_saved_from_the_add_device_form_reads_as_saved_after() {
        let schema = serde_json::json!({
            "properties": {
                "dataset": {
                    "anyOf": [{"$ref": "#/$defs/Secret"}, {"type": "null"}],
                    "x-irori-group": "Thread"
                }
            },
            "$defs": {"Secret": {"type": "string", "writeOnly": true}}
        });
        let keys = ["dataset".to_owned()];
        let rows = SettingRows::new(&schema, &serde_json::Map::new(), &[], &keys);
        assert_eq!(group_status(&rows.0), "Not set");
        rows.0[0].value.set("0e08".to_owned());
        rows.0[0].touched.set(true);
        assert_eq!(group_status(&rows.0), "Entered");
        rows.saved();
        // The box is blank again, which keeps it, and the section says it's there.
        assert_eq!(rows.0[0].value.get_untracked(), "");
        assert_eq!(group_status(&rows.0), "Saved");
    }

    #[test]
    fn a_section_and_a_hex_format_come_from_the_schema() {
        let schema = serde_json::json!({
            "properties": {
                "wifi_ssid": {"type": ["string", "null"], "x-irori-group": "Wi-Fi"},
                "dataset": {
                    "anyOf": [{"$ref": "#/$defs/Secret"}, {"type": "null"}],
                    "format": "hex",
                    "x-irori-group": "Thread"
                },
                "port": {"type": "integer"}
            },
            "$defs": {"Secret": {"type": "string", "writeOnly": true}}
        });
        let fields = fields_from_schema(&schema);
        let field = |key: &str| fields.iter().find(|f| f.key == key).expect("a field");
        assert_eq!(field("wifi_ssid").group.as_deref(), Some("Wi-Fi"));
        assert_eq!(field("port").group, None);
        let dataset = field("dataset");
        assert!(dataset.hex && dataset.kind == FieldKind::Secret);
        // A paste's spaces and line breaks go; anything else that isn't hex is refused.
        assert_eq!(
            parse_row(dataset, "0e08 0000\n0000"),
            Ok(serde_json::json!("0e0800000000"))
        );
        assert!(parse_row(dataset, "0e0").is_err());
        assert!(parse_row(dataset, "not hex!").is_err());
    }
    #[test]
    fn a_schema_with_a_token_has_secrets() {
        let with = serde_json::json!({
            "properties": {"token": {"anyOf": [{"$ref": "#/$defs/Secret"}, {"type": "null"}]}},
            "$defs": {"Secret": {"type": "string", "writeOnly": true}},
        });
        assert!(has_secrets(&with));
        let without = serde_json::json!({"properties": {"port": {"type": "integer"}}});
        assert!(!has_secrets(&without));
    }

    /// A list setting (`known_hosts`) is one comma-separated box: shown joined, sent as an array,
    /// with the schema's example as its placeholder.
    #[test]
    fn a_list_setting_is_entered_comma_separated() {
        let schema = serde_json::json!({
            "properties": {
                "known_hosts": {
                    "type": "array", "default": [], "items": {"type": "string"},
                    "examples": [["192.168.1.40", "192.168.1.41"]]
                },
                "plain": {"type": "array", "items": {"type": "string"}},
            },
        });
        let fields = fields_from_schema(&schema);
        let hosts = fields
            .iter()
            .find(|f| f.key == "known_hosts")
            .expect("field");
        assert_eq!(hosts.kind, FieldKind::List);
        assert_eq!(
            hosts.placeholder.as_deref(),
            Some("Comma-separated, e.g. 192.168.1.40, 192.168.1.41")
        );
        let plain = fields.iter().find(|f| f.key == "plain").expect("field");
        assert_eq!(plain.placeholder.as_deref(), Some("Comma-separated"));

        let current = serde_json::json!({"known_hosts": ["10.0.0.5", "10.0.0.6"]});
        assert_eq!(
            current_value(current.as_object().expect("object"), hosts).as_deref(),
            Some("10.0.0.5, 10.0.0.6")
        );
        assert_eq!(
            parse_field(&FieldKind::List, " 10.0.0.5,10.0.0.6 , ,\n10.0.0.7 "),
            Ok(serde_json::json!(["10.0.0.5", "10.0.0.6", "10.0.0.7"]))
        );
        assert_eq!(
            parse_field(&FieldKind::List, "  "),
            Ok(serde_json::json!([]))
        );
    }
}

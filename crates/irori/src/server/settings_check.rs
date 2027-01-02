//! Checks settings against an extension's `config_schema` before they are saved, for an extension
//! with no program to check them itself (`docs/specs/extensions.md` §6.3).
//!
//! It covers what the settings form can draw, and nothing more: a keyword it doesn't know is
//! passed over, as JSON Schema says an unknown one is.

use irori_types::EntityId;
use serde_json::{Map, Value};

/// How deep a schema is followed.
const DEEPEST: usize = 16;

/// What is wrong with `settings`, as one sentence a person can act on. `settings` is the whole
/// file as it would be after the save, so a setting that is required and was cleared is found too.
pub fn check(schema: &Value, settings: &Map<String, Value>) -> Result<(), String> {
    let empty = Map::new();
    let fields = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    for key in required(schema) {
        if settings.get(key).is_none_or(Value::is_null) {
            let label = label(key, fields.get(key), schema);
            return Err(format!("{label} is required"));
        }
    }
    for (key, value) in settings {
        // A key the schema no longer has is left from an older version, and stays.
        let Some(field) = fields.get(key) else {
            continue;
        };
        one(field, schema, value, 0)
            .map_err(|why| format!("{}{why}", label(key, Some(field), schema)))?;
    }
    Ok(())
}

fn required(schema: &Value) -> impl Iterator<Item = &str> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn label(key: &str, field: Option<&Value>, root: &Value) -> String {
    let title = |field: &Value| {
        field
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let title = field.and_then(|field| title(field).or_else(|| title(resolved(field, root))));
    format!("\"{}\"", title.unwrap_or_else(|| key.replace('_', " ")))
}

fn resolved<'a>(field: &'a Value, root: &'a Value) -> &'a Value {
    field
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix("#/$defs/"))
        .and_then(|name| root.get("$defs")?.get(name))
        .unwrap_or(field)
}

/// What is wrong with one value, starting with a space or a comma so it reads on from its label.
fn one(field: &Value, root: &Value, value: &Value, depth: usize) -> Result<(), String> {
    if depth > DEEPEST {
        return Ok(());
    }
    let field = resolved(field, root);
    for combinator in ["anyOf", "oneOf"] {
        if let Some(branches) = field.get(combinator).and_then(Value::as_array) {
            let mut why = None;
            let fits = branches.iter().any(|branch| {
                one(branch, root, value, depth + 1)
                    .map_err(|wrong| {
                        // `null` says nothing useful about a value that is there.
                        if branch.get("type").and_then(Value::as_str) != Some("null") {
                            why.get_or_insert(wrong);
                        }
                    })
                    .is_ok()
            });
            if !fits {
                return Err(why.unwrap_or_else(|| " has a value it can't have".to_owned()));
            }
        }
    }
    of_type(field, value)?;
    if let Some(choices) = field.get("enum").and_then(Value::as_array)
        && !choices.contains(value)
    {
        let choices: Vec<String> = choices
            .iter()
            .map(|choice| {
                choice
                    .as_str()
                    .map_or_else(|| choice.to_string(), str::to_owned)
            })
            .collect();
        return Err(format!(" must be one of: {}", choices.join(", ")));
    }
    match value {
        Value::Number(number) => within(field, number.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => worded(field, text),
        Value::Array(values) => {
            let limit = |key: &str| field.get(key).and_then(Value::as_u64);
            if let Some(most) = limit("maxItems")
                && values.len() as u64 > most
            {
                return Err(format!(" has {} entries; {most} is the most", values.len()));
            }
            if let Some(least) = limit("minItems")
                && (values.len() as u64) < least
            {
                return Err(format!(" needs at least {least} entries"));
            }
            let Some(items) = field.get("items") else {
                return Ok(());
            };
            for (n, value) in values.iter().enumerate() {
                one(items, root, value, depth + 1).map_err(|why| {
                    format!(", row {}:{}", n + 1, why.trim_start_matches([',', ':']))
                })?;
            }
            Ok(())
        }
        Value::Object(values) => {
            let empty = Map::new();
            let fields = field
                .get("properties")
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            for key in required(field) {
                if values.get(key).is_none_or(Value::is_null) {
                    return Err(format!(
                        " {} is required",
                        label(key, fields.get(key), root)
                    ));
                }
            }
            for (key, value) in values {
                match fields.get(key) {
                    Some(field) => one(field, root, value, depth + 1)
                        .map_err(|why| format!(" {}{why}", label(key, Some(field), root)))?,
                    None if field.get("additionalProperties") == Some(&Value::Bool(false)) => {
                        return Err(format!(" has no field `{key}`"));
                    }
                    None => {}
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn of_type(field: &Value, value: &Value) -> Result<(), String> {
    let names: Vec<&str> = match field.get("type") {
        Some(Value::String(name)) => vec![name],
        Some(Value::Array(names)) => names.iter().filter_map(Value::as_str).collect(),
        _ => return Ok(()),
    };
    let is = |name: &str| match name {
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "number" => value.is_number(),
        // A whole number written with a point is one, as JSON Schema says.
        "integer" => value.as_f64().is_some_and(|number| number.fract() == 0.0),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => true,
    };
    if names.iter().any(|name| is(name)) {
        return Ok(());
    }
    let wanted = names.iter().find(|name| **name != "null").copied();
    Err(match wanted {
        Some("string") => " must be text",
        Some("boolean") => " must be on or off",
        Some("integer") => " must be a whole number",
        Some("number") => " must be a number",
        Some("array") => " must be a list",
        Some("object") => " must be a group of values",
        _ => " must be empty",
    }
    .to_owned())
}

fn within(field: &Value, number: f64) -> Result<(), String> {
    let limit = |key: &str| field.get(key).and_then(Value::as_f64);
    if let Some(least) = limit("minimum")
        && number < least
    {
        return Err(format!(" must be {least} or more"));
    }
    if let Some(most) = limit("maximum")
        && number > most
    {
        return Err(format!(" must be {most} or less"));
    }
    if let Some(above) = limit("exclusiveMinimum")
        && number <= above
    {
        return Err(format!(" must be more than {above}"));
    }
    if let Some(below) = limit("exclusiveMaximum")
        && number >= below
    {
        return Err(format!(" must be less than {below}"));
    }
    Ok(())
}

fn worded(field: &Value, text: &str) -> Result<(), String> {
    let limit = |key: &str| field.get(key).and_then(Value::as_u64);
    let length = text.chars().count() as u64;
    if let Some(most) = limit("maxLength")
        && length > most
    {
        return Err(format!(" must be at most {most} characters"));
    }
    if let Some(least) = limit("minLength")
        && length < least
    {
        return Err(format!(" must be at least {least} characters"));
    }
    match field.get("format").and_then(Value::as_str) {
        Some("entity") => EntityId::try_from(text.to_owned())
            .map(|_| ())
            .map_err(|_| format!(": `{text}` is not an entity ID")),
        Some("date") => text
            .parse::<jiff::civil::Date>()
            .map(|_| ())
            .map_err(|_| format!(": `{text}` is not a date such as 2027-01-31")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "$defs": {"Hour": {"type": "integer", "minimum": 0, "maximum": 23}},
            "required": ["grid"],
            "properties": {
                "grid": {"title": "Grid import", "type": "string", "format": "entity"},
                "car": {"anyOf": [{"type": "string", "format": "entity"}, {"type": "null"}]},
                "reversed": {"type": "boolean"},
                "currency": {"type": "string", "maxLength": 4},
                "plugs": {"type": "array", "maxItems": 2, "items": {"type": "string", "format": "entity"}},
                "prices": {
                    "title": "Prices",
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["kind", "price", "from"],
                        "additionalProperties": false,
                        "properties": {
                            "kind": {"enum": ["import", "export"]},
                            "price": {"title": "Price per kWh", "type": "number", "minimum": 0},
                            "from": {"type": "string", "format": "date"},
                            "start": {"$ref": "#/$defs/Hour"},
                        },
                    },
                },
            },
        })
    }

    fn said(settings: Value) -> String {
        let settings = settings.as_object().cloned().unwrap_or_default();
        check(&schema(), &settings).err().unwrap_or_default()
    }

    #[test]
    fn what_fits_is_let_through() {
        assert_eq!(said(json!({"grid": "sensor.grid"})), "");
        assert_eq!(
            said(json!({
                "grid": "sensor.grid", "car": "sensor.car", "reversed": true, "currency": "JPY",
                "plugs": ["sensor.a", "sensor.b"], "left_over": {"from": "an older version"},
                "prices": [{"kind": "import", "price": 36, "from": "2026-01-01", "start": 23}],
            })),
            ""
        );
    }

    #[test]
    fn what_does_not_fit_is_named_with_its_row() {
        for (change, words) in [
            (json!({"grid": null}), "\"Grid import\" is required"),
            (
                json!({"grid": "solar"}),
                "\"Grid import\": `solar` is not an entity ID",
            ),
            (json!({"car": "car"}), "\"car\": `car` is not an entity ID"),
            (json!({"reversed": "yes"}), "\"reversed\" must be on or off"),
            (
                json!({"currency": "EUROS"}),
                "\"currency\" must be at most 4 characters",
            ),
            (
                json!({"plugs": ["sensor.a", "b"]}),
                "\"plugs\", row 2: `b` is not an entity ID",
            ),
            (
                json!({"plugs": ["sensor.a", "sensor.b", "sensor.c"]}),
                "\"plugs\" has 3 entries; 2 is the most",
            ),
            (
                json!({"prices": [{"kind": "import", "price": -1, "from": "2026-01-01"}]}),
                "\"Prices\", row 1: \"Price per kWh\" must be 0 or more",
            ),
            (
                json!({"prices": [{"kind": "both", "price": 1, "from": "2026-01-01"}]}),
                "\"Prices\", row 1: \"kind\" must be one of: import, export",
            ),
            (
                json!({"prices": [{"kind": "import", "price": 1, "from": "2026-02-30"}]}),
                "\"Prices\", row 1: \"from\": `2026-02-30` is not a date such as 2027-01-31",
            ),
            (
                json!({"prices": [{"kind": "import", "from": "2026-01-01"}]}),
                "\"Prices\", row 1: \"Price per kWh\" is required",
            ),
            (
                json!({"prices": [{"kind": "import", "price": 1, "from": "2026-01-01", "start": 24}]}),
                "\"Prices\", row 1: \"start\" must be 23 or less",
            ),
            (
                json!({"prices": [{"kind": "import", "price": 1, "from": "2026-01-01", "x": 1}]}),
                "\"Prices\", row 1: has no field `x`",
            ),
        ] {
            let mut settings = json!({"grid": "sensor.grid"});
            for (key, value) in change.as_object().cloned().unwrap_or_default() {
                settings[key] = value;
            }
            assert_eq!(said(settings), words);
        }
    }
}

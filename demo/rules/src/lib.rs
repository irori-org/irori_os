//! What the browser demo (`demo/README.md`) can't answer from what was recorded: what a helper
//! would be and say, and what a change to the floorplan makes of it. This is Irori's own code,
//! so the demo refuses what Irori refuses, in the same words.
//!
//! The page writes a question as JSON into memory from [`room`], calls [`ask`], and reads the
//! answer where it points: `{"ok": …}` or `{"error": "…"}`, after its length in four bytes.

use std::collections::BTreeMap;

use irori_helpers::HelperKind;
use irori_types::{Entity, EntityId, EntityState, FloorId, Floorplan, ObjectId, PlanOp, Timestamp};
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
enum Question {
    /// Every kind of helper, for the assistant to choose from.
    Guide,
    /// Whether a helper can be made, and which entities it would be.
    Check {
        kind: String,
        id: ObjectId,
        settings: Value,
    },
    /// Whether all helpers can be kept together.
    CheckAll { helpers: Map<String, Value> },
    /// The entities of a helper, and what it would have said over the last day.
    Preview {
        kind: String,
        id: ObjectId,
        settings: Value,
        entities: Vec<Entity>,
        /// The changes of the entities it reads, oldest first.
        changes: BTreeMap<EntityId, Vec<EntityState>>,
        now: Timestamp,
        time_zone: Option<String>,
    },
    /// The plan with changes made to one floor of it.
    Draw {
        plan: Floorplan,
        floor: FloorId,
        ops: Vec<PlanOp>,
    },
    /// The plan as it would be saved, and the room each device stands in.
    Plan { plan: Floorplan },
}

fn kind_of(table: &str) -> Result<&'static HelperKind, String> {
    HelperKind::of_table(table).ok_or_else(|| format!("there are no helpers called `{table}`"))
}

fn answer(question: &[u8]) -> Result<Value, String> {
    match serde_json::from_slice(question).map_err(|why| why.to_string())? {
        Question::Guide => Ok(json!(irori_helpers::guide())),
        Question::Check { kind, id, settings } => Ok(json!(kind_of(&kind)?.check(&id, &settings)?)),
        Question::CheckAll { helpers } => {
            irori_helpers::check_settings(&helpers)?;
            Ok(Value::Null)
        }
        Question::Preview {
            kind,
            id,
            settings,
            entities,
            changes,
            now,
            time_zone,
        } => {
            let kind = kind_of(&kind)?;
            let preview = kind.preview(
                &id,
                &settings,
                &entities,
                &|entity, _| changes.get(entity).cloned().unwrap_or_default(),
                now,
                time_zone.as_deref(),
            )?;
            let said: Vec<Value> = preview
                .said
                .iter()
                .map(|said| json!({ "at": said.at, "state": said.state, "problem": said.problem }))
                .collect();
            Ok(json!({
                "described": kind.described(&id, &settings, &entities)?,
                "said": said,
                "computed": preview.computed,
            }))
        }
        Question::Draw {
            mut plan,
            floor,
            ops,
        } => {
            plan.floors
                .entry(floor)
                .or_default()
                .apply(&ops)
                .map_err(|why| why.to_string())?;
            plan.check().map_err(|why| why.to_string())?;
            Ok(json!(plan))
        }
        Question::Plan { mut plan } => {
            plan.check().map_err(|why| why.to_string())?;
            plan.keep_originals();
            let mut rooms = Vec::new();
            for level in plan.floors.values() {
                for placed in level.devices.iter().filter(|placed| !placed.copy) {
                    let room = level.areas.iter().find(|area| area.contains(placed.at));
                    if let (Some(device), None, Some(room)) = (&placed.device, &placed.entity, room)
                    {
                        rooms.push(json!([device, room.area]));
                    }
                }
            }
            Ok(json!({ "plan": plan, "rooms": rooms }))
        }
    }
}

/// Memory for a question of `length` bytes. [`ask`] takes it back.
#[unsafe(no_mangle)]
pub extern "C" fn room(length: usize) -> *mut u8 {
    Box::into_raw(vec![0_u8; length].into_boxed_slice()).cast()
}

/// Answers the question at `question`. The answer stays until [`done`] is called with it.
///
/// # Safety
/// `question` is from [`room`], called with the same `length`, and is not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ask(question: *mut u8, length: usize) -> *mut u8 {
    // SAFETY: the caller says it is the box `room` made, given back once.
    let question = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(question, length)) };
    let answer = match answer(&question) {
        Ok(ok) => json!({ "ok": ok }),
        Err(error) => json!({ "error": error }),
    }
    .to_string();
    let length = u32::try_from(answer.len()).unwrap_or(0).to_le_bytes();
    let said = [length.as_slice(), answer.as_bytes()].concat();
    Box::into_raw(said.into_boxed_slice()).cast()
}

/// Frees an answer.
///
/// # Safety
/// `answer` is from [`ask`], `length` is the four bytes of its length and what they say, and
/// it is not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn done(answer: *mut u8, length: usize) {
    // SAFETY: the caller says it is the box `ask` made, given back once.
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(answer, length)) });
}

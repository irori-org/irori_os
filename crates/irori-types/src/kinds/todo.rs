//! `todo`: a to-do or shopping list. Home Assistant's `todo`.
//!
//! Its value is how many items are still to do. One that keeps its items where Irori can read
//! them lists them too. What can be asked of it goes by Home Assistant's names: `todo.add_item`,
//! `todo.update_item` (ticks an item off, or renames it), `todo.remove_item` and
//! `todo.remove_completed_items`.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Data, Typed};
use crate::{InvariantError, Service, ServiceName};

/// The longest item.
pub const ITEM_MOST: usize = 255;
/// The most items a list says, done ones included: every change to a list sends all of it.
pub const ITEMS_MOST: usize = 200;
/// The longest id of an item.
pub const ITEM_ID_MOST: usize = 255;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TodoCapabilities {
    /// Items can be added to it.
    #[serde(default)]
    pub add: bool,
    /// Its items can be ticked off, put back and renamed. Left out when it's not so, as `remove`
    /// is: a core from before format 31 refuses a list that names either.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub update: bool,
    /// Its items can be removed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remove: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TodoState {
    /// How many items are still to do.
    pub open: u32,
    /// Its items, in its own order, done ones included. Absent for a list that only says how
    /// many are left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 200))]
    pub items: Option<Vec<TodoItem>>,
}

/// One item of a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TodoItem {
    /// Which one it is, for as long as it's on the list. Two items can say the same.
    #[schemars(length(min = 1, max = 255))]
    pub id: String,
    /// What it says.
    #[schemars(length(min = 1, max = 255))]
    pub text: String,
    pub done: bool,
}

impl TodoState {
    /// A list that says its items.
    pub fn of(items: Vec<TodoItem>) -> Self {
        Self {
            open: open_of(&items),
            items: Some(items),
        }
    }

    /// Deserialization runs this; call it yourself when building one in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        let Some(items) = &self.items else {
            return Ok(());
        };
        if items.len() > ITEMS_MOST {
            return Err(InvariantError(format!(
                "a list says at most {ITEMS_MOST} items"
            )));
        }
        if self.open != open_of(items) {
            return Err(InvariantError(
                "`open` is how many of a list's items are not done".into(),
            ));
        }
        let mut ids = BTreeSet::new();
        for item in items {
            says_something(&item.text, "an item", ITEM_MOST)?;
            says_something(&item.id, "an item's id", ITEM_ID_MOST)?;
            if !ids.insert(&item.id) {
                return Err(InvariantError("two items of a list have one id".into()));
            }
        }
        Ok(())
    }
}

fn open_of(items: &[TodoItem]) -> u32 {
    u32::try_from(items.iter().filter(|item| !item.done).count()).unwrap_or(u32::MAX)
}

fn says_something(text: &str, what: &str, most: usize) -> Result<(), InvariantError> {
    if text.trim().is_empty() {
        return Err(InvariantError(format!("{what} says something")));
    }
    if text.chars().count() > most {
        return Err(InvariantError(format!(
            "{what} is at most {most} characters"
        )));
    }
    Ok(())
}

/// What `todo.add_item` adds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TodoAddItem {
    #[schemars(length(min = 1, max = 255))]
    pub item: String,
}

impl TodoAddItem {
    /// Deserialization of a call runs this; call it yourself when building one in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        says_something(&self.item, "an item", ITEM_MOST)
    }
}

/// Whether an item is done, in Home Assistant's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    NeedsAction,
    Completed,
}

/// What `todo.update_item` changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TodoUpdateItem {
    /// Which item: its id, or what it says.
    #[schemars(length(min = 1, max = 255))]
    pub item: String,
    /// `completed` ticks it off, `needs_action` puts it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TodoStatus>,
    /// What it says from now on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 255))]
    pub rename: Option<String>,
}

impl TodoUpdateItem {
    /// Deserialization of a call runs this; call it yourself when building one in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        says_something(&self.item, "an item", ITEM_MOST)?;
        match &self.rename {
            Some(rename) => says_something(rename, "an item", ITEM_MOST),
            None if self.status.is_none() => Err(InvariantError(
                "updating an item takes a `status`, a `rename`, or both".into(),
            )),
            None => Ok(()),
        }
    }
}

/// What `todo.remove_item` removes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TodoRemoveItem {
    /// Which item: its id, or what it says.
    #[schemars(length(min = 1, max = 255))]
    pub item: String,
}

impl TodoRemoveItem {
    /// Deserialization of a call runs this; call it yourself when building one in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        says_something(&self.item, "an item", ITEM_MOST)
    }
}

pub(crate) fn primary(state: &TodoState) -> Typed {
    Typed::Number(f64::from(state.open))
}

/// Keeps the items it said last while they still add up to the number.
pub(crate) fn with_primary(previous: Option<&TodoState>, value: &Typed) -> Option<TodoState> {
    match value {
        Typed::Number(open)
            if *open >= 0.0 && open.fract() == 0.0 && *open <= f64::from(u32::MAX) =>
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // checked above
            let open = *open as u32;
            Some(TodoState {
                open,
                items: previous
                    .filter(|previous| previous.open == open)
                    .and_then(|previous| previous.items.clone()),
            })
        }
        _ => None,
    }
}

pub(crate) fn data_of(name: ServiceName) -> Data {
    match name {
        ServiceName::TodoAddItem | ServiceName::TodoUpdateItem | ServiceName::TodoRemoveItem => {
            Data::Required
        }
        _ => Data::None,
    }
}

pub(crate) fn service(
    name: ServiceName,
    data: serde_json::Map<String, serde_json::Value>,
) -> Result<Service, InvariantError> {
    Ok(match name {
        ServiceName::TodoAddItem => Service::TodoAddItem(super::parse(name, data)?),
        ServiceName::TodoUpdateItem => Service::TodoUpdateItem(super::parse(name, data)?),
        ServiceName::TodoRemoveItem => Service::TodoRemoveItem(super::parse(name, data)?),
        ServiceName::TodoRemoveCompletedItems => Service::TodoRemoveCompletedItems,
        _ => return Err(super::not_mine(name)),
    })
}

/// An added item is one more to do, but the list says so itself: a toggle has nothing to go by.
pub(crate) fn asks_for(_: &Service) -> Option<Typed> {
    None
}

pub(crate) fn supports_service(caps: &TodoCapabilities, service: &Service) -> Result<(), String> {
    match service {
        Service::TodoAddItem(_) if !caps.add => Err("cannot be added to".into()),
        Service::TodoUpdateItem(_) if !caps.update => {
            Err("cannot have its items ticked off or renamed".into())
        }
        Service::TodoRemoveItem(_) | Service::TodoRemoveCompletedItems if !caps.remove => {
            Err("cannot have its items removed".into())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, text: &str, done: bool) -> TodoItem {
        TodoItem {
            id: id.into(),
            text: text.into(),
            done,
        }
    }

    #[test]
    fn a_list_counts_what_is_left_and_takes_items_where_it_can() {
        let three = TodoState {
            open: 3,
            items: None,
        };
        assert_eq!(primary(&three), Typed::Number(3.0));
        assert_eq!(with_primary(None, &Typed::Number(3.0)), Some(three));
        assert_eq!(with_primary(None, &Typed::Number(-1.0)), None);
        assert_eq!(with_primary(None, &Typed::Number(1.5)), None);

        let milk = Service::TodoAddItem(TodoAddItem {
            item: "Milk".into(),
        });
        let adds = TodoCapabilities {
            add: true,
            ..TodoCapabilities::default()
        };
        assert!(supports_service(&adds, &milk).is_ok());
        assert!(supports_service(&TodoCapabilities::default(), &milk).is_err());
        assert!(supports_service(&adds, &Service::TodoRemoveCompletedItems).is_err());
        assert!(TodoAddItem { item: " ".into() }.validate().is_err());
        // All that a core from before format 31 knows.
        assert_eq!(
            serde_json::to_value(adds).expect("JSON"),
            serde_json::json!({ "add": true })
        );
    }

    #[test]
    fn a_list_that_says_its_items_counts_the_ones_not_done() {
        let list = TodoState::of(vec![item("1", "Milk", false), item("2", "Eggs", true)]);
        assert_eq!(list.open, 1);
        assert!(list.validate().is_ok());
        assert_eq!(
            with_primary(Some(&list), &Typed::Number(1.0)),
            Some(list.clone())
        );
        assert_eq!(
            with_primary(Some(&list), &Typed::Number(2.0)).and_then(|list| list.items),
            None
        );

        let mut miscounted = list.clone();
        miscounted.open = 2;
        assert!(miscounted.validate().is_err());
        let twice = TodoState::of(vec![item("1", "Milk", false), item("1", "Eggs", true)]);
        assert!(twice.validate().is_err());
        let blank = TodoState::of(vec![item("1", " ", false)]);
        assert!(blank.validate().is_err());
        let long = TodoState::of(
            (0..=ITEMS_MOST)
                .map(|n| item(&n.to_string(), "Milk", false))
                .collect(),
        );
        assert!(long.validate().is_err());
    }

    #[test]
    fn an_update_changes_something() {
        let update = |status, rename: Option<&str>| TodoUpdateItem {
            item: "Milk".into(),
            status,
            rename: rename.map(Into::into),
        };
        assert!(update(Some(TodoStatus::Completed), None).validate().is_ok());
        assert!(update(None, Some("Oat milk")).validate().is_ok());
        assert!(update(None, None).validate().is_err());
        assert!(update(None, Some(" ")).validate().is_err());
    }
}

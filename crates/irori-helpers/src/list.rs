//! A list: things to buy or to do, `todo.<id>`. Items are added, ticked off, renamed and removed,
//! by a person or a flow, and Irori keeps them.

use irori_protocol::types::{
    Capabilities, Name, ObjectId, Service, TODO_ITEMS_MOST, TodoCapabilities, TodoItem, TodoState,
    TodoStatus,
};
use irori_protocol::{MAX_STORED_VALUE, ProtocolError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Made, Role};

/// `[lists.<id>]`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct List {
    pub name: Name,
}

pub(crate) fn made(id: &ObjectId, list: &List) -> Result<Vec<Made>, ProtocolError> {
    Ok(vec![Made::new(
        "list",
        id,
        &list.name,
        Capabilities::Todo(TodoCapabilities {
            add: true,
            update: true,
            remove: true,
        }),
        Role::List,
    )?])
}

/// What a list keeps.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Kept {
    items: Vec<TodoItem>,
    /// How many items it has ever had. The next one's id comes from it, so an id is never used
    /// again: a page ticking off an item that has just been removed doesn't tick another.
    ever: u64,
}

impl Kept {
    pub fn state(&self) -> TodoState {
        TodoState::of(self.items.clone())
    }

    /// The list after `service`, or why it can't be done. An item is named by its id or by what
    /// it says; an id wins.
    pub fn apply(&self, service: &Service) -> Result<Self, String> {
        let mut next = self.clone();
        match service {
            Service::TodoAddItem(add) => {
                if next.items.len() >= TODO_ITEMS_MOST {
                    return Err(format!(
                        "is full: a list holds at most {TODO_ITEMS_MOST} items, done ones included"
                    ));
                }
                next.ever += 1;
                next.items.push(TodoItem {
                    id: format!("item-{}", next.ever),
                    text: add.item.trim().to_owned(),
                    done: false,
                });
            }
            Service::TodoUpdateItem(update) => {
                let done = update.status.map(|status| status == TodoStatus::Completed);
                // Of two that say the same, the one this would change.
                let at = self.find(&update.item, done.map(|done| !done))?;
                let item = &mut next.items[at];
                if let Some(done) = done {
                    item.done = done;
                }
                if let Some(rename) = &update.rename {
                    item.text = rename.trim().to_owned();
                }
            }
            Service::TodoRemoveItem(remove) => {
                let at = self.find(&remove.item, None)?;
                next.items.remove(at);
            }
            Service::TodoRemoveCompletedItems => next.items.retain(|item| !item.done),
            other => return Err(format!("cannot do `{}`", other.name())),
        }
        // Kept as one value, which has a limit of its own. Taking something away always fits.
        if matches!(
            service,
            Service::TodoAddItem(_) | Service::TodoUpdateItem(_)
        ) && next.size() > MAX_STORED_VALUE
        {
            return Err("is full: its items are too long together. Remove some first".to_owned());
        }
        Ok(next)
    }

    /// How large it is as it's kept, in bytes.
    fn size(&self) -> usize {
        serde_json::to_vec(self).map_or(usize::MAX, |bytes| bytes.len())
    }

    /// The item with this id, or that says this, whatever its capitals. Of several that say it,
    /// one whose `done` is `preferring`, and otherwise the first.
    fn find(&self, item: &str, preferring: Option<bool>) -> Result<usize, String> {
        if let Some(at) = self.items.iter().position(|one| one.id == item) {
            return Ok(at);
        }
        let wanted = item.trim().to_lowercase();
        let saying: Vec<usize> = (0..self.items.len())
            .filter(|at| self.items[*at].text.to_lowercase() == wanted)
            .collect();
        saying
            .iter()
            .find(|at| preferring.is_some_and(|done| self.items[**at].done == done))
            .or_else(|| saying.first())
            .copied()
            .ok_or_else(|| format!("has no item {item:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use irori_protocol::types::{TodoAddItem, TodoRemoveItem, TodoUpdateItem};

    fn add(item: &str) -> Service {
        Service::TodoAddItem(TodoAddItem { item: item.into() })
    }

    fn tick(item: &str, status: TodoStatus) -> Service {
        Service::TodoUpdateItem(TodoUpdateItem {
            item: item.into(),
            status: Some(status),
            rename: None,
        })
    }

    fn remove(item: &str) -> Service {
        Service::TodoRemoveItem(TodoRemoveItem { item: item.into() })
    }

    fn after(services: &[Service]) -> Kept {
        services.iter().fold(Kept::default(), |kept, service| {
            kept.apply(service).expect("can be done")
        })
    }

    fn said(kept: &Kept) -> Vec<(&str, bool)> {
        kept.items
            .iter()
            .map(|item| (item.text.as_str(), item.done))
            .collect()
    }

    #[test]
    fn items_are_added_ticked_off_put_back_and_removed() {
        let list = after(&[
            add(" Milk "),
            add("Eggs"),
            tick("milk", TodoStatus::Completed),
        ]);
        assert_eq!(said(&list), [("Milk", true), ("Eggs", false)]);
        assert_eq!(list.state().open, 1);
        assert!(list.state().validate().is_ok());

        let back = list
            .apply(&tick("item-1", TodoStatus::NeedsAction))
            .expect("by its id");
        assert_eq!(back.state().open, 2);
        let cleared = list
            .apply(&Service::TodoRemoveCompletedItems)
            .expect("clears");
        assert_eq!(said(&cleared), [("Eggs", false)]);
        let gone = list.apply(&remove("Eggs")).expect("removes");
        assert_eq!(said(&gone), [("Milk", true)]);
        assert!(list.apply(&remove("Bread")).is_err());
    }

    #[test]
    fn an_item_is_renamed_without_being_ticked() {
        let list = after(&[
            add("Milk"),
            Service::TodoUpdateItem(TodoUpdateItem {
                item: "Milk".into(),
                status: None,
                rename: Some("Oat milk".into()),
            }),
        ]);
        assert_eq!(said(&list), [("Oat milk", false)]);
    }

    #[test]
    fn of_two_that_say_the_same_the_one_still_to_do_is_ticked() {
        let milk = tick("Milk", TodoStatus::Completed);
        let list = after(&[add("Milk"), add("Milk"), milk.clone()]);
        assert_eq!(said(&list), [("Milk", true), ("Milk", false)]);
        let both = list.apply(&milk).expect("the other");
        assert_eq!(both.state().open, 0);
    }

    #[test]
    fn an_id_is_never_used_again_and_a_full_list_says_so() {
        let list = after(&[add("Milk"), remove("Milk"), add("Eggs")]);
        assert_eq!(list.items[0].id, "item-2");

        let full = after(&vec![add("Milk"); TODO_ITEMS_MOST]);
        assert!(full.state().validate().is_ok());
        assert!(full.apply(&add("One more")).is_err());

        // Long items fill it sooner, and say so rather than fail to be kept.
        let mut long = Kept::default();
        let why = loop {
            match long.apply(&add(&"会".repeat(255))) {
                Ok(next) => long = next,
                Err(why) => break why,
            }
        };
        assert!(why.starts_with("is full"), "{why}");
        assert!(long.items.len() > 70 && long.size() <= MAX_STORED_VALUE);
        assert!(long.apply(&tick("item-1", TodoStatus::Completed)).is_ok());
        assert!(long.apply(&remove("item-1")).is_ok());
    }
}

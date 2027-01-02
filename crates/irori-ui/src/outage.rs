//! When to say that Irori can't be reached. A phone drops a page's connection when its app goes to
//! the background, and the page only finds out as it is opened again: it has the connection back
//! in about a second, and nothing was wrong. So a lost connection is said only once it has
//! stayed lost for a while with somebody looking.

use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;

/// How often a lost connection is looked at.
const LOOK: Duration = Duration::from_millis(500);
/// How many looks it has to be lost for, with the page on the screen: 4 seconds. Looks and not
/// the clock: a phone stops the page's timers in the background, and the clock goes on.
const LOOKS: u32 = 8;

/// How many looks in a row found the connection lost, after one more. None while nobody is
/// looking: opened again, the page gets the whole wait to connect in.
fn looked(before: u32, hidden: bool) -> u32 {
    if hidden { 0 } else { (before + 1).min(LOOKS) }
}

/// The live connection being lost. `Copy`, like the signals it is made of.
#[derive(Clone, Copy)]
pub struct Outage {
    trouble: RwSignal<Option<String>>,
    /// Which outage this is, and whether it goes on. A watch left from an earlier one stops.
    lost: StoredValue<(u32, bool)>,
}

impl Outage {
    /// `trouble` is what the page's banner says.
    pub fn new(trouble: RwSignal<Option<String>>) -> Self {
        Self {
            trouble,
            lost: StoredValue::new((0, false)),
        }
    }

    /// There is no connection. Said again with each failed try, which changes nothing.
    pub fn began(self) {
        let (count, lost) = self.lost.get_value();
        if lost {
            return;
        }
        let this = count.wrapping_add(1);
        self.lost.set_value((this, true));
        spawn_local(async move {
            let mut looks = 0;
            loop {
                gloo_timers::future::sleep(LOOK).await;
                if self.lost.try_get_value() != Some((this, true)) {
                    return;
                }
                looks = looked(looks, document().hidden());
                let said = self.trouble.with_untracked(Option::is_some);
                if looks == LOOKS && !said {
                    self.trouble.set(Some(
                        "Cannot connect to Irori. Check that it is running.".to_owned(),
                    ));
                } else if looks == 0 && said {
                    // Said before the page was hidden. It may be long over when it is opened.
                    self.trouble.set(None);
                }
            }
        });
    }

    /// The connection is back, or there is none to have. What the banner says is the caller's.
    pub fn over(self) {
        self.lost.update_value(|(_, lost)| *lost = false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_connection_lost_for_a_while_on_the_screen_counts() {
        let after = |looks: &[bool]| looks.iter().fold(0, |n, hidden| looked(n, *hidden));
        assert!(after(&[false; 7]) < LOOKS, "still trying");
        assert_eq!(after(&[false; 8]), LOOKS);
        assert_eq!(after(&[false; 30]), LOOKS, "and it stays said");
        // However long it was in the background, it starts over when it is opened.
        assert_eq!(after(&[true; 30]), 0);
        let mut opened = vec![false; 20];
        opened.extend([true; 3]);
        opened.extend([false; 2]);
        assert_eq!(after(&opened), 2);
    }
}

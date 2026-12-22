//! The plan on a phone: moving it with fingers, and which readings there is room for.

/// How far a finger travels, in screen pixels, before it is moving the plan rather than tapping
/// something on it.
const SLOP: f64 = 8.0;

/// How wide a letter of a reading is taken to be, in screen pixels. On the generous side: a
/// reading folded that would just have fitted is better than one over its neighbour.
const LETTER: f64 = 7.5;

/// The widest a reading's words get, in screen pixels (`.reading-text` in `index.html`).
const WIDEST: f64 = 176.0;

/// What a marker open on its reading has beside the words: its glyph, and the space after them.
const AROUND: f64 = 46.0;

/// A closed marker's width on a phone, in screen pixels (`--marker` in `index.html`).
const MARKER: f64 = 32.0;

type Spot = (f64, f64);

/// The fingers on the plan, and whether they are moving it yet.
#[derive(Debug, Clone, Default)]
pub(super) struct Fingers {
    down: Vec<(i32, Spot)>,
    moving: bool,
}

/// What a finger's movement does to the plan: everything that was at `from` goes to `to`, with
/// distances multiplied by `by`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Moved {
    pub from: Spot,
    pub to: Spot,
    pub by: f64,
}

impl Fingers {
    /// A finger went down. A second one is always a pinch, never a tap.
    pub fn press(&mut self, id: i32, at: Spot) {
        self.down.retain(|(known, _)| *known != id);
        self.down.push((id, at));
        self.moving |= self.down.len() > 1;
    }

    /// A finger moved. `None` while it may still be a tap, or isn't one of the first two.
    pub fn slide(&mut self, id: i32, to: Spot) -> Option<Moved> {
        let index = self.down.iter().position(|(known, _)| *known == id)?;
        let was = self.down[index].1;
        if !self.moving {
            if (to.0 - was.0).hypot(to.1 - was.1) <= SLOP {
                return None;
            }
            self.moving = true;
        }
        self.down[index].1 = to;
        if index > 1 {
            return None;
        }
        let Some(&(_, other)) = self.down.get(1 - index) else {
            return Some(Moved {
                from: was,
                to,
                by: 1.0,
            });
        };
        let middle = |one: Spot| ((one.0 + other.0) / 2.0, (one.1 + other.1) / 2.0);
        // Never nothing: two fingers in one place have no distance to compare with.
        let apart = |one: Spot| (one.0 - other.0).hypot(one.1 - other.1).max(1.0);
        Some(Moved {
            from: middle(was),
            to: middle(to),
            by: apart(to) / apart(was),
        })
    }

    /// A finger was lifted, or the browser took it away.
    pub fn lift(&mut self, id: i32) {
        self.down.retain(|(known, _)| *known != id);
        self.moving &= !self.down.is_empty();
    }

    pub fn moving(&self) -> bool {
        self.moving
    }
}

/// A marker, as far as finding room for its reading goes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Wanting {
    /// The middle of the closed marker, in screen pixels.
    pub at: Spot,
    /// How many letters its reading has, if it has one.
    pub letters: Option<usize>,
    /// An aimed radar opens to the right rather than evenly on both sides.
    pub aimed: bool,
}

/// Which markers can open on their reading in a canvas this wide without covering another
/// marker, or running off the side. The rest stay closed; zooming in makes room for them.
pub(super) fn room_for(markers: &[Wanting], width: f64) -> Vec<bool> {
    let closed = |marker: &Wanting| (marker.at.0 - MARKER / 2.0, marker.at.0 + MARKER / 2.0);
    let mut taken: Vec<(f64, f64)> = markers.iter().map(closed).collect();
    let mut open = vec![false; markers.len()];
    for (index, marker) in markers.iter().enumerate() {
        let Some(letters) = marker.letters else {
            continue;
        };
        let wide = (letters as f64 * LETTER).min(WIDEST) + AROUND;
        let left = if marker.aimed {
            marker.at.0 - MARKER / 2.0
        } else {
            marker.at.0 - wide / 2.0
        };
        let right = left + wide;
        let clear = markers
            .iter()
            .zip(&taken)
            .enumerate()
            .all(|(other, (its, span))| {
                other == index
                    || (its.at.1 - marker.at.1).abs() >= MARKER
                    || span.1 <= left
                    || span.0 >= right
            });
        if clear && left >= 0.0 && right <= width {
            taken[index] = (left, right);
            open[index] = true;
        }
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(x: f64, y: f64, letters: Option<usize>) -> Wanting {
        Wanting {
            at: (x, y),
            letters,
            aimed: false,
        }
    }

    #[test]
    fn a_tap_that_trembles_moves_nothing() {
        let mut fingers = Fingers::default();
        fingers.press(1, (50.0, 50.0));
        assert_eq!(fingers.slide(1, (54.0, 53.0)), None);
        assert!(!fingers.moving());
    }

    #[test]
    fn one_finger_takes_the_plan_with_it() {
        let mut fingers = Fingers::default();
        fingers.press(1, (50.0, 50.0));
        let moved = fingers.slide(1, (70.0, 50.0));
        assert_eq!(
            moved,
            Some(Moved {
                from: (50.0, 50.0),
                to: (70.0, 50.0),
                by: 1.0
            }),
            "from where it went down, so the plan catches up with the finger"
        );
    }

    #[test]
    fn two_fingers_twice_as_far_apart_are_twice_the_zoom() {
        let mut fingers = Fingers::default();
        fingers.press(1, (100.0, 100.0));
        fingers.press(2, (200.0, 100.0));
        assert!(fingers.moving(), "a second finger is never a tap");
        let moved = fingers.slide(2, (300.0, 100.0));
        assert_eq!(
            moved,
            Some(Moved {
                from: (150.0, 100.0),
                to: (200.0, 100.0),
                by: 2.0
            })
        );
    }

    #[test]
    fn lifting_one_of_two_fingers_goes_on_moving_the_plan() {
        let mut fingers = Fingers::default();
        fingers.press(1, (100.0, 100.0));
        fingers.press(2, (200.0, 100.0));
        fingers.lift(1);
        assert_eq!(
            fingers.slide(2, (201.0, 100.0)),
            Some(Moved {
                from: (200.0, 100.0),
                to: (201.0, 100.0),
                by: 1.0
            })
        );
        fingers.lift(2);
        assert!(!fingers.moving());
    }

    #[test]
    fn a_reading_opens_only_where_it_covers_nothing() {
        let alone = marker(180.0, 100.0, Some(5));
        assert_eq!(room_for(&[alone], 375.0), [true]);
        let beside = marker(220.0, 110.0, None);
        assert_eq!(room_for(&[alone, beside], 375.0), [false, false]);
        let below = marker(180.0, 140.0, None);
        assert_eq!(room_for(&[alone, below], 375.0), [true, false]);
    }

    #[test]
    fn two_readings_that_meet_open_one_at_a_time() {
        let (one, two) = (marker(100.0, 100.0, Some(8)), marker(180.0, 100.0, Some(8)));
        assert_eq!(room_for(&[one, two], 375.0), [true, false]);
    }

    #[test]
    fn a_reading_stays_on_the_screen() {
        assert_eq!(room_for(&[marker(20.0, 100.0, Some(10))], 375.0), [false]);
        let aimed = Wanting {
            aimed: true,
            ..marker(20.0, 100.0, Some(10))
        };
        assert_eq!(room_for(&[aimed], 375.0), [true], "it opens to the right");
    }
}

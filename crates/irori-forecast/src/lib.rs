//! What the extensions that forecast for the home's location share:
//!
//! - [`Spot`]: the home's place, rounded, and when its [`Day`]s begin and end.
//! - [`Whereabouts`] and [`Shown`]: that place kept up to date, and one device whose entities are
//!   reported only when they change.
//!
//! The HTTPS side is in `irori-cloud`, which knows nothing of Irori itself.

mod shown;
mod spot;

pub use shown::{Shown, Whereabouts};
pub use spot::{Day, Spot};

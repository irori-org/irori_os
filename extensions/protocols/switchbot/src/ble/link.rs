//! A connection to one SwitchBot device over Bluetooth, whatever carries it. This machine's radio
//! is one way ([`super::radio`]); the tests' stand-in lock is another. A connection through an
//! ESPHome Bluetooth proxy can be a third (`docs/specs/protocols.md` §5.7).

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::OwnedMutexGuard;

/// A boxed future, so [`Connector`] and [`Link`] can be used as trait objects.
pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Something that can connect to a SwitchBot device by its MAC address.
pub trait Connector: fmt::Debug + Send + Sync {
    /// Connects to the device `mac` (upper case, no colons) and subscribes to its answers. An
    /// `Err` says why not, in words for a person. The caller sets the time limit: dropping the
    /// future gives the attempt up.
    fn connect(&self, mac: &str) -> Boxed<'static, Result<Box<dyn Link>, String>>;
}

/// An open connection. Dropping it disconnects: a device that stays connected stops advertising
/// and takes no other connection.
pub trait Link: Send {
    /// Writes one frame to the device.
    fn write(&mut self, frame: Vec<u8>) -> Boxed<'_, Result<(), String>>;
    /// The next answer from the device; `None` when the connection ended.
    fn answer(&mut self) -> Boxed<'_, Option<Vec<u8>>>;
}

/// One connection to a device at a time, by MAC address. The next one waits until the one before
/// is closed: a disconnect still on its way would otherwise end the new connection.
#[derive(Clone, Default)]
pub struct Places(Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>);

impl Places {
    pub fn take(&self, mac: &str) -> impl Future<Output = OwnedMutexGuard<()>> + Send + 'static {
        let mut places = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(places.entry(mac.to_owned()).or_default()).lock_owned()
    }
}

/// An open connection's place. Dropping it closes the connection, and gives the place up only
/// once that is done.
pub struct Place(Option<(OwnedMutexGuard<()>, Boxed<'static, ()>)>);

impl Place {
    /// `close` is what closes the connection. It runs when this is dropped.
    pub fn new(
        turn: OwnedMutexGuard<()>,
        close: impl Future<Output = ()> + Send + 'static,
    ) -> Self {
        Self(Some((turn, Box::pin(close))))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        if let Some((turn, close)) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                close.await;
                drop(turn);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn a_device_is_connected_to_again_only_once_it_was_disconnected() {
        const CLOSING: Duration = Duration::from_millis(200);
        let places = Places::default();
        let first = Place::new(places.take("A").await, tokio::time::sleep(CLOSING));
        let started = tokio::time::Instant::now();
        drop(first);
        let _other = places.take("B").await;
        assert!(
            started.elapsed() < CLOSING,
            "another device waits for nothing"
        );
        let _again = places.take("A").await;
        assert!(started.elapsed() >= CLOSING);
    }
}

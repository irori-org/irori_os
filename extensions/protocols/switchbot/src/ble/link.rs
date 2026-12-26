//! A connection to one SwitchBot device over Bluetooth, whatever carries it. This machine's radio
//! is one way ([`super::radio`]); the tests' stand-in lock is another. A connection through an
//! ESPHome Bluetooth proxy can be a third (`docs/specs/protocols.md` §5.7).

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::OwnedMutexGuard;

/// A boxed future, so [`Connector`] and [`Link`] can be used as trait objects.
pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Something that can connect to a SwitchBot device by its MAC address.
pub trait Connector: fmt::Debug + Send + Sync {
    /// Connects to the device `mac` (upper case, no colons) and subscribes to its answers. An
    /// `Err` says why not, in words for a person. The caller sets the time limit: dropping the
    /// future gives the attempt up.
    fn connect(&self, mac: &str) -> Boxed<'static, Result<Box<dyn Link>, String>>;

    /// Waits until every connection it made is closed. For the end of the extension: what is
    /// still being closed then would be left open.
    fn closed(&self) -> Boxed<'static, ()> {
        Box::pin(std::future::ready(()))
    }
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
#[derive(Debug, Clone, Default)]
pub struct Places(Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>);

impl Places {
    pub fn take(&self, mac: &str) -> impl Future<Output = OwnedMutexGuard<()>> + Send + 'static {
        let mut places = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(places.entry(mac.to_owned()).or_default()).lock_owned()
    }

    /// Waits until no device is connected to.
    pub fn empty(&self) -> impl Future<Output = ()> + Send + 'static {
        let places = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let places: Vec<_> = places.values().cloned().collect();
        async move {
            for place in places {
                drop(place.lock().await);
            }
        }
    }
}

/// An adapter's turns at connecting: one device at a time.
#[derive(Clone, Default)]
pub struct Air {
    now: Arc<tokio::sync::Mutex<()>>,
    waiting: Arc<AtomicUsize>,
}

impl Air {
    pub async fn take(&self) -> OwnedMutexGuard<()> {
        /// Counts one that waits, also when it stops waiting.
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let _waiting = Waiting(&self.waiting);
        Arc::clone(&self.now).lock_owned().await
    }

    /// When a try at connecting is to end: once nobody waits for its outcome (`unwanted`), or once
    /// it has had `fair` and another device waits for the adapter. A device out of range would
    /// otherwise keep the ones in range waiting.
    pub async fn over(&self, unwanted: impl Future<Output = ()>, fair: Duration) {
        let wanted = async {
            tokio::time::sleep(fair).await;
            while self.waiting.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::select! {
            () = unwanted => {}
            () = wanted => {}
        }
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
    use super::*;

    /// A try at a device that doesn't answer ends when nobody wants it, or another device waits;
    /// left alone, it goes on.
    #[tokio::test]
    async fn a_try_makes_way_for_another_device() {
        const FAIR: Duration = Duration::from_millis(100);
        async fn ends(over: impl Future<Output = ()>) -> bool {
            tokio::time::timeout(Duration::from_millis(400), over)
                .await
                .is_ok()
        }
        let air = Air::default();
        let _turn = air.take().await;
        assert!(!ends(air.over(std::future::pending(), FAIR)).await);
        assert!(ends(air.over(std::future::ready(()), FAIR)).await);

        let other = tokio::spawn({
            let air = air.clone();
            async move { air.take().await }
        });
        assert!(ends(air.over(std::future::pending(), FAIR)).await);
        // One that gave up waiting is waiting no more.
        other.abort();
        let _ = other.await;
        assert!(!ends(air.over(std::future::pending(), FAIR)).await);
    }

    #[tokio::test]
    async fn a_device_is_connected_to_again_only_once_it_was_disconnected() {
        const CLOSING: Duration = Duration::from_millis(200);
        let places = Places::default();
        let first = Place::new(places.take("A").await, tokio::time::sleep(CLOSING));
        let started = tokio::time::Instant::now();
        drop(first);
        let other = places.take("B").await;
        assert!(
            started.elapsed() < CLOSING,
            "another device waits for nothing"
        );
        let again = places.take("A").await;
        assert!(started.elapsed() >= CLOSING);

        let second = Place::new(again, tokio::time::sleep(CLOSING));
        drop(other);
        let started = tokio::time::Instant::now();
        drop(second);
        places.empty().await;
        assert!(started.elapsed() >= CLOSING, "still being closed");
    }
}

//! A connection to one SwitchBot device over Bluetooth, whatever carries it. This machine's radio
//! is one way ([`super::radio`]); the tests' stand-in lock is another. A connection through an
//! ESPHome Bluetooth proxy can be a third (`docs/specs/protocols.md` §5.7).

use std::fmt;
use std::future::Future;
use std::pin::Pin;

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

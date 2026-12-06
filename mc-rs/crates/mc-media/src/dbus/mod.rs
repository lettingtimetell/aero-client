//! A small client for the D-Bus session bus: what the Linux "Now Playing" source (MPRIS) needs and
//! no more. Method calls with replies and timeouts, and signals as notifications, over a local Unix
//! socket. No unsafe code, no system library, no network connection.
//!
//! The wire format, the address list and the handshake are plain functions over bytes, tested on
//! every platform; the socket and its reader thread are Linux only.

pub(crate) mod address;
pub(crate) mod auth;
#[cfg(target_os = "linux")]
pub(crate) mod connection;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod testbus;
pub(crate) mod wire;

/// The bus itself: its name, object path and interface.
pub(crate) const BUS_NAME: &str = "org.freedesktop.DBus";
pub(crate) const BUS_PATH: &str = "/org/freedesktop/DBus";
pub(crate) const BUS_INTERFACE: &str = "org.freedesktop.DBus";

/// The standard properties interface.
pub(crate) const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

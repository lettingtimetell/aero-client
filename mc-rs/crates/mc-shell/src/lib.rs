#![warn(missing_docs)]
// Every `unsafe` call is in `sys` (Windows only) or `unix`, which allow it.
#![deny(unsafe_code)]

//! The Windows calls of Aero Client's packaged start and server address lookup, and the portable
//! folder's starter.
//!
//! `mc-client` is `#![forbid(unsafe_code)]`, so what it needs from Windows beyond the standard
//! library is here, behind safe functions:
//!
//! - [`dialog`]: plain pop-ups (`MessageBoxW`) and the shell's folder picker (`IFileOpenDialog`);
//! - [`dns`]: the SRV records of a name from Windows' DNS client (`DnsQuery_W`), which the server
//!   address lookup asks for `_minecraft._tcp.<host>`;
//! - [`registry`]: one string value of an existing key under `HKEY_CURRENT_USER` (the Settings >
//!   Apps entry `Aero-Client-Setup.exe` writes);
//! - [`stdio`]: this process's standard output and error, sent to files.
//!
//! [`start`] is what `Aero Client.exe` does (the `aero-start` binary, which the packaging copies
//! to the portable folder's root): start `app\mc-client.exe` with its own arguments and exit, or
//! say plainly why it can't.
//!
//! Other platforms build the same API. On Linux the messages and the folder picker are the
//! desktop's dialog programs (`zenity` or `kdialog`, `desktop`), the standard output and error
//! are switched with `dup2` (`unix`), and the SRV records come from a DNS query of the crate's own
//! to the name servers in `/etc/resolv.conf` (`resolv`); without a dialog program a message goes
//! to standard error. Elsewhere messages go to standard error and everything else answers that it
//! isn't available.

pub mod dialog;
pub mod dns;
pub mod registry;
pub mod start;
pub mod stdio;

#[cfg(target_os = "linux")]
mod desktop;
// Built everywhere for its tests: they run on the loopback alone.
#[cfg(any(target_os = "linux", test))]
mod resolv;
#[cfg(windows)]
mod sys;
#[cfg(unix)]
mod unix;

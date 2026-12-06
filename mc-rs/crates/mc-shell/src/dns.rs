//! The SRV records of a name, from Windows' own DNS client: what the server address lookup asks
//! for `_minecraft._tcp.<host>`.
//!
//! `DnsQuery_W` is the resolver every other program uses: it follows the network adapters' DNS
//! servers, their retry schedule and the system's cache.
//!
//! On Linux the crate asks the name servers in `/etc/resolv.conf` itself, as the Java DNS client
//! of vanilla 1.8.9's lookup does there (`crate::resolv`).

use std::io;

/// One SRV record (RFC 2782) as the DNS answer holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrvRecord {
    /// Lower comes first, for a client that follows RFC 2782's choice.
    pub priority: u16,
    /// The share among records of the same priority, for RFC 2782's weighted choice.
    pub weight: u16,
    /// The port the service listens on.
    pub port: u16,
    /// The host the service runs on, without a trailing dot: as Windows gives it (empty or `.`
    /// for the root, "not available here"), and on Linux as Java's client writes it (empty for
    /// the root; octets above 127 as Latin-1 characters, a `.` or `\` inside a label escaped
    /// with `\`).
    pub target: String,
}

/// The SRV records of `name`, in the order of the DNS answer (other record types in it, such as
/// a CNAME on the way, are left out). The name is asked for exactly as given: no DNS suffix of
/// the network is appended to it.
///
/// # Errors
///
/// The DNS client's status: the name doesn't exist or has no SRV records, no DNS server answered
/// in time, the name is invalid, or a record is malformed. On Linux an answer without SRV records
/// is an empty list. On other platforms, always [`io::ErrorKind::Unsupported`].
pub fn srv_records(name: &str) -> io::Result<Vec<SrvRecord>> {
    #[cfg(windows)]
    {
        crate::sys::srv_records(name)
    }
    #[cfg(target_os = "linux")]
    {
        crate::resolv::srv_records(name)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = name;
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::*;

    /// Windows refuses a name whose last label is a number before any query is sent, so this
    /// runs the call, its error and the release of its (empty) result without a network.
    #[cfg(windows)]
    #[test]
    fn an_invalid_name_is_an_error() {
        let error = srv_records("_minecraft._tcp.127.0.0.1").expect_err("not a valid DNS name");
        assert!(error.raw_os_error().is_some(), "{error:?}");
    }

    /// Windows reads the name up to its first NUL, so a name holding one would ask a shorter name
    /// than the one given (and a server it names might answer). Linux refuses it the same way.
    #[test]
    fn a_name_with_a_nul_is_refused() {
        let error =
            srv_records("_minecraft._tcp.a.example\0.b.example").expect_err("not asked for");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error:?}");
    }

    /// A real lookup (DNS only): on Windows through its DNS client, on Linux through the name
    /// servers in `/etc/resolv.conf`. Run it by hand with a server name that publishes a
    /// `_minecraft._tcp` SRV record in `MC_SRV_TEST_HOST`: `cargo test -p mc-shell -- --ignored`.
    #[test]
    #[ignore = "asks the network's DNS servers"]
    fn a_real_srv_record_reads_back() {
        let host = std::env::var("MC_SRV_TEST_HOST")
            .expect("MC_SRV_TEST_HOST: a server name that publishes an SRV record");
        let records =
            srv_records(&format!("_minecraft._tcp.{host}")).expect("a published SRV record");
        let first = records.first().expect("at least one record");
        assert!(!first.target.is_empty(), "{records:?}");
        assert!(!first.target.ends_with('.'), "{records:?}");
        assert_ne!(first.port, 0, "{records:?}");
    }
}

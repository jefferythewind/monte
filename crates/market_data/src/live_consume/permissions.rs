//! A NATS server's `-ERR 'Permissions Violation ...'`: it refused one
//! publish or subscription for the client's identity and kept the
//! connection. The reader returns it as a typed error rather than ending
//! the connection, and each caller decides what it means for it:
//!
//! - a long-lived publisher skips it, logging once per subject and then on
//!   every power of two, so a recorder denied a subject does not log a line
//!   per envelope ([`PermissionDenials`]);
//! - a request reports the server's reason to whoever asked;
//! - a strategy's market-data connection treats it as fatal, so a strategy
//!   denied its feed exits and its service manager restarts or alerts.

use std::collections::BTreeMap;

/// One permissions violation the server reported, as its `-ERR` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionsViolation {
    line: String,
}

impl PermissionsViolation {
    /// The violation a `-ERR` line reports, if it is one.
    pub fn from_err_line(line: &str) -> Option<Self> {
        line.to_ascii_lowercase()
            .contains("permissions violation")
            .then(|| Self {
                line: line.to_owned(),
            })
    }

    /// The subject the server refused, as the line quotes it.
    pub fn subject(&self) -> Option<&str> {
        let start = self.line.find('"')? + 1;
        let end = start + self.line[start..].find('"')?;
        Some(&self.line[start..end])
    }

    /// The server's `-ERR` line.
    pub fn line(&self) -> &str {
        &self.line
    }

    /// The violation inside `error`, if that is what it is.
    pub fn find(error: &anyhow::Error) -> Option<&Self> {
        error.downcast_ref::<Self>()
    }

    /// The violation inside an I/O error from [`super::answer_server`].
    pub fn find_io(error: &std::io::Error) -> Option<&Self> {
        error.get_ref()?.downcast_ref::<Self>()
    }
}

impl std::fmt::Display for PermissionsViolation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "NATS server denied {} to this client's identity ({}): check its publish and \
             subscribe permissions in the server config",
            self.subject().unwrap_or("a subject"),
            self.line
        )
    }
}

impl std::error::Error for PermissionsViolation {}

/// Counts a long-lived connection's permissions violations per subject, and
/// says which to log: the first for each subject, then every power of two,
/// with the count.
#[derive(Debug, Default)]
pub struct PermissionDenials {
    counts: BTreeMap<String, u64>,
}

impl PermissionDenials {
    /// Count `violation`, and return the line to log for it, if any.
    pub fn record(&mut self, violation: &PermissionsViolation) -> Option<String> {
        let key = violation.subject().unwrap_or(violation.line()).to_owned();
        let count = self.counts.entry(key).or_insert(0);
        *count += 1;
        count
            .is_power_of_two()
            .then(|| format!("{violation} (denied {count} time{})", plural(*count)))
    }

    /// Count `violation` and print it to stderr when [`Self::record`] says to.
    pub fn log(&mut self, prefix: &str, violation: &PermissionsViolation) {
        if let Some(line) = self.record(violation) {
            eprintln!("{prefix}: {line}");
        }
    }
}

fn plural(count: u64) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DENIED: &str = "-ERR 'Permissions Violation for Publish to \"md.okx.btc.default\"'";

    #[test]
    fn reads_the_subject_and_only_permissions_violations() {
        let violation = PermissionsViolation::from_err_line(DENIED).unwrap();
        assert_eq!(violation.subject(), Some("md.okx.btc.default"));
        assert!(violation.to_string().contains("md.okx.btc.default"));
        assert!(PermissionsViolation::from_err_line("-ERR 'Authorization Violation'").is_none());
        assert!(PermissionsViolation::from_err_line("-ERR 'Stale Connection'").is_none());
    }

    /// A publisher denied a subject it publishes on every envelope logs the
    /// first denial and then only every power of two, per subject.
    #[test]
    fn denials_are_logged_once_per_subject_then_on_powers_of_two() {
        let mut denials = PermissionDenials::default();
        let violation = PermissionsViolation::from_err_line(DENIED).unwrap();
        let logged = (1..=100)
            .filter_map(|_| denials.record(&violation))
            .collect::<Vec<_>>();
        assert_eq!(logged.len(), 7, "1, 2, 4, 8, 16, 32, 64");
        assert!(logged[0].ends_with("(denied 1 time)"), "{}", logged[0]);
        assert!(logged[6].ends_with("(denied 64 times)"), "{}", logged[6]);
        // Another subject is counted on its own.
        let other = PermissionsViolation::from_err_line(
            "-ERR 'Permissions Violation for Subscription to \"strategy.x.control\"'",
        )
        .unwrap();
        assert!(denials.record(&other).is_some());
    }
}

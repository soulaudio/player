//! `Capability`: one unit of authorization a user holds. Its string form
//! (`scope`) is the canonical wire representation, used as a `--cap` CLI value
//! now and (from Phase B) as an OAuth scope stamped into access tokens. Kept
//! in its own module so the domain ports, the user store, the command layer,
//! and the token signer can each reference one type without coupling to each
//! other.

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

/// One authorization capability. `All` is the operator/admin capability and
/// satisfies every check; the others gate a specific class of action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, ValueEnum)]
pub enum Capability {
    /// Read the catalog and stream tracks (the baseline every user needs).
    #[value(name = "stream")]
    #[serde(rename = "stream")]
    Stream,
    /// Upload or sync audio files into a library root.
    #[value(name = "library:upload")]
    #[serde(rename = "library:upload")]
    LibraryUpload,
    /// Rescan the library and add or remove roots.
    #[value(name = "library:manage")]
    #[serde(rename = "library:manage")]
    LibraryManage,
    /// Create, remove, and re-permission users.
    #[value(name = "users:manage")]
    #[serde(rename = "users:manage")]
    UsersManage,
    /// Every capability (the operator/admin). Satisfies any requirement.
    #[value(name = "*")]
    #[serde(rename = "*")]
    All,
}

impl Capability {
    /// The canonical scope string (OAuth scope and `--cap` CLI value).
    #[must_use]
    pub fn scope(self) -> &'static str {
        match self {
            Capability::Stream => "stream",
            Capability::LibraryUpload => "library:upload",
            Capability::LibraryManage => "library:manage",
            Capability::UsersManage => "users:manage",
            Capability::All => "*",
        }
    }

    /// Parse a scope string back into a capability, or `None` if unrecognised.
    #[must_use]
    pub fn from_scope(s: &str) -> Option<Self> {
        match s {
            "stream" => Some(Capability::Stream),
            "library:upload" => Some(Capability::LibraryUpload),
            "library:manage" => Some(Capability::LibraryManage),
            "users:manage" => Some(Capability::UsersManage),
            "*" => Some(Capability::All),
            _ => None,
        }
    }

    /// Does the `held` set satisfy `required`? `All` grants everything; any
    /// other capability must be held exactly.
    #[must_use]
    pub fn grants(held: &[Capability], required: Capability) -> bool {
        held.iter().any(|&c| c == Capability::All || c == required)
    }

    /// Serialize a capability set into a space-delimited OAuth scope string.
    #[must_use]
    pub fn scopes_to_string(caps: &[Capability]) -> String {
        caps.iter().map(|c| c.scope()).collect::<Vec<_>>().join(" ")
    }

    /// Parse a space-delimited OAuth scope string into capabilities, ignoring
    /// any whitespace-separated token that is not a recognised capability.
    #[must_use]
    pub fn parse_scopes(s: &str) -> Vec<Capability> {
        s.split_whitespace()
            .filter_map(Capability::from_scope)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::Capability;

    #[test]
    fn scope_round_trips_for_every_variant() {
        for cap in [
            Capability::Stream,
            Capability::LibraryUpload,
            Capability::LibraryManage,
            Capability::UsersManage,
            Capability::All,
        ] {
            assert_eq!(Capability::from_scope(cap.scope()), Some(cap));
        }
        assert_eq!(Capability::from_scope("nope"), None);
    }

    #[test]
    fn all_grants_anything_and_exact_matches_grant() {
        assert!(Capability::grants(
            &[Capability::All],
            Capability::UsersManage
        ));
        assert!(Capability::grants(
            &[Capability::Stream, Capability::LibraryUpload],
            Capability::LibraryUpload
        ));
    }

    #[test]
    fn missing_capability_is_denied() {
        assert!(!Capability::grants(
            &[Capability::Stream],
            Capability::UsersManage
        ));
        assert!(!Capability::grants(&[], Capability::Stream));
    }

    #[test]
    fn scopes_round_trip_through_a_space_delimited_string() {
        let caps = vec![Capability::Stream, Capability::UsersManage];
        let s = Capability::scopes_to_string(&caps);
        assert_eq!(s, "stream users:manage");
        assert_eq!(Capability::parse_scopes(&s), caps);
    }

    #[test]
    fn parse_scopes_ignores_unknown_tokens() {
        assert_eq!(
            Capability::parse_scopes("stream library nonsense *"),
            vec![Capability::Stream, Capability::All]
        );
        assert_eq!(Capability::parse_scopes(""), Vec::<Capability>::new());
    }
}

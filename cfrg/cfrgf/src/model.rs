//! Forge-independent model: forges, access levels, bridge API descriptors.
//!
//! Capability traits live with their planners so each capability reads in one
//! place: [`crate::access`] (`RoleMap`, `Grants`), [`crate::collect`]
//! (`Transport`, `EvidenceSource`), [`crate::status`] (`Transport`,
//! `StatusTarget`), [`crate::profile`] (`ProfileConvention`). Adapters
//! (`cfgj`, `cglb`, `cbkt`, `cghb`) implement them; the CLI wires each forge
//! to its adapter. Nothing here touches the network, clock or filesystem.

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

/// Forges understood by identity maps, planners and adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Forge {
    Github,
    Forgejo,
    Gitlab,
    Bitbucket,
}

impl Forge {
    /// The spelling of a setting or an option (any case). cidf knows the kinds of forge and their names; cfrg serves
    /// these four, so Gitea (a kind cidf knows) is refused like any other name.
    pub fn parse(name: &str) -> crate::Result<Self> {
        cidf::Kind::parse(name)
            .ok()
            .and_then(|kind| Self::try_from(kind).ok())
            .ok_or_else(|| crate::failure(format!("Unsupported forge: {name}")))
    }

    pub fn as_str(&self) -> &'static str {
        cidf::Kind::from(*self).name()
    }
}

impl From<Forge> for cidf::Kind {
    fn from(forge: Forge) -> Self {
        match forge {
            Forge::Github => cidf::Kind::Github,
            Forge::Forgejo => cidf::Kind::Forgejo,
            Forge::Gitlab => cidf::Kind::Gitlab,
            Forge::Bitbucket => cidf::Kind::Bitbucket,
        }
    }
}

impl TryFrom<cidf::Kind> for Forge {
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn try_from(kind: cidf::Kind) -> crate::Result<Self> {
        match kind {
            cidf::Kind::Github => Ok(Forge::Github),
            cidf::Kind::Forgejo => Ok(Forge::Forgejo),
            cidf::Kind::Gitlab => Ok(Forge::Gitlab),
            cidf::Kind::Bitbucket => Ok(Forge::Bitbucket),
            cidf::Kind::Gitea => Err(crate::failure(format!(
                "Unsupported forge: {}",
                kind.name()
            ))),
        }
    }
}

/// Canonical access levels. Forge-native roles normalise to one of these
/// before the merge; anything else fails the run closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Read,
    Write,
    Admin,
}

#[cfg(test)]
mod forge_names {
    use super::Forge;

    #[test]
    fn the_four_forges_parse_in_any_case_and_round_trip() {
        for forge in [
            Forge::Github,
            Forge::Forgejo,
            Forge::Gitlab,
            Forge::Bitbucket,
        ] {
            assert_eq!(Forge::parse(forge.as_str()).unwrap(), forge);
            assert_eq!(
                Forge::parse(&format!(" {} ", forge.as_str().to_uppercase())).unwrap(),
                forge
            );
            assert_eq!(Forge::try_from(cidf::Kind::from(forge)).unwrap(), forge);
        }
        assert_eq!(
            ["github", "forgejo", "gitlab", "bitbucket"],
            [
                Forge::Github,
                Forge::Forgejo,
                Forge::Gitlab,
                Forge::Bitbucket
            ]
            .map(|f| f.as_str())
        );
    }

    #[test]
    fn gitea_and_other_names_are_refused_as_before() {
        for name in ["gitea", "sourcehut", ""] {
            let e = Forge::parse(name).unwrap_err().to_string();
            assert_eq!(e, format!("Unsupported forge: {name}"));
        }
        assert!(Forge::try_from(cidf::Kind::Gitea).is_err());
    }
}

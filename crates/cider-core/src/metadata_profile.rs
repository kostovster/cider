// The storage layer persists the kind as a bare discriminant string and the allowed set as a JSON array; both are a frozen storage contract, so the discriminant strings must not drift without a migration.

use core::fmt;

use jiff::Timestamp;

use crate::ReleaseType;

/// The kind of a [`MetadataProfile`] — the built-in policy template it follows.
///
/// Each [`Self::as_str`] is the exact string persisted in the
/// `metadata_profiles.kind` column; the storage contract is frozen without a
/// migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MetadataProfileKind {
    /// Tracks every release type except [`ReleaseType::Other`].
    Standard,
    /// Tracks no release types.
    None,
    /// The [`Self::Standard`] set, emphasising compilations.
    Compilations,
    /// Tracks albums alone ([`ReleaseType::Album`]).
    AlbumsOnly,
}

const KIND_STANDARD: &str = "Standard";
const KIND_NONE: &str = "None";
const KIND_COMPILATIONS: &str = "Compilations";
const KIND_ALBUMS_ONLY: &str = "AlbumsOnly";

impl MetadataProfileKind {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 4] = [
        Self::Standard,
        Self::None,
        Self::Compilations,
        Self::AlbumsOnly,
    ];

    /// The storage-contract string for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => KIND_STANDARD,
            Self::None => KIND_NONE,
            Self::Compilations => KIND_COMPILATIONS,
            Self::AlbumsOnly => KIND_ALBUMS_ONLY,
        }
    }

    /// Parse a storage `kind` string. Returns [`None`] for an unrecognised
    /// string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl fmt::Display for MetadataProfileKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A metadata profile — the policy that decides which [`ReleaseType`]s cider
/// tracks for an artist.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MetadataProfile {
    /// Surrogate primary key.
    pub id: i64,
    /// Operator-chosen display name.
    pub name: String,
    /// The built-in policy template this profile follows.
    pub kind: MetadataProfileKind,
    /// The release types this profile tracks.
    pub allowed_release_types: Vec<ReleaseType>,
    /// Whether an add that names no profile takes this one; exactly one
    /// profile is the default.
    pub is_default: bool,
    pub created_at: Timestamp,
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use crate::MetadataProfileKind;

    #[test]
    fn kind_all_lists_every_variant() {
        assert_eq!(4, MetadataProfileKind::ALL.len());
        assert!(MetadataProfileKind::ALL.contains(&MetadataProfileKind::Standard));
        assert!(MetadataProfileKind::ALL.contains(&MetadataProfileKind::None));
        assert!(MetadataProfileKind::ALL.contains(&MetadataProfileKind::Compilations));
        assert!(MetadataProfileKind::ALL.contains(&MetadataProfileKind::AlbumsOnly));
    }

    #[test]
    fn every_kind_parses_back_from_its_storage_string() {
        for kind in MetadataProfileKind::ALL {
            assert_eq!(Some(kind), MetadataProfileKind::parse(kind.as_str()));
        }
        assert_eq!(
            Some(MetadataProfileKind::AlbumsOnly),
            MetadataProfileKind::parse("AlbumsOnly"),
            "the albums-only kind is stored as `AlbumsOnly`",
        );
    }

    #[test]
    fn a_string_naming_no_metadata_profile_kind_parses_to_none() {
        assert_eq!(
            [None, None, None],
            ["albumsonly", "Albums Only", ""].map(MetadataProfileKind::parse),
            "only a kind's exact storage string parses",
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn kind_serializes_to_its_exact_storage_discriminant() {
        // The `metadata_profiles.kind` column stores these exact bare-name
        // strings; the seed SQL writes "Standard" / "None" / "Compilations" /
        // "AlbumsOnly". Frozen storage contract.
        for (variant, json) in [
            (MetadataProfileKind::Standard, "\"Standard\""),
            (MetadataProfileKind::None, "\"None\""),
            (MetadataProfileKind::Compilations, "\"Compilations\""),
            (MetadataProfileKind::AlbumsOnly, "\"AlbumsOnly\""),
        ] {
            assert_eq!(
                json,
                serde_json::to_string(&variant).expect("serialize kind"),
                "the {variant:?} storage discriminant is frozen",
            );
            let back: MetadataProfileKind = serde_json::from_str(json).expect("deserialize kind");
            assert_eq!(variant, back);
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn metadata_profile_round_trips() {
        use crate::{MetadataProfile, MetadataProfileKind, ReleaseType};
        use jiff::Timestamp;
        let profile = MetadataProfile {
            id: 1,
            name: "Standard".to_owned(),
            kind: MetadataProfileKind::Standard,
            allowed_release_types: vec![ReleaseType::Album, ReleaseType::Ep, ReleaseType::Single],
            is_default: false,
            created_at: Timestamp::from_second(1).expect("ts"),
        };
        let json = serde_json::to_string(&profile).expect("serialize profile");
        let back: MetadataProfile = serde_json::from_str(&json).expect("deserialize profile");
        assert_eq!(profile, back);
    }
}

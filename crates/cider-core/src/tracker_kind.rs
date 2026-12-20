//! Tracker kind — which adapter serves an indexer and what its releases are.

use core::fmt;

use crate::protocol::ReleaseProtocol;

const KIND_NEWZNAB: &str = "newznab";
const KIND_TORZNAB: &str = "torznab";
const KIND_RUTRACKER: &str = "rutracker";
const KIND_THE_PIRATE_BAY: &str = "the_pirate_bay";
const KIND_INTERNET_ARCHIVE: &str = "internet_archive";
const KIND_SOULSEEK: &str = "soulseek";

/// The closed set of tracker kinds cider can build an indexer for.
///
/// Each variant's [`Self::as_str`] is the exact string persisted in the
/// `indexers.kind` column — these strings are the storage contract and must
/// not drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TrackerKind {
    /// Generic newznab Usenet indexer; an `http(s)` release link it serves is
    /// an `.nzb` file.
    Newznab,
    /// Generic torznab torrent indexer; an `http(s)` release link it serves is
    /// a `.torrent` file.
    Torznab,
    /// RuTracker — Russian private tracker (stricter rate limit).
    Rutracker,
    /// The Pirate Bay — public torrent index.
    ThePirateBay,
    /// Internet Archive — public-domain media source.
    InternetArchive,
    /// Soulseek P2P music network, via an external slskd daemon.
    Soulseek,
}

impl TrackerKind {
    /// Every supported kind, in declaration order.
    pub const ALL: [Self; 6] = [
        Self::Newznab,
        Self::Torznab,
        Self::Rutracker,
        Self::ThePirateBay,
        Self::InternetArchive,
        Self::Soulseek,
    ];

    /// The storage-contract string for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Newznab => KIND_NEWZNAB,
            Self::Torznab => KIND_TORZNAB,
            Self::Rutracker => KIND_RUTRACKER,
            Self::ThePirateBay => KIND_THE_PIRATE_BAY,
            Self::InternetArchive => KIND_INTERNET_ARCHIVE,
            Self::Soulseek => KIND_SOULSEEK,
        }
    }

    /// The kind a storage `kind` string names, or [`None`] for an unknown
    /// string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    /// The protocol of every release an indexer of this kind serves.
    #[must_use]
    pub const fn protocol(self) -> ReleaseProtocol {
        match self {
            Self::Newznab => ReleaseProtocol::Usenet,
            Self::Torznab | Self::Rutracker | Self::ThePirateBay | Self::InternetArchive => {
                ReleaseProtocol::Torrent
            }
            Self::Soulseek => ReleaseProtocol::Soulseek,
        }
    }

    /// Whether the links of this kind's releases are files listing their
    /// contents, a `.torrent` or an NZB, which a grab can read before it
    /// downloads: never a magnet-only index or Soulseek.
    #[must_use]
    pub const fn lists_files(self) -> bool {
        match self {
            Self::Torznab | Self::Rutracker | Self::InternetArchive | Self::Newznab => true,
            Self::ThePirateBay | Self::Soulseek => false,
        }
    }
}

impl fmt::Display for TrackerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod test {
    use super::{ReleaseProtocol, TrackerKind};

    #[test]
    fn every_kind_round_trips_through_its_storage_string() {
        for kind in TrackerKind::ALL {
            assert_eq!(Some(kind), TrackerKind::parse(kind.as_str()));
        }
    }

    #[test]
    fn storage_strings_are_the_exact_contract() {
        assert_eq!("newznab", TrackerKind::Newznab.as_str());
        assert_eq!("torznab", TrackerKind::Torznab.as_str());
        assert_eq!("rutracker", TrackerKind::Rutracker.as_str());
        assert_eq!("the_pirate_bay", TrackerKind::ThePirateBay.as_str());
        assert_eq!("internet_archive", TrackerKind::InternetArchive.as_str());
        assert_eq!("soulseek", TrackerKind::Soulseek.as_str());
    }

    #[test]
    fn the_kinds_whose_links_list_their_files() {
        assert_eq!(
            vec![
                TrackerKind::Newznab,
                TrackerKind::Torznab,
                TrackerKind::Rutracker,
                TrackerKind::InternetArchive
            ],
            TrackerKind::ALL
                .into_iter()
                .filter(|kind| kind.lists_files())
                .collect::<Vec<_>>(),
            "The Pirate Bay answers with magnets and Soulseek with peer files; a .torrent and \
             an NZB list theirs",
        );
    }

    #[test]
    fn unknown_kind_string_does_not_parse() {
        assert_eq!(None, TrackerKind::parse("rarbg"));
        assert_eq!(None, TrackerKind::parse(""));
    }

    #[test]
    fn every_tracker_kind_names_its_protocol() {
        let protocols: Vec<(TrackerKind, ReleaseProtocol)> = TrackerKind::ALL
            .into_iter()
            .map(|kind| (kind, kind.protocol()))
            .collect();
        assert_eq!(
            vec![
                (TrackerKind::Newznab, ReleaseProtocol::Usenet),
                (TrackerKind::Torznab, ReleaseProtocol::Torrent),
                (TrackerKind::Rutracker, ReleaseProtocol::Torrent),
                (TrackerKind::ThePirateBay, ReleaseProtocol::Torrent),
                (TrackerKind::InternetArchive, ReleaseProtocol::Torrent),
                (TrackerKind::Soulseek, ReleaseProtocol::Soulseek),
            ],
            protocols,
            "newznab serves Usenet, soulseek peer folders, every other kind torrents"
        );
    }

    #[test]
    fn display_matches_as_str() {
        assert_eq!("rutracker", TrackerKind::Rutracker.to_string());
    }
}

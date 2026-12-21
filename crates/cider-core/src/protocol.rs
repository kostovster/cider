//! Release protocol — the network a release is fetched and downloaded over.
//!
//! An indexer kind names the protocol of every release it serves:
//! a `newznab` indexer serves Usenet releases, a `torznab` indexer and the
//! native trackers serve torrents, and a Soulseek indexer serves peer folders.

/// The network a release is fetched and downloaded over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReleaseProtocol {
    /// BitTorrent: a magnet URI or a `.torrent` file.
    Torrent,
    /// Usenet: an `.nzb` file a Usenet download client fetches the articles of.
    Usenet,
    /// Soulseek: a folder shared by a peer.
    Soulseek,
}

impl ReleaseProtocol {
    /// The rank of a release of this protocol among otherwise equal releases,
    /// lowest first: Usenet, then torrent, then Soulseek.
    #[must_use]
    pub const fn tie_order(self) -> u8 {
        match self {
            Self::Usenet => 0,
            Self::Torrent => 1,
            Self::Soulseek => 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ReleaseProtocol;

    #[test]
    fn a_tie_goes_to_usenet_then_torrent_then_soulseek() {
        let mut protocols = [
            ReleaseProtocol::Soulseek,
            ReleaseProtocol::Torrent,
            ReleaseProtocol::Usenet,
        ];
        protocols.sort_by_key(|protocol| protocol.tie_order());

        assert_eq!(
            [
                ReleaseProtocol::Usenet,
                ReleaseProtocol::Torrent,
                ReleaseProtocol::Soulseek,
            ],
            protocols,
        );
    }
}

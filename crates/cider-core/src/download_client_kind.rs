//! Download-client kinds, the auth each kind takes, and the release transports
//! each kind services.

use core::fmt;

const KIND_QBITTORRENT: &str = "qbittorrent";
const KIND_SOULSEEK: &str = "soulseek";
const KIND_SABNZBD: &str = "sabnzbd";
const KIND_NZBGET: &str = "nzbget";
const AUTH_KIND_SUBNET: &str = "subnet";
const AUTH_KIND_PASSWORD: &str = "password";
const AUTH_KIND_API_KEY: &str = "api_key";

/// The closed set of download-client kinds cider can build a client for.
///
/// Each variant's [`Self::as_str`] is the exact string persisted in the
/// `download_clients.kind` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DownloadClientKind {
    /// qBittorrent Web API.
    Qbittorrent,
    /// Soulseek via the slskd REST API.
    Soulseek,
    /// SABnzbd's JSON API.
    Sabnzbd,
    /// NZBGet's JSON-RPC API.
    Nzbget,
}

impl DownloadClientKind {
    pub const ALL: [Self; 4] = [
        Self::Qbittorrent,
        Self::Soulseek,
        Self::Sabnzbd,
        Self::Nzbget,
    ];

    /// The storage-contract string for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Qbittorrent => KIND_QBITTORRENT,
            Self::Soulseek => KIND_SOULSEEK,
            Self::Sabnzbd => KIND_SABNZBD,
            Self::Nzbget => KIND_NZBGET,
        }
    }

    /// The program's own name, for a sentence the operator reads.
    #[must_use]
    pub const fn product_name(self) -> &'static str {
        match self {
            Self::Qbittorrent => "qBittorrent",
            Self::Soulseek => "slskd",
            Self::Sabnzbd => "SABnzbd",
            Self::Nzbget => "NZBGet",
        }
    }

    /// The kind a storage `kind` string names, or [`None`] for an unknown
    /// string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    /// The auth kinds a client of this kind may be configured with.
    #[must_use]
    pub const fn auth_kinds(self) -> &'static [DownloadClientAuthKind] {
        match self {
            Self::Qbittorrent => &[
                DownloadClientAuthKind::Subnet,
                DownloadClientAuthKind::Password,
            ],
            Self::Soulseek | Self::Sabnzbd => &[DownloadClientAuthKind::ApiKey],
            Self::Nzbget => &[DownloadClientAuthKind::Password],
        }
    }

    /// Whether a client of this kind can service a release of any kind in `urls`.
    #[must_use]
    pub fn accepts_any(self, urls: &[ReleaseUrlKind]) -> bool {
        urls.iter().any(|&url| self.accepts_kind(url))
    }

    /// Whether a client of this kind can service a release of kind `url`.
    #[must_use]
    pub const fn accepts_kind(self, url: ReleaseUrlKind) -> bool {
        match self {
            Self::Qbittorrent => {
                matches!(url, ReleaseUrlKind::Magnet | ReleaseUrlKind::TorrentFile)
            }
            Self::Soulseek => matches!(url, ReleaseUrlKind::PeerFolder),
            Self::Sabnzbd | Self::Nzbget => matches!(url, ReleaseUrlKind::NzbFile),
        }
    }
}

impl fmt::Display for DownloadClientKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a download client authenticates.
///
/// Each variant's [`Self::as_str`] is the exact string persisted in the
/// `download_clients.auth_kind` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DownloadClientAuthKind {
    /// The client trusts the caller's subnet; no credentials.
    Subnet,
    /// A username and a password.
    Password,
    /// An API key, stored as the password.
    ApiKey,
}

impl DownloadClientAuthKind {
    pub const ALL: [Self; 3] = [Self::Subnet, Self::Password, Self::ApiKey];

    /// The storage-contract string for this auth kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Subnet => AUTH_KIND_SUBNET,
            Self::Password => AUTH_KIND_PASSWORD,
            Self::ApiKey => AUTH_KIND_API_KEY,
        }
    }

    /// The auth kind a storage `auth_kind` string names, or [`None`] for an
    /// unknown string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl fmt::Display for DownloadClientAuthKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a release is handed to a download client, without its address or
/// content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseUrlKind {
    /// A `magnet:` URI.
    Magnet,
    /// A `.torrent` file.
    TorrentFile,
    /// An `.nzb` file.
    NzbFile,
    /// A peer-addressed folder (`slsk://`).
    PeerFolder,
}

#[cfg(test)]
mod test {
    use super::{DownloadClientAuthKind, DownloadClientKind, ReleaseUrlKind};

    #[test]
    fn each_kind_is_named_as_its_program_names_itself() {
        assert_eq!(
            ["qBittorrent", "slskd", "SABnzbd", "NZBGet"],
            [
                DownloadClientKind::Qbittorrent,
                DownloadClientKind::Soulseek,
                DownloadClientKind::Sabnzbd,
                DownloadClientKind::Nzbget,
            ]
            .map(DownloadClientKind::product_name),
        );
    }

    #[test]
    fn every_kind_round_trips_through_its_storage_string() {
        for kind in DownloadClientKind::ALL {
            assert_eq!(Some(kind), DownloadClientKind::parse(kind.as_str()));
        }
        for auth in DownloadClientAuthKind::ALL {
            assert_eq!(Some(auth), DownloadClientAuthKind::parse(auth.as_str()));
        }
    }

    #[test]
    fn storage_strings_are_the_exact_contract() {
        assert_eq!(
            vec!["qbittorrent", "soulseek", "sabnzbd", "nzbget"],
            DownloadClientKind::ALL.map(DownloadClientKind::as_str),
        );
        assert_eq!(
            vec!["subnet", "password", "api_key"],
            DownloadClientAuthKind::ALL.map(DownloadClientAuthKind::as_str),
        );
        assert_eq!("sabnzbd", DownloadClientKind::Sabnzbd.to_string());
        assert_eq!("api_key", DownloadClientAuthKind::ApiKey.to_string());
    }

    #[test]
    fn unknown_strings_do_not_parse() {
        assert_eq!(None, DownloadClientKind::parse("transmission"));
        assert_eq!(None, DownloadClientKind::parse(""));
        assert_eq!(None, DownloadClientAuthKind::parse("kerberos"));
        assert_eq!(None, DownloadClientAuthKind::parse(""));
    }

    #[test]
    fn each_kind_takes_its_own_auth_kinds() {
        use DownloadClientAuthKind::{ApiKey, Password, Subnet};
        assert_eq!(
            vec![
                (DownloadClientKind::Qbittorrent, vec![Subnet, Password]),
                (DownloadClientKind::Soulseek, vec![ApiKey]),
                (DownloadClientKind::Sabnzbd, vec![ApiKey]),
                (DownloadClientKind::Nzbget, vec![Password]),
            ],
            DownloadClientKind::ALL
                .into_iter()
                .map(|kind| (kind, kind.auth_kinds().to_vec()))
                .collect::<Vec<_>>(),
            "qBittorrent trusts a subnet or logs in, NZBGet logs in, slskd and SABnzbd take a key",
        );
    }

    #[test]
    fn each_kind_accepts_its_release_kinds() {
        let release_kinds = [
            ReleaseUrlKind::Magnet,
            ReleaseUrlKind::TorrentFile,
            ReleaseUrlKind::NzbFile,
            ReleaseUrlKind::PeerFolder,
        ];
        assert_eq!(
            vec![
                (DownloadClientKind::Qbittorrent, [true, true, false, false]),
                (DownloadClientKind::Soulseek, [false, false, false, true]),
                (DownloadClientKind::Sabnzbd, [false, false, true, false]),
                (DownloadClientKind::Nzbget, [false, false, true, false]),
            ],
            DownloadClientKind::ALL
                .into_iter()
                .map(|kind| (kind, release_kinds.map(|url| kind.accepts_kind(url))))
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn a_kind_accepts_a_set_of_release_kinds_when_it_accepts_one_of_them() {
        let qbittorrent = DownloadClientKind::Qbittorrent;

        assert_eq!(
            (true, false, false),
            (
                qbittorrent.accepts_any(&[ReleaseUrlKind::NzbFile, ReleaseUrlKind::Magnet]),
                qbittorrent.accepts_any(&[ReleaseUrlKind::NzbFile, ReleaseUrlKind::PeerFolder]),
                qbittorrent.accepts_any(&[]),
            ),
            "one accepted kind in the set is enough; none, or an empty set, is not",
        );
    }
}

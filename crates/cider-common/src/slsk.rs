//! A Soulseek peer address, `slsk://<peer>/<path>`: its one parse and the
//! forms it is written in; and slskd's API-key header, application state and
//! the reader of the numbers in its answers.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use url::Url;

use crate::path;

/// The scheme every Soulseek address starts with.
pub const SCHEME: &str = "slsk://";

/// The separators a peer path is split on.
// slskd paths are Windows-style, and slskd itself splits on both.
pub const SEPARATORS: [char; 2] = ['\\', '/'];

/// The request header slskd reads its API key from.
pub const API_KEY_HEADER: &str = "X-API-Key";

// slskd's `SoulseekClientStates` flags; its server `state` joins the set ones with `SERVER_STATE_JOIN`.
const SERVER_STATE_FLAGS: [&str; 7] = [
    "None",
    "Disconnected",
    "Connected",
    "LoggedIn",
    "Connecting",
    "LoggingIn",
    DISCONNECTING,
];
const DISCONNECTING: &str = "Disconnecting";
const SERVER_STATE_JOIN: &str = ", ";
const NOT_A_SERVER_STATE: &str = "not a Soulseek server state";
const NOT_LOGGED_IN: &str = "slskd is not logged in to the Soulseek network";

/// A Soulseek peer and a path in its shares, each as the peer writes it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SlskAddress {
    /// The peer's username, case-sensitive.
    pub peer: String,
    /// A folder or file path in the peer's shares.
    pub path: String,
}

impl SlskAddress {
    /// The address of `peer`'s folder `dir`, without trailing separators.
    #[must_use]
    pub fn folder(peer: String, dir: &str) -> Self {
        Self {
            peer,
            path: dir.trim_end_matches(SEPARATORS).to_owned(),
        }
    }

    /// The address `raw` writes, or `None` when it lacks the scheme or a `/`
    /// after the peer, or holds a malformed `%` escape or invalid UTF-8.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let (peer, path) = raw.strip_prefix(SCHEME)?.split_once('/')?;
        Some(Self {
            peer: path::percent_decode(peer)?,
            path: path::percent_decode(path)?,
        })
    }

    /// Whether the peer and the path are each non-empty and free of ASCII
    /// control characters.
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        [&self.peer, &self.path]
            .into_iter()
            .all(|half| !half.is_empty() && !has_control_char(half))
    }

    /// The handle a download client keys this folder's batch on: every byte
    /// outside the URL unreserved set, `.` included, percent-encoded.
    #[must_use]
    pub fn client_handle(&self) -> String {
        format!(
            "{SCHEME}{}/{}",
            path::encode_path_segment(&self.peer),
            path::encode_path_segment(&self.path)
        )
    }

    /// The link a search row gives this file, encoded as the handle is, or
    /// `None` when `url` refuses it.
    #[must_use]
    pub fn file_url(&self) -> Option<Url> {
        Url::parse(&self.client_handle()).ok()
    }

    /// The link an album folder is grabbed by, `.` kept literal, or `None`
    /// when `url` refuses it.
    #[must_use]
    pub fn folder_grab_url(&self) -> Option<Url> {
        // A folder's release id hashes this exact output, so the folder link
        // keeps `.` literal: the handle's encoding would change every Soulseek
        // folder release id and orphan its blocklist rows. Both decode alike.
        Url::parse(&format!(
            "{SCHEME}{}/{}",
            path::encode_unreserved(&self.peer),
            path::encode_unreserved(&self.path)
        ))
        .ok()
    }
}

/// Whether `name` holds an ASCII control character.
#[must_use]
pub fn has_control_char(name: &str) -> bool {
    // Only the ASCII ones: a real name in an older 8-bit encoding can read
    // as holding U+0080 to U+009F.
    name.contains(|c: char| c.is_ascii_control())
}

/// Deserializes a number of slskd's answer, `None` for any value `N` cannot
/// hold and for one that is no whole number.
///
/// # Errors
/// The deserializer's own error, when the value is no JSON at all.
pub fn stated_number<'de, D, N>(deserializer: D) -> Result<Option<N>, D::Error>
where
    D: Deserializer<'de>,
    N: TryFrom<u64>,
{
    Value::deserialize(deserializer)
        .map(|value| value.as_u64().and_then(|number| N::try_from(number).ok()))
}

/// slskd's answer to `GET /api/v0/application`; a server state holding a
/// word that is not one of slskd's own flags does not decode.
#[derive(Debug, Deserialize)]
pub struct SlskdApplication {
    server: SlskdServer,
}

impl SlskdApplication {
    /// Why slskd is off the Soulseek network, naming its server state, or
    /// `None` while it is connected and logged in.
    #[must_use]
    pub fn offline_reason(&self) -> Option<String> {
        (!self.is_logged_in()).then(|| {
            format!(
                "{NOT_LOGGED_IN} (its server state is {})",
                self.server.state
            )
        })
    }

    /// Whether slskd is connected and logged in to the Soulseek network.
    #[must_use]
    pub const fn is_logged_in(&self) -> bool {
        self.server.is_connected && self.server.is_logged_in
    }

    /// Whether slskd's server state holds the `Disconnecting` flag.
    #[must_use]
    pub fn is_disconnecting(&self) -> bool {
        self.server
            .state
            .split(SERVER_STATE_JOIN)
            .any(|flag| flag == DISCONNECTING)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SlskdServer {
    #[serde(deserialize_with = "server_state")]
    state: String,
    is_connected: bool,
    is_logged_in: bool,
}

// Only a state made of known flags is kept, so an error naming it repeats no other slskd text.
fn server_state<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let state = String::deserialize(deserializer)?;
    if state
        .split(SERVER_STATE_JOIN)
        .all(|flag| SERVER_STATE_FLAGS.contains(&flag))
    {
        Ok(state)
    } else {
        Err(D::Error::custom(NOT_A_SERVER_STATE))
    }
}

#[cfg(test)]
mod test {
    use proptest::prelude::*;

    use super::{SlskAddress, SlskdApplication, stated_number};

    // ASCII, non-ASCII, both separators and the URL metacharacters.
    const PEER: &str = "[a-zA-Z0-9 ./\\\\%?#Üïé日本-]{1,12}";

    const PEERS_AND_PATHS: [(&str, &str); 7] = [
        ("Peer", "Album"),
        ("MixedCase", "Album/"),
        ("a/b", r"Music\Album\"),
        ("ev/il?x#y", r"Music\.."),
        ("Ünï", "a.b"),
        ("Peer", "Déjà Vu"),
        ("Peer", ".."),
    ];

    #[test]
    fn a_handle_parses_back_to_its_peer_and_path() {
        let parsed: Vec<Option<SlskAddress>> = PEERS_AND_PATHS
            .into_iter()
            .map(|(peer, path)| {
                let address = SlskAddress {
                    peer: peer.to_owned(),
                    path: path.to_owned(),
                };
                SlskAddress::parse(&address.client_handle())
            })
            .collect();
        let expected: Vec<Option<SlskAddress>> = PEERS_AND_PATHS
            .into_iter()
            .map(|(peer, path)| {
                Some(SlskAddress {
                    peer: peer.to_owned(),
                    path: path.to_owned(),
                })
            })
            .collect();
        assert_eq!(expected, parsed);
    }

    #[test]
    fn a_folder_address_drops_its_trailing_separators() {
        assert_eq!(
            (
                SlskAddress {
                    peer: "p".to_owned(),
                    path: r"Music\Album".to_owned(),
                },
                SlskAddress {
                    peer: "p".to_owned(),
                    path: "Album".to_owned(),
                },
            ),
            (
                SlskAddress::folder("p".to_owned(), r"Music\Album\/"),
                SlskAddress::folder("p".to_owned(), "Album"),
            ),
        );
    }

    #[test]
    fn an_address_with_an_empty_half_or_an_ascii_control_character_is_not_well_formed() {
        assert_eq!(
            vec![true, true, false, false, false, false, false, false],
            [
                ("peer", r"Music\Déjà Vu"),
                ("peer", "Don\u{92}t"),
                ("", "Album"),
                ("peer", ""),
                ("pe\ner", "Album"),
                ("peer", "\0\\Album"),
                ("peer", "Al\u{1f}bum"),
                ("peer", "Album\u{7f}"),
            ]
            .into_iter()
            .map(|(peer, path)| {
                SlskAddress {
                    peer: peer.to_owned(),
                    path: path.to_owned(),
                }
                .is_well_formed()
            })
            .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn a_number_reads_as_stated_only_within_its_range() {
        fn read<N: TryFrom<u64>>(json: &str) -> Option<N> {
            stated_number(&mut serde_json::Deserializer::from_str(json)).expect("a JSON value")
        }
        assert_eq!(
            vec![Some(0), Some(u32::MAX), None, None, None, None, None],
            [
                "0",
                "4294967295",
                "4294967296",
                "-1",
                "1.5",
                "null",
                r#""1""#
            ]
            .map(read::<u32>),
        );
        assert_eq!(
            vec![Some(u64::MAX), None, None],
            ["18446744073709551615", "18446744073709551616", "-1"].map(read::<u64>),
        );
    }

    #[test]
    fn an_address_without_its_scheme_a_path_or_a_whole_escape_does_not_parse() {
        assert_eq!(
            vec![None; 5],
            [
                "slsk://peer",
                "magnet:?xt=x",
                "http://peer/Album",
                "slsk://peer/Album%2",
                "slsk://pe%GGer/Album",
            ]
            .into_iter()
            .map(SlskAddress::parse)
            .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn a_folder_link_keeps_dots_and_parses_back_like_the_handle() {
        let address = SlskAddress {
            peer: "p.q".to_owned(),
            path: r"@@abc\Music\Album\01 - Song.flac".to_owned(),
        };
        let link = address.folder_grab_url().expect("a folder link");
        assert_eq!(
            (
                "slsk://p.q/%40%40abc%5CMusic%5CAlbum%5C01%20-%20Song.flac",
                Some(address),
            ),
            (link.as_str(), SlskAddress::parse(link.as_str())),
        );
    }

    #[test]
    fn a_folder_link_parses_back_to_a_non_ascii_peer_and_path() {
        let address = SlskAddress {
            peer: "Ünï".to_owned(),
            path: "Na\u{00ef}ve \u{65e5}\u{672c}".to_owned(),
        };
        let link = address.folder_grab_url().expect("a folder link");
        assert_eq!(Some(address), SlskAddress::parse(link.as_str()));
    }

    #[test]
    fn an_application_off_the_network_names_its_state_and_a_logged_in_one_nothing() {
        let reason = |state: &str, connected: bool, logged_in: bool| {
            serde_json::from_value::<SlskdApplication>(serde_json::json!({
                "version": {"full": "0.26.2.0"},
                "server": {"state": state, "isConnected": connected, "isLoggedIn": logged_in},
            }))
            .expect("the application state decodes")
            .offline_reason()
        };
        assert_eq!(
            (
                None,
                Some(
                    "slskd is not logged in to the Soulseek network (its server state is Disconnecting)"
                        .to_owned()
                ),
                Some(
                    "slskd is not logged in to the Soulseek network (its server state is Connected, LoggingIn)"
                        .to_owned()
                ),
            ),
            (
                reason("Connected, LoggedIn", true, true),
                reason("Disconnecting", false, false),
                reason("Connected, LoggingIn", true, false),
            ),
        );
    }

    #[test]
    fn a_server_state_reads_disconnecting_and_logged_in_only_from_whole_flags() {
        let read = |state: &str, connected: bool, logged_in: bool| {
            let application = serde_json::from_value::<SlskdApplication>(serde_json::json!({
                "server": {"state": state, "isConnected": connected, "isLoggedIn": logged_in},
            }))
            .expect("the application state decodes");
            (application.is_disconnecting(), application.is_logged_in())
        };
        assert_eq!(
            vec![(true, false), (false, false), (false, true), (false, false)],
            vec![
                read("Disconnecting", false, false),
                read("Disconnected", false, false),
                read("Connected, LoggedIn", true, true),
                read("Connected, LoggingIn", true, false),
            ],
        );
    }

    #[test]
    fn a_server_state_holding_a_word_slskd_never_writes_does_not_decode() {
        let err = serde_json::from_value::<SlskdApplication>(serde_json::json!({
            "server": {"state": "Connected, Hacked", "isConnected": true, "isLoggedIn": true},
        }))
        .expect_err("an unknown flag is refused");
        assert!(
            err.to_string().starts_with("not a Soulseek server state"),
            "the refusal names no slskd text: {err}"
        );
    }

    proptest! {
        #[test]
        fn any_folder_handle_parses_back_to_its_peer_and_path(peer in PEER, path in path()) {
            let handle = SlskAddress::folder(peer.clone(), &path).client_handle();
            prop_assert_eq!(Some(SlskAddress { peer, path }), SlskAddress::parse(&handle));
        }

        #[test]
        fn any_folder_link_parses_back_to_its_peer_and_path(peer in PEER, path in path()) {
            let address = SlskAddress { peer, path };
            let parsed = address
                .folder_grab_url()
                .map(|link| SlskAddress::parse(link.as_str()));
            prop_assert!(
                parsed.as_ref().is_none_or(|back| back.as_ref() == Some(&address)),
                "{:?} read back as {:?}",
                address,
                parsed
            );
        }
    }

    // A path with no trailing separator that is never `.` or `..`, which the
    // `url` crate collapses as a dot segment.
    fn path() -> impl Strategy<Value = String> {
        prop_oneof![
            "[a-zA-Z0-9 ./\\\\%?#Üïé日本-]{0,15}[a-zA-Z0-9 %?#Üïé日本-]",
            "[a-zA-Z0-9 /\\\\%?#Üïé日本-][a-zA-Z0-9 ./\\\\%?#Üïé日本-]{0,14}\\.",
        ]
    }
}

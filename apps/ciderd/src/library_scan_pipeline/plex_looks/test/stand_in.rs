//! A Plex that keeps what it is told, over the calls the looks make.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_http::test_util;
use cider_mediaserver::{PlexClient, PlexConfig, PlexSections};
use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

pub const MUSIC: &str = "7";
const PLEX_FOLDER: &str = "/data/Music";

/// An album's entry as the stand-in shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    pub artist: String,
    pub title: String,
    /// Below the section's folder.
    pub files: Vec<String>,
    pub genre: Vec<String>,
    pub style: Vec<String>,
    pub locked: BTreeSet<String>,
    /// The identity of the cover it shows.
    pub cover: Option<String>,
    /// The identity of its artist's picture, shown while there is no cover.
    pub artist_s: Option<String>,
    /// The identities of the covers it lists, one shown among them included.
    pub covers: Vec<String>,
}

impl Entry {
    fn shown(&self) -> Option<&str> {
        self.cover.as_deref().or(self.artist_s.as_deref())
    }

    // Shows and locks `cover`, or answers `otherwise` when there is none.
    fn choose(&mut self, cover: Option<String>, otherwise: u16) -> ResponseTemplate {
        if cover.is_none() {
            return ResponseTemplate::new(otherwise);
        }
        self.cover = cover;
        self.locked.insert("thumb".to_owned());
        ResponseTemplate::new(200)
    }
}

/// A picture of 16 by 16 points, light and dark in turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    /// How many of its 256 points are turned round, from the top. An even number
    /// makes it alike to one with none by 1 less a 128th of that number.
    pub turned: usize,
    /// The red, green and blue of its light points.
    pub light: [u8; 3],
    /// Those of its dark ones.
    pub dark: [u8; 3],
}

impl Picture {
    // The head of a PNG.
    fn whole(self) -> Vec<u8> {
        [
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".as_slice(),
            &self.width.to_be_bytes(),
            &self.width.to_be_bytes(),
        ]
        .concat()
    }

    // Two pixels a point each way.
    fn small(self) -> Vec<u8> {
        let pixels = (0..32 * 32).flat_map(|pixel| {
            let point = pixel / 64 * 16 + pixel % 32 / 2;
            let is_light = (point % 2 == 0) != (point < self.turned);
            if is_light { self.light } else { self.dark }
        });
        b"P6\n32 32\n255\n".iter().copied().chain(pixels).collect()
    }
}

#[derive(Debug, Default)]
pub struct Shown {
    pub entries: BTreeMap<String, Entry>,
    /// The pictures it can hand over, by a cover's identity or a web address.
    pub pictures: BTreeMap<String, Picture>,
    /// The status it answers with in place of a picture, by a cover's identity or
    /// a web address.
    pub unread: BTreeMap<String, u16>,
    /// Whether an entry's covers are listed from the second ask on alone.
    pub lists_covers_late: bool,
    /// The status it answers a path holding one of these with.
    pub fails: Vec<(String, u16)>,
    /// The `METHOD path` it leaves unanswered.
    pub stalls_at: Option<String>,
    /// Each request as `METHOD path`, in the order they came.
    pub asked: Vec<String>,
    /// What each whole picture was asked for by, in the order they came.
    pub handed_over: Vec<String>,
    asked_for_covers: BTreeSet<String>,
}

#[derive(Clone, Default)]
struct StandIn(Arc<Mutex<Shown>>);

pub struct Plex {
    server: MockServer,
    shown: StandIn,
}

impl Plex {
    pub async fn new() -> Self {
        let server = MockServer::start().await;
        let shown = StandIn::default();
        Mock::given(any())
            .respond_with(shown.clone())
            .mount(&server)
            .await;
        Self { server, shown }
    }

    pub fn client(&self) -> Arc<PlexClient> {
        client_at(&self.server.uri())
    }

    /// Read or change what it shows.
    pub fn with<T>(&self, act: impl FnOnce(&mut Shown) -> T) -> T {
        act(&mut self.shown.lock())
    }

    pub fn change(&self, key: &str, act: impl FnOnce(&mut Entry)) {
        self.with(|shown| act(shown.entries.get_mut(key).expect("the entry is shown")));
    }

    pub fn entry(&self, key: &str) -> Entry {
        self.with(|shown| shown.entries.get(key).cloned())
            .expect("the entry is shown")
    }

    /// What was asked since the last time, as `METHOD path`.
    pub fn take_asked(&self) -> Vec<String> {
        self.with(|shown| std::mem::take(&mut shown.asked))
    }
}

pub fn client_at(url: &str) -> Arc<PlexClient> {
    PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse(url).expect("a base url"),
            SecretString::new("plex-token"),
            PlexSections {
                movies: None,
                series: None,
                music: Some(MUSIC.to_owned()),
            },
            test_util::open_egress(),
        ),
        test_util::roomy_bucket(),
        test_util::fast_retry(1),
    )
    .map(Arc::new)
    .expect("a Plex client")
}

// What a cover's picture is asked for by: a web address by itself, one that Plex
// stores by a path of the server. Neither is taken for the other.
fn picture_key(identity: &str) -> String {
    if identity.contains("://") && !identity.starts_with("https://") {
        format!("/library/metadata/1/file?url={identity}")
    } else {
        identity.to_owned()
    }
}

impl StandIn {
    fn lock(&self) -> MutexGuard<'_, Shown> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Respond for StandIn {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.lock().answer(request)
    }
}

fn rows(name: &str, rows: &[Value]) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_json(json!({ "MediaContainer": { "size": rows.len(), name: rows } }))
}

fn tags(names: &[String]) -> Vec<Value> {
    names.iter().map(|name| json!({ "tag": name })).collect()
}

fn pair(request: &Request, name: &str) -> Option<String> {
    request
        .url
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

impl Shown {
    fn answer(&mut self, request: &Request) -> ResponseTemplate {
        let path = request.url.path().to_owned();
        let line = format!("{} {path}", request.method);
        self.asked.push(line.clone());
        if let Some((_, status)) = self.fails.iter().find(|(part, _)| line.contains(part)) {
            return ResponseTemplate::new(*status);
        }
        if self.stalls_at.as_ref() == Some(&line) {
            return ResponseTemplate::new(200).set_delay(Duration::from_hours(1));
        }
        let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        match (request.method.as_str(), segments.as_slice()) {
            ("GET", ["library", "sections"]) => rows(
                "Directory",
                &[json!({ "key": MUSIC, "type": "artist", "Location": [{ "path": PLEX_FOLDER }] })],
            ),
            ("GET", ["library", "sections", MUSIC, "all"]) => self.with_files(request),
            ("PUT", ["library", "sections", MUSIC, "all"]) => self.write_tags(request),
            ("GET", ["photo", ":", "transcode"]) => self.hand_over(request),
            (method, ["library", "metadata", key, rest @ ..]) => {
                self.of_entry(request, method, key, rest)
            }
            _ => ResponseTemplate::new(404),
        }
    }

    fn hand_over(&mut self, request: &Request) -> ResponseTemplate {
        let key = pair(request, "url").unwrap_or_default();
        let is_small = pair(request, "format").as_deref() == Some("ppm");
        if !is_small {
            self.handed_over.push(key.clone());
        }
        let is_asked_for = |identity: &String| picture_key(identity) == key;
        let mut unread = self.unread.iter();
        if let Some((_, status)) = unread.find(|(identity, _)| is_asked_for(identity)) {
            return ResponseTemplate::new(*status);
        }
        let mut pictures = self.pictures.iter();
        match pictures.find(|(identity, _)| is_asked_for(identity)) {
            None => ResponseTemplate::new(404),
            Some((_, picture)) if is_small => {
                ResponseTemplate::new(200).set_body_bytes(picture.small())
            }
            Some((_, picture)) => ResponseTemplate::new(200).set_body_bytes(picture.whole()),
        }
    }

    // As Plex does: a comma means "or", and one written as `%2C` is not read as one.
    fn with_files(&self, request: &Request) -> ResponseTemplate {
        let text = pair(request, "file").unwrap_or_default();
        let found: Vec<Value> = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry.files.iter().any(|file| {
                    let path = format!("{PLEX_FOLDER}/{file}");
                    text.split(',').any(|piece| path.contains(piece))
                })
            })
            .map(|(key, entry)| {
                json!({ "ratingKey": key, "title": entry.title, "parentTitle": entry.artist })
            })
            .collect();
        rows("Metadata", &found)
    }

    // As Plex does: a name not taken out stays beside the new ones.
    fn write_tags(&mut self, request: &Request) -> ResponseTemplate {
        let key = pair(request, "id").unwrap_or_default();
        let Some(entry) = self.entries.get_mut(&key) else {
            return ResponseTemplate::new(404);
        };
        for (name, field) in [("genre", &mut entry.genre), ("style", &mut entry.style)] {
            let gone: Vec<String> = pair(request, &format!("{name}[].tag.tag-"))
                .map(|gone| {
                    gone.split(',')
                        .map(|one| one.replace("%2C", ",").replace("%25", "%"))
                        .collect()
                })
                .unwrap_or_default();
            field.retain(|one| !gone.contains(one));
            for (_, new) in request.url.query_pairs().filter(|(key, _)| {
                key.starts_with(&format!("{name}[")) && key.ends_with("].tag.tag")
            }) {
                let new = new.into_owned();
                if !field.contains(&new) {
                    field.push(new);
                }
            }
            if pair(request, &format!("{name}.locked")).as_deref() == Some("1") {
                entry.locked.insert(name.to_owned());
            }
        }
        ResponseTemplate::new(200)
    }

    fn of_entry(
        &mut self,
        request: &Request,
        method: &str,
        key: &str,
        rest: &[&str],
    ) -> ResponseTemplate {
        let Some(entry) = self.entries.get_mut(key) else {
            return ResponseTemplate::new(404);
        };
        match (method, rest) {
            ("GET", []) => rows(
                "Metadata",
                &[json!({
                    "ratingKey": key,
                    "thumb": entry.shown().map(picture_key),
                    "parentThumb": entry.artist_s.as_deref().map(picture_key),
                    "Genre": tags(&entry.genre),
                    "Style": tags(&entry.style),
                    "Field": entry
                        .locked
                        .iter()
                        .map(|name| json!({ "name": name, "locked": true }))
                        .collect::<Vec<_>>(),
                })],
            ),
            ("GET", ["children"]) => rows(
                "Metadata",
                &entry
                    .files
                    .iter()
                    .map(|file| {
                        let file = format!("{PLEX_FOLDER}/{file}");
                        json!({ "Media": [{ "Part": [{ "file": file }] }] })
                    })
                    .collect::<Vec<_>>(),
            ),
            ("GET", ["posters"]) => {
                let first = self.asked_for_covers.insert(key.to_owned());
                let listed: Vec<Value> = entry
                    .covers
                    .iter()
                    .filter(|_| !(first && self.lists_covers_late))
                    .map(|cover| {
                        json!({
                            "key": picture_key(cover),
                            "ratingKey": cover,
                            "selected": Some(cover) == entry.cover.as_ref(),
                        })
                    })
                    .collect();
                rows("Metadata", &listed)
            }
            ("PUT", ["poster"]) => {
                let chosen = pair(request, "url").filter(|cover| entry.covers.contains(cover));
                entry.choose(chosen, 400)
            }
            ("POST", ["posters"]) => {
                let fetched = pair(request, "url")
                    .filter(|address| !self.unread.contains_key(address))
                    .filter(|address| self.pictures.contains_key(address));
                entry.choose(fetched, 500)
            }
            ("PUT", ["merge"]) => {
                let others = pair(request, "ids").unwrap_or_default();
                let files: Vec<String> = others
                    .split(',')
                    .filter_map(|other| self.entries.remove(other))
                    .flat_map(|other| other.files)
                    .collect();
                if let Some(entry) = self.entries.get_mut(key) {
                    entry.files.extend(files);
                }
                ResponseTemplate::new(200)
            }
            _ => ResponseTemplate::new(404),
        }
    }
}

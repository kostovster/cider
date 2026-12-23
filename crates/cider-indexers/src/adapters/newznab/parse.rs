//! Parse a newznab / torznab RSS response into typed [`Release`] rows.
//!
//! An item's base RSS fields are overlaid by its `<torznab:attr>` and
//! `<newznab:attr>` values (seeders, leechers, size, categories, IMDb id). An
//! `<enclosure>` or attr element reads the same self-closing or as a start/end
//! pair; CDATA text is taken as written, never reference-decoded.

use std::collections::BTreeSet;

use cider_core::{ImdbId, IndexerCategory, ReleaseProtocol};
use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimeParser;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::reader::Reader;
use url::Url;

use crate::error::{ParseErrorKind, ParseFailure};
use crate::release::Release;
use crate::trackers;

const TAG_ITEM: &[u8] = b"item";
const TAG_TITLE: &[u8] = b"title";
// Standard RSS enclosure element; its `url` attribute is the download.
const TAG_ENCLOSURE: &[u8] = b"enclosure";
// Standard RSS link element; fallback download target.
const TAG_LINK: &[u8] = b"link";
// Standard RSS publication-date element (RFC 2822).
const TAG_PUBDATE: &[u8] = b"pubDate";
// Standard RSS category element (carries a Newznab numeric code).
const TAG_CATEGORY: &[u8] = b"category";
const TAG_TORZNAB_ATTR: &[u8] = b"torznab:attr";
const TAG_NEWZNAB_ATTR: &[u8] = b"newznab:attr";

// The URL scheme of a magnet link, a torrent whatever feed serves it.
const MAGNET_SCHEME: &str = "magnet";

const ATTR_URL: &[u8] = b"url";
// `length` attribute on `<enclosure>` (size in bytes).
const ATTR_LENGTH: &[u8] = b"length";
const ATTR_NAME: &[u8] = b"name";
const ATTR_VALUE: &[u8] = b"value";

// torznab attribute name carrying the byte size.
const ATTR_VAL_SIZE: &str = "size";
const ATTR_VAL_SEEDERS: &str = "seeders";
const ATTR_VAL_LEECHERS: &str = "leechers";
// torznab attribute name carrying the peer count (seeders + leechers).
const ATTR_VAL_PEERS: &str = "peers";
const ATTR_VAL_CATEGORY: &str = "category";
// newznab / torznab attribute name carrying the IMDb id as a bare number.
const ATTR_VAL_IMDB: &str = "imdb";
// torznab attribute name carrying the IMDb id in its `tt…` form.
const ATTR_VAL_IMDBID: &str = "imdbid";

#[derive(Default)]
struct ItemFields {
    title: Option<String>,
    enclosure_url: Option<String>,
    link: Option<String>,
    pub_date: Option<String>,
    size_bytes: Option<u64>,
    seeders: Option<u32>,
    leechers: Option<u32>,
    peers: Option<u32>,
    categories: BTreeSet<IndexerCategory>,
    imdb_id: Option<ImdbId>,
}

impl ItemFields {
    fn apply_text(&mut self, field: &[u8], value: &str) {
        match field {
            TAG_TITLE => self.title = Some(value.to_owned()),
            TAG_LINK => self.link = Some(value.to_owned()),
            TAG_PUBDATE => self.pub_date = Some(value.to_owned()),
            TAG_CATEGORY => {
                if let Ok(code) = value.trim().parse::<u16>() {
                    self.categories.insert(IndexerCategory::from(code));
                }
            }
            _ => {}
        }
    }

    fn apply_element(&mut self, element: &BytesStart<'_>) {
        match element.name().as_ref() {
            TAG_ENCLOSURE => self.apply_enclosure(element),
            TAG_TORZNAB_ATTR | TAG_NEWZNAB_ATTR => self.apply_torznab_attr(element),
            _ => {}
        }
    }

    fn apply_enclosure(&mut self, element: &BytesStart<'_>) {
        if let Some(url) = trackers::attribute(element, ATTR_URL) {
            self.enclosure_url = Some(url);
        }
        if let Some(size) =
            trackers::attribute(element, ATTR_LENGTH).and_then(|raw| raw.parse::<u64>().ok())
        {
            self.size_bytes = Some(size);
        }
    }

    fn apply_torznab_attr(&mut self, element: &BytesStart<'_>) {
        if let (Some(name), Some(value)) = (
            trackers::attribute(element, ATTR_NAME),
            trackers::attribute(element, ATTR_VALUE),
        ) {
            match name.as_str() {
                ATTR_VAL_SIZE => self.size_bytes = value.parse::<u64>().ok().or(self.size_bytes),
                ATTR_VAL_SEEDERS => self.seeders = value.parse::<u32>().ok(),
                ATTR_VAL_LEECHERS => self.leechers = value.parse::<u32>().ok(),
                ATTR_VAL_PEERS => self.peers = value.parse::<u32>().ok(),
                ATTR_VAL_CATEGORY => {
                    if let Ok(code) = value.parse::<u16>() {
                        self.categories.insert(IndexerCategory::from(code));
                    }
                }
                // An item may carry both forms. The first valid one stays, as
                // it does when several indexers return the release, and a
                // placeholder or malformed one leaves the slot open.
                ATTR_VAL_IMDB | ATTR_VAL_IMDBID if self.imdb_id.is_none() => {
                    self.imdb_id = ImdbId::from_indexer(&value);
                }
                _ => {}
            }
        }
    }

    // Returns `None` when a mandatory field (title, download URL, size, publish date) is missing or unparseable — the caller skips such items rather than failing the whole response.
    fn into_release(self, protocol: ReleaseProtocol) -> Option<Release> {
        let download = self
            .enclosure_url
            .or(self.link)
            .and_then(|raw| Url::parse(&raw).ok());
        let published = self.pub_date.as_deref().and_then(parse_rfc2822);
        let leechers = self.leechers.or_else(|| match (self.peers, self.seeders) {
            (Some(peers), Some(seeders)) => Some(peers.saturating_sub(seeders)),
            _ => None,
        });
        match (self.title, download, self.size_bytes, published) {
            (Some(title), Some(download_url), Some(size_bytes), Some(published_at)) => {
                Some(Release {
                    title,
                    protocol: if download_url.scheme() == MAGNET_SCHEME {
                        ReleaseProtocol::Torrent
                    } else {
                        protocol
                    },
                    download_url,
                    size_bytes,
                    seeders: self.seeders,
                    leechers,
                    published_at,
                    categories: self.categories,
                    source_signals: None,
                    audio: None,
                    imdb_id: self.imdb_id,
                })
            }
            _ => None,
        }
    }
}

/// Parse a newznab / torznab RSS body into release rows downloaded over
/// `protocol`; a magnet link is a [`ReleaseProtocol::Torrent`] whatever
/// `protocol` says.
///
/// Malformed XML returns [`ParseErrorKind::MalformedXml`], though a bare `&`
/// in an element's text is kept as written. Individual items missing a
/// mandatory field are skipped; a body that parses but yields no items
/// returns an empty vector, not an error.
///
/// # Errors
/// Returns the offending detail string plus [`ParseErrorKind`] when the
/// body is not well-formed XML.
pub fn releases(body: &str, protocol: ReleaseProtocol) -> Result<Vec<Release>, ParseFailure> {
    let mut reader = Reader::from_str(body);
    let config = reader.config_mut();
    // No per-event text trimming: a reference splits an element's text into
    // several events, and trimming each would eat the spaces around it. The
    // assembled value is trimmed once instead.
    // Surface truncated / mismatched markup as a parse error rather than
    // silently stopping at EOF with a partial result.
    config.check_end_names = true;
    // Keep a bare `&` in text as written, as attribute values do, rather than
    // failing the whole feed.
    config.allow_dangling_amp = true;
    let mut releases: Vec<Release> = Vec::new();
    let mut current: Option<ItemFields> = None;
    let mut pending_text: Option<Vec<u8>> = None;
    let mut pending_value = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break Ok(releases),
            Ok(Event::Start(start)) => {
                let name = start.name();
                if name.as_ref() == TAG_ITEM {
                    current = Some(ItemFields::default());
                } else if let Some(item) = current.as_mut() {
                    item.apply_element(&start);
                    pending_text = text_target(name.as_ref());
                    pending_value.clear();
                }
            }
            Ok(Event::Empty(empty)) => {
                if let Some(item) = current.as_mut() {
                    item.apply_element(&empty);
                }
            }
            Ok(Event::Text(text)) => {
                if pending_text.is_some()
                    && let Ok(decoded) = text.decode()
                {
                    pending_value.push_str(&decoded);
                }
            }
            Ok(Event::GeneralRef(reference)) => {
                if pending_text.is_some() {
                    push_reference(&mut pending_value, &reference);
                }
            }
            Ok(Event::CData(cdata)) => {
                if pending_text.is_some()
                    && let Ok(decoded) = cdata.decode()
                {
                    pending_value.push_str(&decoded);
                }
            }
            Ok(Event::End(end)) => {
                if let (Some(item), Some(field)) = (current.as_mut(), pending_text.take()) {
                    item.apply_text(&field, pending_value.trim());
                }
                if end.name().as_ref() == TAG_ITEM
                    && let Some(release) =
                        current.take().and_then(|item| item.into_release(protocol))
                {
                    releases.push(release);
                }
            }
            Ok(_) => {}
            Err(err) => {
                break Err(ParseFailure {
                    detail: err.to_string(),
                    kind: ParseErrorKind::MalformedXml,
                });
            }
        }
    }
}

fn text_target(name: &[u8]) -> Option<Vec<u8>> {
    match name {
        TAG_TITLE | TAG_LINK | TAG_PUBDATE | TAG_CATEGORY => Some(name.to_vec()),
        _ => None,
    }
}

fn push_reference(value: &mut String, reference: &BytesRef<'_>) {
    if let Ok(name) = reference.decode() {
        value.push_str(&trackers::resolve_references(&format!("&{name};")));
    }
}

fn parse_rfc2822(raw: &str) -> Option<Timestamp> {
    DateTimeParser::new().parse_timestamp(raw.trim()).ok()
}

#[cfg(test)]
mod test;

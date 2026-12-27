//! The rules by which cider's names go into a song, one set for every format: a
//! [`Head`] says how its format carries a field.

use cider_core::MbId;
use lofty::tag::{ItemKey, TagType};

use super::{SongTags, SourceRelease, TitleTags};

const COMPILATION_FLAG_SET: &str = "1";
const SOURCE_RELEASE_KEYS: [ItemKey; 11] = [
    ItemKey::Barcode,
    ItemKey::CatalogNumber,
    ItemKey::Label,
    ItemKey::Publisher,
    ItemKey::ReleaseCountry,
    ItemKey::OriginalMediaType,
    ItemKey::MusicBrainzReleaseType,
    ItemKey::OriginalReleaseDate,
    ItemKey::ReleaseDate,
    ItemKey::Script,
    ItemKey::SetSubtitle,
];
const TOTAL_SEPARATOR: char = '/';

/// A disc or track number as a field holds it, with the total beside it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Numbered {
    pub number: Option<u32>,
    pub total: Option<u32>,
}

impl Numbered {
    pub fn parse(text: &str) -> Self {
        let read = |part: &str| part.trim().parse().ok();
        match text.split_once(TOTAL_SEPARATOR) {
            Some((number, total)) => Self {
                number: read(number),
                total: read(total),
            },
            None => Self {
                number: read(text),
                total: None,
            },
        }
    }
}

/// The keys a player reads a field from beside the one lofty's key table names.
pub struct Spellings {
    pub album_artists: &'static [&'static str],
    pub disc_totals: &'static [&'static str],
    pub track_totals: &'static [&'static str],
    pub recordings: &'static [&'static str],
    pub releases: &'static [&'static str],
    pub release_tracks: &'static [&'static str],
    pub source_release: &'static [&'static str],
}

/// One tag of a song, whose fields are read and changed by their native keys;
/// what is never named keeps its bytes.
pub trait Head {
    const TYPE: TagType;
    const SPELLINGS: Spellings;

    fn native(key: ItemKey) -> Option<&'static str> {
        key.map_key(Self::TYPE)
    }

    /// Every value `key` holds, one that does not decode as a text no name is.
    fn values(&self, key: &'static str) -> Vec<String>;

    /// Give `key` the one value `value`, where its first entry stood.
    fn put(&mut self, key: &'static str, value: &str);

    fn remove(&mut self, key: &'static str);

    fn numbers(&self, key: &'static str) -> Vec<Numbered> {
        self.values(key)
            .iter()
            .map(|value| Numbered::parse(value))
            .collect()
    }

    fn put_number(&mut self, key: &'static str, number: u16, total: u16);
}

/// Write `wanted` into every tag of one song; `false` when each name was there
/// already, whatever became of the totals.
pub fn name<H: Head>(wanted: &TitleTags, heads: &mut [H]) -> bool {
    let write = Write::judge(wanted, heads);
    let mut named = false;
    for head in heads {
        named |= write.name(head);
    }
    named
}

/// The native keys a write of `wanted` may put, change or take away.
pub fn own_keys<H>(wanted: &TitleTags) -> Vec<&'static str>
where
    H: Head,
{
    let song = wanted.song.as_ref();
    let is_dropped = matches!(wanted.source_release, SourceRelease::Dropped { .. });
    let names = [
        (
            true,
            &[
                ItemKey::AlbumTitle,
                ItemKey::AlbumTitleSortOrder,
                ItemKey::AlbumArtist,
                ItemKey::AlbumArtistSortOrder,
                ItemKey::MusicBrainzReleaseId,
                ItemKey::MusicBrainzTrackId,
            ][..],
        ),
        (wanted.year.is_some(), &[ItemKey::RecordingDate]),
        (
            wanted.release_group.is_some(),
            &[ItemKey::MusicBrainzReleaseGroupId],
        ),
        (
            wanted.album_artist_id.is_some(),
            &[ItemKey::MusicBrainzReleaseArtistId],
        ),
        (
            song.is_some_and(|song| song.title.is_some()),
            &[ItemKey::TrackTitle, ItemKey::TrackTitleSortOrder],
        ),
        (
            song.is_some_and(|song| song.recording.is_some()),
            &[ItemKey::MusicBrainzRecordingId],
        ),
        (
            song.is_some(),
            &[
                ItemKey::DiscNumber,
                ItemKey::DiscTotal,
                ItemKey::TrackNumber,
                ItemKey::TrackTotal,
            ],
        ),
        (is_dropped, &SOURCE_RELEASE_KEYS),
        (is_dropped, &[ItemKey::FlagCompilation]),
    ];
    let spellings = [
        (true, H::SPELLINGS.album_artists),
        (true, H::SPELLINGS.releases),
        (true, H::SPELLINGS.release_tracks),
        (song.is_some(), H::SPELLINGS.disc_totals),
        (song.is_some(), H::SPELLINGS.track_totals),
        (is_dropped, H::SPELLINGS.source_release),
    ];
    names
        .into_iter()
        .filter(|(is_own, _keys)| *is_own)
        .flat_map(|(_is_own, keys)| keys)
        .filter_map(|key| H::native(*key))
        .chain(
            spellings
                .into_iter()
                .filter(|(is_own, _keys)| *is_own)
                .flat_map(|(_is_own, keys)| keys)
                .copied(),
        )
        .collect()
}

// What the song says as a whole, which decides for each of its tags.
struct Write<'tags> {
    wanted: &'tags TitleTags,
    names_a_recording: bool,
    // Its release and release track belong to another release than the album's.
    of_another_release: bool,
}

impl<'tags> Write<'tags> {
    fn judge<H: Head>(wanted: &'tags TitleTags, heads: &[H]) -> Self {
        let held = |key: ItemKey, spellings: &'static [&'static str]| -> Vec<String> {
            heads
                .iter()
                .flat_map(|head| {
                    H::native(key)
                        .iter()
                        .chain(spellings)
                        .flat_map(|key| head.values(key))
                        .collect::<Vec<String>>()
                })
                .filter(|value| !value.trim().is_empty())
                .collect()
        };
        let names_another = |held: &[String], wanted: &MbId| {
            held.iter()
                .any(|id| !id.trim().eq_ignore_ascii_case(wanted.as_str()))
        };
        let of_another_group = wanted.release_group.as_ref().is_some_and(|group| {
            names_another(&held(ItemKey::MusicBrainzReleaseGroupId, &[]), group)
        });
        let releases = held(ItemKey::MusicBrainzReleaseId, H::SPELLINGS.releases);
        Self {
            wanted,
            names_a_recording: !held(ItemKey::MusicBrainzRecordingId, H::SPELLINGS.recordings)
                .is_empty(),
            of_another_release: wanted.release.as_ref().map_or(of_another_group, |release| {
                names_another(&releases, release) || (releases.is_empty() && of_another_group)
            }),
        }
    }

    fn name<H: Head>(&self, head: &mut H) -> bool {
        let id = |id: Option<&MbId>| id.map(ToString::to_string);
        let song = self.wanted.song.as_ref();
        let marks = self.drop_source_release(head);
        let releases = self.of_another_release && self.drop_release(head);
        let named = [
            (
                ItemKey::AlbumTitle,
                Some(self.wanted.album.clone()),
                Some(ItemKey::AlbumTitleSortOrder),
            ),
            (
                ItemKey::AlbumArtist,
                Some(self.wanted.album_artist.clone()),
                Some(ItemKey::AlbumArtistSortOrder),
            ),
            (
                ItemKey::TrackTitle,
                song.and_then(|song| song.title.clone()),
                Some(ItemKey::TrackTitleSortOrder),
            ),
            (
                ItemKey::MusicBrainzReleaseGroupId,
                id(self.wanted.release_group.as_ref()),
                None,
            ),
            (
                ItemKey::MusicBrainzReleaseId,
                id(self.wanted.release.as_ref()),
                None,
            ),
            (
                ItemKey::MusicBrainzReleaseArtistId,
                id(self.wanted.album_artist_id.as_ref()),
                None,
            ),
            (
                ItemKey::MusicBrainzRecordingId,
                id(song
                    .and_then(|song| song.recording.as_ref())
                    .filter(|_recording| !self.names_a_recording)),
                None,
            ),
        ]
        .into_iter()
        .fold(false, |changed, (key, wanted, sorted_by)| {
            wanted.is_some_and(|wanted| put_text(head, key, &wanted, sorted_by)) || changed
        });
        let spelled = self.drop_other_album_artists(head);
        let dated = self.date(head);
        let numbered = song.is_some_and(|song| number(head, song));
        marks || releases || named || spelled || dated || numbered
    }

    fn drop_other_album_artists<H: Head>(&self, head: &mut H) -> bool {
        remove_where(head, H::SPELLINGS.album_artists, |value| {
            value != self.wanted.album_artist
        })
    }

    fn drop_release<H: Head>(&self, head: &mut H) -> bool {
        let release = self
            .wanted
            .release
            .is_none()
            .then(|| H::native(ItemKey::MusicBrainzReleaseId))
            .flatten();
        let gone: Vec<&'static str> = release
            .into_iter()
            .chain(H::native(ItemKey::MusicBrainzTrackId))
            .chain(H::SPELLINGS.releases.iter().copied())
            .chain(H::SPELLINGS.release_tracks.iter().copied())
            .collect();
        remove_where(head, &gone, |_value| true)
    }

    fn drop_source_release<H: Head>(&self, head: &mut H) -> bool {
        match self.wanted.source_release {
            SourceRelease::Kept => false,
            SourceRelease::Dropped { compilation } => {
                let gone: Vec<&'static str> = SOURCE_RELEASE_KEYS
                    .into_iter()
                    .chain((!compilation).then_some(ItemKey::FlagCompilation))
                    .filter_map(H::native)
                    .chain(H::SPELLINGS.source_release.iter().copied())
                    .collect();
                let marks = remove_where(head, &gone, |_value| true);
                let releases = self.drop_release(head);
                let flagged = compilation
                    && put_text(head, ItemKey::FlagCompilation, COMPILATION_FLAG_SET, None);
                marks || releases || flagged
            }
        }
    }

    // A date within the album's year stays as it is.
    fn date<H: Head>(&self, head: &mut H) -> bool {
        let year = self.wanted.year.map(|year| year.to_string());
        year.zip(H::native(ItemKey::RecordingDate))
            .is_some_and(|(year, key)| {
                let dates = head.values(key);
                // The longer of two says more; of two alike the first stays.
                let date = dates
                    .iter()
                    .rev()
                    .filter(|date| date.starts_with(&year))
                    .max_by_key(|date| date.len())
                    .unwrap_or(&year);
                let differs = dates != [date.as_str()];
                if differs {
                    head.put(key, date);
                }
                differs
            })
    }
}

// `true` when the number differed; a total that differs alone is written, but is
// no reason to write the song.
fn number<H: Head>(head: &mut H, song: &SongTags) -> bool {
    [
        (
            ItemKey::DiscNumber,
            ItemKey::DiscTotal,
            H::SPELLINGS.disc_totals,
            song.disc,
            song.disc_total,
        ),
        (
            ItemKey::TrackNumber,
            ItemKey::TrackTotal,
            H::SPELLINGS.track_totals,
            song.track,
            song.track_total,
        ),
    ]
    .into_iter()
    .fold(false, |changed, (key, total_key, spellings, wanted, total)| {
        H::native(key)
            .zip(H::native(total_key))
            .is_some_and(|(key, total_key)| {
                let numbers = head.numbers(key);
                let differs = !matches!(numbers.as_slice(), [only] if only.number == Some(u32::from(wanted)));
                let total_beside = numbers.first().and_then(|first| first.total);
                let total_differs = if key == total_key {
                    total_beside != Some(u32::from(total))
                } else {
                    total_beside.is_some_and(|beside| beside != u32::from(total))
                };
                if differs || total_differs {
                    head.put_number(key, wanted, total);
                }
                put_total(head, total_key, key != total_key, spellings, total);
                differs
            })
            || changed
    })
}

fn put_total<H: Head>(
    head: &mut H,
    key: &'static str,
    has_own_field: bool,
    spellings: &'static [&'static str],
    total: u16,
) {
    let says = |value: &str| Numbered::parse(value).number == Some(u32::from(total));
    if has_own_field && !matches!(head.values(key).as_slice(), [only] if says(only)) {
        head.put(key, &total.to_string());
    }
    remove_where(head, spellings, |value| !says(value));
}

fn put_text<H: Head>(head: &mut H, key: ItemKey, wanted: &str, sorted_by: Option<ItemKey>) -> bool {
    H::native(key).is_some_and(|key| {
        let differs = head.values(key) != [wanted];
        if differs {
            head.put(key, wanted);
            if let Some(sorted_by) = sorted_by.and_then(H::native) {
                head.remove(sorted_by);
            }
        }
        differs
    })
}

// `true` when a value of one of `keys` was `foreign`, whose key is then gone.
fn remove_where<H, F>(head: &mut H, keys: &[&'static str], foreign: F) -> bool
where
    H: Head,
    F: Fn(&str) -> bool,
{
    keys.iter().fold(false, |changed, key| {
        let goes = head.values(key).iter().any(|value| foreign(value));
        if goes {
            head.remove(key);
        }
        goes || changed
    })
}

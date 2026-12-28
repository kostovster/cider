use std::sync::Arc;
use std::time::Duration;

use cider_common::redact;
use cider_core::Genre;
use cider_mediaserver::{
    AlbumEntry, HeldAlbum, MusicSection, PlexClient, PlexError, TagField, Tags,
};
use cider_storage::{DueLook, LooksDue, PlexLook, Storage, StorageError};
use jiff::{SignedDuration, Timestamp};
use tokio::time::Instant;

use crate::stopping::StopSignal;

use self::covers::Sharpened;
use super::plex_merge;

mod covers;

const ALBUMS_PER_PASS: u32 = 100;
// No album is begun later in a pass, so slow sources of covers hold up the next review pass no longer.
const PASS_BEGINS_ALBUMS_FOR: Duration = Duration::from_mins(10);

// Plex asks its online sources once a list of covers is read and lists what they answer some seconds later.
const COVERS_COME_IN: Duration = Duration::from_secs(5);

// Plex scans a folder at its own pace after an import or a move.
const SETTLES_IN: SignedDuration = SignedDuration::from_mins(10);

// The weekly read of the artists' albums has brought every vote it brings by then.
const VOTES_COME_IN: SignedDuration = SignedDuration::from_hours(7 * 24);

const SOON: SignedDuration = SignedDuration::from_hours(1);
// After a look that left something open, or at an album that changed lately, whose entry Plex may still split or make anew.
const LOOKED_AT_AGAIN_IN: [SignedDuration; 4] = [
    SOON,
    SignedDuration::from_hours(6),
    SignedDuration::from_hours(24),
    SignedDuration::from_hours(7 * 24),
];
const CHANGED_LATELY: SignedDuration = SignedDuration::from_hours(7 * 24);

// Finds an entry Plex made anew for another reason, and asks again for covers that were not there.
const A_MONTH: SignedDuration = SignedDuration::from_hours(30 * 24);

/// Gives each album's entry in Plex the genres cider picked and a sharper cover,
/// while the switch for it is on.
pub struct AlbumLooks {
    plex: Option<Arc<PlexClient>>,
    stop: StopSignal,
    covers_come_in: Duration,
}

struct Looked {
    look: PlexLook,
    // Nothing is left to come back for soon.
    settled: bool,
    tally: Tally,
    failure: Option<PlexError>,
}

impl Looked {
    // What was done before the failure stands.
    fn failed(mut self, err: PlexError) -> Self {
        self.settled = false;
        self.tally.failed = 1;
        self.failure = Some(err);
        self
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Tally {
    looked_at: usize,
    genres_written: usize,
    covers_changed: usize,
    not_shown: usize,
    failed: usize,
}

#[derive(Debug, Default)]
struct Pass {
    tally: Tally,
    first_error: Option<String>,
}

impl Pass {
    fn add(&mut self, album: Tally, error: Option<String>) {
        self.tally.looked_at += album.looked_at;
        self.tally.genres_written += album.genres_written;
        self.tally.covers_changed += album.covers_changed;
        self.tally.not_shown += album.not_shown;
        self.tally.failed += album.failed;
        self.first_error = self.first_error.take().or(error);
    }
}

impl AlbumLooks {
    pub const fn new(plex: Option<Arc<PlexClient>>, stop: StopSignal) -> Self {
        Self {
            plex,
            stop,
            covers_come_in: COVERS_COME_IN,
        }
    }

    /// Look at the albums due, a bounded number, one after another; a Plex that
    /// does not answer ends the pass, and so does the word that cider stops,
    /// between two albums. With no Plex client, or the switch off, nothing is
    /// asked or written.
    ///
    /// # Errors
    /// The storage failure that ended the pass.
    pub async fn pass(&self, storage: &Storage, now: Timestamp) -> Result<(), StorageError> {
        let Some(plex) = &self.plex else {
            return Ok(());
        };
        if !storage.plex_settings().get().await?.genres_and_covers {
            return Ok(());
        }
        let when = LooksDue {
            now,
            settled_before: now - SETTLES_IN,
            unvoted_since: now - VOTES_COME_IN,
        };
        let due = storage.plex_looks().due(when, ALBUMS_PER_PASS).await?;
        if due.is_empty() {
            return Ok(());
        }
        let mut pass = Pass::default();
        let ended = match plex.music_section().await {
            Ok(Some(section)) => {
                self.look_at_all(storage, plex, &section, &due, now, &mut pass)
                    .await?
            }
            Ok(None) => return Ok(()),
            Err(err) => Some(err),
        };
        log_pass(&pass, ended.as_ref());
        Ok(())
    }

    // Answers the failure of a Plex that would fail the next album too.
    async fn look_at_all(
        &self,
        storage: &Storage,
        plex: &PlexClient,
        section: &MusicSection,
        due: &[DueLook],
        now: Timestamp,
        pass: &mut Pass,
    ) -> Result<Option<PlexError>, StorageError> {
        let started = Instant::now();
        for album in due {
            if self.stop.is_given() || PASS_BEGINS_ALBUMS_FOR <= started.elapsed() {
                break;
            }
            // An album deleted since the read is in no list.
            let held = plex_merge::held_albums(storage, &[album.album_id]).await?;
            let Some(held) = held.first() else {
                continue;
            };
            let looked = self
                .look_at(storage, plex, section, album, held, now)
                .await?;
            let error = looked
                .failure
                .as_ref()
                .map(|err| redact::log_excerpt(&err.to_string()));
            tracing::debug!(
                album_id = album.album_id,
                not_shown = looked.tally.not_shown,
                genres_written = looked.tally.genres_written,
                covers_changed = looked.tally.covers_changed,
                error,
                "an album was looked at in Plex",
            );
            pass.add(looked.tally, error);
            let next_at = now + looked_at_again_in(album, looked.settled, now);
            storage
                .plex_looks()
                .record(album, &looked.look, next_at)
                .await?;
            if let Some(err) = looked.failure.filter(PlexError::holds_for_every_request) {
                return Ok(Some(err));
            }
        }
        Ok(None)
    }

    async fn look_at(
        &self,
        storage: &Storage,
        plex: &PlexClient,
        section: &MusicSection,
        album: &DueLook,
        held: &HeldAlbum,
        now: Timestamp,
    ) -> Result<Looked, StorageError> {
        let mut looked = Looked {
            look: album.last.clone().unwrap_or_default(),
            settled: false,
            tally: Tally {
                looked_at: 1,
                ..Tally::default()
            },
            failure: None,
        };
        let entry = match write_genres(plex, section, album, held, &mut looked).await {
            Ok(Some(entry)) => entry,
            Ok(None) => {
                looked.tally.not_shown = 1;
                return Ok(looked);
            }
            Err(err) => return Ok(looked.failed(err)),
        };
        if 0 < looked.tally.genres_written {
            // A cover can take a minute, and names that cider locked with no record of it read as someone's.
            storage
                .plex_looks()
                .record(album, &looked.look, now + SOON)
                .await?;
        }
        looked.settled = true;
        Ok(
            match self.sharpen(plex, album, &entry, now, &mut looked).await {
                Ok(()) => looked,
                Err(err) => looked.failed(err),
            },
        )
    }

    async fn sharpen(
        &self,
        plex: &PlexClient,
        album: &DueLook,
        entry: &AlbumEntry,
        now: Timestamp,
        looked: &mut Looked,
    ) -> Result<(), PlexError> {
        let sought_lately = looked
            .look
            .covers_sought_at
            .is_some_and(|sought_at| now < sought_at + A_MONTH);
        // Plex locks a cover cider puts up, so one no longer locked was given back.
        let given_back = looked.look.cover_put_up;
        if entry.cover_locked || given_back || sought_lately {
            return Ok(());
        }
        looked.look.covers_sought_at = None;
        let release_group = album.release_group.as_ref();
        match covers::sharpen(plex, entry, release_group, self.covers_come_in).await? {
            Sharpened::SharpEnough => {}
            Sharpened::Changed => {
                looked.look.cover_put_up = true;
                looked.tally.covers_changed = 1;
            }
            Sharpened::NoneSharper => looked.look.covers_sought_at = Some(now),
            Sharpened::ArchiveFailed => looked.settled = false,
        }
        Ok(())
    }
}

// The album's entry, its genres written; `None` when Plex shows none.
async fn write_genres(
    plex: &PlexClient,
    section: &MusicSection,
    album: &DueLook,
    held: &HeldAlbum,
    looked: &mut Looked,
) -> Result<Option<AlbumEntry>, PlexError> {
    let Some(entry) = plex.album_entry(section, held).await? else {
        return Ok(None);
    };
    if looked.look.entry.as_deref() != Some(entry.key.as_str()) {
        looked.look = PlexLook {
            entry: Some(entry.key.clone()),
            ..PlexLook::default()
        };
    }
    let names = shown_names(&album.genres);
    let fields: Vec<TagField> = TagField::ALL
        .into_iter()
        .filter(|field| {
            let written = written_into(&mut looked.look, *field)
                .as_deref()
                .map(shown_names);
            is_to_write(entry.tags(*field), &names, written.as_deref())
        })
        .collect();
    if !fields.is_empty() {
        plex.write_tags(section, &entry, &fields, &names).await?;
        looked.tally.genres_written = 1;
        for field in fields {
            *written_into(&mut looked.look, field) = Some(album.genres.clone());
        }
    }
    Ok(Some(entry))
}

const fn written_into(look: &mut PlexLook, field: TagField) -> &mut Option<Vec<Genre>> {
    match field {
        TagField::Genre => &mut look.genre,
        TagField::Style => &mut look.style,
    }
}

fn log_pass(pass: &Pass, ended: Option<&PlexError>) {
    let Tally {
        looked_at,
        genres_written,
        covers_changed,
        not_shown,
        failed,
    } = pass.tally;
    let first_error = pass.first_error.as_ref().map(tracing::field::display);
    if let Some(err) = ended {
        tracing::warn!(
            looked_at,
            genres_written,
            covers_changed,
            not_shown,
            failed,
            first_error,
            error = %redact::log_excerpt(&err.to_string()),
            "Plex did not answer, so the albums' genres and covers wait for a later pass",
        );
    } else {
        tracing::info!(
            looked_at,
            genres_written,
            covers_changed,
            not_shown,
            failed,
            first_error,
            "looked at the albums' genres and covers in Plex",
        );
    }
}

fn looked_at_again_in(album: &DueLook, settled: bool, now: Timestamp) -> SignedDuration {
    if settled && album.changed_at + CHANGED_LATELY <= now {
        return A_MONTH;
    }
    usize::try_from(album.asked)
        .ok()
        .and_then(|asked| LOOKED_AT_AGAIN_IN.get(asked))
        .copied()
        .unwrap_or(A_MONTH)
}

fn shown_names(genres: &[Genre]) -> Vec<String> {
    genres.iter().map(Genre::shown).collect()
}

// Whether a field showing `tags` is to show `names` instead. `written` is what
// cider last wrote into it. A locked field that shows anything else is someone's,
// and one unlocked since was given back until the names are others.
fn is_to_write(tags: &Tags, names: &[String], written: Option<&[String]>) -> bool {
    !names.is_empty()
        && written.map_or(!tags.locked, |written| {
            !are_same(names, written) && (!tags.locked || are_same(&tags.names, written))
        })
}

// Plex keeps one spelling of a name for a whole library and lists names in an order of its own.
fn are_same(one: &[String], other: &[String]) -> bool {
    let folded = |names: &[String]| {
        let mut names: Vec<String> = names.iter().map(|name| name.to_lowercase()).collect();
        names.sort_unstable();
        names
    };
    folded(one) == folded(other)
}

#[cfg(test)]
mod test;

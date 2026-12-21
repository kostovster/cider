# Changelog

What changed for someone who runs cider, newest version first. Each version says what to do before and after the upgrade; "Nothing to do" means pull the image and start it.

**Before every upgrade, take a snapshot of the database**, with cider stopped. It is the way back if you need the older version again:

```bash
docker compose stop cider
sqlite3 ./data/cider.db ".backup './cider.db.pre-upgrade'"
```

To go back, stop cider, put the snapshot in place of `cider.db`, delete `cider.db-wal` and `cider.db-shm` if they exist, and start the older image.

**Upgrading from a version before v0.68.0:** read the [upgrade notes of v0.68.0](https://github.com/kostovster/cider/blob/v0.69.0/UPGRADING-v0.68.0.md) first. They cover every earlier version. v0.68.0 is the last version before the source was published. Comments in the database migrations name documents that are not part of this repository, such as `RUNBOOK.md` and the ADRs; the upgrade notes they call `docs/cutover.md` are these.

## Unreleased

- The notices that confirm an action, such as approving a request, follow the chosen theme; in the dark theme they used to be light.
- Soulseek searches spell names the way people name their folders: `&`, `+` and `and` are left out, and so is a word with an apostrophe, or with an accented letter while a plain word remains, so albums such as `April's Neck Brace` are found; torrent and Usenet searches are unchanged. Before a download, a song title that starts with a number (`4U`, `555Hz`) fits its file, a song left without a file takes one the import would accept, a file named for the title with another number (another volume) fits no song, and on albums of one to three songs the Soulseek folder or file must name the album artist, as must every Soulseek file the single-song search takes to fill a partly held album, compilations excepted.
- Movie and TV copies with the same score are no longer picked in the order of their names. The copy higher in the quality profile comes first, so a movie profile that lists 2160p first now gets 4K copies, which are large downloads (often 18 to 40 GB). Among those, an original web copy (WEB-DL) goes before a re-encode (WEBRip), and a copy that names no second language before one that does (MULTi, DUAL, two languages). Nothing that was accepted before is refused, and music keeps its order.
- The Requests page and the requester's My requests page follow an open request by themselves, every 5 seconds, from searching to downloading to done; the Requests page used to keep showing "Searching" while the title was already downloading.
- A single or long mix whose song sits inside a bigger Soulseek folder, which the album search cannot fetch, is now also searched as a single song once the album's own searches found nothing twice, and that one file is fetched; the album search keeps running. A folder cider barred after two refused downloads still bars its files until the bar runs out (14 days), unless you remove it from the blocklist in Settings, Downloading.
- A movie or an episode the library scan takes in records the quality its file name states (`Bluray-1080p`, `1080p.BluRay`), as a downloaded one does; it used to show an unknown quality. A file in a Plex extras folder still records none. This version runs migration 0129, which changes data only: it fills in the quality of the movie and episode files already recorded with none whose names end in cider's own quality tag (`Heat (1995) Bluray-1080p.mkv`). Nothing to do before or after. "Unmonitor what already meets its cutoff" can now count such titles. To go back one version: restore the snapshot, or, with cider stopped, run only the `-- 0129` step of `examples/sql/soft-rollback-to-v0.50.0.sql` (`DELETE FROM _sqlx_migrations WHERE version = 129;`), which removes only the version; the filled-in qualities stay, and the older version reads them. Running the whole file takes the database back to v0.50.0.
- A single song cider downloads to complete an album is no longer refused when its length is within 2 seconds of any length MusicBrainz lists for that recording, when its title carries a note such as `[Bandcamp bonus track]` or a remixer's name with an accent, or when its title tag is cut off at 30 characters (the file name is read instead); while MusicBrainz does not answer, such a download waits, as an album's does. A file without tags is now checked by its length like any other, a file named like `10-artist_title` is track 10, three more spellings of one title agree (`Armada's ... mix` and `Armadas ... Remix`, `Latin1/4` and `Latin 1/4`, a guest credit in brackets that opens with `con`), and an MP3 whose date tag is malformed is read. These change what a file matches, so the matching rules move to version 13: in the days after the upgrade cider downloads once more the releases the older rules refused, so expect a wave of repeat Soulseek, torrent and Usenet downloads for incomplete albums. At start-up the check of files an album download brought before the 10-second length rule now also judges files without tags; `ciderd rejudge-plan`, run from the new image against a copy of your data folder, prints what it would do. This part needs no migration and nothing before or after. To go back, start the older image: it keeps treating what version 13 judged as judged, so nothing is downloaded a third time.

## v0.69.0

- cider is open source, under the GNU General Public License, version 3.
- The image can be pulled without signing in to GitHub.

No database migration. Nothing to do.

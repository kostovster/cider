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
- The release list no longer grabs the same copy twice for one title: after a grab its button reads Grabbed until you search again, and a copy that is already downloading for that title is refused with the reason under its row. The same copy can still be grabbed for two different titles. For API callers, the grab routes of movies, series, seasons, episodes and albums now answer 409 Conflict for a copy already downloading for the same title.
- A torrent or Usenet copy whose title states an MP3 rate below 320 (V0, V2, VBR, 256 kbps, "WEB - MP3 - V0") is listed and ranked as MP3 V0, the last resort after every FLAC and MP3 320 copy; it used to read MP3 320. A music profile that does not list MP3 V0 now refuses such copies. A format joined to its neighbours with dashes or brackets ("Artist-Album-24BIT-WEB-FLAC-2022-GROUP") is read too, so the source's category no longer decides it. A title with WEB in it, filed under a music category, now ranks on the format it names, and one naming only APE, WavPack, DSD or AIFF is refused; it used to take FLAC from a lossless category. No database migration; in the API, the `tier` of such releases changes value and no field changes.
- A single or long mix whose song sits inside a bigger Soulseek folder, which the album search cannot fetch, is now also searched as a single song once the album's own searches found nothing twice, and that one file is fetched; the album search keeps running. A folder cider barred after two refused downloads still bars its files until the bar runs out (14 days), unless you remove it from the blocklist in Settings, Downloading.
- A movie or an episode the library scan takes in records the quality its file name states (`Bluray-1080p`, `1080p.BluRay`), as a downloaded one does; it used to show an unknown quality. A file in a Plex extras folder still records none. This version runs migration 0129, which changes data only: it fills in the quality of the movie and episode files already recorded with none whose names end in cider's own quality tag (`Heat (1995) Bluray-1080p.mkv`). Nothing to do before or after. "Unmonitor what already meets its cutoff" can now count such titles. To go back one version: restore the snapshot, or, with cider stopped, run only the `-- 0129` step of `examples/sql/soft-rollback-to-v0.50.0.sql` (`DELETE FROM _sqlx_migrations WHERE version = 129;`), which removes only the version; the filled-in qualities stay, and the older version reads them. Running the whole file takes the database back to v0.50.0.
- A Soulseek album that a user keeps in disc folders (`CD1`, `Disc 2`) now downloads. cider remembers which folders the search found the album's files in and asks the user's client for each folder by itself. Before, a user running slskd answered with every disc's files in one list, so cider asked for the files in the wrong place and the user's client refused them, or your slskd refused the whole request when two discs held a file of the same name. This version runs migration 0130, which adds the table `soulseek_match_folders` and fills nothing. Nothing to do before or after. A release list left open across the upgrade cannot grab a Soulseek copy until you search again; the automatic searches are not affected. No API change. To take this change back: restore the snapshot, or, with cider stopped, run only the `-- 0130` steps of `examples/sql/soft-rollback-to-v0.50.0.sql` (`DELETE FROM _sqlx_migrations WHERE version = 130;` and `DROP TABLE soulseek_match_folders;`); every Soulseek match keeps its file count.

## v0.69.0

- cider is open source, under the GNU General Public License, version 3.
- The image can be pulled without signing in to GitHub.

No database migration. Nothing to do.

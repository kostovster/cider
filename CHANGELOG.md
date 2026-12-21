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

## v0.69.0

- cider is open source, under the GNU General Public License, version 3.
- The image can be pulled without signing in to GitHub.

No database migration. Nothing to do.

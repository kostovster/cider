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
- Movie and TV copies with the same score are no longer picked in the order of their names. The copy higher in the quality profile comes first, so a movie profile that lists 2160p first now gets 4K copies, which are large downloads (often 18 to 40 GB). Among those, an original web copy (WEB-DL) goes before a re-encode (WEBRip), and a copy that names no second language before one that does (MULTi, DUAL, two languages). Nothing that was accepted before is refused, and music keeps its order.
- The Requests page and the requester's My requests page follow an open request by themselves, every 5 seconds, from searching to downloading to done; the Requests page used to keep showing "Searching" while the title was already downloading.
- A torrent or Usenet copy whose title states an MP3 rate below 320 (V0, V2, VBR, 256 kbps, "WEB - MP3 - V0") is listed and ranked as MP3 V0, the last resort after every FLAC and MP3 320 copy; it used to read MP3 320. A music profile that does not list MP3 V0 now refuses such copies. A format joined to its neighbours with dashes or brackets ("Artist-Album-24BIT-WEB-FLAC-2022-GROUP") is read too, so the source's category no longer decides it. A title with WEB in it, filed under a music category, now ranks on the format it names, and one naming only APE, WavPack, DSD or AIFF is refused; it used to take FLAC from a lossless category. No database migration; in the API, the `tier` of such releases changes value and no field changes.

## v0.69.0

- cider is open source, under the GNU General Public License, version 3.
- The image can be pulled without signing in to GitHub.

No database migration. Nothing to do.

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
- The Requests page and the requester's My requests page follow an open request by themselves, every 5 seconds, from searching to downloading to done; the Requests page used to keep showing "Searching" while the title was already downloading.
- The release list no longer grabs the same copy twice for one title: after a grab its button reads Grabbed until you search again, and a copy that is already downloading for that title is refused with the reason under its row. The same copy can still be grabbed for two different titles. For API callers, the grab routes of movies, series, seasons, episodes and albums now answer 409 Conflict for a copy already downloading for the same title.

## v0.69.0

- cider is open source, under the GNU General Public License, version 3.
- The image can be pulled without signing in to GitHub.

No database migration. Nothing to do.

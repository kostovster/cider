# Release upgrade notes

Later versions are in [CHANGELOG.md](CHANGELOG.md).

The upgrade note for cider v0.68.0, written for an upgrade from any earlier
version: what to do before starting the new image, what each migration does,
what to expect after the upgrade, what changes for scripts calling the API, and
how to roll back. The first start of the new image runs, by itself, every
migration the database lacks:

| You run | Migrations the first start runs |
|---|---|
| v0.67.0 | none |
| v0.66.1, v0.66.0, v0.65.0 | 0128 |
| v0.64.0, v0.63.0, v0.62.0 | 0127, 0128 |
| v0.61.0, v0.60.0, v0.59.0 | 0126 to 0128 |
| v0.58.0 | 0125 to 0128 |
| v0.57.0, v0.56.1, v0.56.0 | 0124 to 0128 |
| v0.55.0 | 0121 to 0128 |
| v0.54.0, v0.53.0 | 0120 to 0128 |
| v0.52.0 | 0114 to 0128 |
| v0.51.3, v0.51.2 | 0112 to 0128 |
| v0.51.0, v0.51.1 | 0111 to 0128 |
| an earlier version | every one the database lacks |

*Before upgrading*, *After the upgrade* and *API changes (for scripts)* are
each split into groups by release, newest first. A group headed *From a
version before vX* applies when the version you run is earlier than vX: an
instance on v0.55.0 reads, in each of the three, every group from the newest
down to *From a version before v0.56.0*. A change that names no step needs
none.

Conventions used below:

- `<deploy-path>` — the cider deployment directory (holds `data/`, `config/`)
- `<backup-dir>` — where pre-upgrade snapshots are written (off the cider box if you can)

The cider data dir (`<deploy-path>/data`) must be writable by **UID 65532** (the
image's nonroot user) before any container runs against it:

```
sudo chown -R 65532:65532 <deploy-path>/data
```

## Before upgrading

### Take a snapshot, whatever version you run

**Take a snapshot of the database**, as close to the upgrade as you can, with
cider stopped. Nothing takes it for you:

```bash
docker compose stop cider   # or: sudo systemctl stop cider
sqlite3 <deploy-path>/data/cider.db ".backup '<backup-dir>/cider.db.pre-upgrade'"
```

`.backup` folds in any WAL state a killed or crashed cider left behind, which a
bare `cp` of `cider.db` would miss. From a version before v0.59.0, this
snapshot is the one way back for the releases migration 0125 unmonitors.

**From a version before v0.55.0, take a snapshot of the music files too** (on
ZFS, `zfs snapshot <dataset>@pre-upgrade`): from the first start on, the review
pass and the scan delete music files whose content the library already holds
as well or better, unreadable partial downloads beside the copies that took
their tracks, and held files cut off inside a whole copy, and nothing in cider
undoes that.

**From a version before v0.53.0, take a snapshot of the library's files**,
music, movies and TV (on ZFS, `zfs snapshot <dataset>@pre-upgrade` for each):
from the first start on, the review pass, the scan and the imports delete and
move duplicate copies of album tracks, movies and episodes, and nothing in
cider undoes that.

### From a version before v0.68.0

#### Preview the re-judge of recorded album files, and snapshot the music files

The first start moves, deletes and sets aside music files a grab landed before
the database first ran v0.67.0 or later (*After the upgrade*, below). Before
upgrading:

- **Print the plan** with the new image, while the older cider runs:

  ```bash
  docker compose pull cider
  docker compose run --rm --no-deps cider --data-dir /data rejudge-plan > rejudge-plan.out
  grep '^rejudge-plan' rejudge-plan.out | cut -f2 | jq -r '[.action, .path, .reason] | @tsv'
  ```

  It changes nothing in the data folder or the library, and prints one line
  per file the first start would move, drop, replace, set aside or leave. It
  works on a copy of the database under `TMPDIR` (else `/tmp`), which needs
  room for a second `cider.db`, and asks MusicBrainz one request a second.
- **Take a snapshot of the music files** (on ZFS, `zfs snapshot
  <dataset>@pre-upgrade`). Neither the older image nor the database snapshot
  restores a file the first start moved, deleted or set aside: the snapshot of
  the files is the one way back for them.

### From a version before v0.63.0

#### A stored download-client health other than healthy or unhealthy stops the client reads

**Storage decodes a download client's stored health once, as `healthy` or
`unhealthy`, and a row holding any other word fails every read that lists the
download clients** with a storage error naming the row and the word
(`download_clients row 3: unknown health "bogus"`): Settings › Downloading,
Home, the setup status and every grab and queue read fail while such a row
exists. cider writes only those two words, or nothing for a client never
tested, so only a row written outside cider holds another one (an older
build's `unsupported` sat only on a row of a kind cider no longer supports,
which already fails on its kind).

**Before upgrading, check the rows** (read-only, safe while cider runs; it
prints nothing when every row is fine):

```sh
sqlite3 -readonly <deploy-path>/data/cider.db \
  "SELECT id, name, health FROM download_clients WHERE health IS NOT NULL AND health NOT IN ('healthy','unhealthy')"
```

**Fix a listed row before upgrading:** Test the client in Settings ›
Downloading, which stores `healthy` or `unhealthy` over the word, or clear the
word with cider stopped:

```sh
docker compose stop cider   # or: sudo systemctl stop cider
sqlite3 <deploy-path>/data/cider.db \
  "UPDATE download_clients SET health = NULL WHERE health IS NOT NULL AND health NOT IN ('healthy','unhealthy');"
docker compose start cider  # or: sudo systemctl start cider
```

A row cleared this way reads as never tested until its next Test. After the
upgrade a listed row cannot be tested, since the Test reads the row first:
clear it with the `UPDATE` above.

### From a version before v0.62.0

Run the read-only checks the sections below give, each safe while cider runs:

- the newznab rows, to know which already carry Music (*A Usenet indexer can
  carry Music*);
- the browse roots and cleanup watch accounts (*A malformed stored browse
  roots or cleanup watch accounts value stops the read*);
- the stored episode qualities (*A stored episode quality that names no tier
  stops its read*);
- the indexers' stored categories (*An indexer's categories are read once, as
  codes*);
- the indexers' timeouts (*An indexer's timeout outside 1 to 25 seconds stops
  the reads*);
- the API keys a non-admin owns (*Demoting an admin who owns API keys is
  refused*).

#### A Usenet indexer can carry Music

**A Usenet (Newznab) indexer can now carry Music.** Nothing changes until you
tick Music on it; then cider searches it for albums and missing tracks and
checks each NZB's file list before downloading. Keep unpacking on in
SABnzbd's `cider` category, which cider created with repair, unpack, delete.
A newznab row that already carries Music, one stored before the indexer
routes refused music codes on a Usenet row, starts searching it with the
upgrade; read the rows before upgrading to know which:

```sh
sqlite3 -readonly <deploy-path>/data/cider.db \
  "SELECT id, name, categories FROM indexers WHERE kind = 'newznab';"
```

A row listing `3010` or `3040` (any `3xxx` code) is searched for music from
the first start.

**`POST /api/indexers` and `PATCH /api/indexers/{id}` store a `newznab` row's
music codes** where they answered `400`, and the indexer editor offers Music
for a Usenet indexer and keeps a ticked Music box when the type becomes Usenet.

**A single track grabbed over Usenet downloads as a one-file job.** Item fill
sends the NZB trimmed to the track's file, with no `.par2` or `.sfv`, and the
import takes the job's one file whatever name SABnzbd gave it.

**Music search-missing reads the music transports**, a Usenet NZB among them.
It refuses (`400`) only when every torrent, Usenet and Soulseek client is
blocked, so a permitted SABnzbd beside a blocked qBittorrent is a route for an
album.

#### A malformed stored browse roots or cleanup watch accounts value stops the read

**Storage decodes the browse roots and the cleanup watch accounts once, as
typed lists, and a stored value of another shape fails the storage read
itself.** cider has only ever written these two values through the API, which
writes valid lists. On a malformed one:

- `GET /api/browse-settings`, the folder picker (`GET /api/fs/browse`) and
  `GET /api/cleanup` still answer `500`, and the logged error reads
  `json column: …` instead of each route's own text;
- the cleanup loop logs `[cleanup] settings read failed; retrying` every
  minute, even while cleanup is disabled, where an enabled policy logged one
  error per firing and a disabled one stayed silent;
- `POST /api/cleanup/run?mode=execute` on a disabled policy answers `500`
  instead of `409`.

**Before upgrading, check both values** (read-only, safe while cider runs; it
prints nothing when both are fine):

```sh
sqlite3 -readonly <deploy-path>/data/cider.db \
  "SELECT 'browse_settings.roots', roots FROM browse_settings
    WHERE CASE WHEN NOT json_valid(roots) THEN 1
               WHEN json_type(roots) <> 'array' THEN 1
               ELSE EXISTS (SELECT 1 FROM json_each(browse_settings.roots) WHERE type <> 'text') END;
   SELECT 'cleanup_settings.watch_accounts', watch_accounts FROM cleanup_settings
    WHERE CASE WHEN NOT json_valid(watch_accounts) THEN 1
               WHEN json_type(watch_accounts) <> 'array' THEN 1
               ELSE EXISTS (SELECT 1 FROM json_each(cleanup_settings.watch_accounts)
                             WHERE type <> 'object'
                                OR json_type(value, '\$.id') IS NOT 'integer'
                                OR json_type(value, '\$.name') IS NOT 'text') END;"
```

**Recovery.** Save the value again through the API: `PUT /api/browse-settings`
with the roots, or `PUT /api/cleanup` with the whole policy, repairs the row.
Or, with cider stopped, set the column to `'[]'` and re-enter the values in
Settings:

```sh
docker compose stop cider   # or: sudo systemctl stop cider
sqlite3 <deploy-path>/data/cider.db \
  "UPDATE browse_settings SET roots = '[]' WHERE id = 1;"
docker compose start cider  # or: sudo systemctl start cider
```

For the watch accounts, run
`UPDATE cleanup_settings SET watch_accounts = '[]' WHERE id = 1;` instead.

#### A stored episode quality that names no tier stops its read

**Storage decodes the quality an episode file or an episode's history row
stores once, as a tier, and a stored word that names no tier fails the read
with a storage error**, where the TV import read it as `Unknown` and the cutoff
check as no tier. cider writes only a tier's own name or nothing, so only a row
written outside cider holds another word. Such a row fails every read that
loads it:

- the series page (`GET /api/series/{id}`), its episode list, history and
  files, an operator file delete and an episode's acquisition read answer
  `500`;
- the TV search of that series, the loop's and search-missing alike, fails its
  plan and its wanted check, and its TV import, its gap check, the boot re-file
  and a library scan of a folder holding the file fail;
- the cleanup of that series' episodes and the file reconcile's retirement of
  such a file once it vanishes from disk fail and are tried again on their next
  run;
- the cutoff check after an import and the operator's cutoff sweep fail;
- a series request's status line, its portal card and title page, its
  completion and the duplicate check of a new request for it fail.

Webhook payloads, API answers and the OpenAPI document are unchanged.

**Before upgrading, check the stored words** (read-only, safe while cider
runs):

```sh
sqlite3 -readonly <deploy-path>/data/cider.db \
  "SELECT DISTINCT quality FROM episode_files;
   SELECT DISTINCT quality FROM episode_history;"
```

Each line it prints must be empty (no quality) or a tier's name as cider
spells it, such as `WebDl1080p`, `BluRay1080p`, `WebDl2160p` or `Sdtv`; a
JSON-quoted `"WebDl1080p"`, a naming-scheme label such as `WEBDL-1080p` or
any other word fails the read.

**Recovery.** With cider stopped, set each such row's quality to the tier it
meant, or to none:
`UPDATE episode_files SET quality = NULL WHERE quality = '<word>';`, and the
same on `episode_history`.

#### An indexer's categories are read once, as codes

**Storage reads an indexer's categories once, as Newznab codes, and a stored
token that is no code fails the read.** The API has refused such a token on a
torrent or Usenet indexer, so only a row written outside that check holds
one. Such a row fails every read of the indexer list with a 500 whose logged
error names the row and the token, for example
`malformed stored data: indexers row 7: category "movies"`: the Settings
sources list (`GET /api/indexers`), setup status, each title's acquisition
read, every search and grab, and every movie, TV and music loop tick. `PATCH` and `DELETE` of that row read it first and answer `500` too, and
Settings cannot list it, so only SQL fixes it.

**A token reads and writes as its code.** A token stored or sent with spaces or
a leading zero (`" 2040"`, `"02040"`) reads as `2040`: `GET /api/indexers`
echoes `"2040"` from the first read after the upgrade, and a write stores
`"2040"`. The column keeps its form, a JSON array of code strings, so v0.61.0
reads every row this release writes. Routing is unchanged, since every reader
trimmed a token before.

**A torrent or Usenet indexer storing no category is no source.** It counted as
a source of every leg though the search fan-out never dialled it; now a movie,
TV or music tick whose only such indexers store none records no search and
stamps nothing, as a tick with no source does. The API has refused an empty
list on these kinds, so only a row written outside that check holds one.

**A Soulseek indexer's categories follow the same rule.** `POST /api/indexers`
and `PATCH /api/indexers/{id}` answer a Soulseek body carrying a token that is
no code with the 400 every other kind answers
(`categories must be Newznab numeric codes; invalid: …`), where they stored
it, and a Soulseek row stored with such a token fails the reads above; a
Soulseek indexer may still carry no category.

**Before upgrading, list the stored categories** (read-only, safe while cider
runs):

```sh
sqlite3 -readonly <deploy-path>/data/cider.db \
  "SELECT id, name, kind, categories FROM indexers;"
```

Each `categories` value must be a JSON array of codes written as strings, such
as `["2040","5040"]` or `[]`; any other token (`"movies"`, `"tv"`) fails the
reads above, and a torrent or Usenet row printing `[]` stops being a source.

**Recovery.** With cider stopped, back up the database, then set the row's
categories to the codes it meant, or delete the row as *A stored indexer or
download client of an unknown kind stops the reads*, below, shows:

```sh
docker compose stop cider   # or: sudo systemctl stop cider
cp <deploy-path>/data/cider.db <deploy-path>/data/cider.db.bak
sqlite3 <deploy-path>/data/cider.db \
  "UPDATE indexers SET categories = '[\"2040\",\"5040\"]' WHERE id = <id>;"
docker compose start cider  # or: sudo systemctl start cider
```

No route, OpenAPI document or configuration changes.

#### An indexer's timeout outside 1 to 25 seconds stops the reads

**Storage reads an indexer's `timeout_secs` once, as whole seconds from 1 to
25, and a stored value outside that range fails the read.** The API has
refused such a value with a 400 (`timeout_secs must be at least 1 second`,
`timeout_secs must be at most 25 seconds; got …`, texts unchanged), so only a
row written outside that check holds one. Before, a search used 25 for a value
above 25 and the shared client default for zero or a negative value, and
`GET /api/indexers` served a value above 25 as 25. Now such a row fails every
read of the indexer list with a 500 whose logged error names the row and the
value, for example `malformed stored data: indexers row 7: timeout_secs 9999`:
the Settings sources list (`GET /api/indexers`), setup status, each title's
acquisition read, every search and grab, and every movie, TV and music loop
tick. `PATCH` and `DELETE` of that row read it first and answer `500` too, and
Settings cannot list it, so only SQL fixes it.

**Before upgrading, list the timeouts outside that range** (read-only, safe
while cider runs):

```sh
sqlite3 -readonly <deploy-path>/data/cider.db \
  "SELECT id, name, timeout_secs FROM indexers
    WHERE timeout_secs IS NOT NULL AND timeout_secs NOT BETWEEN 1 AND 25;"
```

It must print nothing.

**Recovery.** With cider stopped, back up the database, then clear the row's
timeout (the shared client default) or set the seconds it meant, from 1 to 25:

```sh
docker compose stop cider   # or: sudo systemctl stop cider
cp <deploy-path>/data/cider.db <deploy-path>/data/cider.db.bak
sqlite3 <deploy-path>/data/cider.db \
  "UPDATE indexers SET timeout_secs = NULL WHERE id = <id>;"
docker compose start cider  # or: sudo systemctl start cider
```

No route, OpenAPI document or configuration changes.

#### Demoting an admin who owns API keys is refused

**`PATCH /api/users/{id}` answers `409` when it would demote an admin who owns
API keys, and changes nothing.** Its message names each key by its name and
prefix, `revoke the account's API keys before demoting it: 'automation'
(h7qpzqh4)`, and Settings › Access shows it in the account's pane. Revoke the
keys first (Revoke in the account's pane, or
`DELETE /api/users/{id}/keys/{key_id}`), then change the role. Before, the
demotion succeeded and the next start refused to boot, since its preflight
stops on any API key a non-admin owns. Renaming a key owner, resetting its
password or sending its unchanged role still succeed. The route's `409`
description in the OpenAPI document names the new refusal; no configuration
changes.

**Nothing to do on upgrade unless a non-admin already owns a key.** Such an
instance, an admin demoted since the last start while it owned keys, starts on
no version. The read-only check (safe while cider runs) prints nothing on a
healthy instance:

```sh
sqlite3 -readonly <deploy-path>/data/cider.db \
  "SELECT k.id, k.name, u.username, u.role FROM api_keys k JOIN users u ON u.id = k.user_id WHERE u.role <> 'admin';"
```

For each row it prints, with cider stopped and the database backed up, delete
the key (`DELETE FROM api_keys WHERE id = <id>;`) or give its owner the admin
role back (`UPDATE users SET role = 'admin' WHERE username = '<username>';`).

### From a version before v0.61.0

#### A stored indexer or download client of an unknown kind stops the reads

**cider reads an indexer's `kind` and a download client's `kind` and
`auth_kind` once, as it loads the row, and refuses a row whose value it does
not know.** Before, such a row listed with health `unsupported` and its
`/test` answered `501`. Now every read that loads it fails with a 500 whose
logged error names the table, the row id and the value, for example
`malformed stored data: indexers row 7: unknown kind "arenabg"`. Those reads
are the Settings lists, Home, every search and grab, the reconciler and the
health loops, and a `DELETE` of that row, so the row cannot be removed through
the API. The API has refused an unknown kind on every write, so only a row of a
kind cider no longer builds can hold one: `arenabg`, `zamunda` and
`btdirectory` were removed without a migration deleting their rows.

**`/test` never answers `501`, and no health reads `unsupported`.** The two
indexer `/test` routes and the two download-client ones answer `200` with
`healthy`, `unhealthy` or, for an indexer, `rate_limited`. The OpenAPI
document drops the two `501` responses.

**Before upgrading, list the kinds the database holds** (read-only, safe while
cider runs):

```sh
sqlite3 -readonly <deploy-path>/data/cider.db \
  "SELECT kind, COUNT(*) FROM indexers GROUP BY kind;
   SELECT kind, auth_kind, COUNT(*) FROM download_clients GROUP BY 1, 2;"
```

The indexer kinds cider builds are `newznab`, `torznab`, `the_pirate_bay`,
`internet_archive`, `rutracker` and `soulseek`; the client kinds are
`qbittorrent` (`subnet` or `password`), `soulseek` (`api_key`), `sabnzbd`
(`api_key`) and `nzbget` (`password`). Delete any other row in Settings before
upgrading, while the old version still lists it.

**Recovery, if the new version already refuses a row.** The image carries no
`sqlite3`, so delete the row from the host with cider stopped, taking the id
from the logged error. The `PRAGMA` makes the delete take the row's session,
search records and run with it, as cider's own delete does:

```sh
docker compose stop cider   # or: sudo systemctl stop cider
sqlite3 <deploy-path>/data/cider.db \
  "PRAGMA foreign_keys = ON; DELETE FROM indexers WHERE id = <id>;"
docker compose start cider  # or: sudo systemctl start cider
```

For a download client, delete from `download_clients` instead. Its open grabs
then retire past their grace and search again, as for any client deleted
with open grabs.

### From a version before v0.55.0

Skip on Scan review, before upgrading, every folder of an artist or album you
deleted that must stay out (*The review pass searches a row again and judges
it weekly*, below).

### From a version before v0.52.0

**Copy out what you want before upgrading.** On the first music import tick
after the upgrade, every download an older release held is removed with its
files and its hold ended (INFO: "music import loop removed a held refused
download with its files"); one a newer grab of the same release claims is
kept and judged for that grab. An album that had stopped searching searches
again once its backoff passes (*A music download that brings nothing new is
removed, and an album never stops searching*, below). List the held downloads
(a version before v0.40.0 has no such table and held none):

```bash
sqlite3 -readonly <deploy-path>/data/cider.db \
  "SELECT h.download_client, h.external_id, g.title FROM download_hold h JOIN grab_history g ON g.id = h.grab_id ORDER BY h.held_at"
```

### From a version before v0.51.0

**Check these:**

- **`ciderd.toml` settings, the api-key pepper and the music quality pass.**
  *Settings come only from Settings, the api-key pepper only from its file,
  and the music quality pass is retired*, below, gives three steps to take on
  the version you run now.
- **Every block `ciderd.toml` still carries:** *Leftover `ciderd.toml`
  blocks*, below.
- **Browse roots set only in `ciderd.toml`:** *Browse roots apply as soon as
  they are saved*, below.
- **A qBittorrent URL without a port, and qBittorrent's version:** *Download
  clients: one category, the qBittorrent address and version, a queue read per
  client*, below.
- **Scripts and alerts that call the API:** each change *API changes (for
  scripts)*, below, names, and on a version before v0.50.0 also *Scripts
  calling the API from a version before v0.50.0*, below.
- **On a version before v0.50.0:** *From a version before v0.50.0*, below.

#### From a version before v0.50.0

Each group says what changed in the release it names and what an instance on
an earlier version does about it. Read every group whose release is later
than the one you run, newest first: an instance on v0.45.0 reads every group
from *Before v0.50.0* down to *Before v0.45.1*. The migrations a group names
run by themselves at the first start, with the others.

##### Before v0.50.0 (migrations 0098, 0099)

- **`cider-migrate` is not in the image.** The one-time importer from Sonarr,
  Radarr, Lidarr and Seerr, its `migrate`, `parallel-run` and `import-config`
  subcommands and the `cargo xtask migrate` and `cargo xtask parallel-run`
  commands are gone. A script or compose override that starts the image with
  `--entrypoint /usr/local/bin/cider-migrate` fails: remove it. A new instance
  starts empty, or adopts files already on disk with the library scan.
- **Every download client is checked for hard links.** Each enabled client is
  checked against every root folder, at start-up and after a download client
  or root folder changes. Expect a start-up WARN for each client whose
  downloads folder sits on another filesystem than a root folder, and a row on
  Home naming each root folder imports copy into: those imports always copied.
  To have them hard-link, put that client's downloads folder on the same
  filesystem as the root folders, or accept the copies (*Root folders say what
  they hold and when they were checked*, below).
- **Music downloads in formats cider cannot import retire.** cider downloads
  only the music formats its import lands: FLAC, ALAC, WAV, MP3, Ogg Vorbis,
  Opus and AAC. A download cider grabbed for an album that holds only APE,
  WavPack, AIFF or DSD files retires within three import ticks of the upgrade:
  its release is blocklisted for good and the download is removed from its
  client with its files. Copy out any you want to keep before upgrading.
- **Counts over time are approximate for 30 days.** Migration 0098 dates each
  grab that ended before the upgrade at its grab time, so Home's and
  Downloads' 30-day counts are exact only from the upgrade on.

##### Before v0.49.0 (migrations 0088 to 0097)

- **slskd 0.26.0 or newer, with its
  `transfers.download.destination.subdirectory` set to anything but `{}`.**
  With an older slskd every Soulseek grab fails; with `{}` every Soulseek
  import fails. An instance with no slskd client can skip this.
- **A TMDB API key** in Settings › Media servers. TMDB is the only TV source:
  migration 0093 deletes a stored TVDB key, and an instance with a TVDB key and
  no TMDB key has no TV library until a TMDB key is entered (the TV pages
  answer `503` "tv library disabled: set a TMDB API key in Settings → Media
  servers"). A series keeps its TVDB id as its identity, which TMDB resolves
  through its external ids. Its next refresh rewrites its details, episodes
  and artwork from TMDB and keeps its files and monitored flags; a series TMDB
  numbers differently can gain episode rows. A series TMDB cannot find by its
  TVDB id keeps what is stored, and its Refresh answers `502`. A series poster
  or backdrop stored from TVDB (`artworks.thetvdb.com`) does not load through
  the artwork proxy until the series' next refresh replaces it with TMDB's; a
  series request keeps the poster it was made with and never refreshes it, so
  a request made while TVDB was the TV source shows no poster, and the request
  itself still works.
- **Downloads leave their client once imported** (migration 0095). A torrent
  cider grabbed for a library title is deleted from qBittorrent with its files
  once the import brings every file it was grabbed for, so it stops seeding;
  an album's files leave slskd's downloads folder the same way, and a SABnzbd
  or NZBGet job's completed output goes with its history entry (*cider
  deletes every download it is finished with*, below). The switch that kept
  such downloads is gone. To keep seeding a release for a private tracker's
  ratio, add its torrent to qBittorrent yourself under a category other than
  `cider`: cider sees and touches only the `cider` category. Downloads imported
  before the upgrade are not swept: the movie and TV loops never revisit a
  finished grab, so those downloads stay on qBittorrent, SABnzbd or NZBGet
  until you remove them. The music loop reads its finished downloads again: it
  removes one that fills the last missing track of its album, or that brings
  nothing on three reads while the album still wants a track, and keeps the
  rest.
- **The MCP server is retired** (migration 0091). An MCP client configured
  against this instance's `/mcp` stops working: `/mcp` answers the web app's
  page. Migration 0091 drops the MCP tokens, the invocation log and the MCP
  server switch. Remove cider from every MCP client's configuration.
- **The MixtapeTorrent indexer is removed** (migration 0092). Its indexers are
  deleted with their stored tracker sessions, with no prompt; it never served
  a grabbable link. Grab history and blocklist entries keep its name as text,
  and a blocklisted MixtapeTorrent release stays listed until you remove it
  under Settings › Downloading › Blocklist.
- **Every blocklist entry gets a kind** (migration 0096). By its reason, an
  entry for a stall, an error the client reported, a Soulseek batch whose peer
  did not deliver, a vanished download (blocklisted by older versions) or a
  copy refused twice becomes temporary; an entry carrying a matcher version
  becomes the matcher's; every other entry (a file you deleted with "blocklist
  the release", wrong content, an unknown reason) is permanent. The first
  reconcile tick, and the start-up itself, then deletes every temporary entry
  whose release last failed more than 14 days ago, one INFO line each
  (`blocklist entry expired`), so those releases can be grabbed again: expect a
  wave of album searches over the next ticks.
- **Soulseek downloads stuck on a peer end** (migration 0094). Once no file of
  a download has been requested, queued, started or finished for 24 hours, by
  slskd's own times, cider gives up on the files still waiting, imports those
  that arrived, blocklists that peer's folder and searches for the album
  again, so every download already stuck that long ends on the first ticks
  after the upgrade.
- **Let a Soulseek grab of one disc folder finish before upgrading.** cider
  groups a peer's disc folders (`CD1`, `Disc 2`, …) under their album and
  names a Soulseek download by its album folder, so a grab an older version
  made of one disc folder alone, still downloading at the upgrade, is not
  found in slskd's list: it retires as vanished once the Soulseek removal grace
  (6 hours by default) has passed, and its files stay in slskd's downloads
  folder (under the disc folder's name, such as `CD1`) for you to remove.

##### Before v0.46.0

- **Artists a failed review Adopt added stay.** A review Adopt that records
  nothing removes the artist it added, unless an album was added to that
  artist in the meantime; artists a failed Adopt of an older version left
  behind stay in the library: delete them from the artist page if you do not
  want them.

##### Before v0.45.1

- **An indexer's health probe passes only a capabilities document.** A Newznab
  or Torznab indexer whose stored URL is not its API endpoint (a Prowlarr
  indexer saved as `http://host:9696/<id>` instead of
  `http://host:9696/<id>/api`) turns unhealthy at its next re-probe, with a
  reason ending "not a capabilities document; the URL must be the indexer's
  API endpoint, e.g. Prowlarr http://host:9696/<id>/api", and leaves the
  default searches. Correct the URL in Settings › Sources and press Test.

##### Before v0.45.0

- **Five roots left the bundled TLS trust store** (webpki-roots 1.0.11): an
  indexer, download client, media server or webhook reached over HTTPS through
  a chain that ends only at SecureSign Root CA12, Atos TrustedRoot 2011 or one
  of three emSign roots fails TLS after the upgrade.

##### Before v0.42.0

- **A `newznab` indexer is a Usenet indexer.** Its links are fetched as NZBs
  and sent only to SABnzbd or NZBGet. A torrent feed stored with the kind
  `newznab` (a Jackett or Prowlarr Torznab endpoint added as Newznab) is read
  as Usenet. List such rows before upgrading:
  `sqlite3 <deploy-path>/data/cider.db "SELECT id, name, url FROM indexers WHERE kind = 'newznab'"`.
  A stored indexer's kind cannot be changed, so re-add each torrent feed among
  them as "Torrent (Torznab)" and delete the old row.

##### Before v0.41.0 (migrations 0085, 0086)

- **The seeded "HD English" profiles refuse releases in other languages.**
  Migration 0085 gives every quality profile a release language: the seeded
  movie and TV profiles (ids 1 and 2) English, every other profile Any
  language. A movie or TV search under an English profile drops a release
  whose language tags name only other languages, or that carries only a dub
  marker (`DUB`, `DUBBED`, `MVO`, `AVO`, `DVO` or `VO`) and names no language;
  untagged, English, multi-audio and original-audio releases pass, and so does
  a release in the title's own original language. To opt out, set the profile's *Release
  language* to *Any language* in Settings › Quality. A title's original
  language (migration 0086) is filled in by its next metadata refresh;
  refresh a title by hand to have it at once.
- **Reload every admin tab opened before the upgrade.** A quality-profile save
  from such a tab sends no `language` and answers `400` until the page is
  reloaded.

##### Before v0.40.0 (migrations 0082 to 0084)

- **The music quality pass:** step 3 of *Settings come only from Settings, the
  api-key pepper only from its file, and the music quality pass is retired*,
  below.

##### On v0.37.0

- **Refused music downloads v0.37.0 left on disk.** v0.37.0 retired the first
  refused download per album with `delete_files=false`: the transfer left
  qBittorrent or slskd, its files stayed, and nothing sweeps them. Their only
  record is v0.37.0's own log, which the upgrade's container replacement
  discards, so save it before upgrading:
  `docker logs <container> 2>&1 | grep "kept the retired download's files on disk" > kept-downloads.log`
  and
  `docker logs <container> 2>&1 | grep "of a retiring download" > refused-files.log`.
  Then delete by hand only the folders those lines name, after checking with
  `ls` that the folder is the one named (never paste `kept_path` into a shell:
  it is cut when long and has control characters escaped) and that neither
  qBittorrent nor slskd lists a transfer in it. The files came from a peer or
  tracker; treat them as untrusted.

##### Before v0.37.0

- **The egress guard judges a hostname by what it resolves to.** The switch
  is *Allow local-network addresses* in Settings › Network, off by default
  (the `[webhooks]` `allow_private` key is not read; see *Leftover
  `ciderd.toml` blocks*). With it off, cider refuses two kinds of stored
  indexer, download-client, Plex or Jellyfin URL:
  - a host that is a loopback, RFC1918, CGNAT or IPv6 ULA address written as
    an IP, or `localhost` / `*.localhost` (judged as `127.0.0.1`). Such a
    stored Plex or Jellyfin URL stops cider from starting, since the boot
    checks both stored URLs; an indexer or download client on one is not
    dialled;
  - a hostname that resolves to such an address, typically a Docker service
    name such as `http://qbittorrent:8080` or `http://plex:32400`. Boot does
    not resolve names, so cider starts, and each search, grab, refresh or
    Test against that host is refused when it connects.

  Both refusals read like `plex url host must not be a loopback or private
  address unless Allow local-network addresses is turned on in Settings →
  Network`, naming the URL's field. Link-local and cloud-metadata addresses
  stay refused either way. Before upgrading, check the hosts of every stored
  indexer and download client and the Plex and Jellyfin URLs. If any is local
  or resolves to a private address, turn the switch on or point the URL at a
  permitted address.

##### Before v0.36.0 (migrations 0075 to 0078)

- **Each album keeps its own track of a shared recording** (migration 0075).
  Before upgrading, stop any other cider instance on the host: every instance
  shares MusicBrainz's one request a second, and the first track refresh
  spends minutes of it. On the snapshot,
  `sqlite3 -readonly <backup-dir>/cider.db.pre-upgrade "PRAGMA foreign_key_check;"`
  must print nothing: a `track_files` or `track_history` row that points at no
  track fails the migration. A failing guard rolls the whole migration back,
  leaves the database as it was and stops cider from starting, naming the
  guard: `tracks_rebuild_schema_shape`, `tracks_rebuild_fk_clean` or
  `tracks_rebuild_counts_preserved`. After the upgrade, the track refresh
  visits every album 0075 did not stamp, two MusicBrainz requests each, gives
  a track-less album its tracklist and refills the holes of an album that
  agrees with MusicBrainz. An album
  left with a track without a file becomes wanted and is searched for.
- **Grabs of deleted titles are retired** (migration 0078). On its first
  start, every open grab whose title had already been deleted is retired as
  failed ("its library title was deleted", no blocklist entry), and the target
  is cleared from the grab and blocklist rows earlier deletes left. A title
  delete does the same for its own grabs (*A deleted title's grabs, blocklist
  entries and refusals lose their link to it by themselves*, below), and either
  way the download stays on its client: no import loop picks up the download
  of a grab that names no title. List them, and remove from qBittorrent or
  slskd each handle still there:
  `sqlite3 -readonly <deploy-path>/data/cider.db "SELECT id, download_client, external_id FROM grab_history WHERE failure_reason = 'its library title was deleted';"`.

##### Before v0.35.0 (migrations 0073, 0074)

- **The cleanup watch quorum is derived** (migration 0073), and
  `cleanup_settings.required_watchers` is dropped: the bar is half of the
  ticked accounts rounded up, never fewer than two unless only one is ticked.
  A stored value raised above that is lowered. Check what you had before
  upgrading, since the column is gone afterwards:
  `sqlite3 <deploy-path>/data/cider.db "SELECT required_watchers, json_array_length(watch_accounts) FROM cleanup_settings;"`.
  The lever afterwards is the watch account list of the watched-media cleanup
  in Settings › Library.
- **One download category, `cider`** (migration 0074). cider files every
  download under the category `cider` and reads only that category's queue.
  If your download client used another category, set every in-flight
  torrent's category to `cider` in qBittorrent before upgrading; otherwise
  those grabs retire as vanished (no blocklist entry, the partial download
  abandoned) and are grabbed again from the start. Two cider instances sharing
  one qBittorrent act on each other's torrents: give each its own client.
- **Grabs without a client handle are retired.** A grab whose download client
  never reported a handle can never be matched to a download. On the first
  reconcile ticks after the upgrade every such grab is retired as failed once
  its removal grace has passed, with no blocklist entry and nothing deleted
  from the client, so its title is searched again. Count them before
  upgrading:
  `sqlite3 <deploy-path>/data/cider.db "SELECT count(*) FROM grab_history WHERE status = 'grabbed' AND external_id IS NULL;"`.

##### Before v0.29.0 (migrations 0062 to 0067)

- **Settings live in the database.** These migrations add the metadata, Plex,
  webhook, reconcile, indexer-health and browse settings rows, seeded with the
  defaults; from them on, the reconcile loop and the indexer re-probe read
  only their rows (`[reconcile]` and `[indexers]` in `ciderd.toml` are not
  read), and this release reads neither the `[metadata.tmdb]` API key and
  region nor the `[metadata.music]` contact, nor any `[plex]`, `[webhooks]` or
  `[browse]` value. The query of
  *Settings come only from Settings…* step 1 fails on such a version, since
  the tables do not exist yet. Note every value those blocks set before
  upgrading, and enter them after the first start, as *Leftover `ciderd.toml`
  blocks* says. Turn on *Allow local-network addresses* first if your indexers
  or download clients are on local addresses, and enter the TMDB key and the
  MusicBrainz contact, without which the movie, TV and music libraries stay
  off.

##### Before v0.12.0 (migration 0055)

- **Series and artists derive their monitoring from their seasons and
  albums.** Migration `0055_derive_series_artist_monitored` drops
  `series.monitored` and `artists.monitored`, so a series or artist monitored
  at the top with every child off loses its follow state. Take the snapshot
  before upgrading: only it still holds the dropped columns. After the
  upgrade, list those series and artists from it, then monitor the seasons and
  albums you want of each on its page:

  ```bash
  sqlite3 <deploy-path>/data/cider.db "
    ATTACH '<backup-dir>/cider.db.pre-upgrade' AS pre;
    SELECT 'series', p.id, p.title FROM pre.series p WHERE p.monitored = 1
      AND NOT EXISTS (SELECT 1 FROM seasons s WHERE s.series_id = p.id AND s.monitored = 1);
    SELECT 'artist', p.id, p.name FROM pre.artists p WHERE p.monitored = 1
      AND NOT EXISTS (SELECT 1 FROM albums a WHERE a.artist_id = p.id AND a.monitored = 1);"
  ```

#### Settings come only from Settings, the api-key pepper only from its file, and the music quality pass is retired

- **`ciderd.toml` no longer sets the metadata keys, Plex or the webhook bus.** `[metadata.tmdb]` `api_key` and `region`, `[metadata.music]` `user_agent`, `[plex]` and `[webhooks]` are not read, whether or not the matching Settings section was ever saved; before, a section never saved left its TOML values live. A file still carrying them parses, and boot logs one warning naming the ignored sections. The `[metadata.*]` `base_url` keys are still read.
- **`[auth] api_key_hmac_key` is no longer read.** The `api_key_pepper` file in the data dir is the only api-key signing key: boot generates it when no api key exists yet, loads it when present, and refuses to start when api keys exist and the file does not. It no longer copies the TOML key into a missing file. A leftover key gets one boot warning. `GET /api/security-status` reports the pepper's `source` as `generated` or `loaded`, never `migrated`.
- **The music quality pass is retired.** `GET /api/download-settings/quality-backfill` is gone. `POST /api/download-settings/apply-cutoff`, dry run included, no longer answers `409` while that pass is unfinished: only the "Unmonitor once the upgrade cutoff is reached" switch gates it. Migration 0109 drops the `quality_backfill` table (*Migrations*, below). A music file still without a quality keeps none: the album page lists it as Unknown, and it never meets a cutoff, so neither an import nor "Unmonitor what already meets its cutoff" unmonitors its album.

**Before upgrading**, on the version you run now:

1. If `ciderd.toml` sets any of the keys above, make sure Settings holds them (on a version before v0.29.0, which has no such table yet, *Before v0.29.0*, above). A section never saved reads `NULL` here: `sqlite3 <deploy-path>/data/cider.db "SELECT 'metadata', updated_at FROM metadata_settings UNION ALL SELECT 'plex', updated_at FROM plex_settings UNION ALL SELECT 'webhooks', updated_at FROM webhooks_settings"`. For each such section whose TOML block sets a value, enter it in Settings → Media servers (the TMDB key and region, the MusicBrainz contact, Plex) or Settings → Network (local-network targets), and save. A `[webhooks]` `workers` count other than 4 has no Settings control: send it with `PUT /api/webhooks-settings`. Jellyfin never came from the TOML.
2. If api keys exist, check that `<deploy-path>/data/api_key_pepper` exists. If it does not and `ciderd.toml` sets `[auth] api_key_hmac_key`, start the version you run now once, which writes the key into the file, or write the key's exact bytes yourself, with no trailing newline, readable only by the user cider runs as (UID 65532 in the image). Paste the key at a silent prompt, so it stays out of shell history and the process list: `(umask 077; read -rs KEY && printf '%s' "$KEY" > <deploy-path>/data/api_key_pepper)`. Without the file, the new version refuses to start rather than invalidate every api key.
3. On v0.40.0 or later, check that the music quality pass has finished: Settings → Downloading → After download no longer reads "cider is still reading the quality of music imported before v0.39.0", or `sqlite3 <deploy-path>/data/cider.db "SELECT state FROM quality_backfill"` prints `completed`. If not, leave the version you run now up until it has. On a version before v0.40.0, start any version from v0.40.0 to v0.50.0 once and wait the same way; otherwise the music files imported before v0.39.0 keep no quality, as above.

#### Leftover `ciderd.toml` blocks

A `ciderd.toml` from an older version may carry blocks this release does not
read. None stops the boot; each is ignored, and most log one WARN at start-up:

- **`[metadata.tmdb]` `api_key` and `region`, `[metadata.music]`
  `user_agent`, `[plex]`, `[webhooks]`, `[reconcile]`, `[indexers]`
  `health_reprobe_secs` and `[browse]` `roots`.** One WARN names every such
  section: "legacy ciderd.toml still carries settings for DB-backed config
  domains (…); these sections are PARSED BUT IGNORED — their live values come
  from the settings rows (edited in the Settings UI). Enter the values there
  once, then remove the stale sections from the TOML." Enter any value you
  still want before removing a block: the TMDB key and region, the MusicBrainz
  contact and Plex in Settings › Media servers; `[webhooks]` `allow_private`
  as *Allow local-network addresses* in Settings › Network; the browse roots
  in Settings › Library; `[reconcile]` `remove_failed_from_client` as "Remove
  failed downloads" in Settings › Downloading. The other `[reconcile]` values
  have no Settings control: send them with `PUT /api/reconcile-settings`; the
  re-probe cadence with `PUT /api/indexer-settings`; the `[webhooks]` worker
  count and loop cadences with `PUT /api/webhooks-settings`.
- **`[metadata.tmdb]` `base_url` and `image_base_url`, `[metadata.music]`
  `base_url`, `[storage]`, and the top-level server keys** (`host`, `port`,
  `shutdown_timeout_secs`, `trusted_proxies`, `cookie_secure`) are read.
- **`[auth]` `api_key_hmac_key`** gets its own WARN: the `api_key_pepper` file
  in the data dir is the only api-key signing key. Check that the file exists
  before upgrading (step 2 of *Settings come only from Settings, the api-key
  pepper only from its file, and the music quality pass is retired*), then
  remove the key.
- **`[metadata.tvdb]`** gets a WARN: "legacy ciderd.toml still carries a
  [metadata.tvdb] block; TVDB is no longer a metadata provider, so this
  section and any API key in it are PARSED BUT IGNORED — remove it from the
  TOML." The key in it is never logged.
- **`[calendar]`** gets a WARN: calendar-feed links take no default expiry.
  Remove the block.
- **`[cutover]`** gets a WARN: "legacy ciderd.toml still carries a [cutover]
  block, which nothing reads, so this section is PARSED BUT IGNORED — remove it
  from the TOML." The parallel-run daemon it configured is gone.
- **`[mcp]`, `[cleanup]` and `[dashboard]`** are ignored without a warning:
  remove them. The watched-media cleanup is set in Settings › Library, and the
  stall time `[dashboard]` set is the reconcile settings' `stall_ttl_secs`.

#### Browse roots apply as soon as they are saved

**The folder picker reads the browse roots saved in Settings on every request.** A save in Settings › Library › Browse roots applies to the next folder listing, with no restart. A `[browse]` block in `ciderd.toml` is no longer read at all, even before any roots are saved, and the start-up warning about stale TOML sections still names it.

**Before upgrading,** if the folder picker's roots come only from a `[browse]` block in `ciderd.toml`, enter them in Settings › Library › Browse roots (or `PUT /api/browse-settings`), then remove the block. Until then the picker lists nothing.

#### Download clients: one category, the qBittorrent address and version, a queue read per client

- **A grab names no download category.** Every qBittorrent, SABnzbd and NZBGet download has been filed under `cider` since migration 0074 (*Before v0.35.0*, above, for an instance older than that), and the grab bodies stop carrying the media-type key that led there. `POST /api/movies/{id}/grab` answers `400` to a body that still sends `category` (the body takes no unknown field); `POST /api/grab` ignores it. A free-text grab from the command palette, which sent an empty category that every download client refused (`422`), now reaches the client.
- **qBittorrent is reached at its stored URL as written.** A URL with a path, such as a reverse proxy's `https://proxy.lan/qbit`, is honoured: cider calls `https://proxy.lan/qbit/api/v2/…`, not the proxy's root. A URL naming no port reaches its scheme's port (80 for `http`, 443 for `https`), as the Soulseek, SABnzbd and NZBGet clients already did, where it reached 8080.
- **Test refuses a qBittorrent older than 5.0.** It reads qBittorrent's Web API version and reports unhealthy below 2.11, naming both versions; such a qBittorrent has answered the queue's pause and resume and the pack file selection with `404` since v0.48.2.
- **Test of a Soulseek client reads its downloads directory through its path mappings**, as the loops do, so a client whose directory is mapped from a container no longer tests unhealthy.
- **A password-mode qBittorrent is signed into once**, not once per loop tick: the loops reuse the clients the grab path keeps.
- **One unreachable download client no longer empties the queue.** `GET /api/queue` answers `200` with the downloads of every client that answered, where it answered `502`; the live queue on `/ws` and the download progress the stall clock reads keep coming from the other clients, and library lists still show them downloading. The response shape is unchanged, and a warning in the log names the client left out. A client whose address the local-network setting refuses still answers `400`, as before. The reconciler still skips its tick while any enabled client is unreachable.

**Before upgrading:** if a stored qBittorrent URL names no port and qBittorrent listens on 8080, add `:8080` to it in Settings → Downloading. If Test then reports a qBittorrent older than 5.0, upgrade qBittorrent. A script that sends `category` to `POST /api/movies/{id}/grab` must drop it.

## Migrations

At its first start the new image runs, in order, every migration the database
has not applied yet; none needs a step by hand beyond *Before upgrading*,
above. The migrations before 0100 are named in *From a version before
v0.50.0*, above.

### Migrations 0100 to 0110 (v0.51.0)

- **Migration 0100** changes the stored quality profiles (*MP3 V0 as the music
  last resort, and no music upgrades*, below):
  - every music profile's *Allow upgrades* is set off (music never read it); the
    API now refuses it on a music profile, and the music profile dialog no longer
    shows the switch;
  - the seeded music profile ("High Quality", id 3) gains MP3-V0 as its last tier,
    unless it already lists it;
  - any music profile that lists MP3-V0 has it moved to the end of its order.
- **Migration 0101** clears every refusal a review row kept before it, since
  those name no candidate: a row refused before the upgrade reads as untried
  until its next refused Adopt (*A refused review Adopt keeps its candidate
  and each file's cause*, below).
- **Migration 0102** gives each episode and album its own last search time and
  starts each at its series' or artist's, so nothing is searched early after
  the upgrade (*Undated episodes wait for their season, and a long-missing item
  is searched daily*, below).
- **Migration 0103** drops the `calendar_settings` table, which held only the
  default expiry of a calendar feed link (*The calendar lists movies and albums
  and keeps what arrived, Home makes the feed links, and links take no default
  expiry*, below).
- **Migration 0104** starts every season with no empty search and every
  artist's discography unchecked, and remembers no deleted album, so an album
  deleted before the upgrade can come back with the first re-check; delete it
  again and it stays deleted (*Season packs for partly filed seasons, whole
  packs land, and new albums of followed artists*, below).
- **Migration 0105** does for every series behind a request approved before
  the upgrade what approving a whole-series request now does, monitoring every
  season but the Specials, with their episodes, so cider starts searching the
  seasons those requests asked for (*Whole-series requests follow every
  season, and a request completes once its seasons have arrived*, below).
- **Migration 0106** gives the note "removed after watching" to every earlier
  `deleted` row with no release title on an episode that is unmonitored at the
  upgrade, since cleanup unmonitors what it removes and your own file delete
  leaves the episode monitored. A file you deleted by hand from an episode you
  later unmonitored reads as removed after watching too (*Episodes say when
  cleanup removed them after watching*, below).
- **Migration 0107** records on each grab the id of the indexer it came from
  beside its label, and fills it in for earlier grabs whose label is the name
  of exactly one indexer. A grab whose indexer was deleted, or whose label two
  indexers share, counts for none. A renamed indexer keeps its count; a deleted
  one's grabs keep their label (*Indexers say how each has done*, below).
- **Migration 0108** adds the empty column that records a root folder's
  accepted copies: no root folder starts accepted (*Root folders say what they
  hold and when they were checked, copies can be accepted, and a folder in use
  cannot be deleted*, below).
- **Migration 0109** drops the `quality_backfill` table; every quality the
  music quality pass recorded stays (*Settings come only from Settings, the
  api-key pepper only from its file, and the music quality pass is retired*,
  above).
- **Migration 0110** makes grabs, blocklist entries and refusals at a grab name
  their title through a foreign key, and keeps every row. A grab, entry or
  refusal naming a title that still exists keeps naming it. One naming a title
  no longer there names none, and such a grab still waiting on its download is
  retired as failed, "its library title was deleted", as a title delete retires
  one; its download stays on the client (*A deleted title's grabs, blocklist
  entries and refusals lose their link to it by themselves*, below).

### Migration 0111 (v0.51.2)

- **Migration 0111** adds whether each kept refusal can be retried, `false` on
  every row, then marks retryable each refusal kept before the upgrade whose
  sentence is one a `5xx` answers: "an upstream service failed", "internal
  server error", or one of the three sentences of a library with no provider
  ("movie library disabled: …", "tv library disabled: …", "music library
  disabled: …"). Every other kept refusal stays as it was, and every review row
  is kept (*A review refusal a retry can clear leaves Adopt on*, below).

### Migrations 0112 and 0113 (v0.52.0)

- **Migration 0112** adds `scan_review_item.auto_judged_at`, when the library
  scan last judged a review row on its own, unset on every row it finds; the
  first start judges each pending music row once more by it (*The scan adopts
  the music folders their files prove*, below).
- **Migration 0113** drops `albums.search_resumed_at`, when the operator last
  resumed an album's stopped search, and `track_history.setup_failure`, which
  failures did not count toward that stop. Every album and history row is
  kept.

### Migrations 0114 to 0119 (v0.53.0)

- **Migration 0114** drops `movies.availability_min`, each movie's choice of
  when its search opens. Every movie row is kept.
- **Migration 0115** adds three empty columns to `indexers` and changes no row;
  migration 0122 drops them again (*One record says why an indexer sits out,
  and only its judge readmits it*, below, says how a rate-limited source sits
  out).
- **Migration 0116** adds the `copy_settled` kind to `activity_event`,
  rebuilding the table with its eight triggers. Every event is kept with its id.
- **Migration 0117** adds an empty `merged_into` column to
  `deleted_release_groups` and changes no row.
- **Migration 0118** puts every music scan review row resolved `skipped` back
  to pending and unjudged (`state`, `resolved_at`, `auto_judged_at`); its kept
  refusal stays. The review pass at the first start and every 15 minutes
  judges them again, deleting the copies no better than the files the library
  holds and moving the kept copies into their album's folder (*Every skipped
  music folder is judged again*, below).
- **Migration 0119** adds an empty `grab_tracks` table, which records the
  tracks a grab of single tracks covers, a count of empty searches on each
  album (0 on every album), a search time on each track (its album's search
  time) and an empty `track_id` column to `grab_refusal`. Every row is kept
  (*A partly filled album's missing tracks are searched one by one*, below).

### Migration 0120 (v0.55.0)

- **Migration 0120** adds an empty `deleted_artists` table, the MusicBrainz id
  of each artist the operator deletes, adds a `by_operator` mark to
  `deleted_release_groups` (0 on every row recorded before), and clears
  `auto_judged_at` on every pending music scan review row. Every row is kept.

### Migrations 0121 to 0123 (v0.56.0)

- **Migration 0121** rebuilds `indexer_search_outcome`, the record of how each
  indexer answered each search: its `outcome` admits `cut`, `challenged`,
  `auth_refused`, `unreachable` and `malformed` beside the four it had, a new
  `cache` column holds whether a cache answered (`hit`, `miss` or empty), and
  a new `via` column says what dialled (`search` or `probe`). Every recorded
  outcome is kept with its id, as a search with no cache status.
- **Migration 0122** gives each indexer one run of failures, stored on its
  `indexers` row (`sit_out_cause`, `sit_out_since`, `sit_out_until`,
  `sit_out_strikes`, `sit_out_detail`, `sit_out_judge`, and
  `failures_counted_after`), and drops `health`, `last_error`,
  `throttled_until`, `throttled_since` and `last_passed_test_at`. An indexer
  stored unhealthy gets a run named by its last error (a run of timeouts when
  its newest three searches timed out, else a bot challenge, a refused login,
  an unreadable answer, an unreachable host, a refused URL or another
  failure). It waits from its last probe: a run of timeouts two minutes, a
  form login's challenge or refused login six hours, a refused URL nothing,
  any other the probe cadence. A throttle without one becomes a rate limit's
  run with its own times. The indexers keep their ids,
  sessions, outcomes and grabs; the API derives `health` and `last_error`
  from the run and serves the run itself as `sit_out` (*Settings and Home say
  why a source sits out*, below).
- **Migration 0123** adds `missed_source_searches` to `seasons` and `albums`,
  how many of the item's searches in a row missed a source, starting at 0.

### Migration 0124 (v0.58.0)

- **Migration 0124** adds `series_aliases`, each series' extra release names,
  a title and an optional year each, and every series starts with none. A
  series delete takes its names with it.

### Migration 0125 (v0.59.0)

- **Migration 0125** seeds the metadata profile "Albums only" (kind
  `AlbumsOnly`, allowing albums alone) as the default, moves every artist to
  it, and unmonitors every monitored release of another type none of whose
  tracks holds a file; monitored albums and monitored releases of other types
  holding a file keep their flags. Files on disk are untouched, and any
  release is switched back on from its album page.

### Migration 0126 (v0.62.0)

- **Migration 0126** rewrites the quality word each movie file stores from its
  JSON-quoted form (`"WebDl1080p"`) to the bare word (`WebDl1080p`), the form
  every other file table stores. Files on disk and every other column are
  untouched.

Once 0126 has run, an older image refuses the database
(`VersionMissing(126)`) until 0126 is taken back (*Rolling back to v0.61.0*,
below).

**Migration 0126 stores each movie file's quality as the tier's bare name**
(`BluRay1080p`), where v0.61.0 and earlier stored it JSON-quoted
(`"BluRay1080p"`); only a quoted value is rewritten. The movie and movie file
API answers, the webhook payloads and the OpenAPI document are unchanged:
they already served the bare name. Storage now decodes the stored word as it
does an episode's, so a word that names no tier fails the read with a storage
error, as an unreadable quoted value did before.

**An older image cannot read the rewritten rows.** v0.61.0 and earlier read
only the quoted form, so after 0126 has run every read of a movie file, the
movie lists and pages included, fails on them. The older image refuses to
start while `_sqlx_migrations` records 0126; take both back with the step
*Rolling back to v0.61.0*, below, never by deleting the version row alone.

### Migration 0127 (v0.65.0)

- **Migration 0127** adds `retry_at_once` to `grab_history`, whether a grab
  that failed asked for the titles it covered to be searched again at once.
  Every stored grab starts at 0, so no post that died before the upgrade has
  its title searched again sooner.

Once 0127 has run, an older image refuses the database
(`VersionMissing(127)`) until 0127 is taken back (*Rolling back to v0.64.0*,
below).

### Migration 0128 (v0.67.0)

- **Migration 0128** adds `left_out_of_discography` to `albums`, whether the
  artist's discography, as MusicBrainz's artist page shows it, left the
  album's release group out at the artist's last weekly re-check. Every stored
  album starts at 0, so no album is unmonitored or removed by the upgrade.
- It also clears every artist's `discography_checked_at`, so the re-check,
  four artists every 15 minutes, reads every artist again and marks its albums
  within about a day instead of a week. Until an artist is read again its
  Monitored switch can still monitor its left-out albums. Meanwhile an artist
  added after the upgrade waits its turn for its first re-check, and a
  track-less album MusicBrainz did not know is tried again only once its
  artist is read again.

Once 0128 has run, an older image refuses the database
(`VersionMissing(128)`) until 0128 is taken back (*Rolling back to v0.66.1,
v0.66.0 or v0.65.0*, below).

## After the upgrade

What changes once the new image runs, newest release first.

### From a version before v0.68.0

#### The first start re-judges the recorded files of grabbed albums

**On the first start, and at every start after it, ciderd judges again, with
the length rule the import applies since v0.67.0, every recorded file a grab of
its album landed before that rule ran here** (before the database took
migration 0128),
before the pass over unrecorded files. It reads each such file's tags, asks
MusicBrainz for the listings of every file far from its track's length (one
request a second: minutes on a large library), logs the whole plan under
`cider_import::music::rejudge`, then carries it out, one set of albums at a
time:

- a refused file moves onto the track it is (a swapped pair, another volume of
  a series), renamed by the naming scheme and retagged as that track, into its
  album's scheme folder when that album holds no file yet;
- a refused file whose audio the library holds as well or better is deleted,
  and one that is a better copy of another album's file replaces it;
- a refused file whose tags name another recording or title is taken off its
  track and kept on disk as `<name>.set-aside`, which neither cider nor a media
  server reads as audio; its track is wanted again, and an album cider
  unmonitored at its cutoff is monitored again for it;
- every other refused file stays recorded, with one INFO line at every start.

An album MusicBrainz does not answer for is left for a later start, with a
WARN line. A moved file whose name another file still holds stays recorded
under that name with ` (1)`, with a WARN line. A set-aside file comes back by
renaming it without `.set-aside` and a Refresh & scan of its album. cider waits
for a set it started when it is stopped; the example compose file gives it
`stop_grace_period: 75s`, since Docker's own 10 s would stop it inside one.
Going back to an older version restores none of these files (*Rolling back to
v0.67.0*).

### From a version before v0.67.0

#### The music import refuses a file at its own number of another length

**The music matcher version moves to 12.** On the first boot, and at every
reconcile tick after it, ciderd deletes the blocklist entries an older matcher
wrote for releases it refused track by track, one INFO line each (`blocklist
entry expired: the release can be grabbed again`), and the search stops
skipping the releases matcher 11 or an older one judged, for an album or for
one of its tracks (an item grab), imported or failed, so the music loop, item
fill and search-missing may search for and grab each of them once more for an
album still missing files. A release refused under the earlier matcher may
therefore be grabbed and refused once more, and is then remembered under
matcher 12.

What the import of a grabbed download now does differently:

- A file at its own track number lands only within 10 s of a length
  MusicBrainz lists for its track: the track's stored length, else the track
  on any release of the album's release group (its recording, or its disc and
  number under its title), else any release of the track's recording. A file
  or track of unknown length lands as before. Refresh & scan, the library scan
  and the manual import are unchanged, and the manual import still offers such
  a file. Files the library already holds stay recorded.
- A refused file is logged at INFO when its download retires (`music import
  loop refused a file of a retiring download`, with `file_length_ms` and
  `track_length_ms`), and the zero-import line counts it as `length_refused`.
  A download whose every file is refused retires on its third tick like one
  that matched no track: its release is blocklisted until a newer matcher, its
  grab fails with "completed download landed no file: each matched no track of
  its album or lay more than 10 s from every length MusicBrainz lists for its
  track", and cider deletes the download with its files.
- The import asks MusicBrainz for these lengths only for a file far from its
  track's stored length, at one request a second, each answer kept for a day,
  an unknown id and an unreadable answer included.
  While MusicBrainz is busy or unreachable such a download waits in its client
  (one WARN, `music import loop left a download for a later tick`); after a day
  its files are judged on the stored lengths alone, so an unreachable
  MusicBrainz delays such an import by a day at most.

#### An artist's bootleg and promo albums are no longer added or monitored

**An artist's discography is now what MusicBrainz's own artist page lists.**
The artist add and the weekly re-check no longer add a release group whose
releases are only bootleg, promotional or pseudo-releases (a group with an
Official or Withdrawn release, or with none yet, is still added), and once the
re-check has read an artist again it marks each of the artist's stored albums
that page leaves out, which the artist's Monitored switch and a lost file then
never monitor. Picking such an album in the add dialog while adding its artist
still adds it, monitored; an artist already in the library answers as before,
and its page does not list the album. A MusicBrainz mirror set in the metadata
settings must answer `release-group-status=website-default` the way
musicbrainz.org does: one that ignores it lists every group again, and one
that refuses it fails every artist add and re-check.

The upgrade changes no album's monitoring and removes none. Migration 0128
starts every album unmarked and has every artist re-checked within about a
day, four every 15 minutes. Once every artist has been read again, this lists
the albums its discography leaves out that are still monitored:

```sh
sqlite3 -readonly <deploy-path>/data/cider.db \
  "SELECT artist_id, id, title FROM albums WHERE left_out_of_discography = 1 AND monitored = 1;"
```

Unmonitor each with `PATCH /api/artists/{id}/albums/{album_id}`, `{id}` its
`artist_id` and `{album_id}` its `id`, and `{"monitored": false}`, and delete the ones holding no file with
`DELETE /api/albums/{id}` if you want them gone; a deleted album's release
group is never added back.

### From a version before v0.66.0

#### The music matcher reads `Rmx` as `remix`

**The music matcher version moves to 11.** On the first boot, and at every
reconcile tick after it, ciderd deletes the blocklist entries an older matcher
wrote for releases it refused track by track, one INFO line each (`blocklist
entry expired: the release can be grabbed again`), and the search stops
skipping the releases matcher 10 or an older one judged for an album, imported
or failed, so the music loop and search-missing may search for and grab each of
them once more for an album still missing files. An image you go back to reads
a verdict or matcher blocklist entry of version 11 as its own, so a release
refused after the upgrade stays skipped there until you remove its blocklist
entry.

What the import, the album rescan, the library scan and the search for a
missing track's file now match differently:

- A title writing `Rmx` is the track writing `remix`, and the reverse: `In The
  End (Club Rmx)` is the track `In the End (club remix)`. Two remixes still
  differ (`(Club Rmx)` is not `(Techno remix)`), and `(Rmx)` still names a
  version a title without one lacks.
- In a download whose lengths agree with the album's, a file whose title
  writes `Rmx` or `Pt.` where its track's title writes `remix` or `Part` takes
  its own numbered track even when its title differs otherwise: `By Myself
  (Marylin Manson Rmx)` lands on `By Myself (Marilyn Manson remix)`.

### From a version before v0.65.0

#### A torrent grabbed for some of its files now downloads

**An artist pack taken for one album, and a series torrent grabbed for some of
its episodes, now downloads those files from qBittorrent.** cider asked
qBittorrent to skip the other files under a name qBittorrent 5.0.0 and 5.2.4
refuse, so it never worked on them: cider added the torrent stopped, the
request was answered `400`, cider deleted the torrent again and the grab ended
failed. The torrent now keeps only the wanted files and starts, as a missing
album's or episode's own torrent does. Only an instance with a torrent indexer
can meet this.

#### A dead Usenet post no longer holds its title back

**A title whose Usenet post turns out dead is searched again at the next
search tick**, where it waited 4 hours at least and up to 48. A post is dead
when SABnzbd fails its job with a message ending in
` - https://sabnzbd.org/not-complete` ("Aborted, cannot be completed", "Download
failed - Not on your server(s)", in whatever language SABnzbd runs) or NZBGet
ends it `FAILURE/HEALTH`: too many of its articles are gone from the provider.
The post is still blocklisted for 14 days and its job still leaves the client,
but the failure counts toward no backoff, writes no failed line on the title's
own History, and the title page shows its next search as due now. The History
page still lists the failed grab with its reason. That search looks for what the
dead post was to bring alone, for no other missing episode of the series or
album of the artist.

A movie, an episode or an album is searched at once this way three times in 24
hours, and a grab of several episodes only while each of them is within the
three; a further dead post backs its titles off as before, so a provider whose
every job fails does not spend an indexer's daily downloads. A failed repair, a
failed unpack, a stalled job and every other failure back off as before, and so
does the search of a single missing track.

#### An artist pack that arrives as a magnet is refused

**An album's automatic search no longer sends qBittorrent a magnet it wants
only some files of.** It takes an album out of an artist's pack by choosing the
album's files from the pack's `.torrent`. When the pack's link answered the
download itself with a magnet, which lists no files, qBittorrent downloaded the
whole pack, or, when it already held that torrent for another download, cider
deleted that download. The pack is now refused before qBittorrent is asked,
with `the release's copy was refused: only some of its files are wanted, and it
came as a magnet, which lists none to choose from` in the log; refused twice, it
is blocklisted for 14 days and the search takes another copy.
Only an instance with a torrent indexer can meet this. An artist pack picked by
hand whose link answers with a magnet still downloads whole.

#### Two qBittorrent grabs at once no longer take each other's torrent

**cider finds the torrent it just added by a tag, not by what is new in
qBittorrent.** Two grabs sent to one qBittorrent at about the same time could
each be recorded on the other's torrent, and one wanting only some files could
delete the other's download. Each add now carries a tag such as
`cider-3f2a…`, which cider deletes as soon as it knows the torrent; a tag of
that form left in qBittorrent's list is unused and can be deleted. Only an
instance with a torrent indexer can meet this.

#### A wrong qBittorrent password reads as a refused login on 5.2 too

**The Test of a qBittorrent 5.2 client with a wrong password now reads
`download client authentication failed: qBittorrent rejected the login (HTTP
401 Unauthorized)`.** It read `download client rejected request: upstream 401
Unauthorized:`, since qBittorrent 5.2.4 answers a wrong password with 401
where 5.0.0 answers 200 and `Fails.`. A grab sent by hand to such a client now
answers 502, as it does on 5.0.0, no longer 422.

#### The music matcher reads a remix credit spelled another way

**The music matcher version moves to 10.** On the first boot, and at every
reconcile tick after it, ciderd deletes the blocklist entries an older matcher
wrote for releases it refused track by track, one INFO line each (`blocklist
entry expired: the release can be grabbed again`), and the search stops
skipping the releases an older matcher judged for an album, imported or
failed, so the music loop and search-missing may search for and grab each of
them once more for an album still missing files. An image you go back to reads
a verdict or matcher blocklist entry of version 10 as its own, so a release
refused after the upgrade stays skipped there until you remove its blocklist
entry.

What the import, the album rescan and the library scan now match differently:

- A featured artist named before the version word of a bracketed group is part
  of the version, `feat`, `ft` and `featuring` reading as one word there:
  `Sabor Tropical (DJ Sabo Feat Dario Boente Remix)` is the track `Sabor
  Tropical (DJ Sabo ft. Dario Boente Remix)`, and no longer the instrumental
  credited alike, which it could land on before. One named after it with
  `feat` or `featuring` is set aside as before: `(Herma Puma remix feat.
  Redkin)` is `(Herma Puma remix)`; one named with `ft` is not, as before.
- Two titles that differ only in writing `feat`, `ft` or `featuring` are one:
  `(Herma Puma remix ft. Redkin)` is `(Herma Puma remix feat. Redkin)`.
- A file at its own numbered track whose title names the track's version and
  credits more names than the track does lands there when the lengths agree
  within 2 s (`Back 2 Love (DJ Minx Remix)` on `Back 2 Love (Minx remix)`), as
  one crediting fewer already did.

#### Files lying unrecorded in an album's folder are recorded at each start

**Every start records the files an album's folder holds for its missing
tracks**, in every album, monitored or not, that has a file and still misses
one: a file an earlier matcher or a stopped pass left without a record, such
as `09 - Back 2 Love (Minx remix).mp3` beside its thirteen recorded siblings.
Before, such a track stayed missing, and each download of it stopped at the
name the file held. The file is recorded where it lies, with an import line in
the album's History; nothing is moved, renamed, replaced or deleted. An album
this completes is no longer searched.

A file is recorded only when its title or number names the track and its
length lies within 2 s of the track's. **A file you deleted from the library
but kept on disk stays out of it** while it lies where cider recorded it when
it landed, and so does every other file of that track; Refresh & scan on the
album page records it if you want it back. A file moved or renamed since it
landed is held back only from the track you deleted it from.

The log shows the pass under `cider_import::music::unrecorded`: one INFO line
per file it records, one per file it leaves at a missing track's own name in a
monitored album, with both lengths and the reason, at each start, and an
`unrecorded album files judged` line with the counts. A `RUST_LOG` you set
replaces the default filter whole and shows them only when it names
`cider_import::music::unrecorded=info`.

### From a version before v0.64.0

**An album MusicBrainz answers "not found" for is tried again once a week.**
A monitored album with no tracks whose release group MusicBrainz deleted, or
lists no release of yet, was fetched on every track refresh, each time with a
`music track refresh could not fetch album tracks` WARN. It is now fetched
again only after its artist's weekly discography re-check, with one `music
track refresh found no release of an album at the provider` INFO line per try,
and counts under `not_found`, no longer `errored`, in the `music track refresh
tick complete` line. Nothing is removed; an announced album's tracks can
therefore arrive up to a week after MusicBrainz lists its first release.

#### cider fetches far fewer NZBs for missing albums

**A missing album's search no longer opens the artist's other Usenet posts to
look for the album inside them.** When nothing carried the album's own name,
cider searched for the artist alone and fetched up to 20 of the NZBs found;
that second search now asks the torrent indexers only, so a Usenet indexer
counts fewer NZB downloads a day. An album is still downloaded from a Usenet
post that carries its own name, and the picker lists no Usenet post of the
artist as a pack.

#### A library root inside another root of its media is scanned only as itself

**The library scan reads a root folder that lies inside another root folder
of the same media type only from the inner root.** With `/tv` and `/tv/anime`
both TV roots, a scan now reads each series under `/tv/anime` once, named by
its folder below `/tv/anime`, and a title it adds there belongs to the inner
root whichever root was added first; the scan of `/tv` no longer reads
`/tv/anime` as one series as well. Files already in the library keep their
records. An earlier scan may have left Scan review rows that take several
titles as one: for TV the inner root's own folder (`/tv/anime`), for music,
with `/music/classical` inside `/music`, an artist folder directly below the
inner root (`/music/classical/Bach`). Such a row leaves the queue once the
library records every file in it; Skip it, rather than Adopt it, to remove
it sooner. A deployment with no root folder inside another of the same media
type sees no change.

### From a version before v0.63.0

#### A music library scan reads a medium folder as a disc of the album above it

**The library scan reads the album of a music file in a medium folder from
the folder above it.** A folder named by a medium label and a number, the
number followed by a title or the label followed by no space (`Vinyl 1 -
Bonus`, `Cassette_2`, `Vinyl1`, `SACD.2`), and a folder named `Unknown` and a
number (`Unknown 01`), is read as one disc of the album folder above it, as
`CD1` and `Digital Media 01` already were: `Artist/Album (2020)/Unknown 01/`
reads the album `Album` of 2020 by `Artist`. A scan of a root folder holding
such folders may therefore adopt their files under that album, where it put
them on Scan review or adopted them under an album named by the medium
folder. Three spellings that were discs are now read as album titles: a size
of three or more digits before the label (`120 Vinyl 1`), a label written
with more than one space or a tab between its words (`Digital  Media 01`),
and a number above 65535 (`Vinyl 99999`). Files already in the library keep
their records; only a scan you start, and the review pass, read the folders
again.

### From a version before v0.62.0

After the upgrade expect:

- A TV grab of a Usenet pack holding episodes the grab does not cover to reach
  SABnzbd or NZBGet as a job named `<release title> [<8 hex>]`, holding only
  the covered episodes' files and no `.par2` or `.sfv`.
- A newznab indexer whose row already lists a music code (`3xxx`) to be
  searched for albums and missing tracks from the first start, the indexer
  editor to offer Music for a Usenet indexer, and a single track grabbed over
  Usenet to download as a one-file job.
- Music lists to rank a release of a better audio tier first, whatever its
  other score components: a FLAC Soulseek folder now ranks before a
  high-seeder MP3 torrent, so the album loop may grab another copy than it
  did.
- An album search to keep a release that spells the album without its accents,
  `Mong Tuyet` for `Mộng Tuyết`.
- `GET /api/reconcile-settings`, `/api/indexer-settings` and
  `/api/webhooks-settings` to answer a cadence stored below its floor at the
  floor.
- A Plex error in the log and on the cleanup page to name the path Plex
  answered 404 for (`` plex answered not found for `<path>` ``), a Plex request
  the egress guard refuses to show the guard's message alone, and a Plex
  redirect to read `plex redirected the request`; the Settings Test's
  sentences are unchanged.
- The watched-media cleanup to resolve a Plex item whose GUIDs list a zero id
  (`tmdb://0`, `tvdb://0`) before a valid one of the same kind, and in execute
  mode to remove it once its watches qualify, where it counted the item in the
  run report's `skipped`. A cleanup run that reported `skipped` 0 held no such
  item.
- Browse cards and title pages to stop showing Downloading for a download
  whose grab has already closed, as the request status line does.
- A music import pass that retires a download to act on the album its claim
  read, even when a second grab registers on the download meanwhile, and every
  `music import loop could not read the grab …` WARN line but the held
  download's (`… of a held download; keeping it until a later tick`) to be
  gone.
- A library scan waiting on the music metadata provider to name the
  provider's own error (rate limited, unreachable) in its status and, if it
  gives up, in the failed run's error, as movie and series waits do.
- The track-population loop to add a track for a file under a disc folder
  named `CD1`, `Disc 2 - Title`, `Cassette 1`, `SACD 2` or `Vinyl1`.
- The new cider logo in the admin sidebar, on the sign-in screen and in the
  portal headers, and the white mark on a blue tile as the browser tab's icon
  and the home-screen icon.
- An import that its file permissions refuse, or that meets a full disk, while
  it lists a download's files, reads a file's size or compares a copy's audio,
  to name the cause in its log line, `permission denied: <path>` or
  `no space left on device: <path>`, where it read
  `file operation failed on <path>: …`.
- Every movie file's quality to be stored as the bare word, with the movie
  and movie file API answers, the webhook payloads and the OpenAPI document
  unchanged.
- A stored value cider never writes to fail the read that meets it with a
  storage error: text that is not valid UTF-8, a scan review row's state,
  library, parse guess or candidate id or a scan run's state outside the ones
  cider writes, a malformed browse roots or cleanup watch accounts list, an
  episode quality that names no tier, an indexer category token that is no
  code, and an indexer timeout outside 1 to 25 seconds.
- An indexer category stored or sent with spaces or a leading zero
  (`"02040"`) to read and write as its code (`"2040"`), a torrent or Usenet
  indexer storing no category to be no source, and a Soulseek indexer body
  carrying a token that is no code to be answered `400`.
- A manual series grab whose per-episode coverage write fails to answer `500`
  instead of `201`, with no `cider.media.grabbed.v1` event.
- `POST /api/request/movies` and `POST /api/request/series` to answer `409` on
  every ask the portal's Request button would not offer, and each season state
  of the series browse to carry `requestable`.
- `PATCH /api/users/{id}` to answer `409`, naming the keys, when it would demote
  an admin who owns API keys.
- A file named `Artist - Album - 02 - 23 - Title` whose tags give no disc to
  land on disc 2, at track 23 unless its tags give a track.
- The music loop to search for and grab again, once, the releases the
  previous matcher refused or judged for an album still missing files, and
  the matcher blocklist entries to be deleted at the first start (*The music
  matcher reads a name's disc and track fields*, below).

#### A Usenet pack downloads only the episodes its grab covers

**A TV grab of a Usenet pack sends SABnzbd or NZBGet the NZB trimmed to the
files of the episodes it covers.** Before, every NZB went to the daemon as
fetched. The push reads each file's name in the NZB as the TV import reads a
downloaded episode file's, and when the covered episodes' files leave out any
other video or audio file, the upload keeps only those files and drops every
`.par2` and `.sfv`, so the job cannot repair a missing article. Its job is
named after the release and the selection, `Show.S03.1080p.WEB-DL [0a1b2c3d]`,
the first 8 hex digits of a digest over the link and the chosen files, so two
trims of one post never share a name; the TV import still reads the quality
and the episodes from the title in front.

**Everything else downloads whole, as before**, under the release's own name:
a grab whose covered files are every video and audio file the NZB names (a
single episode, a pack whose episodes the grab all covers), an NZB that lists
any archive part (`.rar`, `.rNN`, `.7z`, `.zip`, `.NNN`), or that names no
video or audio file or whose file names read no episode. A pack whose file
names read only episodes the grab does not cover is refused before any client
is asked, as a torrent is ("the release's file list names no episode the grab
covers"), and a second such refusal within 14 days blocklists it.

**An NZB that does not read still never reaches SABnzbd or NZBGet**: cider
reads every NZB it fetches for a grab. One whose markup breaks
after its `<nzb>` root is refused at its fetch as the copy's own fault
(`NZB fetch from <origin>: the NZB breaks at byte …`), which counts toward the
same 14-day blocklist, and a body that is no NZB at all fails the fetch
(`NZB fetch from <origin> returned a non-NZB payload …`, or the indexer's own
error reply, `the indexer answered error <code>: <description>`).

#### Album search folds accents as the import does

**The album search and the music import share one accent fold.** Every
accented or compatibility letter folds to its base letter and combining marks
are dropped, in any script, so a release named `Mong Tuyet` now names the album
`Mộng Tuyết`, and an album search may keep a release it dropped before. The
album search also drops the middle dot, so `Col·lecció` and `Coŀlecció` both
read as the one word `colleccio`.

**The music and TV title agreement also folds `ð`, `ħ` and `ŧ`, in both
cases, and `ı`** to `d`, `h`, `t` and `i`: the import read `Ðorđe` as `orde`
and `Guðrún` as `gu run` before, and reads them as `dorde` and `gudrun` now.

**An album release name longer than 4 KiB once its accents are folded names no
album**, as one written past 4 KiB already did, so the album search passes it
over.

#### A stored value a read cannot decode fails that read

**A stored text value that is not valid UTF-8 now fails the read that meets it
with a storage error, where it crashed the task that read it.** A route
answers `500` and a loop's tick fails. cider writes only valid text, so only a
row written outside cider can hold one. No route, OpenAPI document or
configuration changes.

#### A scan review row or scan run cider never writes stops its read

**Storage reads a scan review row's state, library and parse guess, and a scan
run's state, once, as typed values, and a stored value outside them fails the
read.** A review row whose `state`, `media_type` or `parsed_guess` is not one
cider writes fails the reads that load it, the review list, the review pass and
Home's review labels, where it fell back to its folder name. A row listing a
candidate whose id is not `tmdb:<n>`, `tvdb:<n>` or
`mbid:<artist>:<release group>` fails to read its candidates, so the review
pass leaves that row unjudged instead of skipping the one candidate. A scan run
stored as `paused`, which no cider writes, fails `GET /api/library/scan`.
cider has only ever written readable values, so only a row written outside
cider meets this.

#### The track refill reads a disc from more folder names

**The track-population loop reads a disc folder's number as any medium
folder's.** Its refill adds a track past a disc's highest only for a file in
the album's home folder whose name states that slot, the disc read from the
file's name or else from the folder holding it. That folder's name now states
its disc after any medium label, `CD`, `Disc`, `Disk`, `Vinyl`, `Cassette`,
`SACD`, `Digital Media` or `Unknown`, and after a one- or two-digit size
before any of them (`10 CD 3` states disc 3, `12" Vinyl 01` disc 1), so files
under `CD1/`, `Disc 2 - Title/`, `Cassette 1/`, `SACD 2/` and `Vinyl1/`, which
it read as no disc, now fill their slots. A home folder whose name opens with
a label and a number now states that disc: `CD 1 (1999)` disc 1, and `CD 2023`
disc 2023, which matches no listed disc, where both stated none. `7"Vinyl 1`,
with no space after the size, is no longer a disc folder to the refill. The
import, the duplicate settle and the Soulseek matcher read an album's disc
folders as before.

#### A manual series grab whose episode coverage cannot be recorded fails

**A manual series grab (`POST /api/series/{id}/grab`,
`POST /api/series/{id}/seasons/{number}/grab` or
`POST /api/series/{id}/episodes/{episode_id}/grab`) whose per-episode coverage
write fails answers `500` instead of `201`** and publishes no
`cider.media.grabbed.v1` event. Before, the failed write was logged and the
grab answered `201`. The manual grab now goes through the TV loop's series
grab, which records the coverage before the grab's registration ends. The
download may already be in the client, so check Downloads before grabbing
again.

#### The music matcher reads a name's disc and track fields

**The music matcher version moves to 9.** On the first boot, and at every
reconcile tick after it, ciderd deletes the blocklist entries an older matcher
wrote for releases it refused track by track, one INFO line each (`blocklist
entry expired: the release can be grabbed again`), and the search stops
skipping the releases an older matcher judged for an album, imported or
failed, so the music loop and search-missing may search for and grab each of
them once more for an album still missing files: expect a burst of searches
and grabs after the upgrade. The ranked picker never skipped them. From a
version before v0.55.0, this one first boot also does what v0.55.0's move to
version 8 did.

**A file named `Artist - Album - 02 - 23 - Title` is on disc 2, at track 23
unless its tags give a track**, in the import, the album rescan and the
library scan's adopt, when its tags give no disc; they read it on the folder's
disc, or disc 1, at track 2 when the album had it. The two numbers read as
disc and track when each is a whole field of up to three digits between ` - `
separators, after at least the artist and album fields and with a field after
them; a name with only the artist before them, such as `Paul Kalkbrenner - 7 -
01 - Battery Park` of the album `7`, reads as before. Files already in the
library are not moved or re-read.

**The title agreement's wider accent fold** (*Album search folds accents as
the import does*, above) is judged afresh under the new version: a release the
old matcher refused for `ð`, `ħ`, `ŧ` or `ı` alone is grabbed and judged again.

### From a version before v0.61.0

After the upgrade expect:

- The first start to move the files of each album that shares its folder with
  another album of its artist into a folder of its own, logging each move
  before it touches a file.
- Home to open on the releases of the next four weeks, with what needs you
  beside them, and `/admin/upcoming` to redirect there.
- Every Settings page to show one summary row per item with its fields behind
  Edit, and each quality profile to count the titles using it.
- A grab whose lowest-id capable download client is egress-blocked, or cannot
  be built, to land on the next client that takes its release.
- The album loop and search-missing to start no grab of a Soulseek folder
  whose files would all land on names other files already hold, one INFO
  line when an album starts or stops being passed over.
- An NZB whose root is `<nzb>` but which does not read to be refused at the
  grab, struck, and blocklisted on a second refusal, instead of reaching
  SABnzbd or NZBGet.
- The cleanup report to name an episode `S2E5`, not `S02E05`.

#### Home becomes the list of what is coming

**Home is the Upcoming list.** `/admin` opens on the releases of the next four
weeks, with a side column that lists only what needs the operator and the
library's numbers. `/admin/upcoming` redirects to `/admin`, keeping its
`?lens=` and its `#anchor`, so a bookmark still opens the list; the sidebar has
no Upcoming item.

#### A grab passes over a download client it may not dial

Nothing changes on an instance whose download clients are all permitted.

**A grab whose lowest-id capable download client is egress-blocked, or cannot
be built, lands on the next capable client**, on every grab route and loop,
movies, TV and music alike: a `400`, `422` or `502` that such a grab answered before becomes
a `201` when another client takes its release. Only when no client taking the release can be used does the grab
still answer the lowest one's refusal.

**The loops pass over a release only a blocked client takes.** The movie, TV
and music loops and search-missing count only the clients they can use, so a
release only a blocked or unbuildable client takes is passed over before the
pick and the title reads "No client can take it" (`no_capable_client`). That
can mean grabbing another copy over another protocol: an NZB to SABnzbd while
qBittorrent is blocked. Music search-missing reads the music transports as *A
Usenet indexer can carry Music*, above, says.

**A blocked client left enabled still stops the queue side.** The Queue page
answers `400`, the queue verbs fail, the reconciler retires nothing and the
request status lines stay blank while it is enabled, now even as grabs land on
another client. Disable it, or fix its URL or turn on Allow local-network
addresses in Settings › Network.

**Only a blocked client is marked failing in Settings**, by its address, as
before. A client that does not build for another reason shows only in the log:
each tick or verb that passes over it logs a WARN naming it.

#### Two albums of one title and year get a folder each

**An album's folder carries a mark when another album of its artist has its
name.** Two albums of one artist with one title and year, an album and its
single say, were given one folder, `Feel It Out (2003)`. Now an album holding
no file lands in `Feel It Out (2003) [Single]`, its release type, or, beside
an album of the same type, `[Single dc93da0a]`, the first 8 characters of its
MusicBrainz release group (an EP reads `[EP]`). Every other album keeps
`{Title} ({Year})`, and an album holding files keeps landing where they are,
whatever siblings appear later.

**Every start splits the folders two such albums share.** In each such folder
the album holding most of the files stays, the older on a tie, and each other
moves its files, names unchanged and untagged, into its marked folder beside
it, all of them or none, its rows following with one moved event per file. A
second start moves nothing. Before it touches a file the pass logs its plan
under `cider_import::music::folder_split`: one `album folder split planned`
line per album that moves (the folder, the album that stays, the album, its
destination and file count), a WARN `album folder split refused an album` per
album it leaves, with the reason, and an `album folder split plan` summary;
`album folder split finished` then counts the files moved and the albums
refused. The default log filter shows them; a `RUST_LOG` you set replaces
that filter whole and shows the INFO lines only when it names
`cider_import::music::folder_split=info`. A refused album stays where it is
and is planned again at the next start.

**What you see afterwards.** Plex groups music albums by their tags, not their
folders, so the split changes no album entry by itself: two albums Plex
already showed apart stay apart, and a single Plex folded into its album stays
folded until its tags say otherwise. On a case-insensitive filesystem two
titles differing only in case still share one folder: names compare byte for
byte, so the split does not see them as one name. Should a marked folder lie
on another filesystem than the shared one, the file is copied and its old name
stays, named in a WARN (`album folder split leaves a second name of a file it
moved`); delete it by hand once the new name is confirmed. A stop between a
pass's record and its unlinks leaves an old name linking the moved file, which
the library scan settles as a copy.

### From a version before v0.60.0

After the upgrade expect:

- An item download beside an unreadable file holding its track's name to
  replace that file, and a track whose name another file holds to be passed
  over by item fill until the name is free, one INFO line when a track starts
  or stops being held that way.
- A movie or album loop tick that would ask no source, and a TV tick with only
  a Soulseek indexer enabled, to do nothing: no search outcome and no search
  stamp.
- The album picker to pass over a Soulseek folder an open grab holds and to
  name a failed Soulseek search among its failures, and an album that imported
  a Soulseek folder to grab no other peer's copy of that folder.
- A movie or episode file whose own name states no quality to take its
  download folder's, held to the size floor of the resolution behind the tier
  it is recorded at.
- Every retried indexer request to wait for a rate-limit token.
- No coloured edge stripe anywhere in the UI, season 0 named "Specials", one
  multi-disc track numbering, and Settings keeping unsaved edits across the
  1024 px width.

### From a version before v0.59.0

An open admin tab built before the upgrade reads the new fields (*API changes
(for scripts)*, below) only after a reload.

#### Follow artists for their albums alone

**Adding an artist monitors its albums alone.** The add dialog preselects
"Albums only" for every candidate. Adding an album candidate from search (an
EP, a live record, a single or an album) also monitors that release, whatever
the profile allows, and the add's search looks for it.

**Every artist is re-checked weekly, and its profile decides.** The weekly
discography re-check now reads every artist with a MusicBrainz id, a
monitored album or not, so an artist whose wanted albums all downloaded keeps
getting its new albums. A new release is added monitored, and searched, when
the artist's profile allows its type and it came out no earlier than the
year the artist was added; any other is added unmonitored. An artist on the
None profile is still re-checked, its new releases listed and never
downloaded: that is how to stop following one. At four artists a 15-minute
tick, 384 artists a day, every artist is re-checked once after the upgrade,
then weekly; `artists.discography_checked_at` is set for each once it was.

**The artist's Monitored switch follows the profile.** Turned on, it monitors
the albums whose type the artist's profile allows, and leaves the others as
they are; turned off, it unmonitors every album. On an artist whose profile
allows none of its releases it refuses, naming the profile, under the
artist's actions.

### From a version before v0.58.0

After the upgrade a series can be given the names its releases are published
under. The new API route, `PUT /api/series/{id}/aliases`, and the required
`aliases` field on every `SeriesView` (*API changes (for scripts)*, below)
are read by an open admin tab built before the upgrade only after a reload.

#### A series takes the names its releases go by

**A release published under a name other than the series' title can name the
series.** *Great Greek Myths* (first aired 2016) came as
`Great.Greek.Myths.The.Iliad.2019.S02E..` for season 2 and as
`Great.Greek.Myths.The.Odyssey.2020.S03E..` for season 3, names its title
does not name, so every search of those seasons rejected all its candidates.
Give the series the release names "Great Greek Myths The Iliad" with the year
2019 and "Great Greek Myths The Odyssey" with 2020, and the TV search, the
picker and the TV import read each one as they read the series' title: a
release writing the name, then a year within one of the name's own or no
year, names the series, while one adding words to it
(`…The.Iliad.Extended.2019`) is another show. A name with no year admits any
year beside it, and the series' own title keeps its first-air year, so
`Great.Greek.Myths.2019` still names no series first aired 2016.

**Setting the names.** On the series page, Release names in the ⋯ menu opens
a dialog listing the names, each a title and an optional year, with Add a
name and Save; a saved list reads "Release names saved". A headless client
sends the series' whole list to `PUT /api/series/{id}/aliases`, which replaces
the stored one, for Great Greek Myths
`{"aliases":[{"title":"Great Greek Myths The Iliad","year":2019},{"title":"Great Greek Myths The Odyssey","year":2020}]}`,
and `{"aliases":[]}` clears it. A series takes at most 16 names of at most 512
bytes each, a name never ends in a parenthesised year or country (the year
has its own field), and a year has four digits; any other list answers 400.
A name repeating another of the list or the series' own title or original
title, or one whose releases another series could claim by its title,
original title or names, years aside, answers 409, the last naming that
series, and nothing is stored.

**A save that adds a name searches the series.** Once the write commits, a
saved list holding a name and year the series did not hold before (a year
changed or cleared included) starts the series' missing search on a task of
its own, as adding a series does, so the seasons the new name unlocks are
grabbed without a Search missing click. A save that only removes or repeats
names, and a refused one, starts none.

### From a version before v0.57.0

After the upgrade expect the first start to move the episode files a grab
filed by number onto the episodes their release titles name, logging each
move before it touches a file, and cider to delete each download it is
finished with, imported or refused, torrent or Usenet, inside the client's
mapped downloads folder.

#### A TV episode is filed by the title its release writes

**When a release's numbers disagree with the provider's, its title decides.**
Some releases number a series' episodes in another order than TMDB does:
ROKU's `Great.Greek.Myths.2015.S01E03.Hades.A.Reluctant.King…` is TMDB's
S01E04, *Hades, A Reluctant King*. When the episode a release numbers is a
known, titled one its title disagrees with, and exactly one other regular
episode agrees, the TV import lands the file on the episode the title names
and names it for that episode, and the TV search, the picker and a series
grab's file selection read the release the same way, so a mis-numbered
release is no longer grabbed for the wrong episode. A special is never taken
this way, and an episode whose row has not arrived yet keeps its number, so
its file waits for metadata sync. One INFO line names each file a title
moves. Before, such a file landed on the episode its number names.

**The first start moves the files already filed by number.** At every start
one pass moves each grabbed file whose release's title names another episode
onto that episode, under the naming scheme's name in the series' folder, so a
series whose file names disagree with the provider's numbering has its files
renamed onto the episodes their titles name; a cycle of such moves trades the
files round. Only a file one grab
landed for one episode moves: a file the library scan adopted, one an
untargeted or manual import placed and a season pack's file keep their
episode, so an organised library keeps its numbers. The episode a file moves
onto gets the grab's Grabbed history row and an Imported row, and an episode
the pass leaves without a file is monitored again where cider had unmonitored
it. A second start finds every file on the episode its title names and moves
nothing.

**What the log shows.** Before the pass touches a file it logs its plan under
`cider_import::tv`: one `episode re-file planned: a grabbed file moves onto
the episode its release's title names` line per move (the file id, both
paths, both episode ids and tags), one `episode re-file refused a move` line
per refused move with its reason, a WARN `episode re-file leaves files of a
series on episodes their titles do not name` per series with a refused move,
and one `episode re-file plan` summary; `episode re-file finished` then
counts the files moved, refused and the series skipped. The default log
filter shows them; a `RUST_LOG` you set replaces that filter whole and shows
them only when it names `cider_import::tv=info`.

**A series moves whole or not at all.** A move is refused when another file's
title names the same episode, when the episode it targets keeps a file that
is not moving, or when another file holds its destination name; a refused
series is planned again, and logged, at every start and is never forced, until
you clear what blocks it. A series whose recorded file sizes disagree with its
files on disk is refused with an ERROR (`episode re-file refused the series:
a file's recorded size disagrees with disk`) for you to settle. A stop waits
for the pass up to the drain deadline (`shutdown_timeout_secs`); a crash
between its record and its renames leaves rows naming moves the disk lacks,
which the next start does not repair, so settle those by hand.

#### cider deletes every download it is finished with

**Imported or refused, torrent or Usenet, a finished download leaves its
client with its files.** A torrent cider imported for a library title was
removed with its files before; now a SABnzbd or NZBGet job's completed
output goes too, which cider deletes itself, since neither daemon does,
before the daemon's history record. On each reconcile tick, while
`remove_failed_from_client` is on (the default), cider also removes with its
files every completed qBittorrent, SABnzbd or NZBGet download whose movie or
series grab failed, as a grab the import refused does, those an earlier
release left on its client included. Before, a finished Usenet job's output stayed on
disk after its import and a refused download stayed on its client. A download behind an
untargeted grab (a raw `/api/grab`) or added to the client by hand is still
never removed.

**Where cider deletes, and where it never does.** cider deletes only inside
the local side of the client's path mapping that translates the job's path
(Settings › Downloading › Download clients, *Path mappings*). A client with
no path mapping deletes nothing, and says so once at WARN (`a finished
download lies under none of the client's path mappings, so cider deletes none
of its files; map the client's downloads folder to delete them`). It never
deletes where that mapping's local side is `/`, cider's data directory, or a
folder inside or holding a library root folder, nor an output outside the
client's downloads folder, a symlinked one or one holding another job's
output. A Usenet job keeps its completed output while any open grab names
it. A library
file imported from a download is a hard link, so it keeps its bytes when the
download's name goes.

**Usenet output imported before this release stays.** A completed Usenet job
an earlier release imported lost only its history record, so no client lists
it and no grab names its folder; delete those folders under the client's
downloads folder by hand, once.

### From a version before v0.56.1

After the upgrade expect the downloads of a TV series whose title holds a
year-like word to import, and the movie and TV searches to pass over the disc
images and 3D copies they could grab before.

#### A TV series whose title holds a year-like word is imported

**The TV import names a file's series as the TV search does.** A file's series
is the one its name names before the season marker, by the rule the search
grabs by, so a series whose title owns a year-like word imports its downloads.
Before, every download of *Blade Runner 2099* read as *Blade Runner*, landed
nothing, and its grab was retired as unusable with its release blocklisted for
good, while the search kept grabbing the next copy. The year written before
the marker still picks the series of that year among same-titled ones
(`Doctor.Who.2005` against `Doctor.Who.1963`), and two series the name names
alike are still refused. On its next run the library scan reads a folder named
`Blade Runner 2099 (2026)` as the series *Blade Runner 2099* of 2026, where it
searched the provider for *Blade Runner* of 2099; a folder writing the title
with no year after it still reads its year-like word as the year.

**Releases refused before stay blocklisted.** The upgrade removes no blocklist
entry: a release of such a series the import refused stays skipped until you
remove its entry under Settings › Downloading › Blocklist, and the search
grabs another release of the episode, which now imports.

#### A movie or TV search never picks a disc image or a 3D copy

**A disc image or a 3D copy is never grabbed.** Every movie and TV search (the
loops, search-missing and the ranked pickers) drops a release whose name names
a disc image (`BD25`, `BD50`, `BD66`, `BD100`, `BDMV`, `ISO`, `DVD5`, `DVD9`,
`DVDR`, or `COMPLETE.BLURAY` in a name naming no encode codec) or a 3D copy
(`3D`, `MVC`, `HSBS`, `HOU`, or `Half`, `H` or `Full` before `SBS` or `OU`).
Before, such a release ranked on its Blu-ray tier beside the encodes and could
be grabbed: a 25 GB BD25 3D image downloaded whole, imported nothing and was
blocklisted. A `BluRay.REMUX`, a normal Blu-ray encode and an encoded season
pack written `S01.Complete.BluRay.1080p.x264` are grabbed as before, and a
title owning such a word (the film *ISO*, *3D Man*, *Jaws 3-D*, an episode
titled *The ISO Standard*) is still found, since a word inside the target's
own title and the release group never count. Music searches never read these
words, and a 3D file already on disk is adopted and imported as before. The
free-text search (`/api/search`) lists such a release last, disqualified. A 3D
release naming none of the forms is still grabbed, and the free-text search
reads no form inside a name's own title (`Avatar.3D.2009…`), which a library
search for *Avatar* drops.

### From a version before v0.56.0

After the upgrade expect each source stored unhealthy to sit out as a run
named by its last error, the albums whose best Soulseek folders were barred to
be grabbed from the next allowed tier, and fewer health probes of the sources
searches already answer. An admin tab open across the upgrade reads the old
fields until it is reloaded: reload it.

#### The scan's removal of an album it added records no release group

**An album the scan added and removed again stays in the weekly discography
check.** When an adoption records no file and the scan removes the album it
added for it, the album's release group is no longer recorded as deleted, so
the weekly check adds the album back when MusicBrainz lists it for an artist
you follow, like any other new album. The upgrade removes no row: a release
group the scan recorded this way before the upgrade stays in
`deleted_release_groups`, and the weekly check keeps skipping it until that
row is cleared.

#### A Soulseek album search takes the next allowed tier when the best one is barred

**A barred FLAC folder no longer leaves the album missing.** The Soulseek
album search keeps every allowed tier's folders, ranked by the tier's place
in the profile's order and then by the peer's signals, so when every folder
of a better tier is blocklisted, judged by the running matcher or held by an
open grab, the album is grabbed from the first folder of the next allowed
tier, as the torrent search and the search of single tracks already do.
Before, the search kept only the best tier present and ended with every
release blocklisted or judged. MP3 V0 still ranks after every other allowed
tier, so it is grabbed only when no better folder can be. Nothing to do.

#### A placed music file loses its source release's tags, and a kept copy takes its scheme name

**A retag writes the only totals, and drops another release's own tags.**
Every retag of a FLAC, MPEG or MP4 file removes the totals cider does not
write (a Vorbis `DISCC` or `TRACKC`, an ID3v2 `TOTALTRACKS`, `TOTALDISCS`,
`DISCTOTAL` or `TRACKTOTAL` frame), so the disc and track totals cider writes
are the file's only ones. A file the search of single tracks placed from
another release also loses that release's own tags: its barcode, label,
catalog number, country, media, release type, dates, script and disc
subtitle. ReplayGain, art, ISRC, AcoustID and the tags cider does not map
stay, and an ID3v2.3 tag stays 2.3. Files already in the library are not
retagged.

**A kept copy takes the naming scheme's name inside its folder too.** When
the settle of duplicate copies deletes a copy, the file it keeps moves to its
scheme name in the title's folder from another name inside that folder, as it
already did from outside it, and so does a better copy. A file already at
that name, one whose name is over the length limit and one whose scheme name
another file holds stay where they lie, recorded there. Another version and
the other files adopted in place keep their names.

#### The search of single tracks takes a file only when its name gives the title

**A file's name is read as the import reads a title.** A Soulseek file, and
the file a torrent's list selects, is taken for a track only when a title its
name gives, read also without a leading track number, agrees with the track's
title by the import's own title agreement, decorations that name no version
set aside. A name holding the track's title inside another song's
(`No Pressure (Original Mix)` or `Under Pressure` for *Pressure*), an album
title before the track number, or a version the track's title lacks is no
longer grabbed, so the import no longer refuses such a copy after its
download. The screen of the folder path and the torrent's name for version
words is unchanged.

#### A bot challenge reads as one on every source

**cider tells a Cloudflare bot challenge from the site's answer on every
tracker.** A challenge reads as a bot challenge on every source, where only
RuTracker recognised one and every other source read it as a refused login
or an unreachable host, and it is never retried, since no retry, login,
cookie or mirror URL gets past it; cider never solves one. A 429 stays a rate
limit with its `Retry-After` whatever its page holds, and a RuTracker login
answered 429 now waits the site's `Retry-After`.

#### Each indexer search records why it failed

**A failed search is recorded with its reason, and a search cider's own time
limit ended is no failure.** Each dialled indexer's outcome now names a bot
challenge, a refused login, an unreachable host or an unreadable answer
instead of a plain failure, and a search whose caller ran out of time first
(search-missing's budget, a TV tick's, or a Soulseek search that waited for
its turn) is recorded `cut`: it counts toward no failing source on Home and
neither starts nor ends a run of timeouts, so it never benches an indexer.
The Soulseek leg's searches are recorded
too, so a failing slskd shows on Home like any other source. Each answer
also records whether a cache answered it; nothing reads it. Each
health probe and Test records its outcome too, as `via = 'probe'`. The
re-probe loop gives a benched slskd's test search the time a Soulseek search
needs, so it can pass there; a Test of a benched slskd checks its login
instead.

#### One record says why an indexer sits out, and only its judge readmits it

**A rate limit, a run of timeouts, a failing source and a refused URL are one
run per indexer, and only what can judge the run ends it.** A rate limit or a
run of timeouts waits out the site's `Retry-After`, or two minutes doubling to
two hours, and then rejoins the searches; only an answered search or a Test
ends it, so a health probe a cache answered no longer readmits a tracker that
refuses every search. Three failed searches of an indexer in a row now leave
it out of the default searches too: three timeouts until their wait passes,
any other failure until a probe passes; a search the budget cut never counts.
A run a search began is judged by a test search, one a probe began by the
health probe, and a Test ends any run it passes. The re-probe loop reads the
runs from the database, so a restart keeps every wait; editing an indexer's
URL or credentials makes a failing run due at once, and its timeout a run of
timeouts. Home, the indexer list and the failure webhook read the same
run, so they agree on which sources are out and why.

#### A source its searches answer is not probed

**The re-probe loop leaves a busy source's health to its searches.** A
source with no run that a search answered within the re-probe cadence
(`health_reprobe_secs`, 15 minutes by default) is not probed on that tick, so
a source searched all day takes no extra request from cider's health checks;
the loop's tick line counts it as `busy`. A source never checked still gets
its first probe, and a run that is due is judged whatever the searches
answered. Nothing to do.

#### A search that missed a source says so

**A search that could not ask a source no longer reads as one that found
nothing.** A search every source it would have asked sat out, for a rate
limit or a run of timeouts, records "No source available" (the chip reads Not
searched) and keeps its item's cadence; one that found nothing while a source
sat out, or was rate limited, timed out or cut, names that source ("Nothing
found; The Pirate Bay sat out this search"). Such a search counts no empty
cycle toward a season's pack search or an album's track-by-track search
until the item's two searches before it missed a source too, so an album
searched every day while a tracker refuses reaches its track search about
three days later than before. A source out for a bot challenge or a failure
counts like a disabled one. The release picker lists the sources that sat
out its search, a parked one excepted.

#### Settings and Home say why a source sits out

**Each source that sits out reads by its cause.** Settings › Sources shows
it at once: Slowed down, Benched, Parked (a bot challenge, in amber, no
failure), Login refused, Unreachable, Unreadable, Unhealthy or Not allowed,
each with since when and when cider tries it again, and its reason. Home
lists it once its run is six hours old, worded by its cause ("RuTracker
can't be reached", "Since 03:05 · searches go on without it"), and the
Settings dot counts it at once, unless its site is only slowing it down. A
source a bot challenge parks shows in Settings only, never on Home or in the
dot. A Test that passes for a source
sitting out, for any cause, says it is back in searches.

### From a version before v0.55.0

After the upgrade expect the review pass to judge every pending music row once
more, searching MusicBrainz again for each whose candidates prove nothing, and
the music loop to search for and grab once more the releases the previous
matcher refused.

#### The review pass searches a row again and judges it weekly

**Every pending music folder on Scan review is judged again at the first
start, then once a week.** The review pass (at each start and every 15
minutes) now judges a pending music row whose last judgement is more than 7 days old as
well as one never judged; migration 0120 marks every pending music row never
judged, so the first passes after the upgrade judge all of them. When none of
a row's listed candidates is proven by its files, the pass searches the
folder again the way the scan does, replaces the row's candidates with the
fresh ones, and tries the fresh candidates it had not tried, at most four: a
folder whose release MusicBrainz lists only now is adopted with no click. Each
row costs at most two MusicBrainz searches and four lookups per candidate tried,
at one request a second; this burst follows the matcher's below.

**An artist or album you delete stays out.** From the upgrade, deleting an
artist records its MusicBrainz id, and deleting an album marks its release group
(and every group merged into it) as yours. Neither the review pass nor a library
scan you start adopts a folder on its own onto an artist so recorded, nor onto a
release group so marked, whichever of its credited artists the folder names,
while the library does not hold that artist or album again. Such a folder waits
on Scan review; your own Adopt of it still adds the artist and the album. A
release group the scan recorded when it removed an album its own adoption had
added is not marked, so the scan still adopts onto it. Artists and albums deleted
before the upgrade are neither recorded nor marked, so the scan can adopt their
folders back: skip such a folder on Scan review before upgrading.

#### The scan places more of the music folders waiting on Scan review

**Folders that waited for a hand retag, a held album image or another edition
are adopted on their own.** What the library-scan adopt, its proof and the
review pass now place:

- **A file with no title tag, by its file name.** A file whose tags give no
  title and do not name the album takes the track its file name's leading
  number names when the title the name gives after that number agrees as
  written with that track and names no other track of the album
  (`07 - Title.wav`), and its recording id names no other track. Such a
  claim deletes or replaces no held file unless its recording id is the
  track's. The album rescan and the download import do not read titles from
  file names.
- **A track held by a whole-album image.** A track whose one recorded file
  is more than twice the track's stored length and at least 60 s longer (a
  whole-album or side image) is given to a file of the folder claiming it
  strictly within 2 s of the track's stored length, in the album rescan too:
  the image's row is removed, with a `copy_settled` event of reason
  `unrecorded` naming both files, and the image stays on disk, untouched.
- **A second disc or a bonus track of another edition.** For an album the
  library lists with tracks, the proof now runs the adopt's own choice of
  edition when the stored tracks leave a file of the folder out, and proves
  only an edition other than the one the album lists with a counterpart of
  every track holding a file; the Adopt then rewrites the album's tracklist,
  every recorded file keeping its track. Each such candidate costs up to four
  MusicBrainz requests, at one a second.

#### The scan settles copies of held content across the library

**A folder's file that another album already holds goes.** Once the adopt has
settled a folder on its album, each file it left off that album (matching no
track, yielding, or tagged for another album) is judged against the library:
against the file of each track, on any album, whose recording is the file's,
against the adopted album's own files by identical audio, and by fingerprint
against the held tracks of the album's artists whose title before any bracket
is the file's (*The scan replaces a cut-off copy it holds*, below). The review
pass judges a pending music row none of whose candidates is proven the same
way: each file the library does not record against the held tracks its
recording id names and, by fingerprint, the held tracks of the artists its
candidates credit whose title before any bracket is the file's. When the
library holds every such file's content as well or better, or the one file
each better copy replaces, the copies are deleted, each better copy replaces
the file it copies and moves into that album's folder, retagged, with an
`Upgraded` history row and that album's `copy_settled` events, and a review
row settles; the folder goes once it holds nothing, and a cover, cue sheet or
log left in it stays where it is. A folder holding one file the library lacks
keeps every file. Two files whose audio is the same byte for byte, whatever
their tags, now hold one content wherever cider judges copies.

**Residual: a file's tags are trusted.** A music file's tier and recording id
are read from its tags and header, never from its decoded audio. A file whose
recording-id tag is wrong, ranking equal or worse within 3 s of the track it
names, is deleted as that track's copy, though its real content may be held
nowhere else; a file whose tags claim a better tier and another album's
recording id, within 3 s of that album's file, replaces that file. cider keeps
nothing it deletes: a file on disk before the upgrade comes back from the
snapshot of the music files taken then, a later one only from a later snapshot
or, for a release cider can grab, a new download.

#### An unreadable partial download goes once its copy took the track

**A partial download beside the copy that replaced it is deleted.** An audio
file of a format the tag reader recognises by its extension whose stream does
not read (an `.m4a` cut off before its `moov` atom) is no longer a file to
place: it neither proves nor withholds a candidate, and the adopt never lands
it. Once the adopt, the settle across the library or the review pass has
settled its folder, it is deleted when a readable file of the same folder,
named the same save a copy suffix (`Intro.m4a` and `Intro(1).m4a`,
`Intro (2).m4a` or `Intro copy.m4a`, either way round), took its track; each delete is a
`copy_settled` event of reason `removed_partial` on the twin's album, and the
folder goes once it holds nothing. Any other unreadable file stays where it
is, so a lone broken rip is never deleted, and a pending row whose folder
holds only unreadable audio settles `skipped`, nothing deleted. A file of a
format the tag reader does not recognise (`.alac`) is never such a file.
Residual: each scan searches a folder still keeping an unreadable file again.

#### The music matcher reads a remixer's credit

The first boot's deletion of the previous matcher's blocklist entries, and the
burst of searches and grabs after it, are *The music matcher reads a name's
disc and track fields*, above, which moves the matcher version to 9 (v0.55.0
moved it to 8 the same way). What the import, the
album rescan and the library scan now match differently: a file at its own
numbered track whose title's last qualifier names the version that track's
title names, the track's qualifier adding only a name such as the remixer's,
lands on that track when the lengths agree within 2 s (`Warm & Easy -
Instrumental` on `Warm & Easy (Leo Zero Instrumental)`). Such a file never
replaces or deletes a copy the library holds. Files already in the library are
not moved.

#### The scan replaces a cut-off copy it holds, by its sound

**A held music file the scan finds cut off gives way to the whole copy.** The
library scan and the review pass now compare the sound of two copies of a track
that their lengths, tags and recording ids leave undecided, each decoded in a
short-lived copy of ciderd (at most 30 s and 1 GiB each; a crash or timeout
counts as no answer, so nothing is deleted on it). A held file whose whole
audio lies inside a copy that ranks as well or better and matches the track,
by a length within 2 s of the track's or by the track's recording id, is
deleted and the copy takes the track; a shorter copy inside the held file of
the track's recording is deleted; two copies that sound alike and lie within
3 s of each other are one content; and a review folder's file that sounds like
a track of the same title by an artist the row's candidates credit counts as
that track's copy.
Copies of two recording ids, files longer than 15 minutes and Opus files are
never compared this way. A deleted file comes back only from the snapshot of the
music dataset taken before the upgrade.

### From a version before v0.54.0

v0.54.0 starts writing what migration 0119 added for a search of single
tracks: the `grab_tracks` rows, each track's search time and the track a
refusal names. After the upgrade expect searches of single tracks for the
partly filled albums whose own searches already found nothing twice, searches
for releases spanning the TV seasons whose pack searches stayed empty, and, on
the first review pass, Plex asked to merge the album entries a move of the
last 7 days split.

#### A partly filled album's missing tracks are searched one by one

**An album holding some of its tracks gets the rest one at a time once its
own searches found nothing twice.** When a monitored, released album holds
files but misses some, and its automatic searches have found nothing in two
passes since an album grab last gave a track its file (the count migration
0119 added), the music search loop searches each
of its wanted tracks without a file on its own: at most 8 tracks a tick, the
least recently searched first, each on its own re-search cadence. The query,
the album artist and the track title, goes to Soulseek and to the torrent
indexers whose links are `.torrent` files (torznab, RuTracker, Internet
Archive); The Pirate Bay, whose links are magnets, is never asked, and a
magnet, a single-file torrent or a torrent whose file list cannot be read is
never taken, since no release is downloaded whole for one track. A copy is
taken when its file is the track's: its name holds the title and no version
word the titles lack (`Live`, `Remix`), it is FLAC, MP3 or MP4 of a tier the
profile allows, and a length Soulseek reports is within 3 s of the track's.
The grab downloads only that file: the one Soulseek file, or the track's file
of the torrent, every other file skipped in qBittorrent. An album grab in flight
holds back every search of its tracks, and search-missing, the release pickers
and the album page's Search never search a single track.

**Each grab is recorded with its track.** The grab names its album and the
track it covers, and the track gets a `Grabbed` history row naming the
release. Its import lands only that file, on that track alone, from a
compilation or another album's release too: the file claims its track by its
recording id, its length within 2 s of the track's where both are known, or,
on any album but a Various Artists one, by its title and a length within 2 s;
on a Various Artists album only the recording id claims. It lands retagged in
the album's folder. A download holding no copy of the track fails the grab,
is removed with its files, and the track is searched again after a backoff
(4 h, doubling to 48 h); a copy refused at its grab is recorded against the
track alone. A grab of a single track never counts toward the album's
backoff, blocklist or count of empty searches.

#### Plex album entries a move split are merged

**cider asks Plex to merge an album it shows twice after a move.** When a
settle moves a kept copy of an album's track into the album's folder, Plex
can keep the album entries it had before the move, each holding part of the
tracks. After each review pass, at the start and every 15 minutes, cider
looks at every album whose newest move is 10 minutes to 7 days old. When two
or more Plex entries each carry a title holding the album's, the album's
artist as their album artist and only files cider records on that album, it
merges them into the one with the most tracks; Plex's merge keeps play
history. An entry holding any other file, or whose album artist is spelled
otherwise than cider's artist name, is never merged; merge such a split by
hand in Plex. A failure is one WARN per album,
and the next pass asks again. With no Plex server set up nothing is asked;
Jellyfin gets no merge.

#### A missing season is also searched for releases of several seasons

**A season whose pack search keeps finding nothing is searched for a release
spanning it.** Once a season searched as a pack has found nothing in four
passes since its last grab, the next pass also asks for the series by its bare title and
grabs a release of the series holding that season: `S01-S04`, `Season 1-4`,
`Seasons 1 and 2`, or `Complete Series` when the name names no season. Whichever
search grabs such a release (a season's pack search, which takes `S01-S04` as
season 1's pack, or the span search), its one grab covers every missing episode
of every season the release holds, so it is never grabbed twice. A `.torrent`
whose file list cider reads downloads only the episodes it covered (below); a
magnet, an NZB or a `.torrent` whose file list cannot be read downloads whole,
and its import lands only the monitored episodes and the ones it covered,
leaving the rest of it in place. A pick of such a release on the series page covers every episode of every season it
holds, as a pick of one season's pack covers that season. A release naming one season beside `Complete`
(`S05 Complete`) is still that season's pack. A series whose missing seasons
already stayed empty that long is searched this way on the first pass after
the upgrade.

#### A TV grab downloads only the episodes it covers

**A season pack, a release of several seasons or a single episode's torrent
downloads only the files of the episodes its grab covers.** cider reads each
file's name in the `.torrent` the way the import does and tells qBittorrent to
skip every other file, so a pack grabbed for two missing episodes no longer
downloads the whole season, and the episodes already held stay untouched. A
`.torrent` none of whose file names names a covered episode is refused at its
grab and counts against that copy like any refused copy; a pack whose files are
named only `Season 1/01 - Title.mkv`, which the import never read, is one. A
magnet or an NZB carries no file list and still downloads whole.

### From a version before v0.53.0

**Reload every open browser tab after upgrading**: a page loaded from the
older release still sends a field the API now refuses.

#### An album counts the searches that brought it nothing

**A count of empty searches.** Each album counts the
automatic searches that found nothing for it, and the album downloads the
music import loop retires as bringing nothing new (no progress, or no file
matched); an album download whose import gives a track its file starts the
count again. Search-missing, a manual import and the replacement of a held
file neither count nor reset it. The count decides when a partly filled
album's missing tracks are searched one by one (*A partly filled album's
missing tracks are searched one by one*, above); no API serves it.

#### Every skipped music folder is judged again

**The music folders skipped on Scan review come back to be placed on their
own.** At the first start, and every 15 minutes after while one is left
unjudged, the review pass judges each re-opened row as it
judges a new one: a folder whose files prove an album is adopted, its copies
settled as *The scan settles duplicate copies of album tracks*, below, says
(the best copy kept, the rest deleted, the kept copies moved
into the album's folder); a folder that is gone, holds no file cider imports,
or whose files the library already records is skipped again on its own; any
other stays on Scan review for the operator. The first passes ask MusicBrainz
for each row's candidates at one request a second, so a few hundred rows take
some minutes. Take the snapshot of the library's files (*Before upgrading*,
above) before the upgrade: these folders'
copies are deleted by the same rule. Count what the passes did with
`sqlite3 -readonly <deploy-path>/data/cider.db "SELECT state, count(*) FROM
scan_review_item WHERE media_type = 'music' GROUP BY state"`.

#### One work the provider lists twice becomes one album

**Two albums of one artist whose tracks carry the same recordings, one to one,
become one.** MusicBrainz sometimes lists one work as two release groups, so
the library held it twice. The track-population loop now keeps the album
holding more files (then the better copies, then the older entry), monitored
when either was, and settles each file of the other onto its counterpart track
the way the scan settles a copy: a file of a track the kept album lacks moves
into the kept album's folder under the naming scheme's name, retagged, and
takes its track's history with it; a copy
as good or worse is deleted; a better copy replaces the kept file. When any
file of the other album is another version (another length, say), neither
album changes. The other album is then removed and its release group recorded
as merged, so the weekly discography check never adds it back, and a scanned
folder tagged with it adopts into the kept album. An album holding only part
of another's recordings (an EP inside its album) is never merged. Each merge
logs one INFO line naming both albums; the file deletes and moves are
`copy_settled` events of the kept album, and a tick whose merges settled a
file asks Plex and Jellyfin to refresh their music libraries once.

#### The scan settles duplicate copies of album tracks

**The library scan keeps the best copy of a track and deletes the rest.** A
music folder holding a copy of tracks the library already records, as good or
worse and of the same length (within 3 s), has the copy deleted, and the
folder too once nothing else is left in it; a better copy (FLAC beside a
recorded MP3) takes the track, moves into the album's folder under the naming
scheme's name, and the replaced file is deleted. Once a folder's settle deleted
or replaced a file, its other files and a recorded file of a track whose copy
it deleted move into the album's folder too when they lie elsewhere. A moved
FLAC, MP3 or MP4 file takes the album's tags; any other format (WAV, Ogg
Vorbis, Opus) moves with its tags and bytes as they were. Twin files of one
track in one folder keep one. A copy that may be another version
(another length, a loose title match such as an untitled file at the track's
number, another recording id, an unknown length) is never deleted and still
waits on the review screen. The review pass at each start and every 15
minutes, a review Adopt and an album's Refresh & scan settle copies the same
way, and an album rescan now waits for a running adoption.

**A download replaces a held track's file with a better copy.** A music
download bringing a better copy of the same length (within 3 s) of a track the
library already holds (FLAC for a recorded MP3) replaces it: the new file goes
into the album's folder under the naming scheme's name, retagged with the
album's tags on a private copy (FLAC, MPEG audio such as MP3, and MP4; any
other format keeps its tags), the track's history gains an `Upgraded` row, the replaced file is
deleted (recorded as a `copy_settled` `replaced` event) and the album's
`cider.media.imported.v1` event names the new file. The download keeps its own
file, untouched. A copy as good or worse, or of another length, still lands
nothing, and a manual import never replaces a file. A download's files for an
album that already holds files now land in the folder the album's files are
in, not always in the naming scheme's folder, the manual import's too; a file
filling an empty track keeps its tags as they are. cider never decodes audio, so
a lossy file re-encoded as FLAC counts as FLAC, and a file whose header claims
a better tier at the same length replaces the held one.

**Each delete and move is recorded.** Every file the settle deletes or moves
is kept as a `copy_settled` event of its album in `activity_event` (reason
`removed_copy`, `replaced` or `moved`; `detail` names the path deleted or moved
and the one kept or moved to), written in the transaction that records the
folder. The events do not show on the activity timeline; read them with
`sqlite3 -readonly <deploy-path>/data/cider.db "SELECT at, subject_id, reason,
detail FROM activity_event WHERE kind = 'copy_settled' ORDER BY id"` after the
first scan, before dropping the file snapshot.

#### The scan settles duplicate copies of movies and episodes

**A movie or an episode keeps its best copy too.** A video file the scan finds
for a movie or episodes that already hold a file is judged against each held
file on its own: a copy as good or worse whose stated length is within 1 % is
deleted, with its folder once nothing else is left in it; a better copy (a
BluRay-1080p beside a recorded WEBDL-720p, by the title's profile) takes its
place, and the held file is deleted. Any other version (another cut or length,
a file whose length cannot be read, a 2160p or other tier the profile does not
list, one part of a split movie, a file covering other episodes) is kept and
recorded beside it. A kept copy outside the title's folder moves into it under
the naming scheme's name, with its tier in the name and on its row; an episode
goes into the season folder its season's files use. A copy that cannot move
there (another file holds its name, or the title's files lie directly in a
root folder) stays where it lies: another version is recorded there, and a
better copy replaces the held file from there, which is deleted. The subtitles of a moved or deleted file take the kept file's
name when it is free, are deleted when identical to the subtitle already
holding it, and otherwise stay, with their folder. Lengths are read from
Matroska, WebM and MP4 file headers; any other container is kept. Files in
Plex extras folders (`Extras`, `Featurettes`, `Trailers` and the others Plex
names) are never judged, nor judged against, and a file naming no season
claims no episode. Every delete and move is a `copy_settled` event of the
movie, or of each episode the file backs, read with the query above.

#### A movie or episode upgrade replaces only a copy of the same content

**An upgrade keeps a held file it is not a copy of.** A download better than
the file a movie or an episode holds, by the title's profile and with the
held file's tier read from its name when its row records none, replaces that
file only when its stated length is within 1 % of it; the held file is then
deleted from the library's root folders, never while another title records
it, and its subtitles take the new file's name. A better file of another
length (an extended cut), one against a held file of a tier the profile does
not list, a file the length of which cannot be read, or an episode file whose
held file covers other episodes too, now lands beside the held file, which
stays; before, the held file was deleted, or, for a file shared with another
episode, nothing landed. A download for a movie or series holding files lands
in the folder those files are in, the season folder its season's files use
for an episode, under the naming scheme's name, not always in the naming
scheme's folder. The import's transaction writes a `copy_settled` event of the
movie or of each episode the landed file backs: `replaced` for a replace whose
held row it removed (a held row an operator deleted meanwhile gets no event,
and its file stays), else one `kept_beside` per held file the new file landed
beside. A file an import placed in the library but did not record before a
restart is recorded on the next pass when its bytes are the download's, and
replaces the held file the same way; one the upgrade gate now refuses is
recorded beside the held files with a `kept_beside` event for each. cider never decodes
video, so a file whose header states the held file's length and whose name
claims a better tier replaces it.

#### The scan places folders filed by hand, and settles the review rows it can decide

**More folders place themselves.** The library scan reads an album split into
medium parts (`Digital Media 01`, `12 Vinyl 01`, `Side A`) as one album, a
movie split into `CD1` and `CD2` folders as one movie, an episode file naming
no season by its `Season N` or `Series N` folder and its leading number, and
a name carrying its year at both ends (`1984 (1984)`) by the title before the
closing year. A music folder is searched under its own reading and under its
files' artist and album tags and MusicBrainz ids; a candidate only the tags
found is adopted only when its tracklist takes the folder's files. A movie or
series folder whose own Kodi sidecar (`<file>.nfo` beside the movie file,
`movie.nfo` in its folder, `tvshow.nfo` in the series folder) names an IMDb, TMDB or TVDB id is
adopted under that title when its year agrees with the folder's, and
otherwise that title leads its review row.

**Review rows leave the queue on their own.** The review pass, at each start
and every 15 minutes, resolves `skipped` every pending row whose folder is
gone, holds no file cider imports, or holds only files the library already
records, logging each once at INFO ("[scan] the review row left the queue on
its own"); a root folder that is absent, unreadable or empty settles nothing.
A scan that finds a row's folder already in the library resolves its row the
same way. A music row the provider did not answer for is asked again on the
next 15-minute pass, not at the next start.

#### A movie is searched from its first release, and every add searches at once

**One opening rule for every movie.** A movie's search opens on the earliest
of its cinema, digital and physical dates, whatever it was set to before, and
a movie with no date at all stays unsearched until one is known. A movie that
waited for its home release is searched from its cinema date on, so expect
the first searches of movies now in cinemas after the upgrade. Until a home
release is out, every movie search, the release picker's included, refuses
cam, telesync, telecine and workprint copies. The cinema date is now the
earlier of the wide and the limited theatrical dates, as each movie's next
metadata refresh stores it.

**Every add searches at once.** Adding a movie, a series or an artist, and
approving a request, starts the title's search on the server; an artist's
search starts once its tracklists are filled. The Add dialog has no *Search
for missing on save* switch and no *Start searching* choice, and a movie's
Edit dialog no availability control; the add toast says when searching
starts.

### From a version before v0.52.0

#### A music download that brings nothing new is removed, and an album never stops searching

**Downloads has no Needs a hand section, and Home no row for it.** A music
download that matched nothing or imported nothing new was held on its client
for 7 days for a manual import, and an album whose grabs kept failing stopped
searching until the operator resumed it. Now such a download's release is
blocklisted and the download is removed with its files on the third import
tick that finds it bringing nothing new, and an album keeps searching, waiting
longer after each failure (4 hours, doubling up to 48 hours). The manual
import stays on the album page, for the album's downloads still on a client.
What the first import tick does with the downloads an older release held is
*Copy out what you want before upgrading*, above.

#### The scan adopts the music folders their files prove, and judges the pending rows once more

**A file whose title lands is placed, whatever its album tags say.** A library
scan Adopt, and the scan's own adoption, place a titled file that does not
name the album on the track its title matches, on its tagged number when it
has one, whatever album, album artist or release group its tags name. A file
naming the album keeps the album's slot and title rules, and a file whose
title lands on no track is still refused as tagged for another album.
Rescan and the import compare as before.

**A folder its files prove skips the review screen.** A music unit below the
confident bar, or a confident one whose adoption is not whole, tries up to
four of its candidates in review order and is adopted onto the first whose
tracklist takes every audio file, each onto its own track. A unit no
candidate takes goes to review as before.

**The pending music review rows are judged once more.** The review pass, at
each start and every 15 minutes, judges the pending music rows no judgement
has stamped, which after the upgrade is every pending music row: oldest first,
one at a time, through the rate-limited MusicBrainz provider, so on a long
queue it takes a while, beside everything else cider does. A row its files
prove is adopted as a review Adopt of that candidate would adopt it; any other
row is stamped and stays pending, and a decision the operator made first
stands. A row the provider did not answer for, or whose Adopt answered a
`5xx`, is judged again on the next pass, logged at WARN. The pass logs its
tally at INFO ("[scan] judged the pending review rows again", with `settled`,
`adopted`, `kept` and `unjudged`); with music unconfigured it judges no music
row.

**Nothing to do.** Expect the review queue to shrink after the first start.

#### slskd is healthy only while logged in to Soulseek, and The Pirate Bay's health passes on an empty answer

**slskd off the Soulseek network probes unhealthy.** slskd answers its API in
every state, so the `soulseek` source's health probe and the slskd download
client's Test now pass only while slskd reads connected and logged in, and
otherwise fail naming its state ("slskd is not logged in to the Soulseek
network (its server state is Disconnecting)"). Settings and Home show the
source unhealthy, the default search skips it, and the regular re-probe
stores it healthy again on the first probe after slskd logs back in; a client
row stored unhealthy this way reads healthy again after its next Test. A
delete of an slskd client with open grabs is still refused while slskd
answers, logged in or not.

**The Pirate Bay stays healthy through apibay's cached no-results answer.**
apibay's CDN can keep one no-results answer for the health query's URL for
two hours, which kept The Pirate Bay stored unhealthy and out of every
default search while apibay answered every other request. The probe now
passes on any answer in apibay's own format, its no-results answer included;
a body that does not parse, or whose rows the parser drops every one of,
still fails.

#### Settings › Network names each row's role, and Music lists artists only

**Network rows.** In Settings › Network each source and download-client row
leads its second line with its role ("Source · 127.0.0.1:5030", "Download
client · localhost:8082"), so slskd listed as both reads as two rows, and a
download client takes the download icon whatever its kind.

**Music, Home and the library lists.** Music has no Artists/Albums segment and
no albums tab: a link with `?tab=albums` opens the artist list, and the
artists' Missing lens lists every artist with a monitored album missing, most
missing first, with Search all on it. Home shows no attention count under its
title or on its Home item in the sidebar and phone tab bar. On a phone the
Movies, Series and Music lists' headers carry Add alone.

**Nothing to do**, unless a bookmark opens Music's albums tab.

### From a version before v0.51.3

#### A portal season is taken only while it still wants an episode

**A season reads Coming only while the library still wants one of its
episodes.** The request portal took a season, locked it and read it Coming,
while the season's own monitored flag was on, even when every episode in it was
unmonitored and nothing in it would ever be searched for. A season is now
taken while it holds a monitored episode with no file, aired or not, whatever
its flag: a season flagged on with every episode off can be requested, and one
flagged off holding a monitored, missing episode cannot. A request
(`POST /api/request/series`) follows the same rule: asking for a season that
still wants an episode answers `409`, as asking for a monitored one did.

#### A download client with active downloads can be disabled, and is deleted only once they finish

**A disable is never refused.** `PATCH /api/download-clients/{id}` that
disables a client no longer answers `409` while the client has active
downloads, and no longer dials the client: its grabs stay open while it is
disabled and are judged again once it is enabled. Enabling the client again
restarts each open grab's stall clock, so a download that kept progressing
while the client was disabled is not retired as stalled on the first tick
after.

**A delete waits for the active downloads, enabled or not.**
`DELETE /api/download-clients/{id}` of a reachable client with active
downloads answers `409` with code `conflict` whether or not the client is
enabled; before, a disabled client was deleted, and its grabs retired as
removed past their grace. For a disabled client the sentence reads "Download
client "<name>" has N active download(s). Deleting it now would mark them
failed and search again. Enable it and wait until they finish, then try
again."; for an enabled one it is unchanged ("… Wait until they finish, then
try again."). A client that fails its health probe is still deleted, enabled
or not.

#### A Soulseek removal deletes the files its transfers wrote

**Renamed copies go with their batch.** When slskd lands a file whose name is
taken, it writes it under a new name (`01 - Track_639198796559168130.flac`),
which the transfer record does not show, so a Soulseek removal with its files
left both the renamed copy and the plain name. The removal now names each file
from slskd's completion events (`GET /api/v0/events` on slskd), so it deletes
the copies its own transfers wrote, renamed or not, and leaves another
transfer's. A file whose transfer no event names, or whose path another
transfer completed after it, stays, logged at WARN; an event listing that
cannot be read fails the removal and keeps the transfer records, as a failed
delete does.

**Copies earlier versions left stay.** A batch whose transfer records slskd no
longer keeps has no file list, so its renamed copies stay in slskd's downloads
folder for you to remove.

#### An artist past the release-group limit warns once a week

**The weekly discography re-check no longer retries an artist it cannot
read.** An artist listing more release groups than cider reads from
MusicBrainz was left unchecked and read again on every 15-minute tick, one
request and one warning each time. It is now marked checked with nothing
added, and the warning, naming the count and the limit, comes once a week.

### From a version before v0.51.2

#### A review refusal a retry can clear leaves Adopt on

**A refused Adopt kept on a review row says whether a retry can clear it.** A
refusal the adoption answered with a `5xx` (a provider that did not answer,
cider's own failure, or a library not configured yet) refuses nothing about the
candidate it named, so the review screen leaves Adopt on for that candidate and
marks it with no Refused chip, while the refusal panel still shows the refusal.
A `4xx` refusal keeps Adopt off for its candidate, as before. A confident
folder the scan's own adoption refuses now keeps that refusal on its review row
the same way, so the row says why it waits. `last_refusal` in
`GET /api/library/scan/review` gains `retryable`, `true` for a `5xx` refusal.

### From a version before v0.51.0

#### Scan review evidence

**Run Scan again once.** Review rows stored before the upgrade keep their candidates as they were found: the music titles still read "credit – album", and `artist`, `release_type` and `why` are `null`. The next scan searches every pending row again and fills them in.

#### MP3 V0 as the music last resort, and no music upgrades

Music profiles accept MP3 V0 as a last resort: when a search finds no copy in
any other tier the profile allows, an MP3 V0 copy is grabbed instead of the
album staying missing. A V0 copy never wins over a copy in another allowed
tier, however well seeded it is. No search looks for a better copy of music,
so a V0 album stays V0 unless a later download happens to bring a better copy
of a track or you replace it by hand. Migration 0100 changes the stored
quality profiles (*Migrations*, above).

A music profile you made yourself keeps the tiers you chose; tick MP3-V0 in its
dialog if you want the last resort there too. Saving a music profile now needs
MP3-V0, when ticked, to rank after every other tier; the dialog does that for
you.

**Nothing to do**, unless you do not want MP3 V0 at all: untick it in the "High
Quality" profile after the upgrade.

#### A refused review Adopt keeps its candidate and each file's cause

**Refusals kept before the upgrade are cleared.** A review row's kept refusal now also names the candidate the Adopt was refused for and each file it left out with its cause, so the review screen can mark that candidate and list why each file stayed out. Migration 0101 clears every refusal kept before it (*Migrations*, above).

#### The music matcher trusts lengths, recording ids and twins

**The music matcher moves to a new version** (*The music matcher reads a
name's disc and track fields*, above, says what the first boot does with the
previous matcher's verdicts). What the import now matches differently:

- an MP3 whose recording id sits only in a `MusicBrainz Recording Id` TXXX
  frame is read by that id;
- a file tagged with another album's release group no longer lands on a grabbed
  album by its track number, and a file of the album's own release group whose
  recording id or title names another track goes to that track, or nowhere
  when its length disagrees with it;
- in a grabbed download whose numbered files nearly all match their tracks'
  lengths, each file lands at its number whatever its title says, unless its
  title names another version or another track;
- two copies of one track in one download land the first copy instead of
  neither, and record no import conflict.

Files already in the library are not moved.

#### A tracklist change retries the copies refused for the album, and a scan adoption chooses the edition again

**A copy the music matcher refused for an album may be grabbed again once the
album's tracklist changes.** When the track refresh adds a track to an album,
or an album is first given its tracks, cider forgets the matcher's verdicts on
the album's failed grabs and deletes the matcher blocklist entries written for
the album, so the search may grab those copies again, and an album whose search
stopped because one of them brought nothing new searches again. A copy the
album imported from stays judged, and the copies refused at their grab, the
temporary entries and the permanent ones stay as they are. The upgrade itself
changes nothing: the verdicts are forgotten only when a tracklist changes.

**A library scan adoption onto an album that already lists tracks chooses the
edition again.** A folder of another edition (a bonus disc, a deluxe or a
re-release) adopted onto an album the library already lists was refused with
"no file in the folder was recorded on the chosen album". Now the adoption
picks the edition that holds the folder's files, as it does for a new
album, and rewrites the album's tracklist to it, as long as that edition lists
every track that already holds a file: those tracks keep their files and
history and may be renumbered, tracks without a file the edition does not list
are removed, and the edition's other tracks are added, optional when the
standard edition lacks them. When no edition lists every track holding a file,
the tracklist stays as it is. Such an adoption makes up to three more
MusicBrainz lookups.

#### Album packs may carry extra tracks

When an album search finds nothing and falls back to the artist's packs, a pack
folder that holds the album beside extra tracks (a bonus track, a B-side) is
now the album, as a Soulseek folder already was. Each of the album's titles
still needs a file of its own, and a file naming another version (`(Live)`,
`(Instrumental)`) takes no title. Only the files the album's wanted titles take
and the folder's cue, log and artwork files are downloaded, so the extras never
reach the import. Only a release the artist fallback found is grabbed this
way; the picker marks it **Pack**.

Every other album grab of a `.torrent`, automatic or from the picker, downloads
the whole torrent, and the import refuses the files that are not the album's.
One case changes: a picker grab of an album-scoped torrent whose album folder
held exactly the album's tracks beside other files (a scans folder, say)
downloaded only that folder, and now downloads everything.

#### Ranking by seeders, and Soulseek search turns

**A torrent with a known seeder count is not marked down for its age.** Older
well-seeded releases rank above fresh ones with fewer seeders; the 30-day
penalty stays for a release whose indexer reports no seeder count.

**A Soulseek search may wait up to 30 seconds for its turn** (a rate token or a
search slot) and still search for a whole minute, so the music loop's search
queued behind searches you started yourself does not fail as timed out. One
album's Soulseek search in the loop can take up to 101 seconds.

#### Undated episodes wait for their season, and a long-missing item is searched daily

**An episode with no air date is searched only once its season has an aired
episode.** Until then it reads Upcoming, and its "Why isn't this downloading"
panel says so. An announced season's undated episodes are no longer searched,
and grabbed, before the season starts.

**An item missing for 30 days or more is searched once a day.** A movie,
episode or album is searched every re-search interval (4 hours by default) for
its first 30 days missing, then daily. It counts as missing from the later of
its release or air date and the day it, or its series or artist, was added.
The panel's "Next try" says when an item is searched daily.
`GET /api/{movies,episodes,albums}/{id}/acquisition` gains `search_tier`
(`regular` or `daily`), and its `last_search_at` is now the item's own. Search
missing still searches every missing item at once.

#### Sign-ins survive a browser restart

**Session cookies last as long as the session.** `cider_session` and `cider_csrf` now carry `Max-Age` equal to the session's 30-day lifetime, counted from the sign-in, so closing the browser no longer signs you out. Before, both were browser-session cookies: a phone that closed the tab lost them and signed in again, leaving the old session alive on the server.

**A sign-in ends the session it replaces.** `POST /api/login` sent with a `cider_session` cookie revokes that session before starting the new one.

**Nothing to do.** Sessions started before the upgrade keep their browser-session cookies until the next sign-in.

#### The request portal answers while a download client is down

**A download client that is down does not fail the portal's reads.** The
request portal's browse routes (`GET /api/request/browse/movies`,
`GET /api/request/browse/series` and their detail routes) answered `502` when
one enabled download client could not be reached. They now read the download
queue the way the library views do: the poll loop's fresh snapshot, else a
live read, and an unreachable client reads as nothing downloading. A household
user can browse and request while the operator fixes the client.

#### The calendar lists movies and albums and keeps what arrived, Home makes the feed links, and links take no default expiry

**The calendar lists movies and albums.** Beside the episodes,
`GET /api/calendar` and the iCal feed list each movie's cinema release and its
first home release (the earlier of its digital and physical dates, or both
when they fall on the same day), and each album's release, inside the window.
Each movie day says when cider starts searching for the movie, from the same
availability rule the search gate reads. With the TV library off, the route
and the feed list the movie and album days without episodes, where they
answered `503`.

**The calendar keeps what arrived.** With `monitored=true`, and always in the
feed, the calendar lists the monitored movies, episodes and albums and every
one that holds its file, so an item cider stopped watching once its download
reached the quality cutoff stays on its day. Anyone holding a feed link also
reads these held, unwatched items.

**The feed's events.** A movie day is one all-day event per release, UID
`movie-<id>-cinema@cider.local` or `movie-<id>-home@cider.local`, whose
description says when the search opens, or that the movie is in the library
once cider holds its file; an album is one all-day event, UID
`album-<id>@cider.local`. TMDB and MusicBrainz give dates without a time. An
episode whose air date is a bare date (every date TMDB gives) is an all-day
event on that day; one stored with an air time keeps its 30-minute slot. An
episode from older data whose air time is a real 00:00 UTC also shows as
all-day, on its UTC day. An episode's UID is unchanged, so a subscribed
calendar updates its event in place.

**The list of what is coming.** Home (*Home becomes the list of what is
coming*, above) lists the last 7 days and the next 4 weeks by day, reading a
drop holding every episode of its season as "Season 1 · all 8 episodes", and
a missing episode's "last searched" from the episode's own last search. Its
Calendar feed makes and revokes the links a calendar app subscribes to
(`/api/calendar.ics?token=`); a link made there is shown once, and links made
earlier through the API are listed with their names.

**Feed links take no default expiry.** A new link expires only when its
request names a lifetime (`expires_in_secs`), and otherwise never, until
revoked, as the feed card draws it. `GET` and `PUT /api/calendar-settings` are
removed and answer `404`. Migration 0103 drops the `calendar_settings` table
(*Migrations*, above). Existing
links keep the expiry they were minted with. A `[calendar]` block in
`ciderd.toml` is ignored, with a boot warning naming it (*Leftover
`ciderd.toml` blocks*).

#### Season packs for partly filed seasons, whole packs land, and new albums of followed artists

**A season whose missing episodes found nothing twice is searched as a season
pack.** When every searched episode of a season found nothing in two automatic
searches since the season's last grab (a search that failed neither counts nor
starts the count again), and every episode of the season has aired, the next
search asks for the whole season, as it already did for a season with no file
at all.
Only the missing episodes are recorded as grabbed. A grab for any episode of
the season starts the count again. `GET /api/series/{id}` gains
`pack_fallback` on each season: `true` while its next automatic search is that
season pack.

**A season pack lands every episode it can.** A file of the pack that is no
upgrade for an episode you already have, or meets your profile's cutoff
already, keeps the file you have; the pack's other files land. Before, that
one file stopped the whole download from importing, on every import pass,
until it was removed by hand.

**New albums of your artists join the library.** Once a week cider reads the
release groups of each artist with a MusicBrainz id from MusicBrainz again and
adds the ones it does not have. A new album is monitored when the artist's
metadata profile allows its type and it came out no earlier than the year you
added the artist (an album with no year counts as new); a new album that fails
either rule is added unmonitored (*Follow artists for their albums alone*,
above). Nothing is ever removed, and an album you delete is never added back:
cider remembers its release group for the artist until you delete the artist.
The checks are spread over the week, a few artists per track-refresh cycle, so
MusicBrainz still sees at most one request a second.

#### Reconcile, import and lost-file fixes

**A grab on a disabled download client stays open.** Disabling a client that
cannot be reached no longer retires the grabs of its downloads as removed on
the next reconcile tick: the reconciler does not read a disabled client's
queue, so it judges those grabs again once the client is enabled. Deleting the
client lets them retire as removed past their grace, once the delete is
allowed (*A download client with active downloads can be disabled, and is
deleted only once they finish*, above).

**A download's removal grace runs from when it went missing.** A grab whose
download is absent from its client's queue is retired as removed once it has
been missing for longer than the removal grace (5 minutes, or 6 hours for
Soulseek), counted from the first reconcile tick that found it missing, rather
than from when it was grabbed. A download that was grabbed long ago and then
drops out of the queue gets the whole grace before its grab retires. The time
is kept in memory: after a restart every grace starts over.

**A long title no longer fails its import.** A movie, episode or track whose
library file name ran past 223 bytes (a long title in a script that takes
three bytes a character, for example) failed every import with "File name too
long", because staging adds up to 32 bytes to the name. Such a name is now cut
to fit and ends in a short hash before its extension; the folder keeps the
whole title. Files already in the library keep their names.

**A music import that lands nothing new sends no album event.** When the
music loop walks a download again and every file is already in the library
(a seeding torrent's re-walk), cider no longer sends a second
`cider.media.imported.v1` webhook for the album or asks Plex or Jellyfin to
refresh again. A webhook subscriber now sees one event per album import.

**A grab over files the library already holds now finishes.** When a movie or
album grab completes and every file it brings is already in the library byte
for byte (the same release grabbed again), the grab now reads imported and the
download leaves its client with its files, as a series grab's already did.
Before, the grab stayed open and the download stayed in qBittorrent or slskd
for good. An album grab finishes this way only while the album wants no track
and no file conflicts with one the library holds; otherwise it is handled as
before.

**A failed slskd queue read or health check no longer repeats slskd's text.**
When slskd refuses the transfer listing (read by the Downloads screen, the
reconciler, a resume and a removal) or the Test check in Settings, the error
now reads like `slskd answered the transfer listing with a client error (400
Bad Request)` or `slskd answered the health check with …`, and a listing that
does not decode names only its line and column. slskd's own answer, which can
quote what a peer wrote, is in the DEBUG log. A download client's stored last
error shows the new wording after its next Test.

**A lost file brings back what cider itself stopped watching.** When cider
finds a library file deleted outside it (the 6-hourly file check, or an album
rescan) and a movie or episode is left with no file, or a track of an album
is, cider watches the movie, episode (and its season) or album again and
searches for it if it was cider that stopped watching it: at its quality
cutoff, or by "Apply to existing library". Its "Stopped watching" note clears.
An item you unmonitored yourself stays unmonitored, and a file you delete in
cider, or cleanup deletes, brings nothing back.

#### Whole-series requests follow every season, and a request completes once its seasons have arrived

**A whole-series request monitors every regular season.** Approving one now
monitors every season of the series but the Specials, with their episodes, for
a series added by the request and one already in the library alike; seasons
the series gains later arrive monitored. Before, a new series monitored only
its latest season, and one already in the library changed nothing. Migration
0105 does the same for the requests approved before the upgrade
(*Migrations*, above).

**A series request completes once its seasons have arrived.** A request
completes when every requested season that has aired holds a file for each of
its aired episodes, and at least one has aired; a whole-series request asks for
every regular season. Before, a whole-series request completed on its first
file and a season request on one file per season. Requests completed under the
old rule stay completed.

**The request portal.** A series card reads *In library* once every aired
episode of its regular seasons holds a file, whatever is still to air and
whatever the Specials hold, and a season reads downloaded the same way. The
request page no longer ticks Specials by default. A series search keeps its
results when one title's cross-reference fails; that title shows but cannot be
requested.

#### Webhooks hear of every grab and of failing indexers, and open lists of every change

**Indexer failures are announced.** When an indexer begins sitting out for
any cause but a rate limit, or a rate limit's run turns into another cause
(*One record says why an indexer sits out, and only its judge readmits it*,
above), cider sends `cider.indexer.failed.v1` (`subject` `indexer/<name>`,
`data` `{indexer, reason}`) to the subscribers whose filter matches, whichever
check began the run: the background health check, a Test
(`POST /api/indexers/{id}/test`), a search, or the egress guard refusing its
URL. It is sent once per run: an indexer already sitting out sends nothing
more, by any check or after a restart, until its run ends.

**Every grab is announced.** A movie grab sends `cider.media.grabbed.v1` with
`subject` `movie/<id>` and `data`
`{movie_id, tmdb_id, title, year, release_name, quality}`. An album grab sends
it with `subject` `mb_id:<release_group_uuid>` and `data`
`{album_id, album, artist_id, artist, release_group_mbid, release_name, quality}`,
`quality` being `null` when the release title names no tier. Both the
automatic search and a grab from the release list send it. A manual series
grab sends it as the automatic episode and season-pack grabs do, with the same
`data`: `episodes` lists the episodes of the season the release title names
that the grab covers, in order. A series release title naming no season, or
naming one the library holds no episode of, sends nothing.

**A subscriber that is down does not delay the others.** A delivery waiting
between its retries (5 s, then 30 s, then 5 min) holds none of the delivery
workers, so, until the in-flight cap below is reached, the other subscribers
receive the same event at once. The worker count (`workers` in
`/api/webhooks-settings`) limits concurrent delivery attempts. At most 1024
deliveries are in flight, retry waits included; past that, events wait in the
queue, and a full queue drops them and counts the drop.

**Open lists hear of titles added and removed outside their own page** (the
`/ws` `library.update` frame, unchanged in shape). The watched-media cleanup
sends `removed` for each movie it deletes; a library scan or a review Adopt
sends `added` for each movie, series or artist it adds that stays in the
library, and for each artist the library already held that it adds an album to
(for music, the artist's id); the weekly discography re-read sends `added` for
each artist it adds albums to. An open list showed these only at its next 30 s
refresh.

#### An episode search takes only its episode, a title unmonitored mid-search is left, and movie searches ask only movie indexers

**An automatic episode search grabs only a release naming that episode.**
Before, any release of the series passed, so a search for S23E01 answered
with an S22 release grabbed it and the import later failed it as matching no
wanted episode. A season pack reaches missing episodes only through the
season-pack search, and a release of several seasons (`S01-S02`) only as *A
missing season is also searched for releases of several seasons*, above, says.

**A season, episode or movie you unmonitor while its search runs is not
grabbed.** The check made right before a grab now reads the season or episode
again (monitored, missing, nothing in flight) and the movie's monitored flag;
it let a season pack, an episode and a movie through before. When the season
you unmonitored is refused as a pack, its episodes are not grabbed one by one
in the same search either; a season partly filed or grabbed meanwhile still
has its other missing episodes searched one by one.

**A movie search asks only indexers that carry movies.** Every movie search,
automatic or manual, asks for the Movies categories (`2010,2040,2045,2050`),
as TV searches ask for theirs, so an indexer set to Music only is no longer
dialled for a movie, and The Pirate Bay and Internet Archive are asked for
video only, not music as well.

**A movie's dates are the earliest TMDB lists for each type.** When TMDB
lists a cinema, digital or physical release more than once for your region,
the first date counts, so a later re-release no longer pushes a movie's
availability later. Stored dates change at the movie's next metadata refresh
(a monitored movie without a file refreshes daily).

#### Episodes say when cleanup removed them after watching

**The episode list says which files cleanup removed after watching.** `GET /api/series/{id}/episodes` serves `removed_after_watching` on each episode: `{at, quality}` when cleanup deleted its file after it was watched and it has no file since, else `null`. Cleanup's `deleted` history rows now carry the release title "removed after watching", which the episode history shows; your own file deletes carry none. Migration 0106 notes the earlier rows (*Migrations*, above).

#### Downloads that can never import retire, and packs of bare episode files land

**A download that holds no usable video file retires its grab.** When a movie
or series grab's download completes holding no video file cider imports (only
an archive such as a `.rar`, or only samples), or a movie file far too small
for the film's runtime, the grab reads failed, the release is blocklisted for
good, and the title is searched again; the grab stayed open for good before.
The download leaves its client with its files while `remove_failed_from_client`
is on (*cider deletes every download it is finished with*, above); a download
no grab is behind is left alone.

**A season pack of bare episode files lands.** A pack whose files are named
only `S03E07.mkv` (the show's name only in the torrent's name) lands under the
series it was grabbed for, at the quality the torrent's name carries, where it
landed nothing and its release was blocklisted.

**A pack that lands an episode finishes even beside an episode the library
does not list yet.** The grab reads imported once anything lands, and the
file for the unlisted episode is not imported later; a pack that lands
nothing beside such a file waits for the episode to appear.

**The movie and TV import loops do not ask slskd for its queue.** Only the
music loop reads a Soulseek client.

#### Saving metadata keys, Plex or Jellyfin restarts cider

**Saving metadata keys, Plex or Jellyfin restarts cider in place.** The
process re-executes itself; no restart policy is involved. After the save a
banner reads "Saved. Restarting cider…" and the page locks, Settings › Media
servers or the setup wizard's connect dialog alike. When cider is back the page
unlocks and re-reads what it shows, with no page reload, and a toast says
"cider is back"; if it is not back within 90 seconds the save bar says "cider
did not come back within 90 seconds; check its logs". An import mid-copy stops as on
a container stop and resumes next tick. A save whose connection check fails is
refused as before, and nothing restarts. Every other setting still applies
without a restart.

#### Indexers say how each has done

**The Settings indexer list says how each indexer has done.**
`GET /api/indexers` (and the create and edit answers) serves three new fields
on each indexer: `imported_count`, its grabs that imported; `avg_search_ms`,
the mean time of its searches answered in the last 30 days, `null` when none
answered; and `last_search_at`, when a search last dialled it, Unix seconds,
or `null` when cider keeps no search of it. Settings › Sources shows the last
search for an indexer nothing was imported from yet. How an indexer that times
out sits out the searches is *One record says why an indexer sits out, and
only its judge readmits it*, above. Migration 0107 fills in each earlier
grab's indexer (*Migrations*, above).

#### Root folders say what they hold and when they were checked, copies can be accepted, and a folder in use cannot be deleted

**Each root folder says what it holds and how imports land in it.**
`GET /api/root-folders` (and the single read, the create and the accept-copies
answers) serves on each root folder `title_count` (the movies, series or
artists stored in it), `size_bytes` (the bytes of their recorded files),
`free_bytes` (free space on its filesystem, `null` when cider cannot read it),
`copies_accepted_at`, `hardlink_checked_at` and `hardlink`. `hardlink` says,
for each enabled download client, whether its imports hard-link (`linked`),
copy (`copies`, or `copies_accepted` once accepted) or could not be tested
(`untested`, with its `reason`), and names the client's downloads folder.
`hardlink_checked_at` is when the hard-link checks last ran, in Unix seconds,
`null` before the first; the checks run at start-up and after a download
client or root folder changes, so after a restart the time is the start.

**Accepting copies.** `POST /api/root-folders/{id}/accept-copies` records that
imports into a root folder may copy; Home then stops listing it under
"Hardlinks unavailable". Nothing in the API takes it back, but this does, with
the root folder's id from `GET /api/root-folders`, also while cider runs:
`sqlite3 <deploy-path>/data/cider.db "UPDATE root_folders SET copies_accepted_at = NULL WHERE id = <id>"`.
No root folder starts accepted (migration 0108).

**A refused root-folder delete says why.** `DELETE /api/root-folders/{id}` on
a root folder that movies, series or artists still use answers `409` with code
`conflict` and a sentence naming how many, for example "44 series are stored
in /library/tv. Move them to another root folder or delete them first.", where
it answered `500`; the folder is kept either way. The Settings dialog shows
the sentence in place of the generic failure.

#### Watched-media cleanup moves to Settings › Library and serves its watch quorum

**The watched-media cleanup is edited in Settings › Library**, beside the root
folders and the library scan; Settings › Media servers holds Plex, Jellyfin
and the metadata sources. A saved link to the old place
(`/admin/settings/plex#cleanup`) opens the new one. Choosing Delete watched
asks first, when it is chosen, before the save.

#### Messages name the settings sections as they are now

**The egress refusals name Settings › Network.** A stored indexer,
download-client, Plex or Jellyfin URL refused as a loopback or private address
reads "… host must not be a loopback or private address unless Allow
local-network addresses is turned on in Settings → Network", and a webhook URL
refused as a private address reads "… is a private address; private targets
need Allow local-network addresses turned on in Settings → Network", where
both named "Settings → Network & security".

**A library with no provider names Settings › Media servers.** Its boot
warning and its `503` read "movie library disabled: set a TMDB API key in
Settings → Media servers", "tv library disabled: set a TMDB API key in
Settings → Media servers" and "music library disabled: set a MusicBrainz
contact email in Settings → Media servers", where they named "Settings →
Sources".

#### Writes queue on one connection

**cider writes through one database connection; reads use a separate pool of up to eight that refuse writes.** Writes queue for the one connection instead of failing with `database is locked` (SQLite code 5) when two of them meet, as a library scan's monitoring update could beside a request touching an API key. A write waits up to 30 seconds for the connection before it fails.

#### Dates are read and written by a maintained library

**cider handles dates with jiff in place of chrono**, which is unmaintained. Every timestamp the API serves, the webhook envelope's `time` and every stored date read and print exactly as before. What an API client, an indexer or a log reader could notice:

- An RSS `pubDate` ending in `UTC` or a zone abbreviation cider does not know (`CEST`) is read as UTC, and one with the offset `+2400` is read; before, such a release was left out of the results.
- The calendar's `start` and `end` (`GET /api/calendar` and the iCal feed) also accept an offset written `+0000` or `+02`, a time without seconds, a comma before the fraction, a trailing `[UTC]`, the basic form `20260701T000000Z`, a six-digit year (`+002026`) and the offset `+24:00`; a value with more than nine fraction digits answers `400`. Internet Archive and TMDB dates are read by the same rules.
- A Soulseek transfer time from slskd with more than nine fraction digits is not read (slskd writes seven).
- An instant after 9999-12-30 22:00 UTC is not read: a TMDB date of 9999-12-31 gives no date.
- An instant before 1970 with a fraction of a second is stored truncated toward zero instead of a second earlier; cider stores no such value.
- Log fields print an instant as `2026-11-17T10:00:00Z` instead of `2026-11-17 10:00:00 UTC`.

**Nothing to do.** The cleanup schedule still reads the host's time zone (`TZ`, then `/etc/localtime`) and the image's zoneinfo files, and fires at the same local time.

#### Deletes: one files flag that keeps the files unless set, and files removed only from root folders

**The delete dialogs.** Deleting a movie, series, artist or album opens its
dialog with "Also delete files" unticked (the dialog names no file count,
size or folder): tick it to remove the files too; left as it opens, the
title leaves cider and its files stay on disk. Deleting a single file opens
with "Delete from disk" ticked, as it did.

**Files are deleted only from your root folders.** Deleting a title with its
files, and the cleanup deleting a watched movie or episode, removes a file
only when its folder is inside one of the root folders of that kind of media
(any of them, not only the title's own). If any of the title's files is
elsewhere, reached through a symlinked folder that leads outside, or under a
root folder that cannot be found (an unmounted disk), nothing is deleted: the
delete fails with a `409` naming that file and the title stays, so you can
mount the disk or move the file and delete again; the cleanup leaves that
movie or episode file in place, logs a warning and tries again on its next
run. A file delete with `delete_from_disk=true`
(`DELETE /api/movies/{id}/files/{file_id}`,
`/api/series/{id}/episodes/{episode_id}/files/{file_id}` and
`/api/albums/{album_id}/files/{file_id}`) answers `409` the same way, naming
the file, and the file and its row stay. A symlinked file is unlinked and the
file it points at kept. Each deleted file is logged at INFO
(`deleting a library file from disk`).

#### A deleted title's grabs, blocklist entries and refusals lose their link to it by themselves

Grabs, blocklist entries and refusals at a grab now name their movie, series or album through a foreign key the database follows: deleting a title, by any route, clears the link on every row that names it, and no row can name two titles. Before, a title delete cleared the link by hand, and a row whose title was deleted another way kept naming its id, which the next title added could take. Migration 0110 retires the open grabs of titles already gone (*Migrations*, above).

#### Search results name the indexer serving each link, unreadable sessions are set aside, and grabs with no download client answer alike

- **An indexer whose stored tracker session cannot be read is left out of the search, and the other indexers still answer.** Such a session (one an older build wrote in a shape this one does not read) failed every search that reached its indexer: `GET /api/search` answered `400`, and a title's release search came back without the other indexers' releases. The indexer is now skipped like a stored row no adapter can build.
- **Each release in a search answer names the indexer whose link it carries, `served_by`, and the web app labels a grab with it.** A release several indexers list is one result naming them all in `indexers`, and its `download_url` is one of theirs; a grab labelled with the first of `indexers` could fetch that link through another indexer, a RuTracker session included.
- **A RuTracker grab whose link is not on the site its RuTracker indexer is configured with fails and fetches nothing** (`502`, "an upstream service failed"); the refusal's own text, "indexer refused a grab link off its own site", reaches only the server log. Every link a RuTracker search returns is on that site.
- **A manual series or album grab with no enabled download client answers `422`** ("download client rejected the request: no enabled download client configured"), as the movie grab and `POST /api/grab` already did. The series grabs (`POST /api/series/{id}/grab` and its season and episode forms) and `POST /api/artists/{id}/albums/{album_id}/grab` answered `502`. The music search's grab of an album no enabled download client can take fails with the sentence the movie and TV grabs give, naming the client the release needs ("no enabled download client can service this release: …").

## API changes (for scripts)

What a script, a headless client, a webhook subscriber or a log alert written
against an earlier version must change, newest release first. A paragraph
that opens with an entry's name in italics belongs to that entry of *After the
upgrade*, above.

### From a version before v0.67.0

#### `ciderd apikey` names the step that failed

**A failed `ciderd apikey create` or `ciderd apikey list` names the step that
failed on its `Error:` line and gives the cause on the `Caused by:` lines
below it.** The steps read `open or migrate the database`, `check for existing
api keys`, `resolve api-key pepper`, `read the api-key owner account`, `create
the api-key owner account`, `store the new api key` and `list the api keys`.
Every storage failure printed one line, `Error: open database: <cause>`,
whatever step had failed, and a pepper failure `Error: resolve api-key pepper:
<cause>`. A script reading the old line must match the new ones; the exit
status is still 1.

#### An artist add takes a merged pick, and the artist switch skips left-out albums

*An artist's bootleg and promo albums are no longer added or monitored*: a
`POST /api/artists` whose `release_group_mb_id` names a bootleg or another
release group the artist's MusicBrainz page leaves out answers `201` with the
album added and monitored, as it did before; it is now looked up by its id
instead of found in the artist's list. A `release_group_mb_id` MusicBrainz
merged into another group now answers `201` too, the album stored as the group
it survives as, where it answered `422`. A group MusicBrainz does not credit
the artist with, or does not know, still answers `422`, and its message now
reads `MusicBrainz does not credit the artist with release group <id>, or does
not know it; the artist was not added`. A `PATCH /api/artists/{id}` with
`"monitored": true` skips every album the artist's discography leaves out, and
answers `409` when that leaves none, as for a profile allowing none of the
artist's albums. Its message now reads `the metadata profile "<name>" allows
none of the albums this artist's discography lists, so none was monitored;
give the artist a profile that allows them, or monitor an album on its own`.

### From a version before v0.64.0

#### A review Adopt says when its folder is gone or cannot be read

**`POST /api/library/scan/review` with `action: adopt` answers `500` and adds
nothing for a review row cider cannot read**: its disk is not mounted (the
root folder is empty, missing or unreadable), or its folder or file does not
read. The row keeps the refusal with `retryable: true` in its `last_refusal`,
so the same request adopts once the disk is mounted and reads again. A folder
whose only files have names that are not UTF-8 answers `500` too, until the
files are renamed. A series or album row in any of these cases answered `409`,
saying the folder was moved, emptied or deleted.

**An Adopt of a movie row whose file is gone answers `409` and adds
nothing**, as one of a series or an album already did.

An earlier version read no movie file before an Adopt: for a movie row whose
file was gone or could not be read, it added the movie, unmonitored and
without a file, and then answered `500`.

#### An album grab of an NZB downloads the whole post

**`POST /api/artists/{id}/albums/{album_id}/grab` with `pack: true` and an
`.nzb` link downloads the whole post**, and the import refuses the files that
are not the album's, where only the album's files downloaded. No album search
marks a Usenet release `pack` any more; a `.torrent` pack still downloads the
album's files alone.

### From a version before v0.63.0

The strict read of a download client's stored health is *A stored
download-client health other than healthy or unhealthy stops the client
reads*, under *Before upgrading*, above.

#### The API description declares closed word sets as enums

**The OpenAPI description declares six fields as enums of the words cider
sends**, where it declared a `string`; the JSON is byte for byte the same:

- a `/test` answer's `status` (`ProbeResult`): `healthy`, `unhealthy` or
  `rate_limited` (`ProbeStatus`);
- the `health` of `IndexerView` and `DownloadClientView`: `healthy` or
  `unhealthy` (`Health`), or `null`;
- the `kind` of `RequestView` and `AdminRequestView`: `movie` or `series`
  (`RequestKindView`);
- a review row's `media_type` (`ReviewItemView`): `movie`, `series` or `music`
  (`ReviewMediaView`).

**`ReviewPage.total` is declared with `minimum: 0`.** A client generated from
the description gets these unions and that bound; one that reads the fields as
strings needs no change.

#### A garbled candidate id is refused before its review row is read

**`POST /api/library/scan/review` with `action: adopt` and a `candidate_id`
that does not parse answers `400` at once**, with the sentence it answered
before (`` `<id>` is not among the review row's candidates ``), whatever the
row: a missing row answered `404` and a decided one `409`. The id is no longer
kept as a pending row's `last_refusal`, so the row keeps the refusal it had,
or none. A well-formed id the row does not list is judged on the row's turn
and kept on the row as before.

### From a version before v0.62.0

The indexer category, indexer timeout and API-key owner refusals are *An
indexer's categories are read once, as codes*, *An indexer's timeout outside 1
to 25 seconds stops the reads* and *Demoting an admin who owns API keys is
refused*, under *Before upgrading*, above; the newznab music codes are *A
Usenet indexer can carry Music*, there too.

#### A settings cadence stored below its floor reads at the floor

**`GET /api/reconcile-settings`, `GET /api/indexer-settings` and
`GET /api/webhooks-settings` answer a cadence stored below its floor at the
floor**, as the loops already ran it: `reconcile_interval_secs` 10,
`orphan_sweep_interval_secs` 1 and `orphan_tmp_min_age_secs` 60 in the
reconcile settings, `health_reprobe_secs` 60 in the indexer settings,
`import_poll_secs` 5 and `rss_sync_secs` 60 in the webhooks settings. The API
refuses or floors such a value on every write, so only a row written past it
holds one, and each read of that row logs the WARN `settings row value below
the write-boundary floor; clamping (a non-REST writer bypassed validation)`.
On an instance holding such a row, the next Settings save that echoes the row
writes the floored value back.

#### A request the portal would not offer answers 409

**`POST /api/request/movies` and `POST /api/request/series` refuse every ask
the portal's Request button would not offer**, where they took some of them.
Newly refused with `409`:

- a movie whose download is in flight, monitored or not;
- any ask on a series served `have`, `downloading` or `requested`, including
  another member's ask for a free season of a requested series until its first
  files land;
- a whole-series ask once any regular season is taken (downloaded, requested
  or still wanting an episode);
- a season ask naming a taken season.

The bundled portal never sent these, so only a stale page or a script meets
them; a season number the provider does not list is still accepted. The
`409` message changes from `a pending or approved request already exists for
this target` to `this title is not open to request (held, downloading or
already requested)`. Open requests are untouched.

**`SeasonRequestState` gains a required `requestable`**, on
`GET /api/request/browse/series/{tvdb_id}`'s `season_states`: whether a request
may ask for the season. The other fields and every browse flag are unchanged.

Nothing to do: the create routes take a portal session only, never an API key.

### From a version before v0.61.0

*Home becomes the list of what is coming*, above. **`GET /api/home` changes two fields.** `attention.source_sitting_out` no
longer lists a source its site rate limits, however long the limit holds:
cider waits it out and nothing needs the operator (a source a bot challenge
parks was already left out); Settings › Sources still shows it as Slowed
down. `attention.albums_missing` carries only `count`: its `no_files` and
`nothing_found_last_search` are gone, since no screen reads them.

The `/test` answers of an indexer and a download client are *A stored indexer
or download client of an unknown kind stops the reads*, under *Before
upgrading*, above.

#### Each quality profile counts the titles using it

**`QualityProfileView` gains `title_count`.** Every read of a quality profile
(`GET /api/quality-profiles`, `GET /api/quality-profiles/{id}`, and the
answers of `POST` and `PUT`) carries `title_count`, how many movies, series
and artists use the profile; a profile just created reads 0. Settings ›
Quality shows it on each profile's row ("23 movies", "Unused"). A script that
reads the profiles finds one field more; nothing it sends changes.

#### A root folder's and a quality profile's media type is an enum

**`media_type` on `RootFolderView`, `QualityProfileView` and their create and
replace bodies is `LibraryMediaView`** (`movies`, `tv` or `music`) in the
OpenAPI document, where it was a free string; the values served do not change.
A `POST /api/root-folders`, `POST /api/quality-profiles` or
`PUT /api/quality-profiles/{id}` naming another value still answers `400`, now
with the generic `invalid request body` message in place of
`unknown media_type "<value>"`.

### From a version before v0.60.0

#### `ciderd apikey create` loses `--read-only`

**The `--read-only` flag is gone.** It minted a key owned by a `user`-role
account, `apikey-user`, which every `/api` route refuses, and the next start
then stopped at its check that every API key is owned by an admin ("api keys
must be admin-only"). Every key `ciderd apikey create` mints is owned by the
admin account `apikey-admin`, as a key minted without the flag always was. A
script still passing `--read-only` now stops with an unknown-argument error
and mints nothing. `ciderd apikey create` no longer prints a `scope:` line,
and `ciderd apikey list` no longer prints a SCOPE column: its columns are ID,
NAME, PREFIX and CREATED.

### From a version before v0.59.0

*Follow artists for their albums alone*, above. **API callers.** Every `MetadataProfileView` carries `is_default`, required,
true on the one default profile, and `seeded` is true on it too: deleting it
or changing its kind answers 409, as for the other seeded profiles.
`MetadataProfileRequest.kind` accepts `AlbumsOnly`. `POST /api/artists`
takes an optional `release_group_mb_id`, a release group of the artist to
monitor whatever the profile allows: a malformed one answers 400 and one the
artist does not list 422, with nothing added. `PATCH /api/artists/{id}` with
`monitored: true` monitors only the albums the profile allows, and answers
409 when it allows none of them; a request naming `metadata_profile_id` too
applies the profile first. A log alert on the album merge's failure must
match its new text: `the album merge could not list the artists with a
monitored album` at WARN, which read `the album merge could not list the
followed artists` before.

### From a version before v0.58.0

*A series takes the names its releases go by*, above. **API callers and log alerts.** `PUT /api/series/{id}/aliases` takes
`{"aliases": [{"title", "year"}]}` and answers 200 with the series'
`SeriesView`, 400, 404, 409 or 503 while the TV library is disabled. Every
`SeriesView` (the series list, the series detail's `series`, the add and the
`PATCH`) carries `aliases`, required, `[{"title", "year"}]` in the order they
were set, with `year` `null` for a name that admits any year, so a client
reading `SeriesView` strictly must accept the field. A log alert on the
search an add starts must match its new text: a search that fails as a whole
logs `the search of a title just added or given a new release name failed`
at WARN, which read `the search of a title just added failed` before.

### From a version before v0.57.0

*cider deletes every download it is finished with*, above. **API callers.** No route or field changes. `DELETE
/api/queue/{id}?delete_files=true` of a completed Usenet job deletes its
completed output too. While an open grab names the download it answers 422
(`an open grab still waits on this download; its files were kept`), and a
delete it refuses answers 422 (`the finished download's files were kept:
…`); either way the files and the daemon's record stay.

### From a version before v0.56.1

*A movie or TV search never picks a disc image or a 3D copy*, above. **API callers and log alerts.** No route or field changes. Each release's
score breakdown (`score.components`) carries a `disc_or_3d` component, 0 or a
−1,000,000 cliff, so a client reading the components strictly must accept the
key. The search tick's sample line for a release it could not match (`search
tick saw a release it could not match to a grab candidate`) can read
`reason=disc_image_or_3d`, unless the profile's tiers drop the release too.

### From a version before v0.56.0

Four read shapes change: `GET /api/indexers` serves each indexer's `sit_out`
in place of `bench` and `throttled_until`, `GET /api/home` serves
`attention.source_sitting_out` in place of `source_failing` and
`source_throttled` (each row's `timeouts_in_a_row` moves into it), the
acquisition reads serve `skipped_sources` in place of `unhealthy_indexers`,
and a search outcome can read `sources_unavailable`.

*A bot challenge reads as one on every source*, above. **API callers.** No route or field changes; a log alert or a headless client
matching an indexer's error text must follow: a challenge reads `indexer
behind a bot challenge (<status>)`, such as `(403 Forbidden)`, on every
source, where RuTracker's read `indexer auth failed: RuTracker is behind a
Cloudflare bot challenge for this server's IP, …` with its advice to try
another mirror URL.

*Settings and Home say why a source sits out*, above. `GET /api/indexers` serves each indexer's run while it holds, enabled or
not, as `sit_out` (`cause`, `since`, `until`, `strikes`, `detail` and
`timeouts_in_a_row`; `null` with no run and once a rate limit's or a run of
timeouts' wait has passed), and drops `bench` and `throttled_until`.
`GET /api/home` serves one `attention.source_sitting_out` list (`indexer_id`,
`name`, `cause`, `since`, `until`, `timeouts_in_a_row`) in place of
`source_failing` and `source_throttled`, and `settings_health.failing_sources`
counts every enabled source sitting out but for a rate limit or a bot
challenge.

### From a version before v0.54.0

#### A refused copy is named as the copy's refusal

**API callers.** No route, field or enum value changes; a headless client
matching the sentence of a `422` must follow:

- Every grab route (`POST /api/grab`, `POST /api/movies/{id}/grab`,
  `POST /api/series/{id}/grab`, `POST /api/series/{id}/seasons/{number}/grab`,
  `POST /api/series/{id}/episodes/{episode_id}/grab` and
  `POST /api/artists/{id}/albums/{album_id}/grab`) answers a copy refused at
  its grab (an NZB the client refuses, a Soulseek peer refusing its files) with
  `422` "the release's copy was refused: <reason>", where it read "download
  client rejected the request: <reason>". A request the download client itself
  rejects still reads "download client rejected the request: <reason>".
- The three series grab routes answer a `.torrent` whose file list names no
  episode the grab covers with `422` "the release's copy was refused: the
  release's file list names no episode the grab covers"; before, it was
  grabbed whole.
- `GET /api/artists/{id}/history` lists a `Grabbed` row on each track a grab
  of single tracks covered, naming the release.

### From a version before v0.53.0

*The scan settles duplicate copies of album tracks*, above. **API callers.** A review Adopt's `album_adopted` answer carries `removed`, the
files it deleted, and `POST /api/albums/{id}/refresh` answers `removed` beside
`pruned`, `added` and `ignored`; a rescan records each file it adds with an
`Imported` history row, as an adoption does.

*The scan settles duplicate copies of movies and episodes*, above. **API callers.** A review Adopt of a movie or series folder whose files are
copies the settle could neither delete nor record answers `422` with a
sentence saying so; one that deleted a copy answers `adopted`.

*The scan places folders filed by hand, and settles the review rows it can decide*, above. **API callers.** `POST /api/library/scan/review/{id}/search` reads the row's
folder again and searches under that reading, so the row it answers may carry
another `parsed_guess`; it answers `422` only for a music folder that reads as
nothing and whose files name no artist. A row that left the queue on its own
answers `409` on `GET /api/library/scan/review/{id}`, as a skipped row does.

*A movie is searched from its first release, and every add searches at once*, above. **API callers.** A headless client sending or reading any of these must stop:

- `POST /api/movies` and `PATCH /api/movies/{id}` refuse a body carrying
  `availability_min` with `400`; the add now refuses any field it does not
  know, as the PATCH did. `MovieView` (`GET /api/movies`,
  `GET /api/movies/{id}` and the add and PATCH answers) carries no
  `availability_min`.
- `release_gate` on `MovieView` and the `waiting_for_release` gate of
  `GET /api/movies/{id}/acquisition` carry no `required`.
- An awaited release (the gate's `release`, the calendar's movie `search` in
  `GET /api/calendar`, the `waiting_for_release` progress of a request in
  `GET /api/admin/requests` and in the portal's `GET /api/request/me/requests`)
  is never `cinema_window`, and the calendar feed's movie entries never read
  "90 days after cinemas".
- `POST /api/movies`, `POST /api/series` and `POST /api/artists` answer once
  the title is added, before its search, which runs on its own; an artist's
  waits for its tracklists.
- A client that started a title's `search-missing` after adding it can stop:
  the add runs it, and a second call runs a second search.

### From a version before v0.52.0

*A music download that brings nothing new is removed, and an album never stops searching*, above. **API callers.** A headless client reading any of these must stop:

- `GET /api/needs-a-hand` and `POST /api/albums/{id}/resume-search` are gone
  and answer `404`.
- `GET /api/home` serves no `attention.needs_a_hand`.
- Each download in `GET /api/albums/{id}/manual-import` carries no
  `held_until`.
- `GET /api/movies/{id}/acquisition`, `GET /api/episodes/{id}/acquisition`
  and `GET /api/albums/{id}/acquisition` serve no `search_stopped` gate (with
  its `cause`, `failures` and `last_failed_at`): an album that keeps failing
  shows the `failure_backoff` gate and its next search, as a movie or an
  episode does.
- The search-missing results (`POST /api/albums/search-missing`, and
  `POST /api/albums/{id}/search-missing`, `/api/artists/{id}/search-missing`,
  `/api/movies/{id}/search-missing` and `/api/series/{id}/search-missing`)
  and the `missing_search.progress` frame on `/ws` carry no `stopped` count.

### From a version before v0.51.3

*A portal season is taken only while it still wants an episode*, above. **`monitored` is renamed `wanted`.** Each entry of `season_states` in
`GET /api/request/browse/series/{tvdb_id}` serves `wanted`, whether the
library still wants an episode of that season, in place of `monitored`. The
bundled web app reads `wanted`.

**Nothing to do**, unless a headless client reads a season's `monitored` from
the portal's browse API: read `wanted` instead.

*A download client with active downloads can be disabled, and is deleted only once they finish*, above. **Nothing to do**, unless a script expects the disable's `409` or matches the
delete's sentence: match the new one, or the `code`.

### From a version before v0.51.2

#### A scan review link opens its row, and Home counts the rows decided since the scan began

**One pending review row by its id.** `GET /api/library/scan/review/{id}`
answers a pending row as `GET /api/library/scan/review` lists it, `409` for a
row already adopted or skipped and `404` for an unknown id. The review screen
reads a linked row past the oldest 200 this way, where it opened the oldest
row, and a Skip or Adopt taken there applied to the oldest row.

**`review_pending` in `GET /api/home` gains `decided_since_scan`**, the rows
adopted or skipped since the last scan started, `0` before any scan. The
Settings › Library scan card counts the folders decided since the scan began
from it.

### From a version before v0.51.0

*Scan review evidence*, above. **Review candidates are typed.** Each entry of `candidates` in `GET /api/library/scan/review` now has a fixed shape: `id`, `title`, `artist`, `year`, `poster_url`, `release_type`, `score` and `why`. Its score is `score`, where the opaque JSON said `title_score`, and a music candidate's `title` is the album alone, its credit in `artist` (it read "credit – album"). A music candidate's `poster_url` is its release group's Cover Art Archive front cover (`https://coverartarchive.org/release-group/<id>/front-500`), where it was `null`; a candidate stored before the upgrade keeps `null` until the next scan or Search another title replaces it. A headless client reading those keys must follow.

**A review row shows its folder.** Each review row also carries `folder` (its file count, total size and formats), and `GET /api/library/scan/review/{id}/files` lists the folder's files with their sizes and the music tags read. Both read the folder each time, so listing the review queue now walks each listed row's folder.

**Search another title.** `POST /api/library/scan/review/{id}/search` with `{"query": "<title>"}` searches a pending row's provider (TMDB for a movie or series, MusicBrainz under the folder's artist for music) and replaces the row's candidates with what it finds, so an Adopt may pick one. The next scan replaces them again with its own search of the folder.

*A refused review Adopt keeps its candidate and each file's cause*, above. **New fields.** `last_refusal` in `GET /api/library/scan/review` gains `candidate_id` and `files` (`[{file, reason, cause}]`, empty for a refusal that names no file; `cause` is one of the `UnrecordedCause` codes, such as `no_slot`, `title_disagrees` or `tagged_for_another_album`, beside the `reason` sentence), and each file of `GET /api/library/scan/review/{id}/files` gains `refusal`, its cause code, `null` for a file the kept refusal did not leave out. Each file of an album Adopt's `unrecorded` list gains the same `cause` beside its `reason`. The 422 an Adopt answers is unchanged.

*Album packs may carry extra tracks*, above. **Scripts calling the API.** `POST /api/artists/{id}/albums/{album_id}/grab`
accepts `pack` (default `false`): send the search result's `pack` back so a pack
downloads only the album's files. A grab without it downloads the whole torrent.

**Nothing to do**, unless a script calls the album grab route (above).

*The calendar lists movies and albums and keeps what arrived, Home makes the feed links, and links take no default expiry*, above. **`GET /api/calendar` answers a list of tagged items**, ordered by date. Each
carries `kind`:

- `episode`: `episode`, `series`, `season_number`, `season_episode_count` (how
  many episodes its season lists, aired or not, monitored or not) and
  `last_search_at` (when the automatic search last searched that episode,
  RFC 3339, `null` when it never did);
- `movie`: `movie`, `release` (`cinema`, `digital`, `physical` or
  `digital_and_physical`), its `date`, and `search`: `open`, `on` with the
  `release` that opens it and its day `at`, `undated`, or `null` once cider
  holds the movie's file;
- `album`: `id`, `title`, `release_type`, `cover_art_url`, `monitored`,
  `artist_id`, `artist_name`, `date`, `track_count` and `state` (`available`,
  `missing` or `upcoming`, read from its tracks' files and release day; like a
  movie's state, it ignores downloads in flight).

**Nothing to do**, unless a script reads `GET /api/calendar`: read each item's
`kind` and skip the kinds it does not use. A script that calls
`/api/calendar-settings` drops the call, and sends `expires_in_secs` when
minting a link that should expire.

*Whole-series requests follow every season, and a request completes once its seasons have arrived*, above. **New fields.** Each request of `GET /api/admin/requests` and
`GET /api/request/me/requests`, and the approve, decline and create answers,
gain `progress`, what the title is doing now: `downloading`,
`waiting_for_release` (a movie, with the release and its day), `waiting_to_air`
(a series none of whose requested seasons has aired), `searching` (a movie,
with its last search; the requester's list says only how it ended, never a
release name), `seasons` (complete and requested) or `available`; `null` for a
pending or declined request, and for an approved one while the download client
cannot be read. The movie gate `waiting_for_release`
of `GET /api/movies/{id}/acquisition` gains `release` and `opens_at`.

*Webhooks hear of every grab and of failing indexers, and open lists of every change*, above. **Nothing to do**, unless a subscriber filtering on `cider.media.*` expects
only imports (filter on `cider.media.imported*` instead, or ignore
`cider.media.grabbed.v1`), or should not hear of these events at all: narrow
its event filter.

*Saving metadata keys, Plex or Jellyfin restarts cider*, above. **`/ready`** now answers `{status, boot_id}`; `boot_id` is new each time cider
starts.

*Watched-media cleanup moves to Settings › Library and serves its watch quorum*, above. **`GET /api/cleanup` serves `watch_quorum`**, how many of the ticked accounts
must have watched an item before cleanup deletes it: the value cleanup itself
uses, half of them rounded up and never fewer than two unless only one is
ticked.

*Messages name the settings sections as they are now*, above. **Nothing to do**, unless a log alert or script matches the old wording:
match the new one, or the `code` of the error envelope.

*Deletes: one files flag that keeps the files unless set, and files removed only from root folders*, above. **The four title deletes take one flag, `delete_files`, and keep the files
unless it is `true`.** `DELETE /api/movies/{id}`, `/api/series/{id}`,
`/api/artists/{id}` and `/api/albums/{id}` read `delete_files`, default
`false`. The movie route's `delete_from_disk`, the artist and album routes'
`deleteFiles` and any other query key answer `400` in the JSON error envelope
(`{"code":"bad_request","message":"invalid query parameters"}`) and delete
nothing. An artist or album delete that names no flag keeps its files, where
it removed them. A series delete with `delete_files=true` deletes its episode
files, which stayed on disk whatever the flag said; a file another series also
uses stays.

**Nothing to do**, unless a script deletes titles or files: send
`delete_files=true` where it sent `delete_from_disk=true` (movies) or relied on
the artist and album default, and drop `deleteFiles`. A file a script deletes
from disk must lie in a root folder; mount its disk or move it into one first.

*A deleted title's grabs, blocklist entries and refusals lose their link to it by themselves*, above. `GET /api/blocklist` answers as before: each entry still carries `target_kind` and `target_id`.

*Search results name the indexer serving each link, unreadable sessions are set aside, and grabs with no download client answer alike*, above. **Nothing to do**, unless a script grabs from a search answer or tells a missing download client apart by a `502` from the two grabs above: send the release's `served_by` as the grab's `indexer` (not the first of `indexers`), and read `422` instead of that `502`.

#### Manual import placements and download sizes

**A listed file's proposal is one `placement`.** Each file of
`GET /api/albums/{id}/manual-import/{grab_id}` now carries `placement`, tagged
by `kind`: `fills` (`track_id` and `by`: `number`, `title` or `recording`),
`also_fits` (`track_id`), `keeps` (`track_id`) or `unplaced` (`reason`). It
replaces `proposed_track_id` (now `placement.track_id` of a `fills` file) and
`refusal` (now `placement.reason` of an `unplaced` file). A headless client
reading the two old fields must follow. Several copies of one song now propose
the first by file name, where before every copy was left unproposed.

**Downloads carry their size.** Each download of
`GET /api/albums/{id}/manual-import` also carries `file_count` and
`size_bytes`; a download whose files cannot be read is no longer listed.

#### A webhook keeps its bearer unless a new one is sent

**A blank bearer keeps the stored one.** `PATCH /api/webhooks/{id}` with `"bearer": ""` stored an empty bearer, so deliveries went out without the token. A blank or `null` bearer now keeps the stored one, as an omitted bearer always did.

**Moving a webhook needs its bearer.** A `PATCH` that changes the `url` of a subscriber holding a bearer must send the bearer again; without it the request answers `400` "supply the webhook bearer when changing the URL" and nothing changes, so a stored token never goes to a host it was not given for.

**Nothing to do**, unless a script moves webhooks to a new URL: send the bearer with the new URL.

#### cider always keeps an admin, and a refused user edit changes nothing

**The only admin stays an admin.** `PATCH /api/users/{id}` that would demote the only admin, and `DELETE /api/users/{id}` of the only admin, answer `409` with code `conflict` and "cider needs at least one admin". Before, both went through and reopened first-run bootstrap.

**A user edit applies all of its fields or none.** `PATCH /api/users/{id}` applies its fields in one transaction. A new username another user has answers `409` "username 'x' is taken" and changes nothing; before, it answered `500` after the fields before it had already been saved.

#### A wrong method answers the error envelope, and an indexer edit refuses unknown keys

**405 carries a body.** A request with a method the route does not take, such as `GET /api/login`, answers `405` with `{"code": "method_not_allowed", "message": "method not allowed"}` and its `Allow` header, like every other API error; it answered an empty body before.

**`PATCH /api/indexers/{id}` refuses unknown keys.** A body carrying a key the indexer edit does not know answers `400` and changes nothing, as the download-client bodies already do; before, the key was ignored and the rest applied. The same holds for the `changes` of an existing indexer's Test (`POST /api/indexers/test`).

**Nothing to do**, unless a script sends extra keys in an indexer edit: drop them.

#### The movie search answers like every release search, and the library lists say more

**`POST /api/movies/{id}/search` answers `{releases, failures}`.** It answers the `ReleaseSearchView` the series and album searches answer: `releases`, ranked best first with each release's `score` (`score.total` is the old `score_total`), `seeders`, `published_at`, `indexers` and `blocklisted`, and `failures`, one `{indexer, reason}` per indexer that failed or timed out. The old body, `{"status": "searched", "releases": [...]}` or `{"status": "blocked", "required": ...}`, is gone. The search now runs before the movie is out, whatever its release dates say (the automatic search still waits for the release), and it lists only releases that name the movie, not its making-of or other companion content. `POST /api/movies/{id}/grab` is unchanged; a script that grabs from the new body sends `score.total` as `score_total`.

**New fields, all present and possibly `null`:**

- `GET /api/movies` and `/api/movies/{id}`: `next_search_at` and `search_tier`, when the automatic search next tries a monitored, missing movie (the same as its `/acquisition` read).
- `GET /api/albums`: `last_search_at`, when the automatic search last searched the album, and `last_outcome`, how its last search ended.
- `GET /api/series/{id}/episodes`: `removed_after_watching` (*Episodes say when cleanup removed them after watching*, above).

**New routes.** `POST /api/albums/{id}/search-missing` searches one album's missing tracks now and answers the run tally, like the artist's. `POST /api/albums/search-missing` searches every artist with a missing album, one after another, most missing first; it answers `202` at once and reports its progress on `/ws` as `missing_search.progress` frames, and answers `409` while a run is going.

**Nothing to do**, unless a script reads the movie search's `status`: read `releases` and `failures` instead. A browser tab opened before the upgrade reads the new body as finding nothing until it is reloaded.

#### Account sessions can be listed and signed out

**Your sessions are listed.** `GET /api/me/sessions` lists the signed-in account's live sessions, the current one first: a `handle`, the browser's `user_agent` (its first 256 characters), `created_at`, `last_seen_at`, `expires_at` and `current`. `DELETE /api/me/sessions/{handle}` signs one out (`204`; signing out the current one also clears its cookies), and `POST /api/me/sessions/sign-out-others` signs out every other session (`204`). Both need the `X-CSRF-Token` header, like every session mutation. A handle names a session without carrying its id; one that is not yours answers `404`.

**Nothing to do.** Sessions started before the upgrade are listed too.

#### A throttled sign-in says how long to wait

**The `429` body changes.** `POST /api/login` refused by the per-address throttle still answers `429` with code `rate_limited`, and now also carries `retry_after_secs`, the seconds to wait, in its body and the same number in a `Retry-After` header; the message names the wait. A client that reads only `code` and `message` keeps working.

#### The series list names the episode airing next and counts missing episodes

**`GET /api/series` and `GET /api/series/{id}` replace `next_airing_at` with `next_airing`.** A series with an episode still to air carries `next_airing`: `{at, season_number, episode_number}`, the soonest one (an air date strictly after now, specials included); otherwise `next_airing` is `null`, as it is on the add, update and refresh answers. `next_airing_at` is gone: its date is `next_airing.at`.

**New fields, always present.** `GET /api/series` and `GET /api/series/{id}` serve `missing_episodes`, the count of the monitored episodes whose `state` is `missing` (aired, with no file, and not downloading now; the add, update and refresh answers serve `0`). `GET /api/series/{id}/episodes` serves `quality` on each episode: the quality tier of the newest file backing it, `null` when it has none or its quality is unknown.

**Nothing to do**, unless a script reads `next_airing_at`: read `next_airing.at` instead. A browser tab opened before the upgrade shows no next airing on the series list until it is reloaded.

#### The old dashboard summary is gone, and Home serves no pending-request count

**`GET /api/dashboard/summary` is removed** and answers the JSON `404`
envelope; Home reads `GET /api/home`.

**`GET /api/home` drops `pending_requests`.** The Requests item's badge reads
the pending list, `GET /api/admin/requests?status=pending`, which the Requests
screen shows.

**Nothing to do**, unless a script reads `GET /api/dashboard/summary` (read
`GET /api/home` for the library totals and what needs the operator,
`GET /api/calendar` for what is coming up and `GET /api/activity` for the
latest activity) or reads `pending_requests` from `GET /api/home` (count the
items of `GET /api/admin/requests?status=pending` instead). A browser tab
still showing the old dashboard shows an error until it is reloaded.

#### Series are added by their TMDB id

**`POST /api/series` takes `tmdb_id` alone.** A body naming only `tvdb_id` answers `400` (`tmdb_id is required: a series is added by its TMDB id`); a body naming both is read by its `tmdb_id`. **`GET /api/series/lookup` candidates no longer carry `tvdb_id`**: TMDB never filled it, so it was always `null`, and the add key is the candidate's `tmdb_id`. The request portal's browse and request routes are unchanged.

**Nothing to do**, unless a script adds a series by `tvdb_id`: send the series' `tmdb_id` instead, which the series lookup returns.

#### Malformed request bodies and query strings answer the error envelope

- **A malformed JSON body on sign-in, bootstrap, password change or the account writes answers `400` in the JSON error envelope** (`{"code":"bad_request","message":"invalid request body"}`). `POST /api/login`, `POST /api/bootstrap`, `POST /api/me/password`, `POST /api/users`, `PATCH /api/users/{id}` and `POST /api/users/{id}/keys` answered a missing field with `422`, a body not sent as JSON with `415` and broken JSON with `400`, each in plain text. The key mint's refusal of an unknown field (`scope`, `read_only`) is this `400` too, where it was `422`.
- **A malformed query string answers `400` in the envelope** (`{"code":"bad_request","message":"invalid query parameters"}`) on every route that reads one, such as `GET /api/activity?limit=abc`, where it answered `400` in plain text.
- Every credential a consistent database can hold answers authentication as before. Only an api key or session whose account row is gone, which the foreign keys make unreachable, answers differently: on `/ws` it is `401` where it was `403`, and such a key sent beside a valid session falls through to the session where it was `401`.

**Nothing to do**, unless a script tells these failures apart by status or reads their plain-text body: read the `code` field instead.

#### The artist and album pages list their History by line

`GET /api/artists/{id}` no longer serves `recent_history`, the artist's 20 newest per-track history rows: it serves `history`, the artist's 20 newest History lines, one per album, event, release or file note and UTC day, each `{album_id, event, release_title, note, track_count, at}` with the tracks it counts: `release_title` names a release, `null` on an import line, on a line of file notes and on a line whose events name no release (an operator's file delete); `note` (`import_conflict` or `file_vanished`) says what a line of file notes records, `null` otherwise. `GET /api/albums/{id}`'s `history` takes the same shape: the album's 20 newest lines in place of its 20 newest per-track rows. The artist page ends with its History, and the album page's History reads one line for the tracks imported on a day, or for a day's import conflicts or vanished files, where it read a line per file. `GET /api/artists/{id}/history` is unchanged and still lists every row.

**Nothing to do**, unless a script reads `recent_history` or the album's per-track `history` rows: read the lines, or `GET /api/artists/{id}/history` for every row.

#### Scripts calling the API from a version before v0.50.0

What a script written against an older version must change, in its final
form; the groups above add what changes since v0.50.0.

- An error's `message` is the sentence alone, with no `bad request: `,
  `conflict: ` or `unprocessable: ` prefix: match on `code`. A route of a
  library with no provider configured answers `503`, code `unavailable`, with
  a sentence naming the setting to configure; so does creating or approving a
  request for a title whose library is not set up.
- A request the 30-second request time limit cuts off answers `503` with the
  JSON error envelope, code `timeout`.
- The file deletes (`DELETE /api/movies/{id}/files/{file_id}`,
  `/api/series/{id}/episodes/{episode_id}/files/{file_id}` and
  `/api/albums/{album_id}/files/{file_id}`) need `path`, the file row's path as
  the file list returned it, byte for byte: a row whose path differs answers
  `404` and nothing is deleted; a request without it answers `400`.
- `POST /api/movies/{id}/import`, which imported a file by its server path, is
  gone, and nothing takes a path. Music downloads are imported by hand by file
  token (`POST /api/albums/{id}/manual-import/{grab_id}`).
- `POST /api/movies/bulk` and `POST /api/series/bulk` are gone: call the
  per-title routes, `DELETE /api/movies/{id}` (`delete_files=true` to delete
  the files) and `PATCH /api/movies/{id}` with `monitored`, and the same under
  `/api/series/{id}`.
- `/mcp`, `/api/mcp-tokens` and `/api/mcp-settings` are gone.
- `PUT /api/download-settings` answers `400` to a body naming
  `remove_imported_from_client`, and `GET` does not return it: send
  `{"unmonitor_at_cutoff": true}` (or `false`) alone.
- `PUT /api/metadata-settings` and `POST /api/metadata-settings/test` answer
  `400` to a body naming `tvdb_api_key`, and `GET /api/metadata-settings` does
  not return `has_tvdb_api_key`.
- `GET /api/search` and the series, season, episode, album and artist release
  searches answer `{"releases": […], "failures": [{"indexer": "…", "reason":
  "…"}]}`, not a bare array: read `releases`.
- `GET /api/library/scan/review` lists and counts only the items still waiting
  for a decision, and an item carries no `state` or `resolved_at`.
  `POST /api/library/scan/review` answers what the decision did
  (`{"state": "skipped"}`, `{"state": "adopted"}`, or for an album
  `{"state": "album_adopted", …}` with what it recorded); read
  `GET /api/library/scan` for the scan status.
- Removing a Usenet job SABnzbd or NZBGet is still finishing
  (`DELETE /api/queue/{id}`) answers `422` ("… is still finishing this
  download; remove it again once it has finished."): remove it again once it
  has finished.
- A `failed` entry of `GET /api/activity` is a failed grab, dated when its
  download ended, with the grab's `failure_reason`; the per-title `failed`
  history rows are served on each title's own history. `kind=` takes a
  comma-separated list. The `library.update` frame on `/ws` has the action
  `changed` beside `added` and `removed`: a client matching `action` strictly
  must accept it. `GET /api/home` and `GET /api/downloads` serve Home and
  Downloads.
- A log alert written against an older version's text must match the
  build's: a refused album Adopt reads "no file in the folder was recorded on
  the chosen album: " followed by each cause. The egress refusal and the
  sentences of a library with no provider changed again in this release:
  *Messages name the settings sections as they are now*, above.
- Some Newznab and Torznab release ids differ from an older version's: a
  release id is the SHA-256 of the URL the release is fetched from, so a
  blocklist row an older version wrote for an escaped or enclosure URL no
  longer matches its release.

## Rolling back

Starting an older image on the upgraded database is never a rollback: an image
refuses to start once `_sqlx_migrations` records a migration it does not ship,
and names the first one (`VersionMissing(<version>)`). What going back takes
depends on the version you go back to:

| Back to | The database | `_sqlx_migrations` then reads |
|---|---|---|
| v0.67.0 | nothing: it ships 0128 | `128\|128` |
| v0.66.1, v0.66.0, v0.65.0 | take back 0128 | `127\|127` |
| v0.64.0, v0.63.0, v0.62.0 | take back 0128 and 0127 | `126\|126` |
| v0.61.0, v0.60.0, v0.59.0 | take back 0128 to 0126 | `125\|125` |
| v0.58.0 | take back 0128 to 0125 | `124\|124` |
| v0.57.0, v0.56.1, v0.56.0 | take back 0128 to 0124 | `123\|123` |
| v0.55.0 | take back 0128 to 0121 | `120\|120` |
| v0.54.0, v0.53.0 | take back 0128 to 0120 | `119\|119` |
| v0.52.0 | take back 0128 to 0114 | `113\|113` |
| v0.51.3, v0.51.2 | take back 0128 to 0112 | `111\|111` |
| v0.51.1, v0.51.0 | take back 0128 to 0111 | `110\|110` |
| v0.50.0 | take back 0128 to 0100 | `99\|99` |
| older than v0.50.0 | restore the snapshot | — |

The *Rolling back to …* section of the version you go back to, below, and of
every version after it, says what the older image does with what the newer
ones left: read them from *Rolling back to v0.67.0* down to the version you go
back to. There are two ways back.

**Restore the snapshot** with the image you ran before. This is the only way
back to a version older than v0.50.0. With cider stopped:

```bash
docker compose stop cider   # or: sudo systemctl stop cider
rm -f <deploy-path>/data/cider.db-wal <deploy-path>/data/cider.db-shm
cp <backup-dir>/cider.db.pre-upgrade <deploy-path>/data/cider.db
# then start the image you ran before
```

cider runs the database in WAL mode. A `cider.db-wal` left beside the restored
file belongs to the upgraded database, and SQLite would replay it onto the
snapshot at the next open, so remove it and `cider.db-shm` before copying the
snapshot in. Everything cider recorded since the upgrade is lost.

**Or keep the data with a soft rollback**, the steps in
[`examples/sql/soft-rollback-to-v0.50.0.sql`](examples/sql/soft-rollback-to-v0.50.0.sql).
Each `-- NNNN` line there heads the steps that take back migration NNNN,
newest first. In a copy of the file, delete the steps of every migration the
table, above, does not name for your version, and those of any your database
does not record; keep the `PRAGMA`, `BEGIN;` and `COMMIT;` lines. For v0.50.0
on a database that records 0128, the file runs as it is. Then, with `<steps>`
the file you made:

```bash
docker compose stop cider   # or: sudo systemctl stop cider
sqlite3 <deploy-path>/data/cider.db ".backup '<backup-dir>/cider.db.pre-rollback'"
sqlite3 -bail <deploy-path>/data/cider.db < <steps>
sqlite3 <deploy-path>/data/cider.db "SELECT count(*), max(version) FROM _sqlx_migrations"
```

The steps apply together or not at all. Once the last command prints what the
table says, start the older image.

**The image you go back to.** In the compose file, change the tag on cider's
`image:` line to the version you go back to, for example
`ghcr.io/kostovster/cider:v0.50.0`, and run `docker compose up -d cider`, which
pulls it when Docker does not hold it. Set the line back to `:latest` when you
upgrade again.

### Rolling back to v0.67.0

**Start the v0.67.0 image on the database as it is**: v0.68.0 runs no
migration. The rows stay as v0.68.0 left them, and so do the music files its
re-judge moved, replaced, deleted or set aside; v0.67.0 judges no recorded
file again. A database snapshot from before the upgrade names paths the first
start of v0.68.0 changed, so restore it, for this version or an older one, only
together with the snapshot of the music files (*Before upgrading*).

### Rolling back to v0.66.1, v0.66.0 or v0.65.0

**Restore the snapshot** with the older image, as *Rolling back*, above, does.
**Or keep the data:** with cider stopped, copy the database with `.backup` and
take back 0128:

```sh
docker compose stop cider   # or: sudo systemctl stop cider
sqlite3 <deploy-path>/data/cider.db ".backup '<backup-dir>/cider.db.pre-rollback'"
sqlite3 -bail <deploy-path>/data/cider.db "
  BEGIN;
  ALTER TABLE albums DROP COLUMN left_out_of_discography;
  DELETE FROM _sqlx_migrations WHERE version = 128;
  COMMIT;"
```

Check that `_sqlx_migrations` reads `127|127`, then start the older image,
pulled and pinned as *The image you go back to*, above, says. Every album is
kept with its monitoring; which albums the artist's discography leaves out is
lost. The discography checks the upgrade cleared stay cleared, so the older
image re-checks every artist again, four every 15 minutes, with its browse of
every release group: it adds as albums the groups holding only bootleg,
promotional or pseudo-releases that the library lacks and the operator never
deleted, monitoring them as it monitors any new release, and its
artist Monitored switch monitors the left-out albums again.

v0.65.0 reads a verdict or matcher blocklist entry of the newer matcher
(version 11 or later) as its own, so a release refused after the upgrade stays
skipped until you remove its blocklist entry. The files the newer matcher
landed stay recorded.

An image of v0.66.1 or older reads a verdict or matcher blocklist entry of
matcher 12 as its own the same way. The matcher-11 blocklist entries the
upgrade to matcher 12 deleted are gone, so such an image may grab those
releases again once; the verdicts on their grabs still bind it.

### Rolling back to v0.64.0

**Restore the snapshot** with the v0.64.0 image, as *Rolling back*, above,
does. **Or keep the data:** with cider stopped, copy the database with
`.backup` and take back 0128 and 0127 (on a database that records no 0128,
leave out the first two statements after `BEGIN;`):

```sh
docker compose stop cider   # or: sudo systemctl stop cider
sqlite3 <deploy-path>/data/cider.db ".backup '<backup-dir>/cider.db.pre-rollback'"
sqlite3 -bail <deploy-path>/data/cider.db "
  BEGIN;
  ALTER TABLE albums DROP COLUMN left_out_of_discography;
  DELETE FROM _sqlx_migrations WHERE version = 128;
  ALTER TABLE grab_history DROP COLUMN retry_at_once;
  DELETE FROM _sqlx_migrations WHERE version = 127;
  COMMIT;"
```

Check that `_sqlx_migrations` reads `126|126`, then start the v0.64.0 image,
pulled and pinned as *The image you go back to*, above, says. Every grab is
kept. v0.64.0 searches a title whose Usenet post died again only at its next
re-search, and counts no failure for a post that died under the newer version.
It reads a verdict or matcher blocklist entry of the newer matcher (version 10
or later) as its own, so a release refused after the upgrade stays skipped
until you remove its blocklist entry. The files the newer version recorded at
its starts stay recorded.

### Rolling back to v0.63.0

Start the v0.63.0 image, pulled and pinned as *The image you go back to*,
above, says, once 0128 and 0127 are taken back (*Rolling back to v0.64.0*, above); the
schema is v0.64.0's. v0.63.0 reads an album v0.64.0 stamped
because MusicBrainz did not find it as done, so it never fetches that album's
tracks. To have v0.63.0 try such albums again, clear their stamp with cider
stopped:

```sh
docker compose stop cider   # or: sudo systemctl stop cider
sqlite3 <deploy-path>/data/cider.db \
  "UPDATE albums SET tracks_refreshed_at = NULL WHERE tracks_refreshed_at IS NOT NULL AND NOT EXISTS (SELECT 1 FROM tracks WHERE tracks.album_id = albums.id);"
```

v0.63.0 fetches the artist's other Usenet posts for a missing album again.

### Rolling back to v0.62.0

Start the v0.62.0 image, pulled and pinned as *The image you go back to*,
above, says, once 0128 and 0127 are taken back (*Rolling back to v0.64.0*, above); the
schema is v0.64.0's. A file a v0.63.0 scan adopted from a
medium folder such as `Unknown 01` keeps its record on the album it was
adopted onto.

### Rolling back to v0.61.0

Untick Music on every Usenet indexer first: v0.61.0 refuses to save a Usenet
indexer carrying Music (`400`) and never checks an NZB's file list before a
grab, so it would search that indexer for albums it can never grab.

**Restore the snapshot** with the v0.61.0 image, as *Rolling back*, above,
does. **Or keep the data:** with cider stopped, copy the database with
`.backup` and take back 0128 to 0126, the last of which quotes every movie
file's quality again (on a database that records no 0128, leave out the first
two statements after `BEGIN;`; on one that records no 0127 either, the first
four):

```sh
docker compose stop cider   # or: sudo systemctl stop cider
sqlite3 <deploy-path>/data/cider.db ".backup '<backup-dir>/cider.db.pre-rollback'"
sqlite3 -bail <deploy-path>/data/cider.db "
  BEGIN;
  ALTER TABLE albums DROP COLUMN left_out_of_discography;
  DELETE FROM _sqlx_migrations WHERE version = 128;
  ALTER TABLE grab_history DROP COLUMN retry_at_once;
  DELETE FROM _sqlx_migrations WHERE version = 127;
  UPDATE movie_files SET quality = json_quote(quality) WHERE NOT json_valid(quality);
  DELETE FROM _sqlx_migrations WHERE version = 126;
  COMMIT;"
```

Check that `_sqlx_migrations` reads `125|125`, then start the v0.61.0 image,
pulled and pinned as *The image you go back to*, above, says. Every movie file
is kept.

v0.61.0 reads a verdict or matcher blocklist entry of the newer matcher
(version 9 or later) as its own, so a release refused after the upgrade stays
skipped until you remove its blocklist entry.

### Rolling back to v0.60.0

Start the v0.60.0 image, pulled and pinned as *The image you go back to*,
above, says; the schema is unchanged. The album files the first start moved
stay in their new folders, their rows naming the new paths, so v0.60.0 reads
them as before; it lands a file of an album holding none in the unmarked
folder again (*Two albums of one title and year get a folder each*, above).

### Rolling back to v0.59.0

Start the v0.59.0 image, pulled and pinned as *The image you go back to*,
above, says; the database is unchanged.

### Rolling back to v0.58.0

**Restore the snapshot** with the image you ran before, as *Rolling back*,
above, does; it alone brings back the releases 0125 unmonitored. **Or keep
the data** with the soft rollback to v0.58.0 (*Rolling back*, above), then
start the v0.58.0 image, pulled and pinned as *The image you go back to*,
above, says. Every artist stays on "Albums only",
which the older image reads as a `Standard` profile allowing albums alone,
and the releases 0125 unmonitored stay unmonitored.

### Rolling back to v0.57.0

**Restore the snapshot** with the image you ran before, as *Rolling back*,
above, does. **Or keep the data** with the soft rollback to v0.57.0, v0.56.1
or v0.56.0 (*Rolling back*, above), then start that image, pulled and pinned as
*The image you go back to*, above, says. Every series is kept
and loses its release names, so the older image again rejects the releases
only a name matched; the files imported through them stay in the library.

### Rolling back to v0.56.1

Take the database back as *Rolling back*, above, gives for v0.56.1, keeping
the data, then start the v0.56.1 image, pulled and pinned as *The image you go
back to*, above, says; v0.57.0 itself added no migration. The
files the re-file moved stay where it put them, and their rows record them
there, on the episodes their titles name; a download cider deleted does not
come back. v0.56.1 again files a mis-numbered release's episode by its
number, keeps a finished Usenet job's output on disk after its import, and
leaves a refused download on its client. Restoring the snapshot taken before
the upgrade with the v0.56.1 image, as *Rolling back*, above, does, loses
everything cider recorded since, and its rows name each file the re-file moved
at the name it left, so once the re-file moved a file go back by the soft
rollback, not the snapshot.

### Rolling back to v0.56.0

Take the database back as *Rolling back*, above, gives for v0.56.0, keeping
the data, then start the v0.56.0 image, pulled and pinned as *The image you go
back to*, above, says; v0.56.1 itself added no migration. Or restore the
snapshot taken before the upgrade with the v0.56.0 image, as *Rolling back*,
above, does, losing everything cider recorded since. v0.56.0
again refuses the downloads of a series whose title holds a year-like word,
retiring each grab as unusable and blocklisting its release, and can grab a
disc image or a 3D copy again; the files v0.56.1 imported stay in the library.

### Rolling back to v0.55.0

**Restore the snapshot** with the image you ran before, as *Rolling back*,
above, does. **Or keep the data** with the soft rollback to v0.55.0
(*Rolling back*, above), then start the v0.55.0 image, pulled and pinned as
*The image you go back to*, above, says. The missed-source counts go, and so does each item's last
outcome that no source could answer, which v0.55.0 cannot read; a rate
limit's run is a throttle again with its times and any other run is stored
unhealthy with its reason; the probes' outcomes and the cut searches are
deleted and each typed reason is recorded as `failed`; every other outcome
is kept.

### Rolling back to v0.54.0

**Restore the snapshot** with the image you ran before, as *Rolling back*,
above, does. **Or keep the data** with the soft rollback to v0.54.0 or v0.53.0
(*Rolling back*, above), then start that image, pulled and pinned as *The
image you go back to*, above, says. Which artists and albums you deleted is lost (the `deleted_artists`
table and the `by_operator` mark are dropped; every recorded release group is
kept), so v0.54.0's review pass and scan can adopt their folders back. Every review row
is kept: a pending music row v0.55.0 has not judged since the upgrade is judged
once more by v0.54.0, which never searches it again, and one v0.55.0 judged
keeps its judgement time, so v0.54.0 leaves it on Scan review. v0.54.0 reads a
verdict or matcher blocklist entry of a newer matcher (version 8 or later) as its
own, so a release refused after the upgrade stays skipped until you remove its
blocklist entry. A file v0.55.0 recorded on a track stays recorded. No
rollback restores the music files v0.55.0 deleted: one on disk before the
upgrade comes back only from the file snapshot taken then, a later one only
from a later snapshot or, for a release cider can grab, a new download. An
album image that gave up its track stays on disk with no row, the track
keeping the file that took it. The `copy_settled` events v0.55.0 wrote are
kept, those of reason `unrecorded` and `removed_partial` too; neither v0.54.0
nor v0.53.0 shows any of them, v0.54.0 reads only those of reason `moved`,
for its Plex merge, and v0.53.0 reads none. Both count an unreadable audio
file among a folder's files to place again, so a folder still holding one
proves no candidate by its files and waits on Scan review.

### Rolling back to v0.53.0

Take the database back as *Rolling back*, above, gives for v0.53.0, then start
the v0.53.0 image, pulled and pinned as *The image you go back to*, above,
says; v0.54.0 itself added no migration. A grab of a
release spanning seasons stays recorded on every episode it covered, so its download still
imports them; v0.53.0 runs no search for releases spanning seasons. A TV
download started with only some of its files wanted keeps that selection in
qBittorrent, and v0.53.0 imports the files it holds. v0.53.0 searches no
single track. The grabs of single tracks, their `grab_tracks` rows and the
tracks' `Grabbed` rows are kept, and v0.53.0 still tells such a grab from an
album grab by its `grab_tracks` rows: it writes no `Failed` rows on the
album's tracks for it, neither counts nor resets the album's count of empty
searches for it, never counts its release as judged for the album, and
retires an open one a track delete leaves covering no track. A download of
one still open at the rollback goes through v0.53.0's album import: it is
judged against its whole album, the album is not searched while the grab is
open, and a download it cannot import ends the grab failed and can blocklist
its release for the album, as an album download's can. Count those before
rolling back with `sqlite3 -readonly <deploy-path>/data/cider.db "SELECT
count(*) FROM grab_history WHERE status = 'grabbed' AND id IN (SELECT
grab_id FROM grab_tracks)"`. v0.53.0 merges no Plex album entries; a split it leaves is
merged by hand in Plex. To roll back to v0.52.0 or older, follow *Rolling back
to v0.52.0*, below, whose 0119 steps also end every open grab of single
tracks.

### Rolling back to v0.52.0

**Restore the snapshot** with the image you ran before, as *Rolling back*,
above, does. **Or keep the data** with the soft rollback to v0.52.0
(*Rolling back*, above), whose steps for 0116 delete its settle events, then
start the v0.52.0 image, pulled and pinned as *The image you go back to*,
above, says. Every movie comes back set to *Once it is in cinemas*, which the
older image opens on the cinema date, the closest of its choices to the
first-release rule. Every indexer is kept; which sources were slowed down, and
when each one's Test last passed, are lost, and v0.52.0 stores the next
rate-limited one unhealthy, as it did. No rollback restores library files:
the copies the settle, the imports and the album merges deleted stay deleted
and the moved files stay where they moved, recorded where they lie. Only the
file snapshot taken before the upgrade brings them back, and only the
database snapshot the rows that recorded them. An album merged into
another stays merged, its release group kept as a deleted one. The scan review
rows 0118 re-opened stay pending, since nothing records which were skipped, and
v0.52.0 lists them on Scan review; only the database snapshot skips them again.
The 0119 steps end every open grab of single tracks failed (migration 0119)
before they drop its coverage, so v0.52.0 never claims its download as an
open album grab; v0.52.0 re-walks such a download through the album path, as
the download of a failed album grab, until it is removed. Deploying v0.53.0
or a later image again re-runs 0114 to 0119.

### Rolling back to v0.51.3 or v0.51.2

**Restore the snapshot** with the image you ran before, as *Rolling back*,
above, does. **Or keep the data** with the soft rollback to v0.51.3 or v0.51.2
(*Rolling back*, above), then start that image, pulled and pinned as *The
image you go back to*, above, says. Every album, history and review row is kept; no album reads
resumed and no failure reads as a setup failure, so the older image stops an
album's search after six failed grabs since its last import, as it did, and
when the scan last judged each review row is lost. The downloads v0.52.0
removed stay removed, and the folders its scan adopted stay adopted. Deploying
v0.52.0 again re-runs both migrations, and its next start judges each pending
music row once more.

### Rolling back to v0.51.1 or v0.51.0

**Restore the snapshot** with the image you ran before, as *Rolling back*,
above, does. **Or keep the data** with the soft rollback to v0.51.1 or v0.51.0
(*Rolling back*, above), then start that image, pulled and pinned as *The
image you go back to*, above, says. Every review row and its refusal are kept; what is
lost is which kept refusals a retry can clear, so the older image marks every
kept refusal's candidate refused, as it did. Deploying v0.51.2 or a later
image again re-runs 0111, which marks them by their sentence again.

### Rolling back to v0.50.0

**After a soft rollback**, v0.50.0 runs with what the newer image left in the
database:

- The music profiles stay as migration 0100 left them, MP3 V0 allowed and
  listed last. v0.50.0 does not treat MP3 V0 as a last resort: its Soulseek
  search takes an MP3 V0 folder over a Vorbis or AAC one, and its torrent
  search can take a well-seeded MP3 V0 copy over one of the tier listed before
  it. If that matters, untick MP3-V0 in every music profile before rolling
  back.
- v0.50.0 reads a verdict or matcher blocklist entry of the newer music
  matcher (version 9 or later) as its own, so a release refused after the upgrade stays
  skipped until you remove its blocklist entry.
- An indexer the newer image benched stays stored unhealthy until its
  re-probe passes the lighter health check.
- Albums the weekly discography re-check added stay in the library, and which
  albums you deleted is forgotten, so a later upgrade's re-check can add them
  again.
- Review rows keep their refusal sentence and time; v0.50.0 serves the stored
  candidates as opaque JSON, and a row a newer scan stored shows its album
  title without its artist until v0.50.0 searches it again.
- v0.50.0 takes a `ciderd.toml` value again for a Settings section never
  saved, so leave such a block in place until the rollback is ruled out.

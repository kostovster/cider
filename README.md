# cider

Single-binary, self-hosted replacement for the Sonarr / Radarr / Lidarr / Prowlarr / Seerr (*arr) stack.

Cider is one Rust process (`ciderd`) that serves an embedded React SPA and stores everything in a single SQLite database. It aggregates indexers, hands grabs to an external qBittorrent, SABnzbd or NZBGet (and optionally slskd for Soulseek), imports completed downloads via hardlink, tracks movie / TV / music libraries with TMDB / MusicBrainz metadata, and serves a request portal. It can ask Plex, Jellyfin or both to refresh their libraries after an import. One process, one web UI, one auth boundary — no config file required.

## Features

- Movie, series, and music library management with TMDB / MusicBrainz metadata
- Indexer aggregation with category-routed search and grab (Usenet newznab, torrent torznab and built-in tracker modules)
- qBittorrent integration over its Web API; Usenet acquisition for movies, TV and music via an external SABnzbd or NZBGet; optional Soulseek acquisition via an external slskd daemon
- Each grab goes to the download client that can take it: torrents to qBittorrent, NZBs to SABnzbd or NZBGet, Soulseek folders to slskd
- Hardlink imports of completed downloads (falls back to copy only when a hardlink is impossible)
- Request portal with auto-approval and partial-season requests
- Release calendar, CloudEvents 1.0 webhook notifications, and optional Plex or Jellyfin library refresh

## Requirements

- Docker
- At least one download client — an external qBittorrent for torrents, or SABnzbd or NZBGet (with a Usenet provider) for Usenet — and at least one indexer that client can take releases from (torznab or a built-in tracker module for torrents, newznab for Usenet)
- A TMDB API key for movie and TV metadata (added during first-run setup)
- Optional: slskd for Soulseek, and Plex or Jellyfin (tested with Jellyfin 12.2.0) for post-import library refreshes

Keep the completed-downloads directory and the media library under **one** mount so imports can hardlink; splitting them across separate bind mounts forces a full byte copy (EXDEV).

## Deploy and run

Cider is published as a distroless image at `ghcr.io/kostovster/cider:latest`. Create a `docker-compose.yml`:

```yaml
services:
  cider:
    image: ghcr.io/kostovster/cider:latest
    command: ["--host", "0.0.0.0", "--data-dir", "/data"]
    ports:
      - "8080:8080"
    volumes:
      - ./data:/data
    restart: on-failure:5
```

Then start it:

```bash
mkdir -p ./data
# The image runs as UID 65532; ./data must be writable by it before the first start.
sudo chown -R 65532:65532 ./data
docker compose up -d
```

No config file is needed: `--host 0.0.0.0` makes cider reachable outside the container (the default `127.0.0.1` is not), and `--data-dir /data` puts `cider.db` and its secret files on the mounted volume. The web UI is available on port `8080`.

> Behind a reverse proxy? Cider only honours forwarded `https` from proxies you declare, so set `--trusted-proxy <cidr|ip>` (repeatable) or the auth cookies drop their `Secure` attribute and login breaks. See the notes in [`docker-compose.example.yml`](docker-compose.example.yml).

To mount your media, add the completed-downloads and library directories under a single parent volume — [`docker-compose.example.yml`](docker-compose.example.yml) shows the layout.

The image is built for `linux/amd64`. On another architecture, build from source.

### Upgrading

Read [`CHANGELOG.md`](CHANGELOG.md) from your version up, take a snapshot of the database as it describes, then:

```bash
docker compose pull cider
docker compose up -d cider
```

The first start of a new version migrates the database by itself.

## First-run setup

On its first start cider mints a one-time admin bootstrap token and prints it to the startup log:

```bash
docker compose logs cider 2>&1 | grep bootstrap_token
```

Open the web UI, create the admin account with that token, then follow the built-in setup wizard — it walks you through adding a root folder, a download client, an indexer, metadata providers (TMDB, and optionally Plex or Jellyfin), your first title, and an optional scan of your library that adopts the movies, series and music already in your root folders. Once the admin exists the token is inert and the startup log leaves it out.

## Build from source

You need [Rust](https://rustup.rs) (`rust-toolchain.toml` names the version, and rustup installs it on first use), a C compiler, and Node.js 22.13 or later with corepack, which provides the pnpm version `web/package.json` names.

```bash
git clone https://github.com/kostovster/cider.git
cd cider

# The web UI first: the binary embeds web/dist.
corepack enable
(cd web && pnpm install --frozen-lockfile && pnpm build)

cargo build --release -p ciderd --features web-embedded
mkdir -p ./data
./target/release/ciderd --data-dir ./data
```

cider then listens on `http://127.0.0.1:8080`. `docker build -t cider .` builds the image instead, with nothing but Docker installed. [`examples/`](examples) holds a config file, a systemd unit, and nginx and Cloudflare Tunnel configurations.

## How cider is built

`ciderd` is a Rust workspace of small crates with a React frontend compiled into the binary:

| Part | What it holds |
|---|---|
| `crates/cider-core`, `cider-parser` | The domain types and the release-name parser: no I/O |
| `crates/cider-storage` | The SQLite database, its migrations and every query |
| `crates/cider-indexers`, `cider-download`, `cider-metadata`, `cider-mediaserver` | One adapter per outside service: trackers and Usenet indexers, download clients, TMDB and MusicBrainz, Plex and Jellyfin |
| `crates/cider-search`, `cider-import`, `cider-requests` | The work itself: search and scoring, importing and the library, the request portal |
| `crates/cider-api` | The REST API, the WebSocket and the embedded web UI |
| `apps/ciderd` | The program: configuration, wiring and the background loops |
| `web/` | The web UI: React, TypeScript, Tailwind CSS |
| `xtask/` | Developer commands, run as `cargo xtask <command>` |

Background loops do the recurring work. They look for wanted titles, send each release they pick to a download client, watch its queue, then hardlink what it finished into the library and ask the media server to refresh. A grab that fails is retired and its title is searched again later.

Dependencies point inward: an adapter never knows who calls it, and only `ciderd` sees everything. `cargo xtask deps:check` enforces that. The REST API is described by [`docs/openapi.snapshot.json`](docs/openapi.snapshot.json), from which the web UI's types are generated.

To check a change the way CI does:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo xtask openapi:check
(cd web && pnpm typecheck && pnpm format:check && pnpm lint && pnpm test)
```

## License

Copyright (C) 2026 Ivan Kostov

cider is free software under the [GNU General Public License, version 3](LICENSE). It comes with no warranty.

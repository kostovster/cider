# Contributing to cider

Thank you for looking into it. cider is looked after by one person, so please open an issue before you write a larger change: it saves you work if the idea does not fit. A small fix can come straight as a pull request.

A problem with security does not belong in an issue. [SECURITY.md](SECURITY.md) says how to report it privately.

## Set up

You need [Rust](https://rustup.rs) (`rust-toolchain.toml` names the version, rustup installs it by itself), a C compiler, and Node.js 22.13 or later with corepack.

Run the program in one terminal and the web interface in another:

```bash
mkdir -p ./data
cargo run -p ciderd -- --data-dir ./data      # the API, on http://127.0.0.1:8080
```

```bash
corepack enable
cd web
pnpm install --frozen-lockfile
pnpm dev                                      # the web interface, on http://localhost:5173
```

Open http://localhost:5173. Changes to the web interface show at once; the program is started again by hand. The first start writes a one-time token to its log, and the sign-in page asks for it.

## How the code is organized

| Part | What it holds |
|---|---|
| `crates/cider-core`, `cider-parser` | The domain types and the release-name parser: no I/O |
| `crates/cider-storage` | The SQLite database, its migrations and every query |
| `crates/cider-indexers`, `cider-download`, `cider-metadata`, `cider-mediaserver`, `cider-models` | One adapter per kind of outside service; `cider-models` speaks to the server that translates and listens for the subtitles |
| `crates/cider-search`, `cider-import`, `cider-requests` | The work itself: search and scoring, importing, the library and its subtitles, the request page |
| `crates/cider-api` | The REST API, the WebSocket and the embedded web interface |
| `apps/ciderd` | The program: configuration, wiring and the background loops |
| `web/` | The web interface: React, TypeScript, Tailwind CSS |
| `xtask/` | Developer commands, run as `cargo xtask <command>` |

Dependencies point inward: an adapter never knows who calls it, and only `ciderd` sees everything.

## Check a change

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo xtask lint:grep
cargo xtask deps:check
cargo xtask openapi:check
(cd web && pnpm typecheck && pnpm format:check && pnpm lint && pnpm test)
```

CI runs these and a few more on every pull request. While you work, `cargo test -p <crate>` is enough.

None of them needs `ffmpeg`. If you change how cider reads the tracks, the text or the sound of a video, run the tests over the real programs as well, with the `ffmpeg` and `ffprobe` on your PATH or, as CI does, with the ones the image carries:

```bash
cargo xtask test:media
docker build --target media-tools --output type=local,dest=target/media-tools .   # the image's own
CIDER_MEDIA_TOOLS="$PWD/target/media-tools/bin" cargo xtask test:media
```

## Rules the checks enforce

- **No warnings.** An `#[allow(...)]` outside tests needs a line `// allow-reason: ...` right above it.
- **No `unwrap()`, `expect()`, `panic!` or `as` conversion outside tests**, and no `any` in TypeScript.
- **Dependencies between the crates** follow the table above. Only `cider-storage` talks to the database.
- **A database migration that is in `main` is never edited**, not even its comments. A change of the schema is a new file with the next number in `crates/cider-storage/migrations`.
- **After a change to a checked query or a migration**, the files in `.sqlx/` are made again:

  ```bash
  cargo install sqlx-cli --version "^0.9" --locked   # once
  export DATABASE_URL="sqlite:///tmp/cider-dev.db?mode=rwc"
  cargo sqlx database create
  cargo sqlx migrate run --source crates/cider-storage/migrations
  cargo sqlx prepare --workspace
  ```

- **After a change to the API**, `cargo xtask openapi:gen` writes the API description and the TypeScript types again. Neither is edited by hand.
- **File work in `cider-import`** runs on the blocking pool, never directly in an async function. `cargo xtask lint:grep` says where it does not.

## Tests

- A fix comes with a test that fails without it, a new feature with tests of what it does.
- Unit tests stand beside the code, tests of a whole crate in its `tests/` folder, and tests of the running program in `apps/ciderd/tests/`.
- A release name the parser gets wrong goes into `crates/cider-parser/tests/corpus/`.
- Indexers, download programs, metadata services and model servers are replaced by a mock HTTP server, never contacted.

## The pull request

- One change per pull request, with a title such as `fix: keep the queue in order after a restart`: `feat`, `fix`, `refactor`, `docs`, `test` or `chore`, then what it does in lower case, at most 70 characters.
- Say what you ran to check it. For a change to the web interface add a picture of the desktop and of the phone.
- CI starts on a pull request from outside once it is approved. The maintainer reviews and merges every one of them.
- What you send is published under cider's licence, the [GNU General Public License, version 3](LICENSE).

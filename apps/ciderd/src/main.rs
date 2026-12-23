//! `ciderd` — the single-binary entry point.

mod acquire;
mod adapters;
mod apikey;
mod art_backfill;
mod boot_overlay;
mod child;
mod cleanup;
mod config;
mod credential_probe;
mod episode_sync;
mod file_reconcile;
mod fingerprint;
mod hardlink_probe;
mod indexer_health;
mod library_loops;
mod library_publisher;
mod library_scan;
mod library_scan_pipeline;
mod media_length;
mod movies;
mod music;
mod orphan_sweep;
mod pepper;
mod queue_poll;
mod reconcile;
mod reload;
mod requests;
mod search_budget;
mod shared_parts;
mod soulseek_reconnect;
mod tv;

use std::net::{IpAddr, SocketAddr};
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use jiff::Timestamp;

use cider_api::config_routes::library_scan::ReviewDecisionLock;
use cider_api::movie_routes::handlers::MOVIES_DISABLED;
use cider_api::music_routes::handlers::MUSIC_DISABLED;
use cider_api::series_routes::handlers::SERIES_DISABLED;
use cider_api::{ApiKeyVerifier, EventHub, RouterDeps, TrustConfig};
use cider_common::config::CookieSecureMode;
use cider_common::settings_validation::EgressPolicy;
use cider_common::{config::load_toml, signal::shutdown_signal, tracing as cider_tracing};
use cider_import::AdoptionLock;
use cider_import::settle::fingerprint::Program;
use cider_metadata::tmdb::TmdbProvider;
use cider_storage::Storage;

use crate::acquire::SearchWakes;
use crate::apikey::ApiKeyCommand;
use crate::config::CiderdConfig;
use crate::fingerprint::Request as FingerprintRequest;
use crate::media_length::Request as MediaLengthRequest;
use crate::movies::MovieCollaborators;
use crate::shared_parts::SharedParts;
use crate::tv::TvCollaborators;

const SERVICE_NAME: &str = "ciderd";
const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_CONFIG_PATH: &str = "./ciderd.toml";
const WARNING_NO_WEB_EMBEDDED: &str = "release build without an embedded SPA — UI requests will 404. \
     Rebuild with `cargo build --release --features web-embedded`.";

/// Command-line interface.
#[derive(Debug, Parser)]
#[command(
    name = SERVICE_NAME,
    version = CRATE_VERSION,
    about = "cider — single-binary *arr-stack replacement",
)]
struct Cli {
    /// Path to the TOML config file. Defaults to `./ciderd.toml`.
    #[arg(short, long, default_value = DEFAULT_CONFIG_PATH)]
    config: PathBuf,

    /// Override the bind host (precedence over config file value).
    #[arg(long)]
    host: Option<String>,

    /// Override the bind port (precedence over config file value).
    #[arg(long)]
    port: Option<u16>,

    /// Data directory holding `cider.db` and its sibling secret files
    /// (`instance_key` and the auto-generated api-key pepper). When set,
    /// `storage.path` becomes `<data-dir>/cider.db`, taking precedence over a
    /// TOML `[storage] path` — the zero-TOML way to pin the storage location.
    /// Relative and absolute paths are both honoured as given.
    #[arg(long = "data-dir", value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// Trusted reverse-proxy prefix (CIDR or bare IP). Repeatable. A non-empty
    /// set REPLACES the `[server] trusted_proxies` TOML list wholesale; with no
    /// flag the TOML list is left untouched. An unparseable value is a hard
    /// startup error.
    #[arg(long = "trusted-proxy", value_name = "CIDR")]
    trusted_proxy: Vec<String>,

    /// Override `[server] cookie_secure` (`auto` | `always` | `never`). When
    /// present it wins over the TOML value.
    #[arg(long = "cookie-secure", value_name = "MODE")]
    cookie_secure: Option<CookieSecureMode>,

    /// Optional subcommand. With none, `ciderd` starts the server (the deploy
    /// path) — the host/port overrides apply only to that default-serve mode.
    #[command(subcommand)]
    command: Option<Command>,
}

/// Top-level subcommands. Absent ⇒ serve.
#[derive(Debug, Subcommand)]
enum Command {
    /// Provision and inspect API keys (offline; talks straight to the DB).
    #[command(subcommand_value_name = "ACTION")]
    Apikey(ApiKeyCommand),
    /// Fingerprint one audio file for the server, in a child process of its own.
    #[command(name = cider_import::settle::fingerprint::SUBCOMMAND, hide = true)]
    Fingerprint(FingerprintRequest),
    /// Read one video file's length for the server, in a child process of its own.
    #[command(name = cider_import::length::SUBCOMMAND, hide = true)]
    MediaLength(MediaLengthRequest),
    /// Print what the boot re-judge of recorded album files would do, planned
    /// on a private copy of the database; safe beside a running cider, and
    /// nothing in the data directory or the library is changed.
    RejudgePlan,
}

fn main() -> Result<()> {
    let mut cli = Cli::parse();
    match cli.command.take() {
        Some(Command::Fingerprint(request)) => request.run(),
        Some(Command::MediaLength(request)) => request.run(),
        Some(Command::Apikey(command)) => run(&cli, Some(command)),
        Some(Command::RejudgePlan) => print_rejudge_plan(&cli),
        None => run(&cli, None),
    }
}

// Starts no loop, client or media server: it reads, asks MusicBrainz and prints.
fn print_rejudge_plan(cli: &Cli) -> Result<()> {
    cider_tracing::init(SERVICE_NAME, cider_tracing::CIDERD_FILTER_DIRECTIVES);
    let (cfg, _trust) = cli.load_config()?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?
        .block_on(music::print_rejudge_plan(cfg))
}

// A child asked about one file never comes here: it starts no tracing and loads
// no config, as its standard output carries only its answer.
fn run(cli: &Cli, apikey: Option<ApiKeyCommand>) -> Result<()> {
    cider_tracing::init(SERVICE_NAME, cider_tracing::CIDERD_FILTER_DIRECTIVES);
    let (cfg, trust) = cli.load_config()?;
    // One bound for the whole shutdown, counted from the signal or restart
    // request: open connections drain first, then the tokio blocking pool (an
    // in-flight import copy) gets what is left before it is abandoned. Dropping
    // a `#[tokio::main]` runtime would join that pool unboundedly; an explicit
    // builder keeps the wait a chosen bound under systemd's TimeoutStopSec.
    // Anything abandoned past the bound is reclaimed by the startup orphan sweep.
    let shutdown_timeout = cfg.server.shutdown_timeout();
    // The config path is threaded into `serve` (not the `apikey` subcommand) so
    // the stale-legacy-config WARN fires only on the daemon path.
    let config_path = cli.config.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    let result = runtime.block_on(async move {
        match apikey {
            Some(command) => command
                .run(&cfg)
                .await
                .map(|()| Stop {
                    exit: Exit::Stopped,
                    deadline: Instant::now() + shutdown_timeout,
                })
                .map_err(anyhow::Error::new),
            None => serve(cfg, trust, config_path).await,
        }
    });
    let stop = result?;
    runtime.shutdown_timeout(stop.deadline.saturating_duration_since(Instant::now()));
    match stop.exit {
        Exit::Stopped => Ok(()),
        Exit::Restart => Err(restart_in_place()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exit {
    Stopped,
    Restart,
}

// `deadline` ends the whole shutdown: the connection drain, then the blocking pool.
#[derive(Debug, Clone, Copy)]
struct Stop {
    exit: Exit,
    deadline: Instant,
}

// `exec` returns only on failure, such as the executable replaced or deleted
// while cider ran; the process then exits non-zero.
fn restart_in_place() -> anyhow::Error {
    tracing::info!("restarting to apply saved settings");
    let failure = match std::env::current_exe() {
        Ok(executable) => {
            let mut args = std::env::args_os();
            let mut command = std::process::Command::new(executable);
            if let Some(arg0) = args.next() {
                command.arg0(arg0);
            }
            command.args(args).exec()
        }
        Err(err) => err,
    };
    tracing::error!(
        error = %failure,
        "cider could not restart itself; start it again to apply the saved settings",
    );
    anyhow::Error::new(failure).context("restart in place")
}

// The signal task outlives the select, so a signal during the drain after a
// restart request still marks the exit as a stop: the operator asked to stop.
async fn shutdown_or_restart(restart: cider_api::RestartTrigger, stopped: Arc<AtomicBool>) {
    let signal = tokio::spawn(async move {
        shutdown_signal().await;
        stopped.store(true, Ordering::Release);
    });
    tokio::select! {
        _ = signal => {}
        () = restart.requested() => {}
    }
}

// allow-reason: the composition root linearly wires every collaborator (storage, verifier, event bus, movie/tv/request ports, background loops) before serving; the length is inherent to the wire-up and splitting it would only scatter one initialization sequence.
#[allow(clippy::too_many_lines)]
async fn serve(mut cfg: CiderdConfig, trust: TrustConfig, config_path: PathBuf) -> Result<Stop> {
    warn_if_release_without_spa();
    warn_on_stale_legacy_config(&config_path);
    tracing::info!(
        service = SERVICE_NAME,
        version = CRATE_VERSION,
        host = %cfg.server.host,
        port = cfg.server.port,
        storage = %cfg.storage.path.display(),
        "ciderd starting",
    );

    let storage = Storage::open(&cfg.storage.path)
        .await
        .with_context(|| format!("open db at {}", cfg.storage.path.display()))?;

    // Startup guard: after migrations, assert every api key is owned by an
    // admin. A non-admin-owned key is a torn post-migration state — abort loudly
    // rather than serve, the same class as a failed migration.
    if let Err(err) = cider_storage::migrate::preflight_api_keys_admin_only(storage.pool()).await {
        tracing::error!(error = %err, "FATAL: startup preflight failed — api keys must be admin-only");
        return Err(
            anyhow::Error::new(err).context("startup preflight: api keys must be admin-only")
        );
    }
    reconcile::expire_blocklist(&storage, Timestamp::now()).await;

    // Boot-sourcing overlay: the runtime paths read the
    // settings rows live (loops per tick; a metadata, Plex or Jellyfin save
    // restarts cider), and the collaborators and ApiState inputs built here take
    // the same rows, copied into the effective config after migrations and
    // before any collaborator / ApiState wiring.
    boot_overlay::apply(&mut cfg, &storage)
        .await
        .context("overlay DB-backed settings onto boot config")?;

    // The egress policy is one live cell for the whole process, seeded
    // from the webhooks row's `allow_private` and cloned — never
    // re-derived — into the adapter cache, the router's write boundary and the
    // indexer health loop. `PUT /api/webhooks-settings` stores into
    // it, so every one of those legs reads the new opt-in on its next read and
    // none of them can disagree with another.
    let egress = EgressPolicy::new(cfg.webhooks.allow_private);

    // API-key HMAC pepper: auto-generated as a 0600 sibling of cider.db
    // on first boot and read verbatim thereafter. An absent pepper with keys
    // already stored fails closed here rather than regenerating.
    let keys_exist = storage
        .api_keys()
        .any_exist()
        .await
        .context("check for existing api keys")?;
    let (pepper, pepper_source) =
        pepper::resolve_with_source(&cfg, keys_exist).context("resolve api-key pepper")?;
    let verifier = ApiKeyVerifier::try_from(pepper).context("build the api-key verifier")?;
    // Read-only secret posture for `GET /api/security-status`: a
    // successful resolve means a pepper is present; capture the source here (once,
    // at boot) so the endpoint never re-resolves and mislabels it `loaded`.
    let security_status = cider_api::SecurityStatus {
        api_key_pepper_present: true,
        api_key_pepper_source: pepper::source_label(pepper_source).to_owned(),
    };
    let events = EventHub::new();
    let restart = cider_api::RestartTrigger::new();
    // The `library.update` publish port the loops tell open pages through, over
    // the `/ws` hub: a broadcast sender, of which the router keeps its own clone.
    let loop_publisher: Arc<dyn cider_events::LibraryPublisher> =
        Arc::new(library_publisher::HubLibraryPublisher::new(events.clone()));

    // Webhook delivery bus, built from the enabled stored subscribers.
    // The dispatcher task is held for the process lifetime; dropping the
    // last bus handle winds it down on shutdown. It takes the live egress cell,
    // so every later rebuild reads the opt-in in force rather than this boot
    // value.
    let (event_bus, _dispatcher) =
        adapters::build_event_bus(&storage, cfg.webhooks.workers, &egress)
            .await
            .context("build webhook event bus")?;

    // App-scoped adapter cache: constructed once here and cloned into
    // every seam that builds a `SearchService` (the router, the
    // library collaborators, and the queue-poll loop) so live indexer /
    // download-client adapters are reused across calls instead of rebuilt per
    // operation.
    //
    // It also carries the egress policy into every one of those seams, so
    // the runtime dial of a stored download-client URL is guarded by the same
    // opt-in the API write boundary enforces, and the webhook bus, so an indexer
    // health flip any of them records is published.
    let adapter_cache = cider_search::AdapterCache::new(egress.clone(), Arc::clone(&event_bus));

    // The one Plex client: every bundle below and the watched-media
    // cleanup are handed it, so the process never holds a second one.
    let plex = adapters::build_plex(&cfg.plex, egress.clone())
        .map_err(|err| anyhow::anyhow!(err).context("build plex client"))?
        .map(Arc::new);
    // The one Jellyfin client, built only from the settings row the boot overlay
    // read and handed to every bundle below.
    let jellyfin = adapters::build_jellyfin(&cfg.jellyfin, egress.clone())
        .map_err(|err| anyhow::anyhow!(err).context("build jellyfin client"))?
        .map(Arc::new);

    // The one TMDB provider: the movie and TV bundles share it, its caches and
    // its rate limit. `None` when TMDB has no key.
    let tmdb = adapters::build_tmdb(&cfg.metadata.tmdb)
        .map_err(|err| anyhow::anyhow!(err).context("build TMDB provider"))?
        .map(Arc::new);

    // A file's length and fingerprint are read in a child copy of this binary,
    // never here.
    let program = std::env::current_exe()
        .inspect_err(|err| {
            tracing::warn!(
                error = %err,
                "ciderd's own path did not read, so until a restart every movie or episode download whose length must be known waits, and the library scan and the re-judge of recorded files compare no audio by fingerprint",
            );
        })
        .ok()
        .map(Program::new);

    let shared = SharedParts {
        storage,
        events: event_bus,
        adapter_cache,
        plex,
        jellyfin,
        adoptions: AdoptionLock::default(),
        program,
    };

    // `None` when Settings → Media servers sets no MusicBrainz contact: the music
    // surface then stays unwired and its routes / tools fail closed, mirroring
    // the movie / tv legs.
    let music_collaborators = match music::build_collaborators(&shared, &cfg) {
        Ok(Some(collaborators)) => Some(Arc::new(collaborators)),
        Ok(None) => {
            tracing::warn!("{MUSIC_DISABLED}");
            None
        }
        Err(err) => return Err(anyhow::anyhow!(err).context("build music collaborators")),
    };
    let collaborators = build_movie_collaborators(&shared, tmdb.as_ref());
    // The REST `cider_api::ArtistLibrary` port; the unsize coercion happens at
    // the typed binding (no `as` cast). `None` when no music-metadata provider is
    // configured, leaving the surface failing closed.
    let artist_library: Option<Arc<dyn cider_api::ArtistLibrary>> =
        music_collaborators.clone().map(|c| {
            let library: Arc<dyn cider_api::ArtistLibrary> = c;
            library
        });

    let movie_library: Option<Arc<dyn cider_api::MovieLibrary>> = collaborators.clone().map(|c| {
        let library: Arc<dyn cider_api::MovieLibrary> = c;
        library
    });

    let tv_collaborators = build_tv_collaborators(&shared, tmdb.as_ref());
    // The REST `cider_api::SeriesLibrary` port; the unsize coercion happens at
    // the typed binding (no `as` cast). `None` when no series-metadata provider
    // is configured, leaving the surface failing closed.
    let series_library: Option<Arc<dyn cider_api::SeriesLibrary>> =
        tv_collaborators.clone().map(|c| {
            let library: Arc<dyn cider_api::SeriesLibrary> = c;
            library
        });

    // The credential probes the metadata, Plex and Jellyfin settings routes run
    // before they store a row; a save that passes restarts cider.
    let probe: Arc<dyn cider_api::CredentialProbe> = Arc::new(credential_probe::Prober::new(
        cfg.clone(),
        shared.adapter_cache.clone(),
    ));

    // Request-orchestration collaborators: the composite port the
    // `/api/request/*` create + `/api/admin/requests*` decision routes build a
    // `RequestService` from. Wired over the same movie / TV bundles (so it shares
    // their metadata providers + library-add path) and the shared storage. A
    // missing bundle leaves that target kind failing closed.
    let request_collaborators = Arc::new(requests::RequestCollaborators::new(
        shared.storage.clone(),
        Arc::clone(&shared.events),
        collaborators.clone(),
        tv_collaborators.clone(),
        events.clone(),
    ));
    let removal_reconcile = Arc::clone(&request_collaborators);
    // The unsize coercion happens at the typed binding (no `as` cast).
    let request_api: Arc<dyn cider_api::RequestOps> = request_collaborators;
    let request_ops: Option<Arc<dyn cider_api::RequestOps>> = Some(request_api);

    // Browse-discovery port for the public `/api/request/browse/*` surface. Built
    // over the movie / TV bundles' metadata providers; the unsize coercion happens
    // at the typed binding (no `as` cast). A missing bundle answers that media
    // type's browse with a 503.
    let browse_provider: Option<Arc<dyn cider_api::BrowseProvider>> = {
        let bundle = Arc::new(requests::BrowseCollaborators::new(
            collaborators.as_ref().map(|movies| movies.tmdb()),
            tv_collaborators.as_ref().map(|tv| tv.series()),
        ));
        let provider: Arc<dyn cider_api::BrowseProvider> = bundle;
        Some(provider)
    };

    // The watched-media cleanup engine, one for the run-now REST route and the
    // daily loop, so the two never run at once (unconfigured Plex is a 409 on
    // run-now, an idle loop otherwise).
    let cleanup_engine = cleanup::CleanupEngine::new(
        shared.storage.clone(),
        Arc::clone(&shared.events),
        Arc::clone(&loop_publisher),
        shared.plex.clone(),
    );
    let cleanup_port: Arc<dyn cider_api::CleanupPort> = Arc::new(cleanup_engine.clone());

    // Artwork proxy: cache under the data dir (the DB file's parent). The
    // managed cider-http client (never raw reqwest) is built lazily on the first
    // cache miss inside the cache.
    let artwork = cider_api::ArtworkCache::new(cfg.data_dir());

    // Trusted-proxy / cookie-scheme trust surface, built and validated in
    // `load_config` and threaded in.
    warn_on_insecure_cookie_exposure(&cfg, &trust);

    // First-run library-scan pipeline: built before the router so
    // its confident-adopt collaborators back BOTH the review-adopt executor the
    // router wires and the background scan engine spawned below (one pipeline, two
    // trait objects).
    let scan_review_decisions = ReviewDecisionLock::default();
    let scan_pipeline = Arc::new(library_scan_pipeline::CiderScanPipeline::new(
        shared.storage.clone(),
        Arc::clone(&shared.events),
        Arc::clone(&loop_publisher),
        library_scan_pipeline::ScanCollaborators {
            movie: collaborators.clone(),
            tv: tv_collaborators.clone(),
            music: music_collaborators.clone(),
            fingerprints: shared.program.clone(),
        },
        shared.adoptions.clone(),
        scan_review_decisions.clone(),
    ));
    let scan_executor: Arc<dyn cider_api::ScanReviewExecutor> = scan_pipeline.clone();

    let (router, bootstrap_token) = cider_api::build_router(RouterDeps {
        storage: shared.storage.clone(),
        verifier,
        service_name: SERVICE_NAME,
        version: CRATE_VERSION,
        events: events.clone(),
        adapter_cache: shared.adapter_cache.clone(),
        movies: movie_library,
        cleanup: cleanup_port,
        scan_review_executor: scan_executor,
        scan_review_decisions,
        series: series_library,
        artists: artist_library,
        event_bus: Arc::clone(&shared.events),
        egress,
        trust,
        artwork,
        request_ops,
        browse: browse_provider,
        probe,
        security_status,
        restart: restart.clone(),
    });

    // Surface the one-time bootstrap token in the startup log so an
    // operator can retrieve it on a clean deploy, but only while the first-run
    // gate is open: once a credentialed admin exists the token is inert and
    // logging it would leak a useless secret into the journal. Emitted from the
    // ciderd target so the production default filter (ciderd=info) shows it.
    let admin_exists = shared
        .storage
        .users()
        .credentialed_admin_exists()
        .await
        .context("check first-run bootstrap gate")?;
    if !admin_exists {
        tracing::info!(
            bootstrap_token = %bootstrap_token,
            "Create your admin account in the browser with this setup token. It is logged until \
             an admin exists.",
        );
    }

    // The hard-link check runs at boot and again after every download-client or
    // root-folder write, for the life of the process. Advisory only, so it is
    // spawned rather than awaited.
    tokio::spawn(hardlink_probe::run(
        shared.storage.clone(),
        shared.adapter_cache.clone(),
        events.clone(),
    ));
    let scan_hub = events.clone();
    tokio::spawn(queue_poll::run(
        shared.storage.clone(),
        shared.adapter_cache.clone(),
        events,
    ));
    // Failed-download reconciliation loop: qBittorrent never signals a bad grab,
    // so an errored/stalled/vanished download would otherwise leave its grab stuck
    // `grabbed` forever, blocking re-search of its target (the no-double-grab gate
    // keys off an open grab). This loop retires those grabs — status → `failed`,
    // release blocklisted, per-child `Failed` history (none for a Soulseek peer's
    // fault), and the dead torrent + its partial files removed from the client.
    // It re-reads the `reconcile_settings` row each tick, so the cadence,
    // policy, and enabled flag all apply without a restart — always spawned, idle while the row is disabled, like the
    // cleanup loop. The write boundary rejects a zero interval.
    let search_wakes = SearchWakes::default();
    tokio::spawn(reconcile::run(
        shared.storage.clone(),
        shared.adapter_cache.clone(),
        search_wakes.clone(),
    ));
    // Orphan `.tmp` sweep: reclaims staged temp files an
    // interrupted or SIGKILLed import stranded under a library root. The loop's
    // first tick is the startup sweep; it then re-reads the sweep cadence and the
    // `.tmp` min-age from the `reconcile_settings` row each tick, so a
    // change applies without a restart. The per-root delete is guarded and
    // fail-closed inside `cleanup_orphan_tmps`, so an unmounted root (the music
    // root is a separate filesystem here) is skipped, never mistaken for a
    // directory full of orphans.
    tokio::spawn(orphan_sweep::run(shared.storage.clone()));
    // Library file-row reconciliation: retire `*_files` rows whose file was
    // deleted out-of-band so the media goes file-less and re-acquirable again. Its
    // own slow, guarded sweep loop, independent of the grab reconciler above.
    tokio::spawn(file_reconcile::run_file_reconcile_loop(
        shared.storage.clone(),
        Arc::clone(&loop_publisher),
    ));
    tokio::spawn(requests::run_removal_reconcile_loop(removal_reconcile));
    // Background indexer health re-probe, so a dead indexer is found without a
    // manual `/test`.
    tokio::spawn(indexer_health::run_health_reprobe_loop(
        shared.storage.clone(),
        shared.adapter_cache.clone(),
    ));
    // An slskd hung half way through a disconnect is asked to reconnect,
    // never restarted.
    tokio::spawn(soulseek_reconnect::run(
        shared.storage.clone(),
        shared.adapter_cache.clone(),
    ));
    // The watched-media cleanup loop is DB-driven, not a fixed-interval
    // job: it re-reads the `cleanup_settings` row every poll so a policy or
    // cadence change applies without a restart, and stays idle until enabled.
    tokio::spawn(cleanup::run_cleanup_loop(cleanup_engine));
    // First-run library scan: the walk → parse → match → adopt
    // engine, spawned like the other DB-driven background loops and idle until an
    // operator starts a scan. Wired even when some providers are unconfigured —
    // those media types route their units to review as no-match rather than
    // silently skipping, so a misconfiguration stays visible. Built before the
    // acquisition-loop blocks below consume the collaborator bundles.
    {
        let scan_seam: Arc<dyn library_scan::ScanPipeline> = scan_pipeline.clone();
        let scan_engine = Arc::new(library_scan::LibraryScanEngine::new(
            shared.storage.clone(),
            scan_hub,
            scan_seam,
        ));
        tokio::spawn(library_scan::run_library_scan_loop(scan_engine));
        tokio::spawn(library_scan_pipeline::run_review_rejudge(
            Arc::clone(&scan_pipeline),
            shared.plex.clone(),
        ));
    }
    // The boot re-file moves each grabbed episode file onto the episode its
    // release's title names; shutdown waits for it up to the drain deadline,
    // so a stop rarely falls between the record of its moves and their renames.
    let refile = tv_collaborators.as_ref().map(|tv| {
        let storage = shared.storage.clone();
        let notifiers = tv.notifiers().to_vec();
        let adoptions = shared.adoptions.clone();
        tokio::spawn(async move {
            cider_import::tv::refile::run(&storage, &notifiers, &adoptions, Timestamp::now()).await;
        })
    });
    // Awaited at shutdown, as the re-file is, so a stop rarely falls between
    // the record of its moves and their unlinks.
    let (splitting, split_done) = tokio::sync::oneshot::channel::<()>();
    let split = music_collaborators.as_ref().map(|music| {
        let storage = shared.storage.clone();
        let notifiers = music.notifiers().to_vec();
        let adoptions = shared.adoptions.clone();
        tokio::spawn(async move {
            // Dropped however the split ends, which starts the recording below.
            let _splitting = splitting;
            cider_import::music::folder_split::run(
                &storage,
                &notifiers,
                &adoptions,
                Timestamp::now(),
            )
            .await;
        })
    });
    // The split first, so a file is judged in the folder it ends in; the
    // re-judge of recorded files next, so a file lying unrecorded may take a
    // track it emptied. Awaited at shutdown like the split, and told of the
    // stop, after which it starts nothing.
    let boot_stopping = Arc::new(AtomicBool::new(false));
    let recording = music_collaborators.as_ref().map(|music| {
        let music = Arc::clone(music);
        let library = Arc::clone(&loop_publisher);
        let program = shared.program.clone();
        let stopping = Arc::clone(&boot_stopping);
        tokio::spawn(async move {
            split_done.await.ok();
            music
                .rejudge_recorded_files(
                    library.as_ref(),
                    program.as_ref(),
                    &stopping,
                    Timestamp::now(),
                )
                .await;
            music
                .record_unrecorded_files(library.as_ref(), Timestamp::now())
                .await;
        })
    });
    // Each acquisition loop below re-reads its cadence (and per-tick window) from
    // the `webhooks_settings` row every cycle, so an
    // import-poll / RSS-sync / re-search / episode-sync change applies without a
    // restart.
    //
    // A leg with no bundle here gets its loops when a metadata save restarts
    // cider.
    if let Some(collaborators) = &collaborators {
        library_loops::start_movie(collaborators, &loop_publisher, &search_wakes);
    }
    if let Some(tv_collaborators) = &tv_collaborators {
        library_loops::start_tv(tv_collaborators, &loop_publisher, &search_wakes);
    }
    if let Some(music_collaborators) = &music_collaborators {
        library_loops::start_music(music_collaborators, &loop_publisher, &search_wakes);
    }
    let listener = tokio::net::TcpListener::bind(cfg.server.bind_address())
        .await
        .with_context(|| format!("bind {}", cfg.server.bind_address()))?;
    tracing::info!(addr = %cfg.server.bind_address(), "listening");
    let stop = serve_until_stopped(
        listener,
        router,
        restart,
        cfg.server.shutdown_timeout(),
        &boot_stopping,
    )
    .await?;

    if let Some(refile) = refile {
        finish_boot_pass(refile, "episode re-file", stop.deadline).await;
    }
    if let Some(split) = split {
        finish_boot_pass(split, "album folder split", stop.deadline).await;
    }
    if let Some(recording) = recording {
        finish_boot_pass(
            recording,
            "re-judge of recorded and recording of unrecorded album files",
            stop.deadline,
        )
        .await;
    }
    shared.storage.close().await;
    tracing::info!("ciderd stopped");
    Ok(stop)
}

async fn serve_until_stopped(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    restart: cider_api::RestartTrigger,
    bound: Duration,
    boot_passes_stopping: &AtomicBool,
) -> Result<Stop> {
    let stopped = Arc::new(AtomicBool::new(false));
    let drain = Arc::new(tokio::sync::Notify::new());
    let shutdown = {
        let drain = Arc::clone(&drain);
        async move { drain.notified().await }
    };
    let mut server = tokio::spawn(
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown)
        .into_future(),
    );
    shutdown_or_restart(restart, Arc::clone(&stopped)).await;
    boot_passes_stopping.store(true, Ordering::Release);
    let deadline = Instant::now() + bound;
    drain.notify_one();
    match tokio::time::timeout_at(deadline.into(), &mut server).await {
        Ok(joined) => joined
            .context("join the server task")?
            .context("axum serve")?,
        Err(elapsed) => {
            server.abort();
            tracing::warn!(
                bound_secs = bound.as_secs(),
                %elapsed,
                "connections still open at the shutdown deadline were cut",
            );
        }
    }
    let exit = if stopped.load(Ordering::Acquire) {
        Exit::Stopped
    } else {
        Exit::Restart
    };
    Ok(Stop { exit, deadline })
}

async fn finish_boot_pass(pass: tokio::task::JoinHandle<()>, label: &str, deadline: Instant) {
    if !pass.is_finished() {
        tracing::info!(pass = label, "waiting for a boot pass to finish");
    }
    match tokio::time::timeout_at(deadline.into(), pass).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::error!(pass = label, error = %err, "a boot pass task failed"),
        Err(_elapsed) => {
            tracing::warn!(
                pass = label,
                "a boot pass was still running at the shutdown deadline"
            );
        }
    }
}

// `None` when TMDB has no key: the movie surface then stays unwired and its
// routes / tools fail closed.
fn build_movie_collaborators(
    shared: &SharedParts,
    tmdb: Option<&Arc<TmdbProvider>>,
) -> Option<Arc<MovieCollaborators>> {
    tmdb.map_or_else(
        || {
            tracing::warn!("{MOVIES_DISABLED}");
            None
        },
        |tmdb| {
            let collaborators = MovieCollaborators::build(shared, Arc::clone(tmdb));
            tracing::info!("movie library configured");
            Some(Arc::new(collaborators))
        },
    )
}

// `None` when TMDB, the series provider too, has no key.
fn build_tv_collaborators(
    shared: &SharedParts,
    tmdb: Option<&Arc<TmdbProvider>>,
) -> Option<Arc<TvCollaborators>> {
    tmdb.map_or_else(
        || {
            tracing::warn!("{SERIES_DISABLED}");
            None
        },
        |tmdb| {
            let collaborators = TvCollaborators::build(shared, Arc::<TmdbProvider>::clone(tmdb));
            tracing::info!("tv library + import + rss sync configured");
            Some(Arc::new(collaborators))
        },
    )
}

// Detection reflects whether the SPA is *actually* embedded, not which feature flag enabled it.
fn warn_if_release_without_spa() {
    if !cfg!(debug_assertions) && !cider_api::spa_embedded() {
        tracing::warn!("{}", WARNING_NO_WEB_EMBEDDED);
    }
}

// Reads the file itself, not `serve`'s parsed `CiderdConfig`, whose
// `#[serde(default)]` scalars cannot tell a present key from a defaulted one.
// An absent file warns nothing, and neither does one whose legacy blocks do not
// parse as `LegacyDomains` (a mistyped value in an ignored block): no warning
// below is worth failing a boot over.
fn warn_on_stale_legacy_config(config_path: &std::path::Path) {
    if !config_path.exists() {
        return;
    }
    let Ok(probe) = load_toml::<config::LegacyDomains>(config_path) else {
        return;
    };
    let stale = config::stale_legacy_domains(&probe);
    if !stale.is_empty() {
        let domains = stale.join(", ");
        tracing::warn!(
            stale_domains = %domains,
            config = %config_path.display(),
            "legacy ciderd.toml still carries settings for DB-backed config domains ({domains}); \
             these sections are PARSED BUT IGNORED — their live values come from the settings rows \
             (edited in the Settings UI). Enter the values there once, then remove the stale \
             sections from the TOML.",
        );
    }
    if config::legacy_cutover_present(&probe) {
        tracing::warn!(
            config = %config_path.display(),
            "legacy ciderd.toml still carries a [cutover] block, which nothing reads, so this \
             section is PARSED BUT IGNORED — remove it from the TOML.",
        );
    }
    if config::legacy_calendar_present(&probe) {
        tracing::warn!(
            config = %config_path.display(),
            "legacy ciderd.toml still carries a [calendar] block; calendar-feed links take no \
             default expiry, so this section is PARSED BUT IGNORED — remove it from the TOML.",
        );
    }
    if config::legacy_auth_key_present(&probe) {
        tracing::warn!(
            config = %config_path.display(),
            "legacy ciderd.toml still sets [auth] api_key_hmac_key; api keys are signed only by \
             the api_key_pepper file in the data dir, so this key is PARSED BUT IGNORED — remove \
             it from the TOML.",
        );
    }
    if config::legacy_tvdb_present(&probe) {
        tracing::warn!(
            config = %config_path.display(),
            "legacy ciderd.toml still carries a [metadata.tvdb] block; TVDB is no longer a \
             metadata provider, so this section and any API key in it are PARSED BUT IGNORED — \
             remove it from the TOML.",
        );
    }
}

// `cookie_secure = auto` with an empty `trusted_proxies` is the exposed shape regardless of bind: the bind type only tailors the operator remedy.
#[derive(Debug, PartialEq, Eq)]
enum CookieExposure {
    // Bound loopback-only: forwarded scheme/client headers are ignored until the proxy peer is trusted.
    Loopback,
    NonLoopback,
}

// Returns `None` when `cookie_secure` is pinned or a trusted proxy is configured, since forwarded scheme then drives the `Secure` decision.
fn classify_cookie_exposure(cfg: &CiderdConfig, trust: &TrustConfig) -> Option<CookieExposure> {
    if trust.cookie_secure() != CookieSecureMode::Auto || !trust.trusted_proxies().is_empty() {
        return None;
    }
    let host = cfg.server.host.as_str();
    let loopback_only =
        host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    Some(if loopback_only {
        CookieExposure::Loopback
    } else {
        CookieExposure::NonLoopback
    })
}

// With `cookie_secure = auto` and no trusted proxies, cookies land without the `Secure` attribute and the login throttle degrades.
fn warn_on_insecure_cookie_exposure(cfg: &CiderdConfig, trust: &TrustConfig) {
    match classify_cookie_exposure(cfg, trust) {
        Some(CookieExposure::Loopback) => tracing::warn!(
            host = %cfg.server.host,
            "serving on a loopback address with cookie_secure=auto and no trusted_proxies: if a \
             reverse proxy fronts this bind, its forwarded scheme/client headers are now IGNORED \
             until the proxy's peer address is added to trusted_proxies (or --trusted-proxy) — auth \
             cookies will be set WITHOUT the Secure attribute and login throttling degrades to \
             per-proxy.",
        ),
        Some(CookieExposure::NonLoopback) => tracing::warn!(
            host = %cfg.server.host,
            "serving on a non-loopback address with cookie_secure=auto and no trusted_proxies: auth \
             cookies will be set WITHOUT the Secure attribute, and per-client login throttling \
             degrades to per-peer (every client behind one hop shares a single throttle bucket). For \
             an https deployment, front ciderd with a reverse proxy that sets X-Forwarded-Proto and \
             add that proxy's address to trusted_proxies.",
        ),
        None => {}
    }
}

impl Cli {
    fn load_config(&self) -> Result<(CiderdConfig, TrustConfig)> {
        let mut cfg: CiderdConfig = if self.config.exists() {
            load_toml(&self.config)
                .with_context(|| format!("load config {}", self.config.display()))?
        } else {
            tracing::info!(
                path = %self.config.display(),
                "no config file; falling back to defaults + flags",
            );
            CiderdConfig::default()
        };
        if let Some(host) = self.host.as_deref() {
            host.clone_into(&mut cfg.server.host);
        }
        if let Some(port) = self.port {
            cfg.server.port = port;
        }
        // `--data-dir` sets `storage.path` to `<data-dir>/cider.db`, winning over
        // a TOML `[storage] path`. This runs
        // before `Storage::open` and `pepper::resolve`, both of which anchor
        // `instance_key` and the pepper to `storage.path.parent()` — so the DB and
        // both secret files always colocate under the resolved data dir.
        if let Some(dir) = self.data_dir.as_deref() {
            cfg.storage.path = dir.join(cider_storage::DB_FILE_NAME);
        }
        // A non-empty `--trusted-proxy` list replaces the TOML list wholesale; an
        // empty CLI list leaves the TOML value untouched (zero-TOML parity: the
        // whole trust surface is configurable from the command line alone).
        if !self.trusted_proxy.is_empty() {
            cfg.server.trusted_proxies.clone_from(&self.trusted_proxy);
        }
        if let Some(mode) = self.cookie_secure {
            cfg.server.cookie_secure = mode;
        }
        // Build the trust surface once, eagerly: a bad `trusted_proxies` value is
        // a visible startup error here rather than a silently-dropped prefix at
        // request time, and the validated config threads into `serve` unre-parsed.
        let trust = TrustConfig::new(cfg.server.trusted_proxies.clone(), cfg.server.cookie_secure)
            .map_err(anyhow::Error::new)
            .context("invalid [server] trusted_proxies entry")?;
        Ok((cfg, trust))
    }
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod boot_clients_test {
    use std::sync::Arc;

    use cider_common::config::SecretString;
    use cider_common::settings_validation::EgressPolicy;
    use cider_download::DownloadClientKind;
    use cider_mediaserver::LibraryNotifier;
    use cider_storage::test_util::{TestStorage, storage};
    use futures_util::FutureExt as _;

    use crate::acquire::import_loop::ImportLeg;
    use crate::acquire::shared::test::seed_client;
    use crate::acquire::test_support::quiet_bus;
    use crate::acquire::{EnabledClient, enabled_download_clients};
    use crate::adapters;
    use crate::config::{CiderdConfig, JellyfinBlock, PlexBlock};
    use crate::movies::MovieCollaborators;
    use crate::music::{self, MusicCollaborators};
    use crate::shared_parts::SharedParts;
    use crate::tv::TvCollaborators;

    struct Bundles {
        movie: Arc<MovieCollaborators>,
        tv: Arc<TvCollaborators>,
        music: Arc<MusicCollaborators>,
    }

    impl Bundles {
        // As the composition root wires them once every provider is configured.
        fn over(shared: &SharedParts) -> Self {
            let mut config = CiderdConfig::default();
            config.metadata.tmdb.api_key = Some(SecretString::new("key".to_owned()));
            config.metadata.music.user_agent = Some("cider/0.1.0 (you@example.com)".to_owned());
            let tmdb = adapters::build_tmdb(&config.metadata.tmdb)
                .expect("the TMDB block builds")
                .map(Arc::new);
            Self {
                movie: super::build_movie_collaborators(shared, tmdb.as_ref())
                    .expect("a TMDB provider wires the movie bundle"),
                tv: super::build_tv_collaborators(shared, tmdb.as_ref())
                    .expect("a TMDB provider wires the TV bundle"),
                music: music::build_collaborators(shared, &config)
                    .expect("build the music bundle")
                    .map(Arc::new)
                    .expect("a User-Agent-configured config wires the music bundle"),
            }
        }
    }

    // Two locks would let two settles judge the same copies at once.
    #[tokio::test]
    async fn every_bundle_takes_its_turn_on_the_one_adoption_lock() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let shared = SharedParts::for_tests(storage, Arc::new(quiet_bus().0));
        let bundles = Bundles::over(&shared);
        let locks = [
            ("movie", bundles.movie.adoptions().clone()),
            ("tv", bundles.tv.adoptions().clone()),
            ("music", bundles.music.adoptions()),
        ];

        let turn = shared.adoptions.turn().await;
        for (leg, lock) in &locks {
            assert!(
                lock.turn().now_or_never().is_none(),
                "the {leg} bundle waits while the shared turn is taken",
            );
        }
        drop(turn);
        for (leg, lock) in &locks {
            assert!(
                lock.turn().now_or_never().is_some(),
                "the {leg} bundle gets its turn once the shared one is given back",
            );
        }
        shared.storage.close().await;
    }

    // The cache holds the live clients with their sessions and the Soulseek
    // search budget, so a second one would sign in twice and spend it twice.
    #[tokio::test]
    async fn every_bundle_reaches_a_download_client_through_the_one_adapter_cache() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            "https://qbit.example",
        )
        .await;
        let shared = SharedParts::for_tests(storage, Arc::new(quiet_bus().0));
        let bundles = Bundles::over(&shared);

        let cached = enabled_download_clients(&shared.storage, &shared.adapter_cache)
            .await
            .expect("the shared cache's clients");
        let [cached] = cached.as_slice() else {
            panic!("one client is enabled, got {}", cached.len());
        };
        for (leg, clients) in [
            ("movie", ImportLeg::clients(&bundles.movie).await),
            ("tv", ImportLeg::clients(&bundles.tv).await),
            ("music", ImportLeg::clients(&bundles.music).await),
        ] {
            let clients = clients.expect("the bundle's clients");
            assert!(
                matches!(
                    clients.as_slice(),
                    [EnabledClient { client, .. }] if Arc::ptr_eq(client, &cached.client)
                ),
                "the {leg} bundle reuses the client the shared cache built",
            );
        }
        shared.storage.close().await;
    }

    // The composition root builds one Plex and one Jellyfin client and hands
    // them to every bundle, so each bundle refreshes through those very
    // clients, Plex first, never a second pair built beside them.
    #[tokio::test]
    async fn every_bundle_serves_the_one_boot_plex_and_jellyfin_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let plex = adapters::build_plex(
            &PlexBlock {
                url: Some("http://127.0.0.1:1".to_owned()),
                token: Some(SecretString::new("plex-token".to_owned())),
                ..PlexBlock::default()
            },
            EgressPolicy::new(true),
        )
        .expect("the Plex block builds")
        .map(Arc::new);
        let jellyfin = adapters::build_jellyfin(
            &JellyfinBlock {
                url: Some("http://127.0.0.1:1".to_owned()),
                api_key: Some(SecretString::new("jellyfin-key".to_owned())),
            },
            EgressPolicy::new(true),
        )
        .expect("the Jellyfin block builds")
        .map(Arc::new);

        let shared = SharedParts {
            plex: plex.clone(),
            jellyfin: jellyfin.clone(),
            ..SharedParts::for_tests(storage, Arc::new(quiet_bus().0))
        };
        let bundles = Bundles::over(&shared);

        let plex: Arc<dyn LibraryNotifier> = plex.expect("a Plex client");
        let jellyfin: Arc<dyn LibraryNotifier> = jellyfin.expect("a Jellyfin client");
        for (leg, served) in [
            ("movie", bundles.movie.notifiers()),
            ("tv", bundles.tv.notifiers()),
            ("music", bundles.music.notifiers()),
        ] {
            assert!(
                matches!(
                    served,
                    [first, second] if Arc::ptr_eq(first, &plex) && Arc::ptr_eq(second, &jellyfin)
                ),
                "the {leg} bundle serves the boot Plex client, then the boot Jellyfin client",
            );
        }
        shared.storage.close().await;
    }

    #[tokio::test]
    async fn the_movie_and_tv_bundles_share_one_tmdb_provider() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let shared = SharedParts::for_tests(storage, Arc::new(quiet_bus().0));
        let bundles = Bundles::over(&shared);

        assert_eq!(
            Arc::as_ptr(&bundles.movie.tmdb()).cast::<()>(),
            Arc::as_ptr(&bundles.tv.series()).cast::<()>(),
            "both bundles hold the one provider",
        );
        shared.storage.close().await;
    }
}

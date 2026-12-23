//! `ciderd apikey` — operator-facing API-key provisioning.
//!
//! Only the HMAC fingerprint and the
//! lookup prefix are persisted; the plaintext is printed once and never stored
//! or logged.

use clap::{Args, Subcommand};
use jiff::Timestamp;
use zeroize::Zeroizing;

use cider_common::auth::api_key::GeneratedApiKey;
use cider_common::auth::pepper::PepperError;
use cider_core::Role;
use cider_storage::{ApiKeyRecord, KEY_OWNER_PASSWORD_HASH, Storage, StorageError, UserRecord};

use crate::config::CiderdConfig;

const OWNER_USERNAME: &str = "apikey-admin";

/// `ciderd apikey <subcommand>` — provision and inspect API keys.
#[derive(Debug, Args)]
pub struct ApiKeyCommand {
    #[command(subcommand)]
    action: ApiKeyAction,
}

/// The `apikey` subcommands.
#[derive(Debug, Subcommand)]
enum ApiKeyAction {
    /// Mint a new API key and print its plaintext exactly once.
    Create(CreateArgs),
    /// List the keys of `apikey-admin`, the account this command mints for
    /// (id, name, prefix, created) — never the secret or its hash.
    List,
}

/// Arguments for `apikey create`.
#[derive(Debug, Args)]
struct CreateArgs {
    /// Operator-chosen label for the key (shown by `apikey list`).
    #[arg(long)]
    name: String,
}

/// A typed failure of an `apikey` subcommand: its text names the step that
/// failed, its source is that step's own error.
#[derive(Debug, thiserror::Error)]
pub enum ApiKeyError {
    #[error("open or migrate the database")]
    OpenDatabase(#[source] StorageError),
    #[error("check for existing api keys")]
    CheckForKeys(#[source] StorageError),
    /// An I/O error, an empty pepper file, or an absent pepper guarded by
    /// existing keys.
    #[error("resolve api-key pepper")]
    ResolvePepper(#[source] PepperError),
    #[error("read the api-key owner account")]
    ReadOwner(#[source] StorageError),
    #[error("create the api-key owner account")]
    CreateOwner(#[source] StorageError),
    #[error("store the new api key")]
    CreateKey(#[source] StorageError),
    #[error("list the api keys")]
    ListKeys(#[source] StorageError),
}

impl ApiKeyCommand {
    /// Run the requested `apikey` subcommand against the database and HMAC key
    /// resolved from `cfg`.
    ///
    /// # Errors
    /// Returns [`ApiKeyError`] when the pepper cannot be resolved (`create`), or
    /// a storage call fails: opening or migrating the database, or a read or
    /// write on it.
    pub async fn run(self, cfg: &CiderdConfig) -> Result<(), ApiKeyError> {
        match self.action {
            ApiKeyAction::Create(args) => create(cfg, &args).await,
            ApiKeyAction::List => list(cfg).await,
        }
    }
}

struct MintedKey {
    record: ApiKeyRecord,
    plaintext: Zeroizing<String>,
}

async fn create(cfg: &CiderdConfig, args: &CreateArgs) -> Result<(), ApiKeyError> {
    let minted = mint(cfg, args).await?;
    print_created(
        &minted.record.name,
        minted.record.prefix.as_str(),
        &minted.plaintext,
    );
    Ok(())
}

// Separated from `create` so the persistence path is testable without going through stdout.
async fn mint(cfg: &CiderdConfig, args: &CreateArgs) -> Result<MintedKey, ApiKeyError> {
    let storage = open_storage(cfg).await?;
    // Resolve the same file-backed pepper the server signs under: generated
    // on first mint, or reused if already present.
    let keys_exist = storage
        .api_keys()
        .any_exist()
        .await
        .map_err(ApiKeyError::CheckForKeys)?;
    let pepper = crate::pepper::resolve(cfg, keys_exist).map_err(ApiKeyError::ResolvePepper)?;
    let generated = GeneratedApiKey::mint(&pepper);
    let now = Timestamp::now().as_second();
    let owner = provision_owner(&storage, now).await?;
    let record = storage
        .api_keys()
        .create(
            owner.id,
            &args.name,
            &generated.key_hash,
            &generated.prefix,
            now,
        )
        .await
        .map_err(ApiKeyError::CreateKey)?;
    storage.close().await;
    Ok(MintedKey {
        record,
        plaintext: generated.plaintext,
    })
}

async fn list(cfg: &CiderdConfig) -> Result<(), ApiKeyError> {
    let storage = open_storage(cfg).await?;
    let rows = collect_rows(&storage).await?;
    storage.close().await;
    print_list(&rows);
    Ok(())
}

// The hash is dropped here and never printed or logged.
async fn collect_rows(storage: &Storage) -> Result<Vec<KeyListRow>, ApiKeyError> {
    let owner = storage
        .users()
        .by_username(OWNER_USERNAME)
        .await
        .map_err(ApiKeyError::ReadOwner)?;
    let keys = match owner {
        Some(owner) => storage
            .api_keys()
            .list_for_user(owner.id)
            .await
            .map_err(ApiKeyError::ListKeys)?,
        None => Vec::new(),
    };
    Ok(keys
        .into_iter()
        .map(|key| KeyListRow {
            id: key.id,
            name: key.name,
            prefix: key.prefix,
            created_at: key.created_at,
        })
        .collect())
}

async fn open_storage(cfg: &CiderdConfig) -> Result<Storage, ApiKeyError> {
    Storage::open(&cfg.storage.path)
        .await
        .map_err(ApiKeyError::OpenDatabase)
}

async fn provision_owner(storage: &Storage, now: i64) -> Result<UserRecord, ApiKeyError> {
    let existing = storage
        .users()
        .by_username(OWNER_USERNAME)
        .await
        .map_err(ApiKeyError::ReadOwner)?;
    match existing {
        Some(user) => Ok(user),
        None => storage
            .users()
            .create(OWNER_USERNAME, KEY_OWNER_PASSWORD_HASH, Role::Admin, now)
            .await
            .map_err(ApiKeyError::CreateOwner),
    }
}

// The plaintext goes to stdout only — never the tracing log — so it does not land in journald.
fn print_created(name: &str, prefix: &str, plaintext: &str) {
    println!("API key created.");
    println!("  name:   {name}");
    println!("  prefix: {prefix}");
    println!();
    println!("  {plaintext}");
    println!();
    println!("Store this key now — it will NOT be shown again (only its hash is kept).");
    println!("Present it as `X-API-Key: <key>` or `Authorization: Bearer <key>`.");
}

#[derive(Debug)]
struct KeyListRow {
    id: i64,
    name: String,
    prefix: String,
    // Creation time, Unix seconds.
    created_at: i64,
}

fn print_list(rows: &[KeyListRow]) {
    const ID_WIDTH: usize = 6;
    const NAME_WIDTH: usize = 24;
    const PREFIX_WIDTH: usize = 10;
    if rows.is_empty() {
        println!("No API keys. Create one with `ciderd apikey create --name <label>`.");
        return;
    }
    println!(
        "{:<ID_WIDTH$}  {:<NAME_WIDTH$}  {:<PREFIX_WIDTH$}  CREATED",
        "ID", "NAME", "PREFIX",
    );
    for row in rows {
        println!(
            "{:<ID_WIDTH$}  {:<NAME_WIDTH$}  {:<PREFIX_WIDTH$}  {}",
            row.id, row.name, row.prefix, row.created_at,
        );
    }
}

#[cfg(test)]
mod test;

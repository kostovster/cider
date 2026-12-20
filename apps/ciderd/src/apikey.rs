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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::error::Error as _;

    use cider_common::auth::api_key::lookup_prefix;
    use cider_common::auth::pepper::PepperError;
    use cider_core::Role;
    use cider_storage::test_util::seed_at;
    use cider_storage::{Storage, StorageError};
    use jiff::Timestamp;
    use tempfile::TempDir;

    use super::{
        ApiKeyError, CreateArgs, KEY_OWNER_PASSWORD_HASH, OWNER_USERNAME, collect_rows, mint,
    };
    use crate::config::CiderdConfig;

    const HMAC_KEY: &str = "apikey-test-hmac-key-material";

    type StorageStep = fn(StorageError) -> ApiKeyError;

    // The `TempDir` must outlive the
    // config: the DB file lives in it.
    fn config_with(dir: &TempDir, hmac: &str) -> CiderdConfig {
        let mut cfg = CiderdConfig::default();
        cfg.storage.path = dir.path().join("cider.db");
        if !hmac.is_empty() {
            std::fs::write(dir.path().join("api_key_pepper"), hmac).expect("write the pepper");
        }
        cfg
    }

    fn create_args(name: &str) -> CreateArgs {
        CreateArgs {
            name: name.to_owned(),
        }
    }

    async fn authenticates(storage: &Storage, hmac: &[u8], presented: &str) -> bool {
        storage
            .api_keys()
            .verify(presented, hmac, Timestamp::now().as_second())
            .await
            .expect("verify")
            .is_some()
    }

    #[tokio::test]
    async fn minted_plaintext_authenticates_and_tampered_is_rejected() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = config_with(&dir, HMAC_KEY);
        seed_at(&cfg.storage.path);
        let minted = mint(&cfg, &create_args("ci")).await.expect("mint");

        let storage = Storage::open(&cfg.storage.path).await.expect("reopen");
        assert!(
            authenticates(&storage, HMAC_KEY.as_bytes(), &minted.plaintext).await,
            "minted plaintext must verify through the middleware credential path",
        );
        assert!(
            !authenticates(&storage, HMAC_KEY.as_bytes(), "ck_not-the-real-key-000000").await,
            "a wrong key must be rejected",
        );
        let tampered = format!("{}x", minted.plaintext.as_str());
        assert!(
            !authenticates(&storage, HMAC_KEY.as_bytes(), &tampered).await,
            "a one-char-tampered key must be rejected",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn minted_key_fails_under_a_different_hmac_key() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = config_with(&dir, HMAC_KEY);
        seed_at(&cfg.storage.path);
        let minted = mint(&cfg, &create_args("ci")).await.expect("mint");

        let storage = Storage::open(&cfg.storage.path).await.expect("reopen");
        assert!(
            !authenticates(
                &storage,
                b"a-completely-different-server-key",
                &minted.plaintext
            )
            .await,
            "a key minted under one HMAC must not verify under another",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn every_key_is_owned_by_the_admin_key_owner_and_passes_the_boot_preflight() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = config_with(&dir, HMAC_KEY);
        seed_at(&cfg.storage.path);

        let first = mint(&cfg, &create_args("first"))
            .await
            .expect("the first mint succeeds");
        let second = mint(&cfg, &create_args("second"))
            .await
            .expect("the second mint succeeds");

        let storage = Storage::open(&cfg.storage.path).await.expect("reopen");
        let owner = storage
            .users()
            .by_username(OWNER_USERNAME)
            .await
            .expect("by_username")
            .expect("the key owner exists");
        let preflight = cider_storage::migrate::preflight_api_keys_admin_only(storage.pool())
            .await
            .map_err(|error| error.to_string());
        storage.close().await;
        assert_eq!(
            (Role::Admin, owner.id, owner.id, Ok(())),
            (
                owner.role,
                first.record.user_id,
                second.record.user_id,
                preflight,
            ),
            "both keys belong to the one admin owner, so the next start's preflight passes",
        );
    }

    #[tokio::test]
    async fn stored_record_holds_only_the_hash_never_the_plaintext() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = config_with(&dir, HMAC_KEY);
        seed_at(&cfg.storage.path);
        let minted = mint(&cfg, &create_args("ci")).await.expect("mint");

        let plaintext = minted.plaintext.to_string();
        assert_ne!(
            plaintext, minted.record.key_hash,
            "stored hash must not equal the plaintext",
        );
        assert!(
            !minted.record.key_hash.contains(plaintext.as_str()),
            "stored hash must not contain the plaintext",
        );
        // The stored prefix is the non-secret lookup fragment, not the secret.
        assert_eq!(
            lookup_prefix(&plaintext),
            Some(minted.record.prefix.clone())
        );
        storage_assert_no_plaintext_column(&cfg, &plaintext).await;
    }

    async fn storage_assert_no_plaintext_column(cfg: &CiderdConfig, plaintext: &str) {
        let storage = Storage::open(&cfg.storage.path).await.expect("reopen");
        let candidates = storage
            .api_keys()
            .by_prefix(&lookup_prefix(plaintext).expect("prefix"))
            .await
            .expect("by_prefix");
        assert_eq!(1, candidates.len(), "exactly one row for the fresh prefix");
        let stored = &candidates[0];
        assert_ne!(plaintext, stored.key_hash);
        assert_ne!(plaintext, stored.prefix);
        storage.close().await;
    }

    #[tokio::test]
    async fn fresh_db_path_works_and_a_second_create_is_a_distinct_working_key() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = config_with(&dir, HMAC_KEY);
        assert!(
            !cfg.storage.path.exists(),
            "DB must not exist before the first create",
        );

        let first = mint(&cfg, &create_args("first"))
            .await
            .expect("first mint on a fresh DB");
        let second = mint(&cfg, &create_args("second"))
            .await
            .expect("second mint");

        assert_ne!(
            first.plaintext.as_str(),
            second.plaintext.as_str(),
            "two mints must produce distinct plaintexts",
        );
        assert_ne!(first.record.id, second.record.id);

        let storage = Storage::open(&cfg.storage.path).await.expect("reopen");
        assert!(
            authenticates(&storage, HMAC_KEY.as_bytes(), &first.plaintext).await,
            "first key still works after a second mint",
        );
        assert!(
            authenticates(&storage, HMAC_KEY.as_bytes(), &second.plaintext).await,
            "second key works",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn create_with_no_pepper_file_generates_one() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = config_with(&dir, "");
        seed_at(&cfg.storage.path);
        let minted = mint(&cfg, &create_args("ci"))
            .await
            .expect("a mint with no pepper file generates one");

        let pepper_path = dir.path().join("api_key_pepper");
        assert!(pepper_path.exists(), "the pepper file must be generated");
        let pepper = std::fs::read(&pepper_path).expect("read pepper");

        let storage = Storage::open(&cfg.storage.path).await.expect("reopen");
        assert!(
            authenticates(&storage, &pepper, &minted.plaintext).await,
            "the minted key must verify under the generated pepper",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_absent_pepper_with_keys_fails_closed_whatever_the_toml() {
        let dir = TempDir::new().expect("tempdir");
        let pepper_path = dir.path().join("api_key_pepper");
        let mut cfg: CiderdConfig =
            toml::from_str(&format!("[auth]\napi_key_hmac_key = \"{HMAC_KEY}\"\n"))
                .expect("an [auth] block parses");
        cfg.storage.path = dir.path().join("cider.db");
        seed_at(&cfg.storage.path);
        std::fs::write(&pepper_path, HMAC_KEY).expect("write the pepper");
        mint(&cfg, &create_args("first")).await.expect("first mint");
        std::fs::remove_file(&pepper_path).expect("rm pepper");

        let refused = mint(&cfg, &create_args("second")).await;

        assert!(
            matches!(refused, Err(ApiKeyError::ResolvePepper(_))) && !pepper_path.exists(),
            "with a key stored and no pepper file, a TOML signing key is never written in \
             its place",
        );
    }

    #[tokio::test]
    async fn list_rows_name_every_key_and_no_secret_material() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = config_with(&dir, HMAC_KEY);
        seed_at(&cfg.storage.path);
        let alpha = mint(&cfg, &create_args("alpha"))
            .await
            .expect("the alpha mint succeeds");
        let beta = mint(&cfg, &create_args("beta"))
            .await
            .expect("the beta mint succeeds");

        let storage = Storage::open(&cfg.storage.path).await.expect("reopen");
        let rows = collect_rows(&storage).await.expect("collect rows");
        storage.close().await;

        assert_eq!(
            vec![
                ("alpha", alpha.record.prefix.as_str()),
                ("beta", beta.record.prefix.as_str()),
            ],
            rows.iter()
                .map(|row| (row.name.as_str(), row.prefix.as_str()))
                .collect::<Vec<_>>(),
            "both minted keys are listed, oldest first",
        );

        // The list row type structurally cannot carry the secret: it has no hash
        // or plaintext field. Assert the secret material is absent from every
        // stringified row as a belt-and-braces check against accidental leakage.
        for row in &rows {
            let rendered = format!("{row:?}");
            assert!(
                !rendered.contains(alpha.plaintext.as_str()),
                "list row must not contain a plaintext key",
            );
            assert!(
                !rendered.contains(beta.plaintext.as_str()),
                "list row must not contain a plaintext key",
            );
            assert!(
                !rendered.contains(alpha.record.key_hash.as_str()),
                "list row must not contain a key hash",
            );
        }
    }

    #[tokio::test]
    async fn a_failed_owner_read_names_its_step_and_keeps_the_storage_error() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = config_with(&dir, HMAC_KEY);
        seed_at(&cfg.storage.path);
        let storage = Storage::open(&cfg.storage.path).await.expect("open");
        cider_test_support::fault::drop_table(&storage, "users").await;
        let cause = storage
            .users()
            .by_username(OWNER_USERNAME)
            .await
            .expect_err("the users read fails")
            .to_string();

        let refused = collect_rows(&storage).await.expect_err("the list refuses");
        storage.close().await;

        assert_eq!(
            ("read the api-key owner account".to_owned(), Some(cause)),
            (refused.to_string(), source_text(&refused)),
            "the failed read names its step and carries the storage error as its source",
        );
    }

    #[tokio::test]
    async fn a_failed_key_list_names_its_step_and_keeps_the_storage_error() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = config_with(&dir, HMAC_KEY);
        seed_at(&cfg.storage.path);
        let minted = mint(&cfg, &create_args("ci")).await.expect("mint");
        let storage = Storage::open(&cfg.storage.path).await.expect("reopen");
        cider_test_support::fault::drop_table(&storage, "api_keys").await;
        let cause = storage
            .api_keys()
            .list_for_user(minted.record.user_id)
            .await
            .expect_err("the key list fails")
            .to_string();

        let refused = collect_rows(&storage).await.expect_err("the list refuses");
        storage.close().await;

        assert_eq!(
            ("list the api keys".to_owned(), Some(cause)),
            (refused.to_string(), source_text(&refused)),
            "the owner is read, so the failure names the key list, not the database's opening",
        );
    }

    #[test]
    fn an_api_key_error_names_its_step_before_its_cause() {
        const STORAGE_CAUSE: &str = "pool init: disk I/O error";
        let storage_steps: [(StorageStep, &str); 6] = [
            (ApiKeyError::OpenDatabase, "open or migrate the database"),
            (ApiKeyError::CheckForKeys, "check for existing api keys"),
            (ApiKeyError::ReadOwner, "read the api-key owner account"),
            (ApiKeyError::CreateOwner, "create the api-key owner account"),
            (ApiKeyError::CreateKey, "store the new api key"),
            (ApiKeyError::ListKeys, "list the api keys"),
        ];
        let pepper = PepperError::Empty {
            path: "/data/api_key_pepper".to_owned(),
        };
        let pepper_cause = pepper.to_string();
        let cases = storage_steps
            .into_iter()
            .map(|(step, shown)| {
                let cause = StorageError::PoolInit("disk I/O error".to_owned());
                (step(cause), shown, STORAGE_CAUSE.to_owned())
            })
            .chain([(
                ApiKeyError::ResolvePepper(pepper),
                "resolve api-key pepper",
                pepper_cause,
            )]);

        for (err, shown, cause) in cases {
            let typed = (err.to_string(), source_text(&err));
            assert_eq!(
                (
                    (shown.to_owned(), Some(cause.clone())),
                    vec![shown.to_owned(), cause],
                ),
                (
                    typed,
                    anyhow::Error::new(err)
                        .chain()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>(),
                ),
                "the step is the error's text and its typed source the cause, so the CLI's \
                 `Error:` line names the step and its `Caused by:` line the cause, each once",
            );
        }
    }

    #[test]
    fn key_owner_password_hash_is_not_a_valid_phc_string() {
        // The owner is reached only via its api key; its password must never
        // verify. A valid argon2 PHC string starts with `$argon2`; the sentinel
        // deliberately does not, so `verify_password` rejects it as malformed.
        assert!(
            !KEY_OWNER_PASSWORD_HASH.starts_with("$argon2"),
            "owner password sentinel must not be a usable PHC hash",
        );
    }

    fn source_text(err: &ApiKeyError) -> Option<String> {
        let source = err.source()?;
        source
            .downcast_ref::<StorageError>()
            .map(ToString::to_string)
            .or_else(|| {
                source
                    .downcast_ref::<PepperError>()
                    .map(ToString::to_string)
            })
    }
}

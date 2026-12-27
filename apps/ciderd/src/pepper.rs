//! Boot-time resolution of the api-key HMAC pepper.
//!
//! Anchors the pepper file to the resolved DB path's parent — literally "next
//! to `cider.db`", the same anchor `instance_key` and the artwork cache use.

use std::path::PathBuf;

use cider_common::auth::pepper::{self, LoadedPepper, PepperError, PepperSource};
use zeroize::Zeroizing;

use crate::config::CiderdConfig;

/// Resolve the pepper the api-key verifier signs under, generating it on first
/// boot.
///
/// `keys_exist` is whether any api key is already stored: an absent pepper with
/// keys present fails closed rather than regenerating (which would invalidate
/// every issued key).
///
/// # Errors
/// Propagates [`PepperError`] — an I/O failure, an empty or torn-short pepper
/// file, or an absent pepper guarded by existing keys.
pub fn resolve(cfg: &CiderdConfig, keys_exist: bool) -> Result<Zeroizing<Vec<u8>>, PepperError> {
    resolve_with_source(cfg, keys_exist).map(|(bytes, _source)| bytes)
}

/// As [`resolve`], but also returns how the pepper was resolved
/// ([`PepperSource`]).
///
/// # Errors
/// Propagates [`PepperError`] exactly as [`resolve`].
pub fn resolve_with_source(
    cfg: &CiderdConfig,
    keys_exist: bool,
) -> Result<(Zeroizing<Vec<u8>>, PepperSource), PepperError> {
    let path = pepper_path(cfg);
    let LoadedPepper { bytes, source } = pepper::load_or_create(&path, keys_exist)?;
    if source == PepperSource::Generated {
        tracing::info!(path = %path.display(), "generated a new api-key HMAC pepper");
    }
    Ok((bytes, source))
}

/// The `GET /api/security-status` label for a resolved [`PepperSource`].
#[must_use]
pub fn source_label(source: PepperSource) -> &'static str {
    match source {
        PepperSource::Generated => "generated",
        PepperSource::Loaded => "loaded",
    }
}

fn pepper_path(cfg: &CiderdConfig) -> PathBuf {
    cfg.data_dir().join(pepper::PEPPER_FILE_NAME)
}

#[cfg(test)]
mod test {
    use std::path::PathBuf;

    use crate::config::CiderdConfig;

    #[test]
    fn the_pepper_lies_in_the_database_s_folder_else_the_working_directory() {
        assert_eq!(
            [
                PathBuf::from("/var/lib/cider/api_key_pepper"),
                PathBuf::from("./api_key_pepper"),
                PathBuf::from("./api_key_pepper"),
            ],
            [
                super::pepper_path(&config_at("/var/lib/cider/cider.db")),
                super::pepper_path(&config_at("cider.db")),
                super::pepper_path(&config_at("/")),
            ],
        );
    }

    fn config_at(db_path: &str) -> CiderdConfig {
        let mut cfg = CiderdConfig::default();
        cfg.storage.path = PathBuf::from(db_path);
        cfg
    }
}

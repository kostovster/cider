//! Storage configuration block.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The SQLite database file name.
///
/// Its parent directory is the "data dir" under which the sibling secret files
/// (`instance_key`, the api-key pepper) also live; the `--data-dir` flag
/// sets `storage.path` to `<data-dir>/cider.db`.
pub const DB_FILE_NAME: &str = "cider.db";

const DEFAULT_PATH: &str = "./data/cider.db";

/// Storage configuration block. Flattenable into a top-level service
/// config via `#[serde(flatten)]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageConfig {
    /// On-disk path to the SQLite database file. Created on first
    /// startup with the parent directory if missing.
    #[serde(default = "StorageConfig::default_path")]
    pub path: PathBuf,
}

impl StorageConfig {
    fn default_path() -> PathBuf {
        PathBuf::from(DEFAULT_PATH)
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            path: Self::default_path(),
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::StorageConfig;
    use std::path::PathBuf;

    #[test]
    fn default_path_is_data_cider_db() {
        let cfg = StorageConfig::default();
        assert_eq!(PathBuf::from("./data/cider.db"), cfg.path);
    }

    #[test]
    fn default_path_file_name_matches_db_file_name() {
        let cfg = StorageConfig::default();
        assert_eq!(
            Some(std::ffi::OsStr::new(super::DB_FILE_NAME)),
            cfg.path.file_name(),
        );
    }
}

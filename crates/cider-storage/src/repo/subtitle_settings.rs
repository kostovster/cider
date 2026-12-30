//! Whether cider makes subtitles, in which languages and with which models.
//!
//! Callers pass and receive the API key in plaintext; it is never stored in
//! plaintext, and `Debug` of every type that holds it shows it as `<redacted>`.
//!
//! Timestamps are i64 Unix seconds.

use std::collections::BTreeSet;
use std::fmt;

use cider_common::config::SECRET_DISPLAY;
use cider_common::crypto::Encryptor;
use cider_core::SubtitleLanguage;
use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

use super::optional_secret;

/// What is entered on the subtitles card, stored or not.
///
/// `Debug` shows the API key as `<redacted>`.
#[derive(Clone, PartialEq, Eq)]
pub struct SubtitleChoices {
    /// Whether subtitles are made; stored as on only with a
    /// [work order](Self::work_order).
    pub make_subtitles: bool,
    pub languages: BTreeSet<SubtitleLanguage>,
    /// Base URL of the models.
    pub url: Option<String>,
    pub api_key: Option<String>,
    pub translating_model: Option<String>,
    /// The model that writes down speech; without one, a video whose English is
    /// in its sound alone gets no subtitles.
    pub listening_model: Option<String>,
}

impl SubtitleChoices {
    /// What the subtitles are made with, whatever the switch says.
    ///
    /// # Errors
    /// The first [`MissingPart`] that lacks.
    pub fn work_order(&self) -> Result<WorkOrder, MissingPart> {
        match (&self.url, &self.translating_model) {
            (None, _) => Err(MissingPart::Address),
            (Some(_), None) => Err(MissingPart::TranslatingModel),
            (Some(_), Some(_)) if self.languages.is_empty() => Err(MissingPart::Language),
            (Some(url), Some(translating_model)) => Ok(WorkOrder {
                url: url.clone(),
                api_key: self.api_key.clone(),
                translating_model: translating_model.clone(),
                listening_model: self.listening_model.clone(),
                languages: self.languages.clone(),
            }),
        }
    }
}

impl fmt::Debug for SubtitleChoices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubtitleChoices")
            .field("make_subtitles", &self.make_subtitles)
            .field("languages", &self.languages)
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_key| SECRET_DISPLAY))
            .field("translating_model", &self.translating_model)
            .field("listening_model", &self.listening_model)
            .finish()
    }
}

/// A part of the choices without which no subtitles can be made, in the order
/// they are asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingPart {
    Address,
    TranslatingModel,
    Language,
}

/// Choices subtitles can be made with: an address, a translating model and one
/// language at least.
///
/// `Debug` shows the API key as `<redacted>`.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WorkOrder {
    pub url: String,
    pub api_key: Option<String>,
    pub translating_model: String,
    pub listening_model: Option<String>,
    pub languages: BTreeSet<SubtitleLanguage>,
}

impl fmt::Debug for WorkOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkOrder")
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_key| SECRET_DISPLAY))
            .field("translating_model", &self.translating_model)
            .field("listening_model", &self.listening_model)
            .field("languages", &self.languages)
            .finish()
    }
}

/// The stored subtitle settings, with the API key in plaintext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleSettings {
    pub choices: SubtitleChoices,
    /// Last write time, Unix seconds, or `None` when never written.
    pub updated_at: Option<i64>,
}

/// Reads and overwrites the singleton `subtitle_settings` row.
pub struct SubtitleSettingsRepo<'pool> {
    pool: &'pool Pool,
    encryptor: &'pool Encryptor,
}

impl<'pool> SubtitleSettingsRepo<'pool> {
    /// A repo over `pool` that stores the API key under `encryptor`.
    #[must_use]
    pub const fn new(pool: &'pool Pool, encryptor: &'pool Encryptor) -> Self {
        Self { pool, encryptor }
    }

    /// The current settings.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] when the stored API key does not decrypt under
    /// this instance's key or is not UTF-8, [`StorageError::MalformedData`] when
    /// the stored languages do not read, or [`StorageError::Query`] on a query
    /// failure.
    pub async fn get(&self) -> Result<SubtitleSettings, StorageError> {
        let row = sqlx::query_as::<_, SubtitleSettingsRow>(
            "SELECT make_subtitles, languages, url, api_key_enc, translating_model,
                    listening_model, updated_at
             FROM subtitle_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await?;
        self.decrypt_row(row)
    }

    /// Overwrite the settings with `choices`, record `updated_at` as the write
    /// time, and return the stored settings. With another address or model every
    /// video that waits for its next try is due at once.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] on an encrypt/decrypt failure, or
    /// [`StorageError::Query`] on a query failure, a switch that is on without a
    /// [work order](SubtitleChoices::work_order) included.
    pub async fn put(
        &self,
        choices: &SubtitleChoices,
        updated_at: i64,
    ) -> Result<SubtitleSettings, StorageError> {
        let api_key_enc = optional_secret::encrypt(self.encryptor, choices.api_key.as_deref())?;
        let languages = serde_json::to_string(&choices.languages)?;
        let mut tx = self.pool.begin_immediate().await?;
        sqlx::query!(
            "UPDATE subtitle_work SET failures = 0, next_at = 0
              WHERE next_at > 0
                AND EXISTS (SELECT 1 FROM subtitle_settings
                             WHERE (url, translating_model, listening_model) IS NOT (?1, ?2, ?3))",
            choices.url,
            choices.translating_model,
            choices.listening_model,
        )
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query_as::<_, SubtitleSettingsRow>(
            "UPDATE subtitle_settings
             SET make_subtitles = ?1, languages = ?2, url = ?3, api_key_enc = ?4,
                 translating_model = ?5, listening_model = ?6, updated_at = ?7
             WHERE id = 1
             RETURNING make_subtitles, languages, url, api_key_enc, translating_model,
                       listening_model, updated_at",
        )
        .bind(choices.make_subtitles)
        .bind(languages)
        .bind(&choices.url)
        .bind(api_key_enc)
        .bind(&choices.translating_model)
        .bind(&choices.listening_model)
        .bind(updated_at)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        self.decrypt_row(row)
    }

    fn decrypt_row(&self, row: SubtitleSettingsRow) -> Result<SubtitleSettings, StorageError> {
        Ok(SubtitleSettings {
            choices: SubtitleChoices {
                make_subtitles: row.make_subtitles,
                languages: languages_of(&row.languages)?,
                url: row.url,
                api_key: optional_secret::decrypt(self.encryptor, row.api_key_enc)?,
                translating_model: row.translating_model,
                listening_model: row.listening_model,
            },
            updated_at: row.updated_at,
        })
    }
}

#[derive(FromRow)]
struct SubtitleSettingsRow {
    make_subtitles: bool,
    languages: String,
    url: Option<String>,
    api_key_enc: Option<Vec<u8>>,
    translating_model: Option<String>,
    listening_model: Option<String>,
    updated_at: Option<i64>,
}

fn languages_of(stored: &str) -> Result<BTreeSet<SubtitleLanguage>, StorageError> {
    serde_json::from_str(stored)
        .map_err(|e| StorageError::MalformedData(format!("languages: {stored:?}: {e}")))
}

#[cfg(test)]
mod test;

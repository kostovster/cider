//! Shared write-boundary helpers for the per-domain settings surfaces
//! (`/api/metadata-settings`, `/api/plex-settings`, …).
//!
//! Two shared concerns live here: the tri-state secret merge (an omitted secret keeps the stored one, an
//! explicit `null` clears it, an empty value never blanks it), and the guard
//! that refuses to ride a stored credential to a changed URL.

use std::fmt;

use cider_common::error::CiderError;
use serde::{Deserialize, Deserializer};

pub use cider_common::settings_validation::{
    MIN_CLEANUP_MARGIN_HOURS, duration_secs, effective_cleanup_margin_hours, validate_browse_root,
    validate_cleanup_margin, validate_nonzero_cadence, validate_plex_url, validate_workers,
};

const DEBUG_KEEP: &str = "Keep";
const DEBUG_CLEAR: &str = "Clear";
const DEBUG_SET_REDACTED: &str = "Set(<redacted>)";

/// A tri-state secret-field update on a settings PUT body.
///
/// The three states a secret needs to distinguish (an `Option<Option<String>>`
/// would carry them, but clippy's `option_option` lint rightly directs a custom
/// enum here): a field carrying `#[serde(default)]` of this type is [`Keep`] when
/// the key is absent, [`Clear`] when the key is present as JSON `null`, and
/// [`Set`] when it carries a string.
///
/// [`Keep`]: SecretUpdate::Keep
/// [`Clear`]: SecretUpdate::Clear
/// [`Set`]: SecretUpdate::Set
#[derive(Clone, Default, PartialEq, Eq)]
pub enum SecretUpdate {
    /// The key was omitted — keep the stored secret.
    #[default]
    Keep,
    /// The key was present as `null` — clear the stored secret.
    Clear,
    /// The key carried a value — set it (a blank value still keeps the stored
    /// secret).
    Set(String),
}

impl SecretUpdate {
    /// Whether the update leaves the stored secret in use: omitted, or set
    /// blank.
    pub(crate) fn rides_stored(&self) -> bool {
        match self {
            Self::Keep => true,
            Self::Set(value) => value.trim().is_empty(),
            Self::Clear => false,
        }
    }
}

/// `Debug` shows a set value as `Set(<redacted>)`, never the secret.
impl fmt::Debug for SecretUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keep => f.write_str(DEBUG_KEEP),
            Self::Clear => f.write_str(DEBUG_CLEAR),
            Self::Set(_) => f.write_str(DEBUG_SET_REDACTED),
        }
    }
}

impl<'de> Deserialize<'de> for SecretUpdate {
    fn deserialize<D>(de: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        // serde only calls this when the key is present; `#[serde(default)]`
        // supplies `Keep` for an absent key. Present-and-null → `Clear`.
        Ok(Option::<String>::deserialize(de)?.map_or(Self::Clear, Self::Set))
    }
}

/// What a settings request asks of a URL and its credential.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CredentialRequest<'request> {
    /// The URL the request supplies, or `None` when it supplies none.
    pub(crate) url: Option<&'request str>,
    /// Whether the request leaves the stored credential in use.
    pub(crate) rides_stored: bool,
}

/// The stored URL and whether a credential is stored beside it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StoredCredential<'stored> {
    /// The stored URL, or `None` when none is stored.
    pub(crate) url: Option<&'stored str>,
    /// Whether a credential is stored.
    pub(crate) present: bool,
}

/// Merge an incoming secret update against the stored secret under the
/// omit-keeps rule.
///
/// - [`SecretUpdate::Keep`] (omitted) → keep the stored secret;
/// - [`SecretUpdate::Set`] with a blank value → keep the stored secret (an empty
///   field never silently blanks a stored secret);
/// - [`SecretUpdate::Clear`] (explicit `null`) → clear the stored secret;
/// - [`SecretUpdate::Set`] with a non-blank value → set it.
#[must_use]
pub(crate) fn merge_secret(incoming: SecretUpdate, stored: Option<String>) -> Option<String> {
    match incoming {
        SecretUpdate::Keep => stored,
        SecretUpdate::Clear => None,
        SecretUpdate::Set(value) if value.trim().is_empty() => stored,
        SecretUpdate::Set(value) => Some(value),
    }
}

/// Refuse a request that would send the stored credential to a URL other
/// than the stored one.
///
/// `credential` names the credential in the message, e.g. `Plex token`.
///
/// # Errors
/// [`CiderError::BadRequest`] reading `supply the {credential} when changing
/// the URL` when the request supplies a URL other than the stored one, lets
/// the stored credential ride, and a credential is stored.
pub(crate) fn guard_stored_secret_against_url_change(
    request: CredentialRequest<'_>,
    stored: StoredCredential<'_>,
    credential: &str,
) -> Result<(), CiderError> {
    let Some(new_url) = request.url else {
        return Ok(());
    };
    if Some(new_url) != stored.url && request.rides_stored && stored.present {
        return Err(CiderError::BadRequest(format!(
            "supply the {credential} when changing the URL"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::{SecretUpdate, merge_secret};

    #[test]
    fn a_secret_update_never_prints_its_value() {
        assert_eq!(
            ["Keep", "Clear", "Set(<redacted>)"],
            [
                format!("{:?}", SecretUpdate::Keep),
                format!("{:?}", SecretUpdate::Clear),
                format!("{:?}", SecretUpdate::Set("hunter2".to_owned())),
            ],
        );
    }

    #[test]
    fn merge_secret_keeps_stored_when_omitted() {
        assert_eq!(
            Some("stored".to_owned()),
            merge_secret(SecretUpdate::Keep, Some("stored".to_owned())),
        );
    }

    #[test]
    fn merge_secret_keeps_stored_when_blank() {
        assert_eq!(
            Some("stored".to_owned()),
            merge_secret(
                SecretUpdate::Set("   ".to_owned()),
                Some("stored".to_owned())
            ),
        );
    }

    #[test]
    fn merge_secret_clears_on_explicit_null() {
        assert_eq!(
            None,
            merge_secret(SecretUpdate::Clear, Some("stored".to_owned())),
        );
    }

    #[test]
    fn merge_secret_sets_a_new_value() {
        assert_eq!(
            Some("fresh".to_owned()),
            merge_secret(
                SecretUpdate::Set("fresh".to_owned()),
                Some("stored".to_owned())
            ),
        );
    }
}

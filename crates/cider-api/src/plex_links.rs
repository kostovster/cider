//! The port a title of the library is found in Plex through.

use async_trait::async_trait;
use cider_core::{TmdbId, TvdbId};
use cider_storage::StorageError;
use serde::Serialize;
use utoipa::ToSchema;

/// A title to find in Plex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlexTitle {
    Movie(TmdbId),
    Series(TvdbId),
    /// The library's artist with this id.
    Artist(i64),
    /// The library's album with this id.
    Album(i64),
}

/// Where a title opens in Plex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlexLinkView {
    Listed {
        /// The title in Plex's web app.
        web_url: String,
        /// The title in the Plex app of an iPhone or iPad.
        app_url: String,
    },
    /// Plex does not list the title, as for a while after its import.
    NotListed,
    /// No Plex is connected, or none of its libraries is chosen for the
    /// title's kind.
    NotConnected,
}

/// Why a title could not be looked for.
#[derive(Debug, thiserror::Error)]
pub enum PlexLinkError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// Plex failed the lookup, for a reason that names neither its address nor
    /// a credential.
    #[error("plex: {0}")]
    Plex(String),
}

/// Finds a title of the library in Plex.
#[async_trait]
pub trait PlexLinks: Send + Sync {
    /// Where `title` opens in Plex now.
    ///
    /// # Errors
    /// [`PlexLinkError`] when the library could not be read or Plex failed.
    async fn link(&self, title: PlexTitle) -> Result<PlexLinkView, PlexLinkError>;
}

/// A [`PlexLinks`] with no Plex behind it.
#[derive(Debug, Clone, Copy)]
pub struct NoPlex;

#[async_trait]
impl PlexLinks for NoPlex {
    async fn link(&self, _title: PlexTitle) -> Result<PlexLinkView, PlexLinkError> {
        Ok(PlexLinkView::NotConnected)
    }
}

//! Which library a thing belongs to as the API names it, and the setting that
//! library cannot do without.

use cider_core::MediaType;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The library a root folder or a quality profile holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LibraryMediaView {
    /// Movies.
    Movies,
    /// TV series.
    Tv,
    /// Music.
    Music,
}

impl From<MediaType> for LibraryMediaView {
    fn from(media: MediaType) -> Self {
        match media {
            MediaType::Movies => Self::Movies,
            MediaType::Tv => Self::Tv,
            MediaType::Music => Self::Music,
        }
    }
}

impl From<LibraryMediaView> for MediaType {
    fn from(media: LibraryMediaView) -> Self {
        match media {
            LibraryMediaView::Movies => Self::Movies,
            LibraryMediaView::Tv => Self::Tv,
            LibraryMediaView::Music => Self::Music,
        }
    }
}

/// A setting the operator has not supplied, named as its settings field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MissingSetting {
    /// The TMDB API key the movie and TV libraries need.
    TmdbApiKey,
    /// The MusicBrainz contact the music library needs.
    MusicbrainzUserAgent,
}

impl MissingSetting {
    /// The setting the metadata provider of `media` needs.
    #[must_use]
    pub const fn for_media(media: MediaType) -> Self {
        match media {
            MediaType::Movies | MediaType::Tv => Self::TmdbApiKey,
            MediaType::Music => Self::MusicbrainzUserAgent,
        }
    }
}

#[cfg(test)]
mod test {
    use cider_core::MediaType;
    use serde_json::Value;

    use super::LibraryMediaView;

    #[test]
    fn every_media_type_round_trips_through_its_library_view_and_serves_its_storage_string() {
        let round_trips: Vec<(MediaType, Value)> = MediaType::ALL
            .into_iter()
            .map(|media| {
                let view = LibraryMediaView::from(media);
                (
                    MediaType::from(view),
                    serde_json::to_value(view).expect("serialises"),
                )
            })
            .collect();
        assert_eq!(
            MediaType::ALL
                .into_iter()
                .map(|media| (media, Value::from(media.as_str())))
                .collect::<Vec<_>>(),
            round_trips,
            "each library comes back as itself and is served as the string storage keeps",
        );
    }
}

//! Error type for the requests orchestrator. Storage and port failures keep
//! their cause; the REST status of each: `NotRequestable`,
//! `IllegalTransition`, `AlreadyArrived`, `AlreadyDeclined` and a busy title
//! 409, `UnknownTarget` and a season the provider does not list 422,
//! `NotTheRequesters` 403, the not-found variants 404, a library that is not set
//! up 503 with its sentence, a library store failure 500, any other port failure
//! 502.

use cider_core::{RequestStatus, RequestTargetKind};
use cider_storage::StorageError;

use crate::ports::{LibraryError, MetadataLookupError};

/// Failure modes of the requests orchestrator.
#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    /// A persistence operation failed.
    #[error("storage: {0}")]
    Storage(#[from] StorageError),

    /// A metadata-existence lookup could not run: its library is unconfigured
    /// or the provider errored (distinct from the provider cleanly reporting
    /// the target does not exist, which is [`Self::UnknownTarget`]).
    #[error("metadata lookup: {0}")]
    Metadata(#[from] MetadataLookupError),

    /// A library add or hold could not run: the library is not set up, a store
    /// read failed, the title is busy, or the add failed.
    #[error("library: {0}")]
    Library(#[from] LibraryError),

    /// The requested target does not exist in the metadata provider — an
    /// unknown TMDB id for a movie, or an unknown TVDB id for a series. The
    /// request is rejected before any row is written.
    #[error("no {kind} exists for the requested id {id}")]
    UnknownTarget {
        kind: RequestTargetKind,
        /// The external id that resolved to nothing.
        id: u32,
    },

    /// The title, or a season asked for, is not open to request: held,
    /// downloading or already requested. The REST layer maps this to 409
    /// Conflict.
    #[error("this title is not open to request (held, downloading or already requested)")]
    NotRequestable,

    /// No user has the requester's id.
    #[error("request user {id} not found")]
    RequesterNotFound {
        /// The requester id that was missing.
        id: i64,
    },

    /// A decision targeted a request row that does not exist.
    #[error("request {id} not found")]
    RequestNotFound {
        /// The request id that was missing.
        id: i64,
    },

    /// A decision was applied to a request that is not in a state the
    /// transition is legal from — e.g. approving an already-`Declined` or
    /// `Completed` request. The guarded storage write refuses the flip; the
    /// REST layer maps this to 409 Conflict.
    #[error("cannot move request {id} from {from} to {to}")]
    IllegalTransition {
        /// The request id whose transition was refused.
        id: i64,
        /// The request's actual current status.
        from: RequestStatus,
        /// The status the caller tried to move it to.
        to: RequestStatus,
    },

    /// Another user's request was to be taken back.
    #[error("not the requester's own request")]
    NotTheRequesters,

    /// A request was to be taken back after something it asks for arrived.
    #[error("Part of this has already arrived, so it can't be cancelled.")]
    AlreadyArrived,

    /// A declined request was to be taken back.
    #[error("This request was declined, so there is nothing to cancel.")]
    AlreadyDeclined,
}

impl From<RequestError> for cider_common::error::CiderError {
    fn from(err: RequestError) -> Self {
        use RequestError as E;
        match err {
            E::Storage(storage) | E::Library(LibraryError::Storage(storage)) => storage.into(),
            E::Metadata(MetadataLookupError::Unconfigured(sentence))
            | E::Library(LibraryError::Unconfigured(sentence)) => Self::Unavailable(sentence),
            E::Library(refused @ LibraryError::SeasonNotListed { .. }) => {
                Self::Unprocessable(refused.to_string())
            }
            E::Library(busy @ LibraryError::TitleBusy) => Self::Conflict(busy.to_string()),
            E::Metadata(_) | E::Library(_) => Self::Upstream(err.to_string()),
            E::UnknownTarget { .. } => Self::Unprocessable(err.to_string()),
            E::NotRequestable
            | E::IllegalTransition { .. }
            | E::AlreadyArrived
            | E::AlreadyDeclined => Self::Conflict(err.to_string()),
            E::NotTheRequesters => Self::Forbidden,
            E::RequesterNotFound { .. } | E::RequestNotFound { .. } => Self::NotFound,
        }
    }
}

#[cfg(test)]
mod test {
    use cider_common::error::CiderError;
    use cider_core::RequestTargetKind;
    use cider_storage::StorageError;

    use super::RequestError;
    use crate::ports::{LibraryError, MetadataLookupError};

    const SENTENCE: &str = "movie library disabled: set a TMDB API key in Settings → Media servers";

    #[test]
    fn an_unconfigured_port_answers_503_with_its_sentence() {
        for err in [
            RequestError::Metadata(MetadataLookupError::Unconfigured(SENTENCE)),
            RequestError::Library(LibraryError::Unconfigured(SENTENCE)),
        ] {
            let label = err.to_string();
            let err = CiderError::from(err);
            assert_eq!(
                (503, SENTENCE.to_owned()),
                (err.status().as_u16(), err.public_message()),
                "an unconfigured port answers 503 with its sentence: {label}",
            );
        }
    }

    #[test]
    fn an_unknown_target_answers_422_naming_its_kind_and_id() {
        for (kind, text) in [
            (
                RequestTargetKind::Movie,
                "no movie exists for the requested id 7",
            ),
            (
                RequestTargetKind::Series,
                "no series exists for the requested id 7",
            ),
        ] {
            let err = CiderError::from(RequestError::UnknownTarget { kind, id: 7 });
            assert_eq!(
                (422, text.to_owned()),
                (err.status().as_u16(), err.public_message()),
            );
        }
    }

    #[test]
    fn a_season_the_provider_does_not_list_answers_422_naming_it() {
        let err = CiderError::from(RequestError::Library(LibraryError::SeasonNotListed {
            number: 9,
        }));
        assert_eq!(
            (
                422,
                "the metadata provider lists no season 9 of this series".to_owned(),
            ),
            (err.status().as_u16(), err.public_message()),
        );
    }

    #[test]
    fn a_title_not_open_to_request_answers_409_with_its_sentence() {
        let err = CiderError::from(RequestError::NotRequestable);
        assert_eq!(
            (
                409,
                "this title is not open to request (held, downloading or already requested)"
                    .to_owned(),
            ),
            (err.status().as_u16(), err.public_message()),
        );
    }

    #[test]
    fn a_library_store_failure_answers_500() {
        let err = CiderError::from(RequestError::Library(LibraryError::Storage(
            StorageError::PoolInit("database is locked".to_owned()),
        )));
        assert_eq!(
            500,
            err.status().as_u16(),
            "a store failure behind a library add answers 500",
        );
    }

    #[test]
    fn a_failed_port_answers_502() {
        for err in [
            RequestError::Metadata(MetadataLookupError::Failed {
                reason: "operation timed out".to_owned(),
            }),
            RequestError::Library(LibraryError::Failed {
                reason: "no Movies root folder configured".to_owned(),
            }),
        ] {
            let label = err.to_string();
            let err = CiderError::from(err);
            assert_eq!(
                (502, CiderError::Upstream(String::new()).public_message()),
                (err.status().as_u16(), err.public_message()),
                "a failed port answers 502: {label}",
            );
        }
    }
}

use std::error::Error;

use cider_common::error::CiderError;
use cider_download::DownloadError;
use cider_indexers::IndexerError;

use super::SearchServiceError;

#[test]
fn download_rejection_maps_to_unprocessable_with_the_reason() {
    // The rejection is a caller error; it must surface as a 422 carrying
    // the reason, not a bare 502 diagnosable only at debug level.
    let err = SearchServiceError::Download(DownloadError::Rejected {
        reason: "qBittorrent cannot download an NZB".to_owned(),
    });
    let cider: cider_common::error::CiderError = err.into();
    assert!(matches!(
        &cider,
        cider_common::error::CiderError::Unprocessable(msg)
            if msg.contains("qBittorrent cannot download an NZB")
    ));
}

#[test]
fn an_indexer_build_error_keeps_its_cause_and_its_texts() {
    let err = SearchServiceError::IndexerBuild(IndexerError::AuthFailed {
        reason: "refused".to_owned(),
    });
    assert_eq!(
        "invalid request: indexer auth failed: refused",
        err.to_string(),
        "the build error renders behind the invalid-request prefix",
    );
    let cause = Error::source(&err).and_then(|source| source.downcast_ref::<IndexerError>());
    assert!(
        matches!(cause, Some(IndexerError::AuthFailed { reason }) if reason == "refused"),
        "the source is the indexer's own error, got {cause:?}",
    );
    assert!(
        matches!(
            CiderError::from(err),
            CiderError::BadRequest(body) if body == "indexer auth failed: refused"
        ),
        "the 400 body is the build error's own text",
    );
}

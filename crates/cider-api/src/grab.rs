//! Shared write-boundary validation for the grab routes.

use cider_common::error::CiderError;

/// Reject a grab `download_url` the enqueue path cannot act on.
///
/// Accepts a `magnet:` URI, an `http`/`https` URL (a `.torrent` or an `.nzb`)
/// or an `slsk://<peer>/<dir>` peer folder; everything else (another scheme, an
/// unparseable string, a malformed peer folder) is a [`CiderError::BadRequest`].
///
/// # Errors
/// [`CiderError::BadRequest`] when `download_url` is none of a magnet URI, an
/// http(s) URL or a well-formed `slsk://` peer-folder URI.
pub fn validate_download_url(download_url: &str) -> Result<(), CiderError> {
    cider_search::parse_release_url(download_url)
        .map(|_release| ())
        .map_err(CiderError::from)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::panic)]
    use cider_common::error::CiderError;

    use super::validate_download_url;

    #[test]
    fn accepts_a_magnet_uri() {
        assert!(validate_download_url("magnet:?xt=urn:btih:abc").is_ok());
    }

    #[test]
    fn accepts_http_and_https_torrent_urls() {
        assert!(validate_download_url("http://tracker.example/dl/1.torrent").is_ok());
        assert!(validate_download_url("https://tracker.example/dl/1.torrent?apikey=k").is_ok());
    }

    #[test]
    fn accepts_a_peer_folder_uri() {
        // slsk:// classifies to PeerFolder at the seam; the API write boundary
        // accepts it — servicing/routing is a download-client concern.
        assert!(validate_download_url("slsk://peer/Music%5CAlbum").is_ok());
    }

    #[test]
    fn rejects_a_non_torrent_scheme() {
        assert!(matches!(
            validate_download_url("ftp://evil.example/payload"),
            Err(CiderError::BadRequest(_))
        ));
        assert!(matches!(
            validate_download_url("file:///etc/passwd"),
            Err(CiderError::BadRequest(_))
        ));
    }

    #[test]
    fn rejects_an_unparseable_string() {
        assert!(matches!(
            validate_download_url("not a url"),
            Err(CiderError::BadRequest(_))
        ));
    }
}

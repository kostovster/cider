use cider_http::client::{Builder, RedirectPolicy};
use cider_http::egress::EgressGuard;
use reqwest::Client;

use crate::client::DownloadError;

/// An HTTP client that follows no redirect and carries `egress` as its
/// connect-time egress guard, which judges the addresses a host name resolves
/// to, never a request's own IP-literal host.
///
/// # Errors
/// [`DownloadError::Other`] if the HTTP client's TLS backend fails to init.
pub fn no_redirect(egress: EgressGuard) -> Result<Client, DownloadError> {
    Builder::new()
        .with_redirect_policy(RedirectPolicy::None)
        .with_egress_guard(egress)
        .build()
        .map_err(|err| DownloadError::Other {
            source: Box::new(err),
        })
}

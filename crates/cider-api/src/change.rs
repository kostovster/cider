//! A change a request starts and must not leave half done.

use cider_common::detached;
use cider_common::error::CiderError;

/// Run a request's `change` to its end, also once nobody waits for the answer.
/// A refusal is an answer, so one nobody waits for is no failure to log.
pub async fn run_to_end<F, T>(change: F) -> Result<T, CiderError>
where
    F: Future<Output = Result<T, CiderError>> + Send + 'static,
    T: Send + 'static,
{
    detached::run(async move {
        match change.await {
            Err(refusal) if refusal.is_refusal() => Ok(Err(refusal)),
            ended => ended.map(Ok),
        }
    })
    .await
    .flatten()
}

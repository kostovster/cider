//! The scripting every metadata fake shares: a failure a call answers with,
//! per-method call counts, and one async hook run before every call.

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use cider_http::Error as HttpError;
use cider_metadata::MetadataError;
use reqwest::StatusCode;

/// A failure a fake answers a call with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeFailure {
    NotFound,
    RateLimited,
    AuthFailed(String),
    Malformed(String),
    /// A 502 from the provider whose error body is the given text.
    Unreachable(String),
    TooManyReleaseGroups {
        listed: usize,
        limit: usize,
    },
}

impl FakeFailure {
    #[must_use]
    pub fn error(&self) -> MetadataError {
        match self {
            Self::NotFound => MetadataError::NotFound,
            Self::RateLimited => MetadataError::RateLimited,
            Self::AuthFailed(reason) => MetadataError::AuthFailed {
                reason: reason.clone(),
            },
            Self::Malformed(detail) => MetadataError::Malformed {
                detail: detail.clone(),
            },
            Self::Unreachable(body) => MetadataError::Unreachable {
                source: HttpError::Upstream {
                    status: StatusCode::BAD_GATEWAY,
                    body: body.clone(),
                    retry_after: None,
                    challenged: false,
                },
            },
            Self::TooManyReleaseGroups { listed, limit } => MetadataError::TooManyReleaseGroups {
                listed: *listed,
                limit: *limit,
            },
        }
    }
}

#[derive(Clone)]
struct Failing {
    failure: FakeFailure,
    calls: FailingCalls,
}

#[derive(Clone, Copy)]
enum FailingCalls {
    Every,
    First(usize),
}

impl FailingCalls {
    const fn fails(self, made: usize) -> bool {
        match self {
            Self::Every => true,
            Self::First(times) => made <= times,
        }
    }
}

/// The hook a fake awaits before it answers each call, given the call.
pub type BeforeCall<C> = Arc<dyn Fn(C) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// A fake's script over its calls `C`: the failures it answers with, the hook
/// it runs first and the calls it has received.
pub struct Script<C> {
    failures: HashMap<C, Failing>,
    before_call: Option<BeforeCall<C>>,
    calls: Arc<Mutex<HashMap<C, usize>>>,
}

impl<C> Clone for Script<C>
where
    C: Clone,
{
    fn clone(&self) -> Self {
        Self {
            failures: self.failures.clone(),
            before_call: self.before_call.clone(),
            calls: Arc::clone(&self.calls),
        }
    }
}

impl<C> Default for Script<C> {
    fn default() -> Self {
        Self {
            failures: HashMap::new(),
            before_call: None,
            calls: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

// allow-reason: test-support fake; a poisoned call-count lock means a thread panicked holding it, which must fail the test, not read as zero calls.
#[allow(clippy::expect_used)]
impl<C> Script<C>
where
    C: Copy + Eq + Hash + Send + Sync,
{
    pub fn fail(&mut self, call: C, failure: FakeFailure) {
        self.failures.insert(
            call,
            Failing {
                failure,
                calls: FailingCalls::Every,
            },
        );
    }

    /// Answer the first `times` calls of `call` with `failure`, and the later
    /// ones as if none were scripted.
    pub fn fail_first(&mut self, call: C, failure: FakeFailure, times: usize) {
        self.failures.insert(
            call,
            Failing {
                failure,
                calls: FailingCalls::First(times),
            },
        );
    }

    pub fn run_before_each_call(&mut self, hook: BeforeCall<C>) {
        self.before_call = Some(hook);
    }

    /// Count `call`, run the hook, then answer the scripted failure, if any.
    pub async fn enter(&self, call: C) -> Result<(), MetadataError> {
        let made = *self
            .calls
            .lock()
            .expect("the call counts are not poisoned")
            .entry(call)
            .and_modify(|made| *made += 1)
            .or_insert(1);
        if let Some(hook) = &self.before_call {
            hook(call).await;
        }
        self.failures
            .get(&call)
            .filter(|failing| failing.calls.fails(made))
            .map_or(Ok(()), |failing| Err(failing.failure.error()))
    }

    /// How many times `call` was made, across every clone of the fake.
    #[must_use]
    pub fn calls(&self, call: C) -> usize {
        self.calls
            .lock()
            .expect("the call counts are not poisoned")
            .get(&call)
            .copied()
            .unwrap_or_default()
    }
}

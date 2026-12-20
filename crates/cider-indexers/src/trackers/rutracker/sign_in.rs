use cider_core::{FormLoginCredential, IndexerAuth};
use cider_http::error::{self, HttpError, read_body_capped};
use cider_http::throttled::Runner;
use reqwest::header::{HeaderMap, SET_COOKIE};
use reqwest::{Client, StatusCode};
use url::Url;

use crate::error::IndexerError;
use crate::session::Session;

// The login form's path and field names, ported from Jackett's `RuTracker.cs`.
const PATH_LOGIN: &str = "forum/login.php";
const FIELD_USERNAME: &str = "login_username";
const FIELD_PASSWORD: &str = "login_password";
// Without this submit field the login answers 200 with no session cookie.
// reqwest's `.form()` percent-encodes the value, which RuTracker accepts.
const FIELD_SUBMIT: &str = "login";
const SUBMIT_VALUE: &str = "вход";
const SESSION_COOKIE_NAME: &str = "bb_session";
const LOGIN_CAPTCHA_MESSAGE: &str = "RuTracker login is captcha-gated, which cider cannot solve — switch this indexer to a captcha-gated cookie in settings";
const LOGIN_REJECTED_MESSAGE: &str =
    "RuTracker rejected the login — check the indexer username and password";
// The source prefix of RuTracker's login captcha image, the marker
// `RuTracker.cs` keys its captcha handling on.
const CAPTCHA_IMAGE_MARKER: &str = "static.rutracker.cc/captcha/";

/// The sign-in a RuTracker indexer's stored credential calls for.
pub enum SignIn {
    /// A username and password: a form login, signed in again once on a login
    /// wall.
    Password(FormLoginCredential),
    /// An operator-pasted cookie (a session cookie or a captcha-gated one),
    /// replayed as is; a login wall asks the operator for a fresh one.
    Cookie(String),
    /// No credential, or an API key RuTracker has no use for: requests carry
    /// no cookie.
    None,
}

impl SignIn {
    pub fn new(auth: &IndexerAuth) -> Self {
        match auth {
            IndexerAuth::FormLogin(credential) => Self::Password(credential.clone()),
            IndexerAuth::SessionCookie(credential) => Self::Cookie(credential.cookie().to_owned()),
            IndexerAuth::CaptchaGatedCookie(credential) => {
                Self::Cookie(credential.cookie().to_owned())
            }
            IndexerAuth::None | IndexerAuth::ApiKey(_) => Self::None,
        }
    }

    /// The session to replay: a form login's cookies, the pasted cookie, or
    /// the empty session. `login_client` must not follow redirects.
    ///
    /// # Errors
    /// [`IndexerError::AuthFailed`] naming why RuTracker refused the login;
    /// [`IndexerError::Challenged`] when a bot challenge answered it;
    /// [`IndexerError::RateLimited`] on a `429`; [`IndexerError::Unreachable`]
    /// when the login POST fails past its retries.
    pub async fn session(
        &self,
        login_client: &Client,
        runner: &Runner,
        rate_limit_key: &str,
        base_url: &Url,
    ) -> Result<Session, IndexerError> {
        match self {
            Self::Password(credential) => {
                log_in(credential, login_client, runner, rate_limit_key, base_url).await
            }
            Self::Cookie(cookie) => Ok(Session::new(cookie.clone(), None)),
            Self::None => Ok(Session::empty()),
        }
    }

    /// Whether a login wall is answered by signing in again; otherwise the
    /// operator must re-provision the cookie.
    pub const fn relogs_in(&self) -> bool {
        matches!(self, Self::Password(_))
    }
}

struct LoginResponse {
    status: StatusCode,
    // The `name=value` pair of every `Set-Cookie`, joined for a `Cookie:` header.
    cookie_header: String,
    body: String,
}

impl LoginResponse {
    // RuTracker's login 302s with `bb_session` on the redirect and an empty
    // body, so the cookie, not a body marker, says the login passed.
    fn signed_in(&self) -> bool {
        self.status != StatusCode::UNAUTHORIZED
            && self.status != StatusCode::FORBIDDEN
            && cookie_header_has(&self.cookie_header, SESSION_COOKIE_NAME)
    }
}

async fn log_in(
    credential: &FormLoginCredential,
    login_client: &Client,
    runner: &Runner,
    rate_limit_key: &str,
    base_url: &Url,
) -> Result<Session, IndexerError> {
    let url = base_url
        .join(PATH_LOGIN)
        .map_err(|err| IndexerError::AuthFailed {
            reason: format!("invalid login path: {err}"),
        })?;
    let form = [
        (FIELD_USERNAME, credential.username()),
        (FIELD_PASSWORD, credential.password()),
        (FIELD_SUBMIT, SUBMIT_VALUE),
    ];
    let response = runner
        .run(rate_limit_key, || post_login(login_client, &url, &form))
        .await?;
    if response.signed_in() {
        Ok(Session::new(response.cookie_header, None))
    } else {
        Err(IndexerError::AuthFailed {
            reason: login_failure_reason(&response).to_owned(),
        })
    }
}

async fn post_login(
    client: &Client,
    url: &Url,
    form: &[(&str, &str)],
) -> Result<LoginResponse, HttpError> {
    let response = client.post(url.clone()).form(form).send().await?;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = read_body_capped(response).await?;
    // `map_answer` keeps none of the body: a host or proxy that echoes the
    // submitted form would otherwise carry the password into the surfaced error.
    let refusal = error::map_answer(status, &headers, &bytes);
    if refusal.is_challenge() || refusal.is_rate_limit() || status.is_server_error() {
        Err(refusal)
    } else {
        Ok(LoginResponse {
            status,
            cookie_header: cookie_header_from(&headers),
            body: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }
}

fn cookie_header_from(headers: &HeaderMap) -> String {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|raw| raw.split(';').next())
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

// Matches on the cookie name only, so a value that happens to contain the
// name does not count.
fn cookie_header_has(cookie_header: &str, name: &str) -> bool {
    cookie_header
        .split(';')
        .filter_map(|pair| pair.split_once('='))
        .any(|(cookie_name, _)| cookie_name.trim() == name)
}

// Each reason is fixed text, so neither the response body nor the submitted
// password can reach it: the reason is persisted and shown to the operator.
fn login_failure_reason(response: &LoginResponse) -> &'static str {
    if response.body.contains(CAPTCHA_IMAGE_MARKER) {
        LOGIN_CAPTCHA_MESSAGE
    } else {
        LOGIN_REJECTED_MESSAGE
    }
}

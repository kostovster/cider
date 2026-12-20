// Adding an auth method is a new variant the compiler checks, never a schema change.

use core::fmt;

/// Storage discriminator for an [`IndexerAuth`].
///
/// Each [`Self::as_str`] is the exact string persisted in the
/// `indexers.auth_kind` column — these strings are the storage contract and
/// must not drift without a migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AuthKind {
    /// No authentication — public trackers (ThePirateBay, Internet Archive).
    None,
    /// A single API key sent on each request (newznab / torznab).
    ApiKey,
    /// A stored session cookie with no automated refresh.
    SessionCookie,
    /// Username + password driving an automated form login.
    FormLogin,
    /// An operator-provisioned cookie for a captcha-gated tracker; cider
    /// validates and prompts re-provision but never solves the captcha.
    CaptchaGatedCookie,
}

const KIND_NONE: &str = "none";
const KIND_API_KEY: &str = "api_key";
const KIND_SESSION_COOKIE: &str = "session_cookie";
const KIND_FORM_LOGIN: &str = "form_login";
const KIND_CAPTCHA_GATED_COOKIE: &str = "captcha_gated_cookie";

impl AuthKind {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::ApiKey,
        Self::SessionCookie,
        Self::FormLogin,
        Self::CaptchaGatedCookie,
    ];

    /// The storage-contract string for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => KIND_NONE,
            Self::ApiKey => KIND_API_KEY,
            Self::SessionCookie => KIND_SESSION_COOKIE,
            Self::FormLogin => KIND_FORM_LOGIN,
            Self::CaptchaGatedCookie => KIND_CAPTCHA_GATED_COOKIE,
        }
    }

    /// Parse a storage `auth_kind` string back into a kind. Returns [`None`]
    /// for an unrecognised string so the storage layer surfaces a clean
    /// error rather than panicking on bad data.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl fmt::Display for AuthKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

const REDACTED: &str = "<redacted>";

/// A single API key (newznab / torznab).
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ApiKeyCredential {
    key: String,
}

impl ApiKeyCredential {
    #[must_use]
    pub const fn new(key: String) -> Self {
        Self { key }
    }

    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }
}

impl fmt::Debug for ApiKeyCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiKeyCredential")
            .field("key", &REDACTED)
            .finish()
    }
}

/// A stored session cookie with no automated refresh.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SessionCookieCredential {
    cookie: String,
}

impl SessionCookieCredential {
    #[must_use]
    pub const fn new(cookie: String) -> Self {
        Self { cookie }
    }

    #[must_use]
    pub fn cookie(&self) -> &str {
        &self.cookie
    }
}

impl fmt::Debug for SessionCookieCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionCookieCredential")
            .field("cookie", &REDACTED)
            .finish()
    }
}

/// Username + password driving an automated form login.
///
/// The login *form* itself (path, field names, success marker) is
/// per-tracker code data in `cider-indexers`, not part of the stored secret.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FormLoginCredential {
    username: String,
    password: String,
}

impl FormLoginCredential {
    #[must_use]
    pub const fn new(username: String, password: String) -> Self {
        Self { username, password }
    }

    #[must_use]
    pub fn username(&self) -> &str {
        &self.username
    }

    #[must_use]
    pub fn password(&self) -> &str {
        &self.password
    }
}

impl fmt::Debug for FormLoginCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FormLoginCredential")
            .field("username", &self.username)
            .field("password", &REDACTED)
            .finish()
    }
}

/// An operator-provisioned cookie for a captcha-gated tracker (RuTracker).
/// The operator solves the captcha once in a browser and provides the
/// resulting cookie; cider validates and refreshes-by-prompt.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CaptchaCookieCredential {
    cookie: String,
}

impl CaptchaCookieCredential {
    #[must_use]
    pub const fn new(cookie: String) -> Self {
        Self { cookie }
    }

    #[must_use]
    pub fn cookie(&self) -> &str {
        &self.cookie
    }
}

impl fmt::Debug for CaptchaCookieCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptchaCookieCredential")
            .field("cookie", &REDACTED)
            .finish()
    }
}

/// The typed authentication an indexer instance carries.
///
/// Closed and exhaustively matched — a new method is a new variant, never a
/// schema change. `Debug` redacts every secret via the per-credential impls
/// above.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum IndexerAuth {
    None,
    ApiKey(ApiKeyCredential),
    SessionCookie(SessionCookieCredential),
    FormLogin(FormLoginCredential),
    CaptchaGatedCookie(CaptchaCookieCredential),
}

impl IndexerAuth {
    /// The storage discriminator for this auth.
    #[must_use]
    pub const fn kind(&self) -> AuthKind {
        match self {
            Self::None => AuthKind::None,
            Self::ApiKey(_) => AuthKind::ApiKey,
            Self::SessionCookie(_) => AuthKind::SessionCookie,
            Self::FormLogin(_) => AuthKind::FormLogin,
            Self::CaptchaGatedCookie(_) => AuthKind::CaptchaGatedCookie,
        }
    }

    /// Whether this auth carries a secret that must be encrypted at rest.
    /// Only [`Self::None`] has none.
    #[must_use]
    pub const fn has_secret(&self) -> bool {
        !matches!(self, Self::None)
    }
}

#[cfg(test)]
mod test {
    use super::{
        ApiKeyCredential, AuthKind, CaptchaCookieCredential, FormLoginCredential, IndexerAuth,
        SessionCookieCredential,
    };

    #[test]
    fn auth_kind_round_trips_through_storage_string() {
        for kind in AuthKind::ALL {
            assert_eq!(Some(kind), AuthKind::parse(kind.as_str()));
        }
    }

    #[test]
    fn unknown_auth_kind_string_does_not_parse() {
        assert_eq!(None, AuthKind::parse("oauth2"));
        assert_eq!(None, AuthKind::parse(""));
    }

    #[test]
    fn kind_matches_variant() {
        assert_eq!(AuthKind::None, IndexerAuth::None.kind());
        assert_eq!(
            AuthKind::ApiKey,
            IndexerAuth::ApiKey(ApiKeyCredential::new("k".to_owned())).kind()
        );
        assert_eq!(
            AuthKind::SessionCookie,
            IndexerAuth::SessionCookie(SessionCookieCredential::new("c".to_owned())).kind()
        );
        assert_eq!(
            AuthKind::FormLogin,
            IndexerAuth::FormLogin(FormLoginCredential::new("u".to_owned(), "p".to_owned())).kind()
        );
        assert_eq!(
            AuthKind::CaptchaGatedCookie,
            IndexerAuth::CaptchaGatedCookie(CaptchaCookieCredential::new("c".to_owned())).kind()
        );
    }

    #[test]
    fn only_none_has_no_secret() {
        assert!(!IndexerAuth::None.has_secret());
        assert!(IndexerAuth::ApiKey(ApiKeyCredential::new("k".to_owned())).has_secret());
        assert!(
            IndexerAuth::FormLogin(FormLoginCredential::new("u".to_owned(), "p".to_owned()))
                .has_secret()
        );
    }

    #[test]
    fn debug_redacts_every_secret() {
        let api = format!("{:?}", ApiKeyCredential::new("supersecretkey".to_owned()));
        assert!(!api.contains("supersecretkey"), "api key leaked: {api}");

        let cookie = format!(
            "{:?}",
            SessionCookieCredential::new("sesscookie".to_owned())
        );
        assert!(!cookie.contains("sesscookie"), "cookie leaked: {cookie}");

        let captcha = format!("{:?}", CaptchaCookieCredential::new("capcookie".to_owned()));
        assert!(
            !captcha.contains("capcookie"),
            "captcha cookie leaked: {captcha}"
        );

        let form = format!(
            "{:?}",
            FormLoginCredential::new("alice".to_owned(), "hunter2".to_owned())
        );
        assert!(!form.contains("hunter2"), "password leaked: {form}");
        assert!(form.contains("alice"), "username should be visible: {form}");
    }

    #[test]
    fn whole_auth_debug_redacts() {
        let auth = IndexerAuth::ApiKey(ApiKeyCredential::new("topsecret".to_owned()));
        assert!(!format!("{auth:?}").contains("topsecret"));
    }
}

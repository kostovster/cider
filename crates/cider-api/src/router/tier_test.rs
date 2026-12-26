use std::collections::BTreeSet;

use axum::Router;
use axum::http::{Request, StatusCode};
use cider_core::Role;
use cider_storage::Storage;
use serde_json::{Value, json};

use crate::openapi::OPENAPI_JSON;
use crate::test_util::{
    bearer, cookie, csrf, json_request, respond, seed_admin_key, seed_session, seed_user,
};

use super::test_harness::router;

// Who a route lets in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    Anyone,
    AnyAccount,
    AnySession,
    AdminSession,
    Operator,
}

impl Tier {
    fn of(path: &str) -> Self {
        match path {
            "/ready"
            | "/api/version"
            | "/api/login"
            | "/api/bootstrap"
            | "/api/bootstrap/status" => Self::Anyone,
            "/api/me" | "/api/artwork" => Self::AnyAccount,
            "/api/logout" => Self::AnySession,
            other if other.starts_with("/api/me/") || other.starts_with("/api/request/") => {
                Self::AnySession
            }
            other if other.starts_with("/api/users") => Self::AdminSession,
            _operator => Self::Operator,
        }
    }

    const fn admits(self, caller: Caller) -> bool {
        match self {
            Self::Anyone => true,
            Self::AnyAccount => !matches!(caller, Caller::Nobody),
            Self::AnySession => matches!(caller, Caller::MemberSession | Caller::AdminSession),
            Self::AdminSession => matches!(caller, Caller::AdminSession),
            Self::Operator => matches!(caller, Caller::AdminSession | Caller::AdminKey),
        }
    }

    // How the document states a tier's sign-in: the credentials it takes, each
    // enough by itself, or one empty requirement where it asks for none.
    fn stated(self) -> Value {
        if self.admits(Caller::Nobody) {
            return json!([{}]);
        }
        [
            (Caller::AdminKey, "api_key"),
            (Caller::AdminSession, "session_cookie"),
        ]
        .into_iter()
        .filter(|(caller, _scheme)| self.admits(*caller))
        .map(|(_caller, scheme)| json!({ scheme: [] }))
        .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Caller {
    Nobody,
    MemberSession,
    AdminSession,
    AdminKey,
}

impl Caller {
    const ALL: [Self; 4] = [
        Self::Nobody,
        Self::MemberSession,
        Self::AdminSession,
        Self::AdminKey,
    ];
}

struct Accounts {
    member: i64,
    admin: i64,
    key: String,
}

#[tokio::test]
async fn every_documented_route_is_served_to_its_tier_alone() {
    let (router, storage, _dir) = router().await;
    let accounts = Accounts {
        key: seed_admin_key(&storage).await,
        member: seed_user(&storage, "member", "a long password", Role::User).await,
        admin: seed_user(&storage, "admin", "a long password", Role::Admin).await,
    };
    let mut tiers = BTreeSet::new();
    for (method, path) in documented() {
        let tier = Tier::of(&path);
        tiers.insert(tier);
        for caller in Caller::ALL {
            let status = status_for(&router, &storage, &accounts, caller, &method, &path).await;
            let served = !matches!(
                status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED
            );
            assert_eq!(
                tier.admits(caller),
                served,
                "{method} {path} is {tier:?}, and answered {caller:?} with {status}"
            );
            assert!(
                caller != Caller::Nobody || status != StatusCode::NOT_FOUND,
                "{method} {path} is documented and not routed"
            );
        }
    }
    assert_eq!(5, tiers.len(), "the document holds routes of every tier");
    storage.close().await;
}

#[test]
fn every_operation_states_the_sign_in_its_tier_takes() {
    for (method, path) in documented() {
        let operation = &OPENAPI_JSON["paths"][&path][method.to_lowercase()];
        let stated = operation
            .get("security")
            .or_else(|| OPENAPI_JSON.get("security"));
        let tier = Tier::of(&path);
        assert_eq!(Some(&tier.stated()), stated, "{method} {path} is {tier:?}");
    }
}

fn documented() -> Vec<(String, String)> {
    OPENAPI_JSON["paths"]
        .as_object()
        .expect("the document lists the paths")
        .iter()
        .flat_map(|(path, operations)| {
            operations
                .as_object()
                .expect("a path lists its methods")
                .keys()
                .map(|method| (method.to_uppercase(), path.clone()))
        })
        .collect()
}

// Each request comes in a session of its own, since some routes end sessions,
// and names ids nothing has, so none acts on a row another request needs.
async fn status_for(
    router: &Router,
    storage: &Storage,
    accounts: &Accounts,
    caller: Caller,
    method: &str,
    path: &str,
) -> StatusCode {
    let headers = match caller {
        Caller::Nobody => Vec::new(),
        Caller::MemberSession => session_of(storage, accounts.member).await,
        Caller::AdminSession => session_of(storage, accounts.admin).await,
        Caller::AdminKey => vec![bearer(&accounts.key)],
    };
    let request: Request<_> = json_request(method, &with_unknown_ids(path), &headers, None);
    respond(router, request).await.0
}

async fn session_of(storage: &Storage, user_id: i64) -> Vec<(&'static str, String)> {
    let (session, token) = seed_session(storage, user_id).await;
    vec![cookie(&session), csrf(&token)]
}

fn with_unknown_ids(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            if segment.starts_with('{') {
                "987654"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

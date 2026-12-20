#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::net::SocketAddr;

use cider_api::test_util::{now, seed_key};
use cider_api::{RouterDeps, build_router};
use cider_common::auth::api_key::GeneratedApiKey;
use cider_common::auth::session::SessionStore;
use cider_core::Role;
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{SqliteSessionStore, Storage};
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::http::Uri;
use tokio_tungstenite::tungstenite::{ClientRequestBuilder, Error};

const WS_SUBPROTOCOL: &str = "cider.v1";

async fn serve() -> (SocketAddr, Storage, TempDir, String) {
    let TestStorage { storage, dir } = storage().await;
    let user = storage
        .users()
        .create("op", "h", Role::Admin, now())
        .await
        .expect("user");
    let (session_id, _csrf) = {
        let store = SqliteSessionStore::new(storage.pool().clone());
        let s = store
            .create_session(user.id, 86_400, now(), None, None)
            .await
            .expect("session");
        (s.id, s.csrf_token)
    };

    let (router, _token) = build_router(RouterDeps::for_tests(storage.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (addr, storage, dir, session_id)
}

#[tokio::test]
async fn ws_answers_each_credential() {
    let (addr, storage, _dir, admin_session) = serve().await;
    let admin = storage
        .users()
        .by_username("op")
        .await
        .expect("read admin")
        .expect("admin row")
        .id;
    let user = storage
        .users()
        .create("bob", "h", Role::User, now())
        .await
        .expect("user")
        .id;
    let orphan = storage
        .users()
        .create("gone", "h", Role::Admin, now())
        .await
        .expect("orphan")
        .id;
    let admin_key = seed_key(&storage, admin).await;
    let user_key = seed_key_ignoring_role(&storage, user).await;
    let unmatched_key = GeneratedApiKey::mint(RouterDeps::TEST_SIGNING_KEY)
        .plaintext
        .to_string();
    let orphan_key = seed_key(&storage, orphan).await;
    let user_session = seed_session(&storage, user, now()).await;
    let expired_session = seed_session(&storage, admin, now() - 2 * 86_400).await;
    let orphan_session = seed_session(&storage, orphan, now()).await;
    cider_test_support::fault::delete_ignoring_foreign_keys(&storage, "users", orphan).await;

    let cases: [(&str, Option<&str>, Option<&str>, u16); 13] = [
        ("none", None, None, 401),
        ("admin key", Some(&admin_key), None, 101),
        ("user key", Some(&user_key), None, 403),
        ("unmatched key", Some(&unmatched_key), None, 401),
        ("orphan key", Some(&orphan_key), None, 401),
        ("admin session", None, Some(&admin_session), 101),
        ("user session", None, Some(&user_session), 403),
        ("expired session", None, Some(&expired_session), 401),
        ("orphan session", None, Some(&orphan_session), 401),
        (
            "admin key + user session",
            Some(&admin_key),
            Some(&user_session),
            403,
        ),
        (
            "admin key + expired session",
            Some(&admin_key),
            Some(&expired_session),
            101,
        ),
        (
            "user key + admin session",
            Some(&user_key),
            Some(&admin_session),
            101,
        ),
        (
            "unmatched key + admin session",
            Some(&unmatched_key),
            Some(&admin_session),
            101,
        ),
    ];
    let mut expected = Vec::new();
    let mut cells = Vec::new();
    for (name, key, session, status) in cases {
        expected.push(format!("{name}: {status}"));
        cells.push(format!(
            "{name}: {}",
            handshake_status(addr, key, session).await
        ));
    }

    assert_eq!(
        expected, cells,
        "each credential answers the /ws handshake with the expected status",
    );
    storage.close().await;
}

async fn seed_key_ignoring_role(storage: &Storage, user_id: i64) -> String {
    let key = GeneratedApiKey::mint(RouterDeps::TEST_SIGNING_KEY);
    cider_test_support::fault::insert_api_key_ignoring_role(
        storage,
        user_id,
        &key.key_hash,
        &key.prefix,
        now(),
    )
    .await;
    key.plaintext.to_string()
}

async fn seed_session(storage: &Storage, user_id: i64, created_at: i64) -> String {
    SqliteSessionStore::new(storage.pool().clone())
        .create_session(user_id, 86_400, created_at, None, None)
        .await
        .expect("session")
        .id
}

async fn handshake_status(addr: SocketAddr, key: Option<&str>, session: Option<&str>) -> u16 {
    let uri: Uri = format!("ws://{addr}/ws").parse().expect("uri");
    let mut request = ClientRequestBuilder::new(uri).with_sub_protocol(WS_SUBPROTOCOL);
    if let Some(key) = key {
        request = request.with_sub_protocol(key);
    }
    if let Some(session) = session {
        request = request.with_header("cookie", format!("cider_session={session}"));
    }
    match tokio_tungstenite::connect_async(request).await {
        Ok((_socket, response)) => response.status().as_u16(),
        Err(Error::Http(response)) => response.status().as_u16(),
        Err(other) => panic!("the handshake neither upgraded nor was refused: {other:?}"),
    }
}

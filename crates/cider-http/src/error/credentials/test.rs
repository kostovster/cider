use reqwest::{RequestBuilder, StatusCode};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::error::test::{assert_struck, echo_server, upstream_body};
use crate::error::{HttpError, MAX_UPSTREAM_BODY_BYTES, map_response, send};

const MEDIABROWSER_KEY: &str = "0123456789abcdef0123456789abcdef";

async fn echoed_error(request: RequestBuilder) -> HttpError {
    map_response(send(request).await.expect("response")).await
}

async fn answering(status: u16, body: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .mount(&server)
        .await;
    server
}

async fn authorized_error(server: &MockServer, authorization: &str) -> HttpError {
    echoed_error(
        reqwest::Client::new()
            .post(format!("{}/Library/Refresh", server.uri()))
            .header("Authorization", authorization),
    )
    .await
}

fn body_tail(err: &HttpError) -> &str {
    let body = upstream_body(err);
    body.get(body.len().saturating_sub(64)..).unwrap_or(body)
}

#[tokio::test]
async fn an_echoed_credential_header_is_struck_from_the_error() {
    let server = echo_server().await;
    let err = echoed_error(
        reqwest::Client::new()
            .post(format!("{}/api", server.uri()))
            .header("X-API-Key", "hdr-key-1")
            .bearer_auth("bearer-tok-2")
            .header("Cookie", "theme=dark; bb_session=cookie-sess-3")
            .header("X-Request-Id", "visible-id"),
    )
    .await;
    assert_struck(&err, &["hdr-key-1", "bearer-tok-2", "cookie-sess-3"]);
    let body = upstream_body(&err);
    assert!(
        body.contains("<redacted>"),
        "each struck credential leaves a marker: {body}"
    );
    assert!(
        body.contains("visible-id"),
        "non-credential headers stay: {body}"
    );
}

#[tokio::test]
async fn a_basic_credential_is_struck_decoded_too() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_string("basic-user-5 may not log in with basic-pass-6"),
        )
        .mount(&server)
        .await;
    let err = echoed_error(
        reqwest::Client::new()
            .post(format!("{}/jsonrpc", server.uri()))
            .basic_auth("basic-user-5", Some("basic-pass-6")),
    )
    .await;
    assert_struck(&err, &["basic-user-5", "basic-pass-6"]);
    assert_eq!(
        "<redacted> may not log in with <redacted>",
        upstream_body(&err)
    );
}

#[tokio::test]
async fn a_basic_credential_that_decodes_to_no_login_is_struck_as_sent() {
    // `nocolon-user` with no `:`, and two bytes that are not UTF-8 before
    // `:pw-9`, each base64-encoded.
    for credential in ["bm9jb2xvbi11c2Vy", "//46cHctOQ=="] {
        let server = echo_server().await;
        let err = echoed_error(
            reqwest::Client::new()
                .post(format!("{}/api", server.uri()))
                .header("Authorization", format!("Basic {credential}")),
        )
        .await;
        assert_struck(&err, &[credential]);
        let body = upstream_body(&err);
        assert!(
            body.contains("127.0.0.1"),
            "{credential}: only the credential itself is struck: {body}"
        );
    }
}

#[tokio::test]
async fn a_scheme_credential_that_is_not_basic_is_struck_as_sent() {
    let server = echo_server().await;
    let err = echoed_error(
        reqwest::Client::new()
            .post(format!("{}/api", server.uri()))
            .header("Authorization", "Basic not*base64")
            .header("X-Auth", "Digest ZGlnZXN0OnVzZXI="),
    )
    .await;
    assert_struck(&err, &["not*base64", "ZGlnZXN0OnVzZXI="]);
    let body = upstream_body(&err);
    assert!(
        body.contains("127.0.0.1"),
        "only the credentials themselves are struck: {body}"
    );
}

#[tokio::test]
async fn map_response_strikes_a_bare_token_from_a_mediabrowser_authorization() {
    let server = answering(401, MEDIABROWSER_KEY).await;
    let err = authorized_error(
        &server,
        &format!("MediaBrowser Token=\"{MEDIABROWSER_KEY}\""),
    )
    .await;
    assert_struck(&err, &[MEDIABROWSER_KEY]);
    assert_eq!("<redacted>", upstream_body(&err));
}

#[tokio::test]
async fn map_response_strikes_an_unquoted_auth_param_token() {
    let server = answering(401, MEDIABROWSER_KEY).await;
    let err = authorized_error(&server, &format!("MediaBrowser Token={MEDIABROWSER_KEY}")).await;
    assert_struck(&err, &[MEDIABROWSER_KEY]);
    assert_eq!("<redacted>", upstream_body(&err));
}

#[tokio::test]
async fn map_response_strikes_the_token_among_other_auth_params() {
    let server = answering(401, &format!("{MEDIABROWSER_KEY} is not a key of cider")).await;
    let err = authorized_error(
        &server,
        &format!(r#"MediaBrowser Client="cider", Device="d", Token="{MEDIABROWSER_KEY}""#),
    )
    .await;
    assert_struck(&err, &[MEDIABROWSER_KEY]);
    assert_eq!("<redacted> is not a key of cider", upstream_body(&err));
}

#[tokio::test]
async fn an_empty_auth_param_value_is_not_recorded() {
    let body = "the token \"\" was rejected = denied";
    let server = answering(401, body).await;
    let err = authorized_error(&server, r#"MediaBrowser Token="""#).await;
    assert_eq!(body, upstream_body(&err));
}

#[tokio::test]
async fn an_unterminated_quoted_auth_param_is_not_recorded() {
    let body = "the token \" \" was rejected: \"unauthorized\"";
    let server = answering(401, body).await;
    let err = authorized_error(&server, r#"MediaBrowser Token=""#).await;
    assert_eq!(body, upstream_body(&err));
}

#[tokio::test]
async fn a_blank_quoted_auth_param_is_not_recorded() {
    let body = "the token \" \" was rejected: \"unauthorized\"";
    let server = answering(401, body).await;
    let err = authorized_error(&server, r#"MediaBrowser Token=" ""#).await;
    assert_eq!(body, upstream_body(&err));
}

#[tokio::test]
async fn a_padded_basic_credential_records_no_auth_param() {
    // A token68 whose text before the padding carries the `key` marker:
    // split as an auth-param it would yield the needle `=`.
    let credential = "aKeyaKeyaKeyZA==";
    let server = answering(401, &format!("a=b&c=%3D&pad=== {credential} %3D%3D=done")).await;
    let err = authorized_error(&server, &format!("Basic {credential}")).await;
    assert_struck(&err, &[credential]);
    assert_eq!(
        "a=b&c=%3D&pad=== <redacted> %3D%3D=done",
        upstream_body(&err)
    );
}

#[tokio::test]
async fn a_bearer_token68_with_padding_is_unchanged() {
    let token = "abcWebhookTokenxyz==";
    let server = answering(401, &format!("a=b&c=%3D&pad=== {token} %3D%3D=done")).await;
    let err = echoed_error(
        reqwest::Client::new()
            .post(format!("{}/hook", server.uri()))
            .bearer_auth(token),
    )
    .await;
    assert_struck(&err, &[token]);
    assert_eq!(
        "a=b&c=%3D&pad=== <redacted> %3D%3D=done",
        upstream_body(&err)
    );
}

#[tokio::test]
async fn a_short_flag_cookie_leaves_the_rest_of_the_body_readable() {
    let server = echo_server().await;
    let err = echoed_error(
        reqwest::Client::new()
            .post(format!("{}/api", server.uri()))
            .header(
                "Cookie",
                "bb_ssl=1; remember_web_59ba=remember-me-10; bb_session=s9",
            ),
    )
    .await;
    assert_struck(&err, &["remember-me-10", "s9"]);
    let body = upstream_body(&err);
    assert!(
        body.contains("127.0.0.1"),
        "a one-character flag cookie value must not strike every `1` in the body: {body}"
    );
}

#[tokio::test]
async fn an_echoed_query_credential_is_struck_as_the_url_carried_it() {
    let server = echo_server().await;
    let err =
        echoed_error(reqwest::Client::new().post(format!("{}/api?apikey=k/y z+1", server.uri())))
            .await;
    assert_struck(&err, &["k/y%20z+1", "y%20z"]);
}

#[tokio::test]
async fn an_echoed_credential_query_parameter_is_struck_in_every_encoding() {
    let server = echo_server().await;
    let err = echoed_error(
        reqwest::Client::new()
            .post(format!("{}/api", server.uri()))
            .query(&[
                ("t", "search"),
                ("apikey", "q key/1+2"),
                ("X-Plex-Token", "plex-tok"),
            ]),
    )
    .await;
    assert_struck(&err, &["q key/1+2", "q+key%2F1%2B2", "plex-tok"]);
    assert!(
        upstream_body(&err).contains("t=search"),
        "non-credential query parameters stay: {}",
        upstream_body(&err)
    );
}

#[tokio::test]
async fn an_echoed_form_credential_is_struck_from_the_error() {
    let server = echo_server().await;
    let err = echoed_error(
        reqwest::Client::new()
            .post(format!("{}/login", server.uri()))
            .form(&[("username", "bob"), ("password", "form-pass-4")]),
    )
    .await;
    assert_struck(&err, &["form-pass-4"]);
    assert!(
        upstream_body(&err).contains("username=bob"),
        "non-credential form fields stay: {}",
        upstream_body(&err)
    );
}

#[tokio::test]
async fn an_echoed_json_credential_is_struck_from_the_error() {
    let server = echo_server().await;
    let err = echoed_error(
        reqwest::Client::new()
            .post(format!("{}/login", server.uri()))
            .json(&serde_json::json!({
                "apikey": "json-key-5",
                "nested": [{ "token": "json-tok-6" }],
                "api_keys": ["json-arr-key-11"],
                "user_token": 90_817_263,
                "query": "kept-text",
            })),
    )
    .await;
    assert_struck(
        &err,
        &["json-key-5", "json-tok-6", "json-arr-key-11", "90817263"],
    );
    assert!(
        upstream_body(&err).contains("kept-text"),
        "non-credential JSON fields stay: {}",
        upstream_body(&err)
    );
}

#[tokio::test]
async fn a_streamed_request_body_withholds_the_error_body() {
    let server = echo_server().await;
    let form = reqwest::multipart::Form::new().text(
        "urls",
        "magnet:?xt=urn:btih:abc&tr=https%3A%2F%2Ft.example%2Fannounce%3Fpasskey%3Dmagnet-pk-7",
    );
    let err = echoed_error(
        reqwest::Client::new()
            .post(format!("{}/add", server.uri()))
            .multipart(form),
    )
    .await;
    assert_struck(&err, &["magnet-pk-7"]);
    assert_eq!("<body withheld>", upstream_body(&err));
    assert_eq!(Some(StatusCode::BAD_REQUEST), err.status());
}

#[tokio::test]
async fn a_credential_cut_at_the_body_cap_leaves_no_prefix() {
    let secret = "cut-secret-cut-secret";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500).set_body_string(format!(
            "{}{secret}",
            "x".repeat(MAX_UPSTREAM_BODY_BYTES - 6)
        )))
        .mount(&server)
        .await;
    let err = map_response(
        send(
            reqwest::Client::new()
                .get(format!("{}/big", server.uri()))
                .query(&[("apikey", secret)]),
        )
        .await
        .expect("response"),
    )
    .await;
    assert!(
        !upstream_body(&err).contains(&secret[..6]),
        "no prefix of a credential cut at the cap may survive: …{}",
        body_tail(&err)
    );
}

#[tokio::test]
async fn the_longest_of_several_credentials_cut_at_the_body_cap_leaves_no_prefix() {
    let longest = "z-long-secret-z-long-secret";
    let server = answering(
        500,
        &format!("{}{longest}", "x".repeat(MAX_UPSTREAM_BODY_BYTES - 20)),
    )
    .await;
    let err = echoed_error(
        reqwest::Client::new()
            .post(format!("{}/big", server.uri()))
            .query(&[("apikey", "a-short-key"), ("token", longest)]),
    )
    .await;
    assert_eq!(
        "x".repeat(64),
        body_tail(&err),
        "no part of the longer credential may stand before the cut"
    );
}

#[tokio::test]
async fn a_whole_credential_just_inside_the_body_cap_is_struck_not_cut() {
    let secret = "cut-secret-cut-secret";
    let tail = secret.len() - 2;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500).set_body_string(format!(
            "{}{secret}{}",
            "x".repeat(MAX_UPSTREAM_BODY_BYTES - secret.len() - tail),
            "y".repeat(tail + 64)
        )))
        .mount(&server)
        .await;
    let err = map_response(
        send(
            reqwest::Client::new()
                .get(format!("{}/big", server.uri()))
                .query(&[("apikey", secret)]),
        )
        .await
        .expect("response"),
    )
    .await;
    assert!(
        !upstream_body(&err).contains(&secret[..6]),
        "a credential that ends inside the cap must be struck whole: …{}",
        body_tail(&err)
    );
}

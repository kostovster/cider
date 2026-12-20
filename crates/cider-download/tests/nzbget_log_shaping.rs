#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::config::SecretString;
use cider_common::log_capture::LogCapture;
use cider_download::{
    CategoryWrites, DownloadClient, DownloadClientAuthKind, DownloadClientConfig, DownloadClientId,
    DownloadClientKind, DownloadHandle,
};
use serde_json::json;
use url::Url;
use wiremock::matchers::body_partial_json;
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn no_log_line_carries_the_password() {
    const PASSWORD: &str = "MARKpwd5e1f0c9a";
    let capture = LogCapture::ciderd();
    let server = MockServer::builder().start().await;
    for list in ["listgroups", "history"] {
        Mock::given(body_partial_json(json!({"method": list})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"version": "1.1", "id": 1, "result": []})),
            )
            .mount(&server)
            .await;
    }
    let client = nzbget(&server, "MARKpwclient", PASSWORD);

    client
        .remove(
            &DownloadHandle {
                client_id: DownloadClientId::new(1),
                external_id: "11:b229971d71c32687".to_owned(),
            },
            true,
        )
        .await
        .expect("nothing is left to remove");
    Mock::given(body_partial_json(json!({"method": "listgroups"})))
        .respond_with(ResponseTemplate::new(500).set_body_string(format!("echo {PASSWORD}")))
        .with_priority(1)
        .mount(&server)
        .await;
    client.health().await.expect_err("NZBGet fails");

    assert!(
        capture.has_line_with(&[
            "MARKpwclient",
            "NZBGet lists no job under this handle",
            "11:b229971d71c32687",
        ]),
        "the adapter logged the handle it found nothing under; captured:\n{}",
        capture.text(),
    );
    assert!(
        !capture.text().contains(PASSWORD),
        "no line carries the password; captured:\n{}",
        capture.text(),
    );
}

fn nzbget(server: &MockServer, name: &str, password: &str) -> Box<dyn DownloadClient> {
    cider_download::build(
        DownloadClientKind::Nzbget,
        DownloadClientConfig {
            username: Some(SecretString::new("nzbget")),
            password: Some(SecretString::new(password)),
            category_writes: CategoryWrites::CreateWhenMissing,
            ..DownloadClientConfig::for_test(
                name,
                Url::parse(&server.uri()).expect("server url"),
                DownloadClientAuthKind::Password,
            )
        },
    )
    .expect("build the NZBGet client")
}

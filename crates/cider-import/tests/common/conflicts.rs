use std::time::Duration;

use tokio::task::JoinHandle;
use url::Url;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers};

use cider_events::{BusConfig, EventBus, SafeWebhookUrl, Subscriber};

// The destination of a last conflict event a test publishes itself: once it has arrived, every event published before it has too.
pub const SENTINEL: &str = "/sentinel";

// An event bus delivering import-conflict events to a capture server of its own, one delivery at a time, so they arrive in publish order.
pub struct Capture {
    pub server: MockServer,
    pub bus: EventBus,
    _dispatcher: JoinHandle<()>,
}

pub async fn capture() -> Capture {
    let server = MockServer::builder().start().await;
    Mock::given(matchers::method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let url = Url::parse(&format!("{}/hook", server.uri())).expect("subscriber url");
    let subscriber = Subscriber::new(
        "conflicts",
        SafeWebhookUrl::from_url_trusted(url),
        None,
        vec!["cider.media.import_conflict.v1".to_owned()],
    );
    let (bus, dispatcher) = EventBus::start(
        BusConfig {
            workers: 1,
            ..BusConfig::default()
        },
        vec![subscriber],
    )
    .expect("event bus");
    Capture {
        server,
        bus,
        _dispatcher: dispatcher,
    }
}

// The destinations of the conflict events `server` received, in order, once the [`SENTINEL`] one has arrived.
pub async fn destinations(server: &MockServer) -> Vec<String> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let destinations: Vec<String> = server
                .received_requests()
                .await
                .expect("received requests recorded")
                .iter()
                .map(|request| {
                    let event: serde_json::Value =
                        serde_json::from_slice(&request.body).expect("event body is json");
                    event["data"]["destination_path"]
                        .as_str()
                        .expect("a destination path")
                        .to_owned()
                })
                .collect();
            if destinations.iter().any(|path| path == SENTINEL) {
                return destinations;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the sentinel event arrives")
}

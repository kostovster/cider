//! The CloudEvents 1.0 structured-mode envelope.
//!
//! Only structured mode is implemented — binary mode (CloudEvents
//! attributes in `ce-*` HTTP headers) is out of scope.

use cider_common::rfc3339;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::event::{EVENT_SOURCE, Event};

/// The CloudEvents `specversion` cider emits.
pub const SPEC_VERSION: &str = "1.0";
/// The CloudEvents `datacontenttype` — every event's `data` is JSON.
pub const DATA_CONTENT_TYPE: &str = "application/json";

/// A CloudEvents 1.0 envelope in structured mode.
///
/// Field order mirrors the spec example for readable wire output; serde
/// (de)serializes by name regardless. `data` is a generic JSON value so the
/// envelope stays event-agnostic — the typed `data` schemas live on the
/// per-event payload structs in [`crate::event`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CloudEvent {
    /// Always `"1.0"`.
    pub specversion: String,
    /// Unique event id (uuid v4) — the subscriber dedup key.
    pub id: String,
    /// Event source. Always `"cider"`.
    pub source: String,
    /// Event type, e.g. `cider.media.imported.v1`.
    #[serde(rename = "type")]
    pub event_type: String,
    /// RFC3339 emission timestamp.
    #[schema(value_type = String, format = DateTime)]
    #[serde(serialize_with = "rfc3339::serialize_zulu")]
    pub time: Timestamp,
    /// Always `"application/json"`.
    pub datacontenttype: String,
    /// The entity the event is about, e.g. `movie/12345`.
    pub subject: String,
    /// The typed event payload.
    pub data: serde_json::Value,
}

impl Event {
    /// Wrap this event in a CloudEvents 1.0 envelope with a fresh uuid v4 `id`
    /// stamped at `time`.
    ///
    /// # Errors
    /// Returns [`serde_json::Error`] if the payload fails to serialize —
    /// unreachable for the plain DTO payloads.
    pub fn as_cloudevents_at(&self, time: Timestamp) -> Result<CloudEvent, serde_json::Error> {
        self.data().map(|data| CloudEvent {
            specversion: SPEC_VERSION.to_owned(),
            id: Uuid::new_v4().to_string(),
            source: EVENT_SOURCE.to_owned(),
            event_type: self.event_type().to_owned(),
            time,
            datacontenttype: DATA_CONTENT_TYPE.to_owned(),
            subject: self.subject(),
            data,
        })
    }

    /// Wrap this event in a CloudEvents 1.0 envelope, stamped at the current
    /// time with a fresh uuid v4 `id`.
    ///
    /// # Errors
    /// Returns [`serde_json::Error`] if the payload fails to serialize —
    /// unreachable for the plain DTO payloads.
    pub fn as_cloudevents(&self) -> Result<CloudEvent, serde_json::Error> {
        self.as_cloudevents_at(Timestamp::now())
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use jiff::Timestamp;

    use super::{CloudEvent, DATA_CONTENT_TYPE, SPEC_VERSION};
    use crate::event::{EVENT_SOURCE, Event, FilePayload, MediaImported};
    use cider_core::{QualityTier, TmdbId};

    fn imported() -> Event {
        Event::MediaImported(MediaImported {
            movie_id: 42,
            tmdb_id: TmdbId::try_from(550_i64).expect("valid tmdb id"),
            title: "Fight Club".to_owned(),
            year: Some(1999),
            file: FilePayload::new("/lib/x.mkv".to_owned(), 1024, QualityTier::BluRay1080p),
        })
    }

    #[test]
    fn envelope_carries_all_cloudevents_1_0_attributes() {
        let time = Timestamp::from_second(1_700_000_000).expect("time");
        let ce = imported().as_cloudevents_at(time).expect("envelope");
        assert_eq!(SPEC_VERSION, ce.specversion);
        assert_eq!(EVENT_SOURCE, ce.source);
        assert_eq!("cider.media.imported.v1", ce.event_type);
        assert_eq!(DATA_CONTENT_TYPE, ce.datacontenttype);
        assert_eq!("movie/42", ce.subject);
        assert_eq!(time, ce.time);
        assert_eq!(42, ce.data["movie_id"].as_i64().expect("movie_id"));
    }

    fn instant(text: &str) -> Timestamp {
        text.parse().expect("the instant parses")
    }

    #[test]
    fn the_time_is_written_with_its_fraction_in_three_six_or_nine_digits_and_a_z() {
        assert_eq!(
            [
                "2026-11-17T10:00:00Z",
                "2026-11-17T10:00:00.500Z",
                "2026-11-17T10:00:00.123Z",
                "2026-11-17T10:00:00.123400Z",
                "2026-11-17T10:00:00.123456Z",
                "2026-11-17T10:00:00.123456780Z",
                "2026-11-17T10:00:00.123456789Z",
            ]
            .map(serde_json::Value::from),
            [
                "2026-11-17T10:00:00Z",
                "2026-11-17T10:00:00.5Z",
                "2026-11-17T10:00:00.123Z",
                "2026-11-17T10:00:00.1234Z",
                "2026-11-17T10:00:00.123456Z",
                "2026-11-17T10:00:00.12345678Z",
                "2026-11-17T10:00:00.123456789Z",
            ]
            .map(|text| {
                let envelope = imported()
                    .as_cloudevents_at(instant(text))
                    .expect("envelope");
                serde_json::to_value(envelope).expect("the envelope serializes")["time"].clone()
            }),
        );
    }

    #[test]
    fn the_time_reads_back_from_the_text_it_was_written_as() {
        let written = [
            "2026-11-17T10:00:00Z",
            "2026-11-17T10:00:00.500Z",
            "2026-11-17T10:00:00.123400Z",
            "2026-11-17T10:00:00.123456780Z",
            "2026-11-17T10:00:00.123456789Z",
        ];
        assert_eq!(
            written.map(instant),
            written.map(|text| {
                let mut value = serde_json::to_value(
                    imported()
                        .as_cloudevents_at(instant("2026-11-17T00:00:00Z"))
                        .expect("envelope"),
                )
                .expect("the envelope serializes");
                value["time"] = serde_json::Value::from(text);
                serde_json::from_value::<CloudEvent>(value)
                    .expect("the envelope deserializes")
                    .time
            }),
        );
    }

    #[test]
    fn id_is_a_uuid_v4() {
        let ce = imported().as_cloudevents().expect("envelope");
        let parsed = uuid::Uuid::parse_str(&ce.id).expect("id is a uuid");
        assert_eq!(
            uuid::Version::Random,
            parsed.get_version().expect("version")
        );
    }

    #[test]
    fn two_envelopes_get_distinct_ids() {
        let first = imported().as_cloudevents().expect("first");
        let second = imported().as_cloudevents().expect("second");
        assert_ne!(first.id, second.id, "each event gets a unique id");
    }

    #[test]
    fn envelope_round_trips_through_json() {
        let time = Timestamp::from_second(1_700_000_000).expect("time");
        let ce = imported().as_cloudevents_at(time).expect("envelope");
        let json = serde_json::to_string(&ce).expect("serialize");
        let back: super::CloudEvent = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(ce, back);
        assert!(json.contains("\"type\":\"cider.media.imported.v1\""));
    }
}

//! In-memory CloudEvents 1.0 emitter and webhook subscriber registry.
//!
//! cider's outbound notification surface. An
//! [`EventBus`] takes typed [`Event`]s, wraps each in a [`CloudEvent`] 1.0
//! envelope, and fans it out over HTTP to the [`Subscriber`]s whose event-type
//! globs match — under a bounded queue, an N-worker delivery pool, a fixed
//! 5s/30s/5min retry schedule, drop-and-count backpressure, and per-subscriber
//! [`SubscriberHealth`].
//!
//! Delivery is in-memory (events are dropped, never persisted, under
//! backpressure) and filtering is a minimal `*`-glob over the event type.

pub mod bus;
pub mod delivery;
pub mod envelope;
pub mod event;
pub mod glob;
pub mod health;
pub mod library;
pub mod subscriber;
pub mod url;

pub use bus::{BusConfig, DEFAULT_QUEUE_CAPACITY, DEFAULT_WORKERS, EventBus, PublishError};
pub use delivery::{RETRY_SCHEDULE, deliver, delivery_client};
pub use envelope::{CloudEvent, DATA_CONTENT_TYPE, SPEC_VERSION};
pub use event::{
    AlbumGrabbed, AlbumImported, AlbumImportedPartial, CleanedEpisode, CleanedMovie, EVENT_SOURCE,
    EpisodeFilePayload, EpisodeGrabbed, EpisodeImportConflict, EpisodeImported, EpisodeUpgraded,
    Event, FilePayload, IndexerFailed, MediaCleaned, MediaGrabbed, MediaImportConflict,
    MediaImported, MediaUpgraded, MissingTrack, RequestApproved, RequestCompleted, RequestCreated,
    RequestDeclined, TYPE_ALBUM_IMPORTED_PARTIAL, TYPE_MEDIA_CLEANED, TrackImportConflict,
    TrackPayload,
};
pub use health::{DeliveryOutcome, HealthSnapshot, OutcomeRecord, SubscriberHealth};
pub use library::{LibraryChange, LibraryChangeAction, LibraryPublisher, NoopLibraryPublisher};
pub use subscriber::{BearerToken, Subscriber};
pub use url::{SafeWebhookUrl, WebhookUrlError};

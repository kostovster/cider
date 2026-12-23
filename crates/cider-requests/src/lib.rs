//! The requests orchestrator.
//!
//! A user submits a [`Request`](cider_core::Request) for a movie or series;
//! an admin (or an auto-approve rule) approves it, which adds the target to the
//! library; an import later satisfies it, which completes it. [`RequestService`]
//! drives that lifecycle, composing storage, the event bus, and two inverted
//! ports (existence validation, library-add) so it never depends on the peer
//! orchestrators.

mod delivery;
mod eligibility;
mod error;
mod ports;
mod service;

pub use delivery::SeriesRequestDelivery;
pub use eligibility::{Eligibility, SeasonCoverage, Standing};
pub use error::RequestError;
pub use ports::{
    LibraryError, MetadataLookupError, RequestLibrary, RequestMetadata, SeriesListing, TitleHold,
};
pub use service::{
    Approver, ImportedTarget, RemovedTargetsReconcile, RequestService, UndoneRequest,
};

//! The calendar's releases and its iCal feed.
//!
//! [`ical`] serves the public `GET /api/calendar.ics`, authenticated by a
//! revocable `?token=` in place of an api key; [`tokens`] holds the authenticated
//! `/api/calendar/tokens` routes that issue, list and revoke those tokens;
//! [`view`] holds the `GET /api/calendar` wire views.

pub mod ical;
pub(crate) mod items;
pub mod tokens;
pub mod view;

pub use ical::calendar_ics;
pub use tokens::{
    CalendarTokenViewDto, CreateCalendarTokenRequest, CreatedCalendarToken, create_calendar_token,
    list_calendar_tokens, revoke_calendar_token,
};

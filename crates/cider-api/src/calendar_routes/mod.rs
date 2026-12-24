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

use axum::routing::{delete, get};

use crate::operator_routes::OperatorRoutes;

pub use ical::calendar_ics;
pub use tokens::{
    CalendarTokenViewDto, CreateCalendarTokenRequest, CreatedCalendarToken, create_calendar_token,
    list_calendar_tokens, revoke_calendar_token,
};

const ROUTE_CALENDAR_TOKENS: &str = "/api/calendar/tokens";
const ROUTE_CALENDAR_TOKEN_BY_ID: &str = "/api/calendar/tokens/{id}";

pub(crate) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_CALENDAR_TOKENS,
            get(list_calendar_tokens).post(create_calendar_token),
        )
        .route(ROUTE_CALENDAR_TOKEN_BY_ID, delete(revoke_calendar_token))
}

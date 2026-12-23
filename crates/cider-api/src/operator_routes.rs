//! The list the operator's routes are registered on.

use std::vec;

use axum::routing::MethodRouter;

use crate::state::ApiState;

type OperatorRoute = (&'static str, MethodRouter<ApiState>);

/// The routes behind the operator's auth layer, each path with its methods.
// Data rather than a `Router`, so the gating tests can walk every path and
// method registered behind that layer.
#[derive(Default)]
pub struct OperatorRoutes(Vec<OperatorRoute>);

impl OperatorRoutes {
    pub fn route(mut self, path: &'static str, methods: MethodRouter<ApiState>) -> Self {
        self.0.push((path, methods));
        self
    }

    pub fn merge(mut self, area: Self) -> Self {
        self.0.extend(area.0);
        self
    }
}

impl IntoIterator for OperatorRoutes {
    type Item = OperatorRoute;
    type IntoIter = vec::IntoIter<OperatorRoute>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

//! THROWAWAY PROTOTYPE, 2026-12-22. It passed 135 of 135 access checks and 2,742 of 2,751 corpus cases.
//! It uses camelCase names and pages with `nodes`. The product uses the names and the lists of REST.
//!
//! `POST /graphql`: each field calls a REST endpoint of the same app in process.
#![forbid(unsafe_code)]

pub mod http_api;
pub mod limits;
pub mod rest;
pub mod run;
pub mod schema;

use apollo_compiler::collections::HashMap;
use apollo_compiler::schema::Implementers;
use apollo_compiler::{Name, Schema, validation::Valid};
use jerrycan_core::{App, Extension, Headers, Internal, RawBody, post};
pub use limits::Limits;
use std::sync::Arc;

/// The schema, and the table from its fields to the REST operations.
pub struct Api {
    pub schema: Valid<Schema>,
    pub implementers: HashMap<Name, Implementers>,
    pub table: schema::Table,
    pub limits: Limits,
}
pub struct GraphQl {
    pub openapi: serde_json::Value,
    pub limits: Limits,
}

impl GraphQl {
    pub fn from_openapi(doc: &str) -> Self {
        let openapi = serde_json::from_str(doc).expect("openapi.json is valid JSON");
        Self { openapi, limits: Limits::default() }
    }
    pub fn build(self) -> Api {
        let table = schema::build(&self.openapi);
        let schema = Schema::parse_and_validate(&table.sdl, "schema.graphql");
        let schema = schema.unwrap_or_else(|e| panic!("openapi.json gives no valid schema:\n{}", e.errors));
        Api { implementers: schema.implementers_map(), schema, table, limits: self.limits }
    }
}

impl Extension for GraphQl {
    fn register(self, mut app: App) -> App {
        let api = Arc::new(self.build());
        for op in &api.table.ops {
            app = app.expect_route(op.method.clone(), &op.path);
        }
        let path = format!("{}/graphql", api.table.base);
        let handler = move |rest: Internal, headers: Headers, body: RawBody| {
            let api = api.clone();
            async move { http_api::handle(api, rest, headers, body).await }
        };
        app.route(&path, post(handler).body_limit(256 << 10))
    }
}

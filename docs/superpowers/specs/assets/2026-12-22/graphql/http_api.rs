//! GraphQL over HTTP, and the order of the checks.
use crate::{Api, limits, run};
use apollo_compiler::parser::{Parser, SourceMap};
use apollo_compiler::response::{ExecutionResponse, GraphQLError, JsonMap};
use apollo_compiler::{ExecutableDocument, introspection, request, validation::Valid};
use http::{HeaderValue, StatusCode, header};
use jerrycan_core::{Error, Headers, Internal, IntoResponse, JcBody, RawBody, Response, Result};
use std::sync::Arc;

/// The query did not run: there is no `data`.
type Refused = (StatusCode, Vec<GraphQLError>);

/// A document that passed all checks.
pub struct Ready {
    pub doc: Valid<ExecutableDocument>,
    pub name: Option<String>,
    pub vars: Valid<JsonMap>,
}

pub async fn handle(api: Arc<Api>, rest: Internal, headers: Headers, body: RawBody) -> Result<Response> {
    // `Json<T>` does not check the type. This check also stops a form of a foreign site.
    let sent = headers.get("content-type").unwrap_or_default().split(';').next();
    if !sent.unwrap_or_default().trim().eq_ignore_ascii_case("application/json") {
        return Err(Error::unsupported_media_type());
    }
    let only_json = headers.get("accept").is_some_and(|a| !a.contains("graphql-response") && !a.contains("*/*"));
    let out = match check(&api, &body.0) {
        Ok(ready) => execute(&api, rest, ready).await,
        Err(e) => Err(e),
    };
    let (status, json) = match &out {
        Ok(out) => (StatusCode::OK, capped(out, api.limits.answer)),
        Err((status, errors)) => (*status, capped(&serde_json::json!({ "errors": errors }), usize::MAX)),
    };
    let json = json.ok_or_else(|| Error::unprocessable("the answer is too large, ask for less rows"))?;
    // GraphQL over HTTP: only a 2xx has the old type, also for a client that accepts only this type.
    let old = only_json && out.is_ok();
    let kind = if old { "application/json" } else { "application/graphql-response+json" };
    let mut r = http::Response::new(JcBody::full(json));
    *r.status_mut() = status;
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    Ok(r.into_response())
}

async fn execute(api: &Arc<Api>, rest: Internal, r: Ready) -> std::result::Result<ExecutionResponse, Refused> {
    let op = r.doc.operations.get(r.name.as_deref()).map_err(|e| refuse_request(&e, &r.doc.sources))?;
    let out = run::run(api, &rest, &r.doc, op, &r.vars).await;
    out.map_err(|e| refuse_request(&e, &r.doc.sources))
}

pub fn check(api: &Api, body: &[u8]) -> std::result::Result<Ready, Refused> {
    let l = &api.limits;
    let refuse = |status, code: &str, text: String| {
        let mut e = GraphQLError::new(text, None, &Default::default());
        e.extensions.insert("code", code.into());
        (status, vec![e])
    };
    let invalid = |code, text| refuse(StatusCode::UNPROCESSABLE_ENTITY, code, text);
    let first = |errors: &apollo_compiler::validation::DiagnosticList| -> Vec<GraphQLError> {
        errors.iter().take(5).map(|d| d.to_json()).collect()
    };
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        query: String,
        operation_name: Option<String>,
        variables: Option<JsonMap>,
    }
    let req: Request = serde_json::from_slice(body).map_err(|e| match e.is_data() {
        true => invalid("GRAPHQL_REQUEST", e.to_string()),
        false => refuse(StatusCode::BAD_REQUEST, "GRAPHQL_REQUEST", e.to_string()),
    })?;
    // The parser limit also counts the levels of an input value.
    let mut parser = Parser::new().recursion_limit(64).token_limit(l.tokens);
    let ast = parser.parse_ast(req.query, "query").map_err(|e| (StatusCode::BAD_REQUEST, first(&e.errors)))?;
    let doc = ast.to_executable_validate(&api.schema);
    let doc = doc.map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, first(&e.errors)))?;
    let name = req.operation_name;
    let op = doc.operations.get(name.as_deref()).map_err(|e| refuse_request(&e, &doc.sources))?;
    let vars = request::coerce_variable_values(&api.schema, op, &req.variables.unwrap_or_default());
    let vars = vars.map_err(|e| refuse_request(&e, &doc.sources))?;
    let cost = limits::cost(&api.table, &doc, &vars, &op.selection_set, &mut Default::default());
    if cost.depth > l.depth {
        return Err(invalid("GRAPHQL_DEPTH", format!("the query has {} levels, the limit is {}", cost.depth, l.depth)));
    }
    if cost.fixed > l.cost {
        let text = format!("the query costs {}, the limit is {}: ask for less rows with `first`", cost.fixed, l.cost);
        return Err(invalid("GRAPHQL_COST", text));
    }
    if op.is_mutation() && op.root_fields(&doc).count() > l.calls {
        return Err(invalid("GRAPHQL_CALLS", format!("a request has at most {} mutations", l.calls)));
    }
    if op.root_fields(&doc).any(|f| f.name == "__schema" || f.name == "__type") {
        if !l.introspection {
            return Err(invalid("GRAPHQL_INTROSPECTION", "introspection is off: read schema.graphql".into()));
        }
        introspection::check_max_depth(&doc, op).map_err(|e| refuse_request(&e, &doc.sources))?;
    }
    Ok(Ready { doc, name, vars })
}

fn refuse_request(e: &request::RequestError, sources: &SourceMap) -> Refused {
    (StatusCode::UNPROCESSABLE_ENTITY, vec![e.to_graphql_error(sources)])
}

/// `None`: the text is larger than `max`.
fn capped(v: &impl serde::Serialize, max: usize) -> Option<Vec<u8>> {
    struct Cap(Vec<u8>, usize);
    impl std::io::Write for Cap {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.0.len() + b.len() > self.1 {
                return Err(std::io::ErrorKind::OutOfMemory.into());
            }
            self.0.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut cap = Cap(Vec::new(), max);
    serde_json::to_writer(&mut cap, v).ok().map(|()| cap.0)
}

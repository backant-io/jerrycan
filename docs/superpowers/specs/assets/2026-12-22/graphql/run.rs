//! The library executes. It runs the query again until each call has an answer: a pass
//! notes each call without an answer and skips its field, then the noted calls run.
use crate::Api;
use crate::rest::Call;
use crate::schema::Type as Fields;
use apollo_compiler::executable::Operation;
use apollo_compiler::request::RequestError;
use apollo_compiler::resolvers::{Execution, FieldError, ObjectValue, ResolveInfo, ResolvedValue};
use apollo_compiler::response::{ExecutionResponse, GraphQLError, JsonMap, JsonValue};
use apollo_compiler::schema::Type;
use apollo_compiler::{ExecutableDocument, validation::Valid};
use futures_util::{StreamExt, stream};
use jerrycan_core::{Error, Internal, Result};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

/// `Err`: the place of the error in the list of the request.
type Store = HashMap<Call, std::result::Result<JsonValue, usize>>;

struct Pass<'s> {
    api: &'s Api,
    store: &'s Store,
    open: RefCell<Vec<Call>>,
    /// The mutation field that runs in this pass.
    only: Option<&'s str>,
}
struct Row<'s> {
    pass: &'s Pass<'s>,
    ty: &'s str,
    value: &'s JsonValue,
    /// The path of the call that gave this row.
    from: &'s [(String, String)],
}

impl ObjectValue for Row<'_> {
    fn type_name(&self) -> &str {
        self.ty
    }
    fn resolve_field<'a>(&'a self, info: &'a ResolveInfo<'a>) -> std::result::Result<ResolvedValue<'a>, FieldError> {
        static NONE: std::sync::LazyLock<Fields> = std::sync::LazyLock::new(Fields::default);
        let (pass, name) = (self.pass, info.field_name());
        let fields = pass.api.table.types.get(self.ty).unwrap_or(&NONE);
        let ty = &info.field_definition().ty;
        let Some(link) = fields.links.get(name) else {
            let json = fields.props.get(name).map_or(name, |p| p.json.as_str());
            return Ok(shape(pass, ty, self.from, self.value.get(json).unwrap_or(&JsonValue::Null)));
        };
        if self.ty == "Mutation" && pass.only != Some(info.field_selections()[0].response_key().as_str()) {
            return Ok(ResolvedValue::SkipForPartialExecution);
        }
        let call = pass.api.table.call(link, self.value, self.from, info.arguments());
        match pass.store.get_key_value(&call) {
            Some((call, Ok(v))) => Ok(shape(pass, ty, &call.path, v)),
            Some((_, Err(i))) => Err(FieldError { message: i.to_string() }),
            None => {
                let mut open = pass.open.borrow_mut();
                if !open.contains(&call) {
                    open.push(call);
                }
                Ok(ResolvedValue::SkipForPartialExecution)
            }
        }
    }
}

fn shape<'a>(pass: &'a Pass<'a>, ty: &'a Type, from: &'a [(String, String)], v: &'a JsonValue) -> ResolvedValue<'a> {
    match v {
        JsonValue::Null => ResolvedValue::null(),
        JsonValue::Array(items) if ty.is_list() => {
            ResolvedValue::List(Box::new(items.iter().map(move |i| Ok(shape(pass, ty.item_type(), from, i)))))
        }
        _ => match pass.api.schema.get_object(ty.inner_named_type()) {
            Some(o) => ResolvedValue::object(Row { pass, ty: o.name.as_str(), value: v, from }),
            None => ResolvedValue::Leaf(pass.api.table.scalar_out(ty.inner_named_type(), v)),
        },
    }
}

fn pass(
    api: &Api,
    doc: &Valid<ExecutableDocument>,
    op: &Operation,
    vars: &Valid<JsonMap>,
    store: &Store,
    only: Option<&str>,
) -> std::result::Result<(ExecutionResponse, Vec<Call>), RequestError> {
    let pass = Pass { api, store, open: RefCell::default(), only };
    let root = Row { pass: &pass, ty: op.object_type(), value: &JsonValue::Null, from: &[] };
    let out = Execution::new(&api.schema, doc)
        .operation(op)
        .implementers_map(&api.implementers)
        .coerced_variable_values(vars)
        .enable_schema_introspection(api.limits.introspection)
        .execute_sync(&root)?;
    Ok((out, pass.open.take()))
}

pub async fn run(
    api: &Api,
    rest: &Internal,
    doc: &Valid<ExecutableDocument>,
    op: &Operation,
    vars: &Valid<JsonMap>,
) -> std::result::Result<ExecutionResponse, RequestError> {
    let budget = &Budget::new(api, rest);
    let mut roots = vec![None];
    if op.is_mutation() {
        let keys = op.root_fields(doc).map(|f| Some(f.response_key().as_str()));
        roots = keys.collect::<apollo_compiler::collections::IndexSet<_>>().into_iter().collect();
    }
    let mut errors = Vec::new();
    let mut out = ExecutionResponse { data: Some(JsonMap::new()), errors: vec![] };
    // Each mutation runs to its end with its own store, before the next one starts.
    for only in roots {
        let mut store = Store::new();
        let part = loop {
            let (part, open) = pass(api, doc, op, vars, &store, only)?;
            if open.is_empty() {
                break part;
            }
            let answers = stream::iter(open).map(|call| async move {
                let answer = budget.send(api, rest, &call).await;
                (call, answer)
            });
            for (call, r) in answers.buffer_unordered(api.limits.parallel).collect::<Vec<_>>().await {
                store.insert(call, r.map_err(|e| (errors.push(e), errors.len() - 1).1));
            }
        };
        out.errors.extend(part.errors);
        if let (Some(all), Some(data)) = (&mut out.data, part.data) {
            all.extend(data);
        }
    }
    for e in &mut out.errors {
        extend(e, &errors);
    }
    Ok(out)
}

/// What one request can use: the time, the number of calls and the bytes of their answers.
pub struct Budget {
    stop: Instant,
    calls: AtomicUsize,
    bytes: AtomicUsize,
}
impl Budget {
    /// It ends before the outer handler gets its 503, so the finished fields are in `data`.
    pub fn new(api: &Api, rest: &Internal) -> Self {
        let now = Instant::now();
        let stop = now + (rest.deadline() - now) * api.limits.time / 100;
        Self { stop, calls: 0.into(), bytes: 0.into() }
    }

    pub async fn send(&self, api: &Api, rest: &Internal, call: &Call) -> Result<JsonValue> {
        let l = &api.limits;
        let refuse = |code, text| Err(Error::new(http::StatusCode::UNPROCESSABLE_ENTITY, code, text));
        if self.calls.fetch_add(1, Relaxed) >= l.calls {
            return refuse("GRAPHQL_CALLS", format!("the query needs more than {} REST calls", l.calls));
        }
        if Instant::now() >= self.stop {
            return Err(Error::handler_timeout());
        }
        let mut answer = (JsonValue::Null, 0);
        if self.bytes.load(Relaxed) <= l.answer {
            let call = tokio::time::timeout_at(self.stop.into(), api.table.send(rest, call));
            answer = call.await.unwrap_or_else(|_| Err(Error::handler_timeout()))?;
        }
        if self.bytes.fetch_add(answer.1, Relaxed) + answer.1 > l.answer {
            return refuse("GRAPHQL_ANSWER", "the REST answers are too large, ask for less rows".into());
        }
        Ok(answer.0)
    }
}

/// The resolver gives the place of the REST error as the message. This function writes the
/// text, the code, the status and the details of REST.
pub fn extend(e: &mut GraphQLError, errors: &[Error]) {
    let text = e.message.strip_prefix("resolver error: ").unwrap_or(&e.message);
    // The library made the other errors: a wrong answer of the endpoint, or a wrong argument.
    let answer = ["resolver returned", "non-null type", "list type", "Non-list type"];
    let other = match answer.iter().any(|p| text.starts_with(p)) {
        true => Error::internal("the answer is not as in openapi.json"),
        false => Error::unprocessable(text),
    };
    let error = text.parse::<usize>().map_or(&other, |i| &errors[i]);
    e.message = error.message().to_string();
    if error.status().is_server_error() && error.code() != "JC0503" {
        e.message = "internal error".into();
    }
    e.extensions.insert("code", error.code().into());
    e.extensions.insert("status", error.status().as_u16().into());
    if let Some(d) = error.details() {
        e.extensions.insert("details", d.clone().into());
    }
}

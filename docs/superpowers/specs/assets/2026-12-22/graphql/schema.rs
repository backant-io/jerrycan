//! `openapi.json` to SDL text, and the table that the resolver reads.
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// One REST operation that GraphQL can call.
pub struct Op {
    id: String,
    /// The operation id in camelCase: the name of the field.
    pub field: String,
    pub method: http::Method,
    /// The path with the base path.
    pub path: String,
    pub args: Vec<Arg>,
    pub body: Option<String>,
    pub out: Out,
}
/// A path or query parameter.
pub struct Arg {
    pub name: String,
    pub rest: String,
    pub in_path: bool,
    pub ty: String,
}
/// The answer. `Page` has the default of `limit`.
pub enum Out {
    Done,
    One(String),
    List(String),
    Page(String, u64),
}
impl Out {
    fn sdl(&self) -> String {
        match self {
            Out::Done => "Boolean".into(),
            Out::One(t) => t.clone(),
            Out::List(t) => format!("[{t}!]"),
            Out::Page(t, _) => format!("{t}Page"),
        }
    }
    fn entity(&self) -> Option<&String> {
        match self {
            Out::Done => None,
            Out::One(t) | Out::List(t) | Out::Page(t, _) => Some(t),
        }
    }
}
/// A field that calls an operation. `bound`: the parameters that the client does not give.
pub struct Link {
    pub op: usize,
    pub bound: Vec<(String, Source)>,
}
pub enum Source {
    /// A field of the row.
    Row(String),
    /// A path parameter of the call that gave the row.
    Path(String),
}
/// A field that is a JSON property. `number`: an integer in JSON, but text in GraphQL.
pub struct Prop {
    pub json: String,
    pub ty: String,
    pub number: bool,
}
#[derive(Default)]
pub struct Type {
    pub links: HashMap<String, Link>,
    pub props: HashMap<String, Prop>,
    pub page: bool,
}
#[derive(Default)]
pub struct Table {
    pub sdl: String,
    pub base: String,
    pub ops: Vec<Op>,
    /// The operations that are not in the schema, with the reason.
    pub skipped: Vec<String>,
    pub types: HashMap<String, Type>,
    /// Enum type to its (name, value) list.
    pub enums: BTreeMap<String, Vec<(String, String)>>,
    /// The (entity, field) pairs that a link uses: these are `ID`.
    keys: BTreeSet<(String, String)>,
}

pub fn build(doc: &Value) -> Table {
    let mut t = Table {
        base: doc["servers"][0]["url"].as_str().unwrap_or("").trim_end_matches('/').into(),
        ..Default::default()
    };
    let relations = relations(doc);
    for (entity, _, _, bound) in &relations {
        let fields = bound.iter().filter_map(|b| if let Source::Row(f) = &b.1 { Some(f.clone()) } else { None });
        t.keys.extend(fields.map(|f| (entity.clone(), f)));
    }
    t.operations(doc);
    let (mut types, mut inputs, mut pages) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for op in &t.ops {
        types.extend(op.out.entity().cloned());
        inputs.extend(op.body.clone());
        pages.extend(if let Out::Page(t, _) = &op.out { Some(t.clone()) } else { None });
    }
    let mut sdl = "scalar JSON scalar BigInt scalar Decimal scalar Date scalar DateTime scalar UUID\n\
                   type PageInfo { hasNextPage: Boolean! endCursor: String }\n"
        .to_string();
    let mut bodies = BTreeMap::new();
    for name in &types {
        let fields = t.fields(doc, name, name, "writeOnly");
        bodies.insert(name.clone(), fields);
    }
    // To the parent and to the children: the `links` of an answer with one row.
    for (entity, name, target, bound) in relations {
        let op = t.ops.iter().position(|o| o.id == target);
        if let (Some(op), Some(fields)) = (op, bodies.get_mut(&entity))
            && !t.types[&entity].links.contains_key(&name)
        {
            fields.push(field_sdl(&name, &t.ops[op], &bound));
            t.types.entry(entity).or_default().links.insert(name, Link { op, bound });
        }
    }
    for (name, fields) in bodies {
        sdl += &block("type", &name, fields);
    }
    for name in &pages {
        sdl += &format!("type {name}Page {{ nodes: [{name}!]! pageInfo: PageInfo! }}\n");
        t.types.entry(format!("{name}Page")).or_default().page = true;
    }
    for name in &inputs {
        let fields = t.fields(doc, name, &input_name(name), "readOnly");
        sdl += &block("input", &input_name(name), fields);
    }
    for (name, values) in &t.enums {
        let names = values.iter().map(|v| v.0.clone()).collect();
        sdl += &block("enum", name, names);
    }
    for (root, get) in [("Query", true), ("Mutation", false)] {
        let mut fields = Vec::new();
        for (i, op) in t.ops.iter().enumerate() {
            if (op.method == http::Method::GET) == get {
                fields.push(field_sdl(&op.field, op, &[]));
                let link = Link { op: i, bound: vec![] };
                t.types.entry(root.into()).or_default().links.insert(op.field.clone(), link);
            }
        }
        if !fields.is_empty() {
            sdl += &block("type", root, fields);
        }
    }
    t.sdl = sdl;
    t
}

impl Table {
    fn operations(&mut self, doc: &Value) {
        let auth = doc["components"]["securitySchemes"].is_object();
        for (path, methods) in doc["paths"].as_object().into_iter().flatten() {
            for (method, o) in methods.as_object().into_iter().flatten() {
                let id = o["operationId"].as_str().unwrap_or_default();
                let ok = o["responses"].as_object().into_iter().flatten().find(|r| r.0.starts_with('2'));
                let (status, answer) = ok.map(|r| (r.0.as_str(), json_schema(r.1))).unwrap_or(("", &Value::Null));
                let entity = named(answer).or(named(&answer["items"])).unwrap_or_default();
                let args = o["parameters"].as_array().into_iter().flatten().map(|p| self.arg(p, &entity)).collect();
                let limit = o["parameters"].as_array().into_iter().flatten().find(|p| p["name"] == "limit");
                let out = match (named(answer), named(&answer["items"]), limit) {
                    _ if status == "204" => Some(Out::Done),
                    (Some(t), ..) => Some(Out::One(t)),
                    (_, Some(t), None) => Some(Out::List(t)),
                    (_, Some(t), Some(l)) => Some(Out::Page(t, l["schema"]["default"].as_u64().unwrap_or(50))),
                    _ => None,
                };
                let body = json_schema(&o["requestBody"]);
                let public_write = auth && method != "get" && o["security"].is_null();
                let reason = match &out {
                    _ if path == "/graphql" => "this endpoint",
                    _ if o["x-graphql"] == false => "\"graphql\": false",
                    _ if public_write && o["x-graphql"] != true => "a write without a login",
                    None if answer.is_null() => "the answer has no type",
                    None => "the answer has no name",
                    _ if o["requestBody"].is_object() && named(body).is_none() => "the body has no name",
                    _ => "",
                };
                if let (Some(out), "") = (out, reason) {
                    self.ops.push(Op {
                        id: id.into(),
                        field: camel(id),
                        method: method.to_uppercase().parse().expect("an HTTP method"),
                        path: format!("{}{path}", self.base),
                        args,
                        body: named(body),
                        out,
                    });
                } else {
                    self.skipped.push(format!("{id}: {reason}"));
                }
            }
        }
    }

    fn arg(&mut self, p: &Value, entity: &str) -> Arg {
        let rest = p["name"].as_str().unwrap_or_default().to_string();
        let in_path = p["in"] == "path";
        let (name, ty) = match rest.as_str() {
            "limit" => ("first".into(), "Int".into()),
            "cursor" => ("after".into(), "String".into()),
            _ if in_path => (camel(&rest), "ID!".into()),
            _ => {
                let parts: Vec<_> = rest.split('.').map(camel).collect();
                (parts.join("_"), self.type_of(entity, &rest, &p["schema"]).0)
            }
        };
        Arg { name, rest, in_path, ty }
    }

    /// The fields of a component. `hidden`: the mark that takes a field out.
    fn fields(&mut self, doc: &Value, name: &str, gql: &str, hidden: &str) -> Vec<String> {
        let schema = &doc["components"]["schemas"][name];
        let required = |p: &str| schema["required"].as_array().is_some_and(|r| r.iter().any(|x| x == p));
        let mut out = Vec::new();
        for (prop, s) in schema["properties"].as_object().into_iter().flatten() {
            if s[hidden] == true {
                continue;
            }
            let (ty, number) = self.type_of(name, prop, s);
            let named = ty.trim_matches(['[', ']', '!']).to_string();
            let info = Prop { json: prop.clone(), ty: named, number };
            self.types.entry(gql.into()).or_default().props.insert(camel(prop), info);
            out.push(format!("{}: {ty}{}", camel(prop), if required(prop) { "!" } else { "" }));
        }
        out
    }

    /// The GraphQL type of a value, and `true` for an integer that is text in GraphQL.
    fn type_of(&mut self, owner: &str, name: &str, s: &Value) -> (String, bool) {
        let key = name == "id" || self.keys.contains(&(base_name(owner).into(), name.into()));
        let small = |v: &Value| v.as_i64().is_some_and(|n| i32::try_from(n).is_ok());
        if let Some(values) = s["enum"].as_array().and_then(|v| enum_names(v)) {
            let ty = format!("{}{}", base_name(owner), upper_first(&camel(name)));
            if *self.enums.entry(ty.clone()).or_insert_with(|| values.clone()) == values {
                return (ty, false);
            }
        }
        // OpenAPI 3.1: a value that can be null has the type `["integer", "null"]`.
        let kinds = s["type"].as_array().into_iter().flatten().chain([&s["type"]]);
        let kind = kinds.filter_map(Value::as_str).find(|k| *k != "null");
        let ty = match (kind, s["format"].as_str()) {
            (Some("array"), _) => {
                let (item, number) = self.type_of(owner, name, &s["items"]);
                return (format!("[{item}!]"), number);
            }
            (Some("integer"), _) if key => return ("ID".into(), true),
            (Some("integer"), _) if small(&s["minimum"]) && small(&s["maximum"]) => "Int",
            (Some("integer"), _) => return ("BigInt".into(), true),
            (Some("string"), _) if key => "ID",
            (Some("string"), Some("decimal")) => "Decimal",
            (Some("string"), Some("date")) => "Date",
            (Some("string"), Some("date-time")) => "DateTime",
            (Some("string"), Some("uuid")) => "UUID",
            (Some("string"), _) => "String",
            (Some("number"), _) => "Float",
            (Some("boolean"), _) => "Boolean",
            _ => "JSON",
        };
        (ty.into(), false)
    }
}

/// (entity, field, operation id, parameters) of each OpenAPI link on an answer with one row.
fn relations(doc: &Value) -> Vec<(String, String, String, Vec<(String, Source)>)> {
    let mut out = Vec::new();
    let paths = doc["paths"].as_object().into_iter().flatten();
    for o in paths.flat_map(|p| p.1.as_object().into_iter().flatten()) {
        for answer in o.1["responses"].as_object().into_iter().flatten().map(|r| r.1) {
            let Some(entity) = named(json_schema(answer)) else { continue };
            for (name, l) in answer["links"].as_object().into_iter().flatten() {
                let bound = l["parameters"].as_object().into_iter().flatten().filter_map(|(param, from)| {
                    let from = from.as_str()?;
                    let row = from.strip_prefix("$response.body#/").map(|f| Source::Row(f.into()));
                    Some((param.clone(), row.or(from.strip_prefix("$request.path.").map(|f| Source::Path(f.into())))?))
                });
                let target = l["operationId"].as_str().unwrap_or_default();
                out.push((entity.clone(), camel(name), target.into(), bound.collect()));
            }
        }
    }
    out
}

fn field_sdl(name: &str, op: &Op, bound: &[(String, Source)]) -> String {
    let free = op.args.iter().filter(|a| bound.iter().all(|b| b.0 != a.rest));
    let mut args: Vec<_> = free.map(|a| format!("{}: {}", a.name, a.ty)).collect();
    args.extend(op.body.as_ref().map(|b| format!("input: {}!", input_name(b))));
    let args = if args.is_empty() { String::new() } else { format!("({})", args.join(", ")) };
    format!("{name}{args}: {}", op.out.sdl())
}
fn block(kind: &str, name: &str, lines: Vec<String>) -> String {
    format!("{kind} {name} {{\n  {}\n}}\n", lines.join("\n  "))
}
/// A `GET` of one row by its key: 404 is `null`.
pub fn is_detail(op: &Op) -> bool {
    op.method == http::Method::GET && op.path.ends_with('}') && matches!(op.out, Out::One(_))
}
fn json_schema(v: &Value) -> &Value {
    &v["content"]["application/json"]["schema"]
}
fn named(s: &Value) -> Option<String> {
    s["$ref"].as_str()?.rsplit('/').next().map(str::to_string)
}
fn base_name(component: &str) -> &str {
    component.strip_suffix("Request").unwrap_or(component)
}
pub fn input_name(component: &str) -> String {
    format!("{}Input", base_name(component))
}
/// `None`: a value gives no legal name, or two values give the same name.
fn enum_names(values: &[Value]) -> Option<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    for v in values {
        let v = v.as_str()?;
        let name: String = v.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
        let legal = name.starts_with(|c: char| c.is_ascii_alphabetic()) && out.iter().all(|o| o.0 != name);
        legal.then(|| out.push((name, v.to_string())))?;
    }
    Some(out)
}
fn upper_first(s: &str) -> String {
    s.chars().take(1).flat_map(char::to_uppercase).chain(s.chars().skip(1)).collect()
}
fn camel(s: &str) -> String {
    let mut parts = s.split(['_', '-']);
    let first = parts.next().unwrap_or_default().to_string();
    first + &parts.map(upper_first).collect::<String>()
}

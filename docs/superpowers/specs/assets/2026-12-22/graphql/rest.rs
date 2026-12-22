//! One field is one REST call: the arguments go out, the JSON comes back.
use crate::schema::{Link, Out, Source, Table, is_detail};
use apollo_compiler::response::{JsonMap, JsonValue, serde_json_bytes::json};
use jerrycan_core::{Error, Internal, Result};

/// A REST call. Two fields with the same call share one answer.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Call {
    op: usize,
    pub path: Vec<(String, String)>,
    query: Vec<(String, String)>,
    body: String,
}

impl Table {
    /// `from`: the path of the call that gave the row.
    pub fn call(&self, link: &Link, row: &JsonValue, from: &[(String, String)], args: &JsonMap) -> Call {
        let op = &self.ops[link.op];
        let (mut path, mut query) = (Vec::new(), Vec::new());
        for a in &op.args {
            let value = match link.bound.iter().find(|b| b.0 == a.rest).map(|b| &b.1) {
                Some(Source::Row(field)) => row.get(field.as_str()).cloned(),
                Some(Source::Path(name)) => from.iter().find(|p| p.0 == *name).map(|p| p.1.as_str().into()),
                None => args.get(a.name.as_str()).cloned(),
            };
            let value = &value.unwrap_or_default();
            let text = self.text(a.ty.trim_matches(['[', ']', '!']), value);
            if a.in_path {
                path.push((a.rest.clone(), text));
            } else if !value.is_null() {
                query.push((a.rest.clone(), text));
            }
        }
        let body = op.body.as_ref().zip(args.get("input"));
        let body = body.map(|(b, v)| self.input(&crate::schema::input_name(b), v).to_string());
        Call { op: link.op, path, query, body: body.unwrap_or_default() }
    }

    /// The text of a parameter. A list is a comma list.
    fn text(&self, ty: &str, v: &JsonValue) -> String {
        match v {
            JsonValue::Null => String::new(),
            JsonValue::Array(a) => a.iter().map(|v| self.text(ty, v)).collect::<Vec<_>>().join(","),
            JsonValue::String(s) => self.value(ty, s.as_str()).to_string(),
            v => v.to_string(),
        }
    }
    /// An enum name back to its value.
    fn value<'a>(&'a self, ty: &str, name: &'a str) -> &'a str {
        let pair = self.enums.get(ty).and_then(|e| e.iter().find(|e| e.0 == name));
        pair.map_or(name, |p| p.1.as_str())
    }

    /// An input object to the JSON body. A `JSON` value does not change.
    fn input(&self, ty: &str, v: &JsonValue) -> JsonValue {
        let (Some(fields), Some(t)) = (v.as_object(), self.types.get(ty)) else { return v.clone() };
        let mut out = JsonMap::new();
        for (name, v) in fields {
            if let Some(p) = t.props.get(name.as_str()) {
                out.insert(p.json.as_str(), self.scalar_in(&p.ty, p.number, v));
            }
        }
        out.into()
    }
    fn scalar_in(&self, ty: &str, number: bool, v: &JsonValue) -> JsonValue {
        match v {
            JsonValue::Array(a) if ty != "JSON" => a.iter().map(|v| self.scalar_in(ty, number, v)).collect(),
            JsonValue::String(s) if number => s.as_str().parse::<i64>().map_or(v.clone(), JsonValue::from),
            JsonValue::String(s) => self.value(ty, s.as_str()).into(),
            JsonValue::Number(n) if ty == "ID" && !number => n.to_string().into(),
            _ => v.clone(),
        }
    }

    /// A JSON value of an answer to its GraphQL form.
    pub fn scalar_out(&self, ty: &str, v: &JsonValue) -> JsonValue {
        match v {
            JsonValue::Number(n) if ty == "ID" || ty == "BigInt" => n.to_string().into(),
            JsonValue::Number(n) if ty == "Float" => n.as_f64().into(),
            JsonValue::String(s) => match self.enums.get(ty).and_then(|e| e.iter().find(|e| e.1 == s.as_str())) {
                Some(e) => e.0.as_str().into(),
                None => v.clone(),
            },
            _ => v.clone(),
        }
    }

    /// The answer, and its size.
    pub async fn send(&self, rest: &Internal, call: &Call) -> Result<(JsonValue, usize)> {
        let op = &self.ops[call.op];
        let body = call.body.clone().into();
        let r = rest.call(op.method.clone(), &op.path, &call.path, &call.query, body).await;
        let (headers, body) = match r {
            // A foreign row and an absent row give the same answer.
            Err(e) if e.status() == 404 && is_detail(op) => return Ok((JsonValue::Null, 0)),
            r => r?,
        };
        if matches!(op.out, Out::Done) {
            return Ok((true.into(), 0));
        }
        let size = body.len();
        let v = JsonValue::from_bytes(body).map_err(|_| Error::internal("the answer is not JSON"))?;
        if !matches!(op.out, Out::Page(..)) {
            return Ok((v, size));
        }
        let next = headers.get("x-next-cursor").and_then(|v| v.to_str().ok());
        Ok((json!({ "nodes": v, "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next } }), size))
    }
}

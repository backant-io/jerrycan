//! The checks before a query runs.
use crate::schema::{Out, Table};
use apollo_compiler::ast::Value;
use apollo_compiler::collections::HashMap;
use apollo_compiler::executable::{Field, Selection, SelectionSet};
use apollo_compiler::response::JsonMap;
use apollo_compiler::{ExecutableDocument, Name};

#[derive(Clone, Debug)]
pub struct Limits {
    pub tokens: usize,
    pub depth: u32,
    pub cost: u64,
    pub calls: usize,
    /// REST calls at the same time for one request.
    pub parallel: usize,
    pub answer: usize,
    /// The query stops at this part of the handler timeout, in percent.
    pub time: u32,
    pub introspection: bool,
}
impl Default for Limits {
    fn default() -> Self {
        let env = std::env::var("JERRYCAN_ENV").unwrap_or_default();
        let introspection = ["dev", "development", "test", "local"].contains(&env.as_str());
        Self { tokens: 15_000, depth: 8, cost: 20_000, calls: 101, parallel: 4, answer: 8 << 20, time: 90, introspection }
    }
}

/// A selection set costs `fixed + rows * per_row`. `rows` is the page size of the field
/// around it, so each fragment is calculated one time for all page sizes.
#[derive(Clone, Copy, Default)]
pub struct Cost {
    pub fixed: u64,
    per_row: u64,
    pub depth: u32,
}
/// A list without a page size.
const ROWS: u64 = 50;

pub fn cost<'d>(
    table: &Table,
    doc: &'d ExecutableDocument,
    vars: &JsonMap,
    set: &'d SelectionSet,
    memo: &mut HashMap<&'d Name, Cost>,
) -> Cost {
    let mut sum = Cost::default();
    for s in &set.selections {
        let c = match s {
            Selection::Field(f) if f.name.starts_with("__") => Cost { fixed: 1, per_row: 0, depth: 1 },
            Selection::Field(f) => {
                let c = cost(table, doc, vars, &f.selection_set, memo);
                let depth = c.depth + 1;
                let ty = table.types.get(set.ty.as_str());
                if ty.is_some_and(|t| t.page) && f.name == "nodes" {
                    Cost { fixed: 1, per_row: c.fixed, depth }
                } else {
                    let rows = if f.ty().is_list() { ROWS } else { 1 };
                    let page = page_size(table, set, f, vars).saturating_mul(c.per_row);
                    Cost { fixed: rows.saturating_mul(c.fixed).saturating_add(page).saturating_add(1), per_row: 0, depth }
                }
            }
            Selection::InlineFragment(i) => cost(table, doc, vars, &i.selection_set, memo),
            Selection::FragmentSpread(s) => match (memo.get(&s.fragment_name), doc.fragments.get(&s.fragment_name)) {
                (Some(c), _) => *c,
                (None, Some(f)) => {
                    let c = cost(table, doc, vars, &f.selection_set, memo);
                    memo.insert(&s.fragment_name, c);
                    c
                }
                _ => Cost::default(),
            },
        };
        sum.fixed = sum.fixed.saturating_add(c.fixed);
        sum.per_row = sum.per_row.saturating_add(c.per_row);
        sum.depth = sum.depth.max(c.depth);
    }
    sum
}

/// `first`, or the default of the endpoint.
fn page_size(table: &Table, set: &SelectionSet, f: &Field, vars: &JsonMap) -> u64 {
    let link = table.types.get(set.ty.as_str()).and_then(|t| t.links.get(f.name.as_str()));
    let Some(Out::Page(_, default)) = link.map(|l| &table.ops[l.op].out) else { return 0 };
    let first = f.specified_argument_by_name("first").and_then(|v| match v.as_ref() {
        Value::Int(i) => i.try_to_i32().ok().map(i64::from),
        Value::Variable(v) => vars.get(v.as_str())?.as_i64(),
        _ => None,
    });
    first.map_or(*default, |n| n.max(0) as u64)
}

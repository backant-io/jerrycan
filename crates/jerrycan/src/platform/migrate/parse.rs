//! Per-statement parsing with graceful degradation (resolved ambiguity #1):
//! tokenize once (dollar-quoted bodies are single tokens, so a top-level `;`
//! is a safe boundary), slice the source per statement, parse each slice
//! independently. Unparseable statements degrade to `Unparsed` — they feed the
//! publication recognizer and the gap report; they never abort a migration.

use sqlparser::ast::Statement;
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer};

#[derive(Debug)]
pub enum RawStatement {
    Parsed {
        stmt: Box<Statement>,
        sql: String,
        line: usize,
    },
    Unparsed {
        sql: String,
        line: usize,
    },
}

/// Byte offset of the start of each 1-based line (for Location → offset math).
fn line_offsets(sql: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(sql.match_indices('\n').map(|(i, _)| i + 1))
        .collect()
}

pub fn split_and_parse(sql: &str) -> Vec<RawStatement> {
    let dialect = PostgreSqlDialect {};
    let offsets = line_offsets(sql);
    let to_offset = |line: u64, col: u64| -> usize {
        offsets.get(line as usize - 1).copied().unwrap_or(0) + (col as usize - 1)
    };
    let tokens = match Tokenizer::new(&dialect, sql).tokenize_with_location() {
        Ok(t) => t,
        // A file the tokenizer rejects outright becomes one Unparsed blob.
        Err(_) => {
            return vec![RawStatement::Unparsed {
                sql: sql.trim().to_string(),
                line: 1,
            }];
        }
    };
    let mut out = Vec::new();
    let mut stmt_start: Option<usize> = None; // byte offset
    let mut stmt_line = 1usize;
    for tok in &tokens {
        let at = to_offset(tok.span.start.line, tok.span.start.column);
        match &tok.token {
            Token::Whitespace(_) => {}
            Token::SemiColon => {
                if let Some(start) = stmt_start.take() {
                    push_statement(&mut out, &sql[start..at], stmt_line);
                }
            }
            _ => {
                if stmt_start.is_none() {
                    stmt_start = Some(at);
                    stmt_line = tok.span.start.line as usize;
                }
            }
        }
    }
    if let Some(start) = stmt_start {
        push_statement(&mut out, &sql[start..], stmt_line);
    }
    out
}

fn push_statement(out: &mut Vec<RawStatement>, stmt_sql: &str, line: usize) {
    let stmt_sql = stmt_sql.trim();
    if stmt_sql.is_empty() {
        return;
    }
    match Parser::parse_sql(&PostgreSqlDialect {}, stmt_sql) {
        Ok(mut stmts) if stmts.len() == 1 => out.push(RawStatement::Parsed {
            stmt: Box::new(stmts.remove(0)),
            sql: stmt_sql.to_string(),
            line,
        }),
        _ => out.push(RawStatement::Unparsed {
            sql: stmt_sql.to_string(),
            line,
        }),
    }
}

const COPY_STDIN_MESSAGE: &str = "schema.sql contains a `COPY ... FROM stdin` data block, \
which means it is a full pg_dump. Export the schema alone with `pg_dump --schema-only` and run the migration again.";

/// Refuses a full `pg_dump` before statement splitting: a `COPY ... FROM stdin;`
/// statement is followed by raw data rows that the statement splitter would
/// otherwise merge with the next statement (hiding that table).
///
/// This is a statement-level check, not a line search: text inside string
/// literals, quoted identifiers, comments and dollar-quoted bodies is skipped.
pub fn reject_copy_from_stdin(sql: &str) -> Result<(), String> {
    for words in statement_words(sql) {
        if words.first().map(String::as_str) == Some("copy")
            && words.windows(2).any(|w| w[0] == "from" && w[1] == "stdin")
        {
            return Err(COPY_STDIN_MESSAGE.to_string());
        }
    }
    Ok(())
}

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The bare (unquoted, uncommented) words of each top-level `;`-terminated
/// statement, lowercased.
fn statement_words(sql: &str) -> Vec<Vec<String>> {
    let b = sql.as_bytes();
    let n = b.len();
    let mut out = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    let mut i = 0;
    while i < n {
        match b[i] {
            b';' => {
                out.push(std::mem::take(&mut cur));
                i += 1;
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                i = find_from(b, i, b"\n").map_or(n, |p| p + 1);
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = find_from(b, i + 2, b"*/").map_or(n, |p| p + 2);
            }
            b'\'' => {
                // `E'...'` strings honour backslash escapes.
                let escapes =
                    i > 0 && matches!(b[i - 1], b'E' | b'e') && (i < 2 || !is_word_byte(b[i - 2]));
                i = skip_quoted(b, i + 1, b'\'', escapes);
            }
            b'"' => i = skip_quoted(b, i + 1, b'"', false),
            b'$' => match dollar_tag_len(b, i) {
                Some(len) => {
                    let tag = &b[i..i + len];
                    i = find_from(b, i + len, tag).map_or(n, |p| p + len);
                }
                None => i += 1,
            },
            c if is_word_byte(c) => {
                let start = i;
                while i < n && is_word_byte(b[i]) {
                    i += 1;
                }
                cur.push(sql[start..i].to_ascii_lowercase());
            }
            _ => i += 1,
        }
    }
    out.push(cur);
    out
}

/// Index just past the closing `quote`, starting the scan at `i` (just past the
/// opening quote). A doubled quote is an escaped quote.
fn skip_quoted(b: &[u8], mut i: usize, quote: u8, backslash_escapes: bool) -> usize {
    while i < b.len() {
        if backslash_escapes && b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == quote {
            if b.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    b.len()
}

/// Length of a dollar-quote opener (`$$` or `$tag$`) at `i`, if there is one.
fn dollar_tag_len(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    match b.get(j) {
        Some(&c) if c == b'$' => Some(2),
        Some(&c) if c.is_ascii_alphabetic() || c == b'_' => {
            while j < b.len() && is_word_byte(b[j]) {
                j += 1;
            }
            (b.get(j) == Some(&b'$')).then(|| j + 1 - i)
        }
        _ => None,
    }
}

fn find_from(b: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    b.get(from..)?
        .windows(pat.len())
        .position(|w| w == pat)
        .map(|p| from + p)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = r#"
create table public.todos (id uuid primary key, title text not null);

create function public.touch() returns trigger as $$
begin
  new.updated_at := now(); return new; -- note: this ; inside the body must not split it
end;
$$ language plpgsql;

alter publication supabase_realtime add table public.todos;
"#;

    #[test]
    fn splits_on_top_level_semicolons_and_survives_dollar_quoting() {
        let stmts = split_and_parse(DUMP);
        assert_eq!(stmts.len(), 3, "{stmts:?}");
        assert!(
            matches!(&stmts[0], RawStatement::Parsed { .. }),
            "CREATE TABLE parses"
        );
        // ALTER PUBLICATION is not in sqlparser's grammar → degrades, never aborts.
        match &stmts[2] {
            RawStatement::Unparsed { sql, line } => {
                assert!(sql.contains("supabase_realtime"));
                assert_eq!(*line, 10, "1-based line of the statement start");
            }
            other => panic!("expected Unparsed, got {other:?}"),
        }
    }

    #[test]
    fn a_dollar_quoted_body_stays_one_statement() {
        let stmts = split_and_parse(DUMP);
        let fn_sql = match &stmts[1] {
            RawStatement::Parsed { sql, .. } | RawStatement::Unparsed { sql, .. } => sql,
        };
        assert!(
            fn_sql.contains("language plpgsql"),
            "body + tail intact: {fn_sql}"
        );
    }

    #[test]
    fn a_copy_from_stdin_block_stops_with_a_schema_only_hint() {
        const PROOF: &str = r#"create table public.notes (id bigint primary key, body text not null);
COPY public.notes (id, body) FROM stdin;
2	text
\.
create table public.after (id bigint primary key, x text);
"#;
        let err = reject_copy_from_stdin(PROOF).expect_err("COPY FROM stdin must stop");
        assert!(err.contains("pg_dump --schema-only"), "{err}");

        // The same text inside a literal, a quoted identifier, a comment or a
        // dollar-quoted body is not a data block.
        const QUOTED: &str = r#"create table t (x text default 'COPY x FROM stdin;');
create table "COPY y FROM stdin;" (id int);
-- COPY z FROM stdin;
/* COPY w FROM stdin; */
create function f() returns text as $$ COPY v FROM stdin; $$ language sql;
"#;
        assert!(reject_copy_from_stdin(QUOTED).is_ok());
        assert!(reject_copy_from_stdin(DUMP).is_ok());
    }
}

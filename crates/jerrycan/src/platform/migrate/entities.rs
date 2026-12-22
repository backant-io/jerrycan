//! Spec §Deterministic translator (1): CREATE TABLE → Entity/Field/belongs_to.
//! Reserved-schema tables (auth/storage/cron/…) are handled by their own
//! mappers; this stage only sees `public` tables the caller passes in.

use super::gaps::{GapItem, GapKind, Severity};
use super::pgmodel::{FkAction, PgDatabase, PgFk, PgTable};
use super::typemap::{MappedType, map_pg_type};
use crate::platform::design::{BelongsTo, Design, Entity, Field, FieldType, OnDelete};
use std::collections::{BTreeMap, BTreeSet};

pub struct BuildResult {
    /// (source "schema.table", entity) — table key kept for seeding + grouping.
    pub entities: Vec<(String, Entity)>,
    pub gaps: Vec<GapItem>,
    /// table key → (source column → entity column) for every column the entity
    /// renamed: a primary key becomes the entity key `id`, and a foreign key to a
    /// renamed key becomes `{target}_id`. The seed maps CSV headers through this.
    pub renames: BTreeMap<String, BTreeMap<String, String>>,
}

const IRREGULAR: &[(&str, &str)] = &[
    ("people", "person"),
    ("children", "child"),
    ("statuses", "status"),
];

fn singularize(word: &str) -> String {
    for (plural, singular) in IRREGULAR {
        if word == *plural {
            return (*singular).to_string();
        }
    }
    if let Some(stem) = word.strip_suffix("ies") {
        return format!("{stem}y");
    }
    if let Some(stem) = word.strip_suffix("ses") {
        return format!("{stem}s");
    }
    if word.len() > 1 && word.ends_with('s') && !word.ends_with("ss") {
        return word[..word.len() - 1].to_string();
    }
    word.to_string()
}

/// "order_items" → "OrderItem" (last segment singularized, all PascalCased).
pub fn entity_name(table: &str) -> String {
    let segments: Vec<&str> = table.split('_').collect();
    let mut out = String::new();
    for (i, seg) in segments.iter().enumerate() {
        let seg = if i == segments.len() - 1 {
            singularize(seg)
        } else {
            (*seg).to_string()
        };
        let mut chars = seg.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

pub fn build_entities(db: &PgDatabase) -> BuildResult {
    build_entities_filtered(db, &std::collections::BTreeSet::new())
}

/// Build entities for every `public.*` table except those in `exclude` (the
/// membership table is represented by tenancy, so it's excluded by the orchestrator).
pub fn build_entities_filtered(
    db: &PgDatabase,
    exclude: &std::collections::BTreeSet<String>,
) -> BuildResult {
    let mut entities = Vec::new();
    let mut gaps = Vec::new();
    let mut renames = BTreeMap::new();
    for (key, table) in &db.tables {
        if !key.starts_with("public.") || exclude.contains(key) {
            continue;
        }
        if let Some((entity, table_renames)) = build_one(key, table, db, &mut gaps) {
            if !table_renames.is_empty() {
                renames.insert(key.clone(), table_renames);
            }
            entities.push((key.clone(), entity));
        }
    }
    BuildResult {
        entities,
        gaps,
        renames,
    }
}

/// Whether `table`'s single-column primary key can be the entity key `id` under
/// the contract (integer/string/uuid, and no other column already named `id`).
/// Shared by the table's own build and by the fks that point at it, so a child
/// only follows a renamed key when the parent really becomes an entity.
fn renamed_key_permitted(table: &PgTable, db: &PgDatabase) -> bool {
    let [pk] = table.pk.as_slice() else {
        return false;
    };
    if pk == "id"
        || table.columns.iter().any(|c| c.name == "id")
        || table
            .fks
            .iter()
            .any(|fk| fk.columns.as_slice() == [pk.clone()])
    {
        return false;
    }
    table
        .columns
        .iter()
        .find(|c| &c.name == pk)
        .is_some_and(|c| {
            matches!(
                map_pg_type(&c.pg_type, &db.enums),
                MappedType::Field {
                    field_type: FieldType::Integer | FieldType::String | FieldType::Uuid,
                    ..
                }
            )
        })
}

/// Whether `fk` references the single primary key of a public table whose key
/// is renamed to `id` (see [`renamed_key_permitted`]).
fn references_renamed_key(fk: &PgFk, db: &PgDatabase) -> bool {
    if !fk.ref_table.starts_with("public.") {
        return false;
    }
    db.tables
        .get(&fk.ref_table)
        .is_some_and(|parent| renamed_key_permitted(parent, db) && fk.ref_columns == parent.pk)
}

fn build_one(
    key: &str,
    table: &PgTable,
    db: &PgDatabase,
    gaps: &mut Vec<GapItem>,
) -> Option<(Entity, BTreeMap<String, String>)> {
    if table.pk.len() > 1 {
        gaps.push(GapItem {
            kind: GapKind::UnmappedType,
            source: key.to_string(),
            location: format!("schema.sql:{}", table.line),
            reason: "composite primary key".into(),
            original: format!("primary key ({})", table.pk.join(", ")),
            suggested: "model the join table as its own entity with a surrogate id".into(),
            severity: Severity::Blocking,
        });
        return None;
    }

    let name = entity_name(&table.name);
    let mut belongs_to = Vec::new();
    let mut suppressed: Vec<String> = Vec::new();
    // The entity key is always `id` (questions.rs, design.rs). A table keyed by
    // another column gets that column renamed to `id` — never a synthetic id,
    // which would renumber the rows and detach every child from its parent.
    let key_column: Option<&str> = table
        .pk
        .first()
        .map(String::as_str)
        .filter(|pk| *pk != "id");
    if let Some(pk) = key_column
        && table.columns.iter().any(|c| c.name == "id")
    {
        gaps.push(GapItem {
            kind: GapKind::UnmappedType,
            source: key.to_string(),
            location: format!("schema.sql:{}", table.line),
            reason: format!(
                "primary key `{pk}` would become the entity key `id`, but the table already has an `id` column"
            ),
            original: format!("primary key ({pk})"),
            suggested: "rename the `id` column in the source, or model the key by hand".into(),
            severity: Severity::Blocking,
        });
        return None;
    }
    // Column renames (source name → entity name) and one report item per rename.
    let mut renames: BTreeMap<String, String> = BTreeMap::new();
    let mut notes: Vec<GapItem> = Vec::new();
    let mut derived_fks: BTreeSet<String> = BTreeSet::new();

    for fk in &table.fks {
        if fk.columns.len() != 1 {
            continue;
        }
        let column = &fk.columns[0];
        let target_table = fk.ref_table.rsplit('.').next().unwrap_or(&fk.ref_table);
        let target = entity_name(target_table);
        let on_delete = match fk.on_delete {
            FkAction::Cascade => OnDelete::Cascade,
            FkAction::SetNull => OnDelete::SetNull,
            FkAction::Restrict => OnDelete::Restrict,
        };
        let derived = Design::fk_column(&target);
        if *column == derived {
            // The default derivation reproduces this column exactly — un-aliased.
            belongs_to.push(BelongsTo {
                entity: target,
                on_delete,
                r#as: None,
            });
            suppressed.push(column.clone());
        } else if let Some(alias) = column.strip_suffix("_id").filter(|a| {
            // Alias pattern `^[a-z][a-z0-9_]*$` — the same shape a hand-authored
            // `as` must satisfy (JC0560), so the round-trip is validation-clean.
            !a.is_empty()
                && a.starts_with(|c: char| c.is_ascii_lowercase())
                && a.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        }) {
            // Aliased fk (issue #119): a `{alias}_id` column referencing a table
            // whose default fk column would differ (`snake(target)_id != column`).
            // Round-trip it losslessly as `belongs_to { entity, as: alias }` — this
            // is exactly how two refs to one table (from_account_id/to_account_id) or
            // a self-reference (parent_id) are expressed. `belongs_to.fk_column()`
            // reproduces `column`, so an import → design → migrate loop is a fixpoint.
            belongs_to.push(BelongsTo {
                entity: target,
                on_delete,
                r#as: Some(alias.to_string()),
            });
            suppressed.push(column.clone());
        } else if references_renamed_key(fk, db)
            && !table.columns.iter().any(|c| c.name == derived)
            && derived_fks.insert(derived.clone())
        {
            // The referenced key is now `id`, so this column can't keep its own
            // name: it becomes the default relation `{snake(target)}_id` (e.g.
            // `country_code` → `country_id`). The value is the same key, so the
            // seeded data still points at the right parent.
            belongs_to.push(BelongsTo {
                entity: target.clone(),
                on_delete,
                r#as: None,
            });
            suppressed.push(column.clone());
            notes.push(GapItem {
                kind: GapKind::ForeignKey,
                source: format!("{key}.{column}"),
                location: format!("schema.sql:{}", table.line),
                reason: format!(
                    "foreign key `{column}` references `{}`, whose key is now the entity key `id`; the relation is kept as `belongs_to {target}` with the column `{derived}`",
                    fk.ref_table
                ),
                original: format!("references {}", fk.ref_table),
                suggested: format!("the column is now `{derived}` in the entity and the seed"),
                severity: Severity::Advisory,
            });
            renames.insert(column.clone(), derived);
        } else {
            // The column can't be expressed as an alias (no `_id` suffix, or a
            // non-snake stem) — don't guess. Keep it as a plain field and document
            // the dropped FK relation (never silently drop the reference).
            gaps.push(GapItem {
                kind: GapKind::ForeignKey,
                source: format!("{key}.{column}"),
                location: format!("schema.sql:{}", table.line),
                reason: format!(
                    "fk column `{column}` is not `{{alias}}_id`-shaped, so it can't round-trip as a belongs_to alias to `{}`",
                    Design::fk_column(&target)
                ),
                original: format!("references {}", fk.ref_table),
                suggested:
                    "rename the column to `{snake_target}_id` (or a snake `{alias}_id`) in the seed mapping, or keep it as a plain field + handler-enforced integrity"
                        .to_string(),
                severity: Severity::Advisory,
            });
        }
    }

    // A key that is also a foreign key (a 1:1 extension table) has no field to
    // rename: it would silently get a synthetic id. Blocking, like the collision.
    if let Some(pk) = key_column
        && suppressed.iter().any(|c| c == pk)
    {
        gaps.push(GapItem {
            kind: GapKind::UnmappedType,
            source: key.to_string(),
            location: format!("schema.sql:{}", table.line),
            reason: format!(
                "primary key `{pk}` is also a foreign key, so it cannot become the entity key `id`"
            ),
            original: format!("primary key ({pk})"),
            suggested: "model the key by hand, or give the table its own surrogate id".into(),
            severity: Severity::Blocking,
        });
        return None;
    }

    let mut fields = Vec::new();
    for col in &table.columns {
        if suppressed.contains(&col.name) {
            continue;
        }
        match map_pg_type(&col.pg_type, &db.enums) {
            MappedType::Field { field_type, values } => {
                let field_name = if key_column == Some(col.name.as_str()) {
                    renames.insert(col.name.clone(), "id".into());
                    notes.push(GapItem {
                        kind: GapKind::UnmappedType,
                        source: key.to_string(),
                        location: format!("schema.sql:{}", table.line),
                        reason: format!(
                            "primary key `{}` is the entity key `id` in the generated app; its values are seeded as `id`",
                            col.name
                        ),
                        original: format!("primary key ({})", col.name),
                        suggested: "no action needed when the key values are kept; the old name is not a field".into(),
                        severity: Severity::Advisory,
                    });
                    "id".to_string()
                } else {
                    col.name.clone()
                };
                fields.push(Field {
                    name: field_name,
                    field_type,
                    required: col.not_null,
                    unique: col.unique,
                    index: col.indexed,
                    values: col.check_in_values.clone().or(values),
                    // Migration import derives no server-owned default from a
                    // Postgres column default (that stays a run-time concern).
                    default: None,
                    // Migration import derives no range/length constraints (#80);
                    // a CHECK on the source column stays a run-time concern.
                    min: None,
                    max: None,
                    min_len: None,
                    max_len: None,
                    // Migration import sets no explicit write_only (#112); a
                    // `password_hash` column is auto-hidden by the classifier.
                    write_only: false,
                    // Migration import derives no capacity reservation (#187);
                    // `reserve_against` is a design-authored wiring only.
                    reserve_against: None,
                });
            }
            MappedType::Unmappable { pg_type, reason } => {
                gaps.push(GapItem {
                    kind: GapKind::UnmappedType,
                    source: format!("{key}.{}", col.name),
                    location: format!("schema.sql:{}", table.line),
                    reason: reason.to_string(),
                    original: pg_type,
                    suggested: "model as string/json or a separate entity; update the seed mapping"
                        .into(),
                    severity: Severity::Blocking,
                });
            }
        }
    }

    // The `id` column becomes the primary key: questions.rs requires it map to
    // integer/string/uuid. A bad pk type is a blocking gap; the table is skipped.
    if let Some(id) = fields.iter().find(|f| f.name == "id")
        && !matches!(
            id.field_type,
            FieldType::Integer | FieldType::String | FieldType::Uuid
        )
    {
        gaps.push(GapItem {
            kind: GapKind::UnmappedType,
            source: format!("{key}.{}", key_column.unwrap_or("id")),
            location: format!("schema.sql:{}", table.line),
            reason: "the id column becomes the primary key and must be integer/string/uuid".into(),
            original: format!("{:?}", id.field_type),
            suggested: "change the pk type or model a surrogate id".into(),
            severity: Severity::Blocking,
        });
        return None;
    }

    // Preserve the source table name losslessly: pin `table` only when the
    // default (snake_case + pluralization) would NOT reproduce it, so a clean
    // name stays override-free while an irregular one round-trips exactly.
    let table = (Design::default_table_name(&name) != table.name).then(|| table.name.clone());

    gaps.extend(notes);
    Some((
        Entity {
            name,
            table,
            belongs_to,
            public_read: false,
            unique: vec![],
            fields,
        },
        renames,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::design::{FieldType, OnDelete};
    use crate::platform::migrate::{parse, pgmodel::PgDatabase};

    const SCHEMA: &str = r#"
create table public.workspaces (id uuid primary key, name text not null);
create table public.order_items (
    id uuid primary key,
    workspace_id uuid not null references public.workspaces(id) on delete cascade,
    author_id uuid references public.workspaces(id),
    label text not null check (label in ('a', 'b')),
    qty integer,
    location point
);
"#;

    fn build() -> BuildResult {
        let db = PgDatabase::fold(&parse::split_and_parse(SCHEMA));
        build_entities(&db)
    }

    #[test]
    fn a_table_becomes_a_singular_pascal_entity_with_mapped_fields() {
        let out = build();
        let item = out
            .entities
            .iter()
            .find(|(_, e)| e.name == "OrderItem")
            .map(|(_, e)| e)
            .unwrap();
        assert_eq!(
            item.fields
                .iter()
                .find(|f| f.name == "id")
                .unwrap()
                .field_type,
            FieldType::Uuid
        );
        let label = item.fields.iter().find(|f| f.name == "label").unwrap();
        assert_eq!(
            label.values.as_deref(),
            Some(&["a".to_string(), "b".to_string()][..])
        );
        let qty = item.fields.iter().find(|f| f.name == "qty").unwrap();
        assert!(!qty.required, "nullable column → required: false");
    }

    #[test]
    fn matching_fk_becomes_belongs_to_and_the_column_is_suppressed() {
        let out = build();
        let item = out
            .entities
            .iter()
            .find(|(_, e)| e.name == "OrderItem")
            .map(|(_, e)| e)
            .unwrap();
        let bt = item
            .belongs_to
            .iter()
            .find(|b| b.entity == "Workspace")
            .unwrap();
        assert_eq!(bt.on_delete, OnDelete::Cascade);
        // workspace_id is derived by belongs_to — an explicit field would fail questions.rs.
        assert!(!item.fields.iter().any(|f| f.name == "workspace_id"));
    }

    #[test]
    fn aliased_fk_round_trips_as_belongs_to_as_and_unmappable_types_still_gap() {
        let out = build();
        let item = out
            .entities
            .iter()
            .find(|(_, e)| e.name == "OrderItem")
            .map(|(_, e)| e)
            .unwrap();
        // author_id references workspaces but snake(Workspace)_id == workspace_id ≠
        // author_id, so it round-trips (issue #119) as `belongs_to Workspace as
        // author` — a SECOND, distinct reference to Workspace — NOT a ForeignKey gap.
        let author = item
            .belongs_to
            .iter()
            .find(|b| b.r#as.as_deref() == Some("author"))
            .expect("author_id must round-trip as `belongs_to Workspace as author`");
        assert_eq!(author.entity, "Workspace");
        assert_eq!(author.fk_column(), "author_id");
        // The aliased column is suppressed (it IS the belongs_to), not a plain field,
        // and no ForeignKey gap is raised for it (the reference is expressed, not lost).
        assert!(!item.fields.iter().any(|f| f.name == "author_id"));
        assert!(!out.gaps.iter().any(|g| g.kind
            == crate::platform::migrate::gaps::GapKind::ForeignKey
            && g.source.contains("author_id")));
        // A column that cannot become a belongs_to at all (point type) still gaps as
        // an unmapped type and its field is dropped — the migrator never guesses.
        assert!(out.gaps.iter().any(|g| g.kind
            == crate::platform::migrate::gaps::GapKind::UnmappedType
            && g.source.contains("location")));
        assert!(!item.fields.iter().any(|f| f.name == "location"));
    }

    #[test]
    fn naming_helpers_are_deterministic() {
        assert_eq!(entity_name("order_items"), "OrderItem");
        assert_eq!(entity_name("companies"), "Company");
        assert_eq!(entity_name("statuses"), "Status");
        assert_eq!(entity_name("people"), "Person");
        assert_eq!(entity_name("workspace"), "Workspace");
    }

    #[test]
    fn source_table_name_is_preserved_losslessly_only_when_the_default_would_drift() {
        // WHY: the importer must reproduce the SOURCE DB's exact table names.
        // A name the default table rule round-trips (workspaces → Workspace →
        // workspaces) stays override-free; an irregular plural the default would
        // NOT reproduce (people → Person → persons ≠ people) gets a pinned
        // `table` override so the generated schema matches the source exactly.
        let schema = r#"
create table public.people (id uuid primary key, name text not null);
create table public.workspaces (id uuid primary key, name text not null);
"#;
        let db = PgDatabase::fold(&parse::split_and_parse(schema));
        let out = build_entities(&db);
        let person = out
            .entities
            .iter()
            .find(|(_, e)| e.name == "Person")
            .unwrap();
        assert_eq!(
            person.1.table.as_deref(),
            Some("people"),
            "irregular plural must be pinned so the table stays `people`, not `persons`"
        );
        let ws = out
            .entities
            .iter()
            .find(|(_, e)| e.name == "Workspace")
            .unwrap();
        assert!(
            ws.1.table.is_none(),
            "a name the default rule reproduces needs no override"
        );
    }
}

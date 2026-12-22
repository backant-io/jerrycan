//! `jerrycan migrate --from supabase`: the deterministic translator (spec
//! 2026-07-10). Two front-ends (offline export dir, live catalogs) fold into
//! one PgDatabase IR; pure stages translate what is safe and gap-report the rest.

pub mod authmap;
pub mod cronmap;
pub mod crud;
pub mod entities;
pub mod export;
pub mod gaps;
pub mod grouping;
pub mod live;
pub mod migrationmd;
pub mod parse;
pub mod pgmodel;
pub mod realtimemap;
pub mod redact;
pub mod rls;
pub mod seed;
pub mod storagemap;
pub mod tenancy;
pub mod typemap;

use gaps::{GapItem, GapKind, Severity};
use migrationmd::SeedSummary;
use seed::{SeedColumn, SeedType, SeedWriter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use tenancy::TableAccess;
use typemap::{MappedType, map_pg_type};

use crate::platform::design::{Design, Entity, FieldType, ModuleDesign, RealtimeDesign, Tenancy};

/// #144: does `entity` reach `tenant` by following `belongs_to` edges? A DIRECT
/// child (`belongs_to == tenant`) returns true; a GRANDCHILD returns true through
/// its parent chain; an unowned table returns false. This mirrors the framework's
/// transitive `Design::tenant_path` on the migrator's pre-`Design` entity model, so
/// `strip_public`'s tenant-owned test is as deep as the framework's. `seen` guards a
/// `belongs_to` cycle (a malformed export). The tenant's OWN table is excluded by the
/// caller (`tenant_path(tenant)` is `None`), not here.
fn reaches_tenant(
    entity: &str,
    tenant: &str,
    by_name: &BTreeMap<String, &Entity>,
    seen: &mut BTreeSet<String>,
) -> bool {
    if entity == tenant {
        return true;
    }
    if !seen.insert(entity.to_string()) {
        return false; // cycle
    }
    let Some(e) = by_name.get(entity) else {
        return false;
    };
    e.belongs_to
        .iter()
        .any(|b| reaches_tenant(&b.entity, tenant, by_name, seen))
}

pub struct MigrateOptions {
    pub export_dir: PathBuf,
    pub out_dir: PathBuf,
    pub name: Option<String>,
    pub bulk_threshold: usize,
}

pub struct MigrateOutput {
    pub design: Design,
    pub gaps: Vec<GapItem>,
    pub created: Vec<String>,
    pub seed: SeedSummary,
}

fn kebab(s: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() || !trimmed.starts_with(|c: char| c.is_ascii_lowercase()) {
        format!("app-{trimmed}").trim_end_matches('-').to_string()
    } else {
        trimmed
    }
}

fn field_to_seed(ft: FieldType) -> SeedType {
    match ft {
        FieldType::Integer => SeedType::Integer,
        FieldType::Float => SeedType::Float,
        FieldType::Boolean => SeedType::Boolean,
        FieldType::Datetime => SeedType::Datetime,
        FieldType::Uuid => SeedType::Uuid,
        FieldType::Json => SeedType::Json,
        FieldType::String => SeedType::Text,
    }
}

fn seed_type_of(db: &pgmodel::PgDatabase, table_key: &str, col: &str) -> SeedType {
    let pg = db
        .tables
        .get(table_key)
        .and_then(|t| t.columns.iter().find(|c| c.name == col))
        .map(|c| c.pg_type.as_str())
        .unwrap_or("text");
    match map_pg_type(pg, &db.enums) {
        MappedType::Field { field_type, .. } => field_to_seed(field_type),
        MappedType::Unmappable { .. } => SeedType::Text,
    }
}

/// The deterministic Supabase→jerrycan pipeline (offline front-end).
pub fn run_migrate(opts: &MigrateOptions) -> Result<MigrateOutput, String> {
    let export = export::Export::open(&opts.export_dir)?;
    let stmts = parse::split_and_parse(&export.schema_sql);
    let db = pgmodel::PgDatabase::fold(&stmts);
    let providers = providers_from_export(&export);
    let edge_names = export
        .function_dirs
        .iter()
        .map(|d| {
            d.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("edge")
                .to_string()
        })
        .collect();
    let fe = FrontendInputs {
        providers,
        buckets_json: export.buckets_json.clone(),
        cron_sql: export.cron_sql.clone(),
        edge_names,
        seed: Some(&export),
    };
    emit_from_db(db, opts, fe)
}

/// Front-end-supplied inputs the shared translator/emit tail consumes. The
/// offline path fills these from the export dir; `--live` fills them from
/// catalog queries. `seed` is `None` for live (rows are not streamed in v1).
pub(crate) struct FrontendInputs<'a> {
    pub providers: Vec<String>,
    pub buckets_json: Option<String>,
    pub cron_sql: Option<String>,
    pub edge_names: Vec<String>,
    pub seed: Option<&'a export::Export>,
}

/// M3: does the export actually carry `auth.users`? The `users` module and the
/// JWT auth block are a TRANSLATION of that table, so they are emitted only when
/// it is really there: its dumped DDL (the documented
/// `--schema public,auth,storage` dump, and every `--live` read), a foreign key
/// that references it (a `--schema public` dump keeps the reference), or its
/// exported rows. `auth.uid()` in a policy names the identity but not the table —
/// that goes to the gap queue instead of conjuring a user surface nobody asked for.
fn export_has_auth_users(db: &pgmodel::PgDatabase, fe: &FrontendInputs) -> bool {
    const AUTH_USERS: &str = "auth.users";
    db.tables.contains_key(AUTH_USERS)
        || db
            .tables
            .values()
            .any(|t| t.fks.iter().any(|fk| fk.ref_table == AUTH_USERS))
        || fe.seed.is_some_and(|e| {
            e.data_files
                .iter()
                .any(|(schema, table, _)| schema == "auth" && table == "users")
        })
}

fn emit_from_db(
    db: pgmodel::PgDatabase,
    opts: &MigrateOptions,
    fe: FrontendInputs,
) -> Result<MigrateOutput, String> {
    let providers = fe.providers.clone();
    let det = tenancy::detect(&db);
    let access_map = tenancy::table_access(&db, &det);
    // M3: the `users` module (User entity + register/login) is a translation of
    // `auth.users` — emitted only when the export actually carries that table.
    let auth_users = export_has_auth_users(&db, &fe);
    // …but the AUTH MODEL is a separate question. A source that restricts rows
    // with RLS (`auth.uid()`, membership) authenticates its callers, so the
    // migrated guards need a session even when the export forgot the auth schema.
    // Dropping the model there would silently unguard every restricted table, so
    // the design keeps jwt auth WITHOUT an identity surface (questions.rs allows
    // auth with no `User` entity — the external-IdP shape) and the mismatch goes
    // to the gap queue. Neither half is guessed: no source auth at all ⇒ no auth.
    let auth_needed = !auth_users
        && (det.tenant_table.is_some()
            || access_map
                .values()
                .any(|a| !matches!(a, TableAccess::NoRls)));
    let auth_model = auth_users || auth_needed;

    // Entities: every public table except the membership table (tenancy owns it).
    let mut exclude = BTreeSet::new();
    if let Some(mt) = &det.membership_table {
        exclude.insert(mt.clone());
    }
    let mut build = entities::build_entities_filtered(&db, &exclude);
    let mut gaps: Vec<GapItem> = build.gaps.clone();
    if auth_needed {
        gaps.push(GapItem {
            kind: GapKind::RlsPolicy,
            source: "auth.users (missing from the export)".into(),
            location: "schema.sql".into(),
            reason: "the source restricts rows by the authenticated user (RLS/`auth.uid()`/membership) but the export carries no `auth.users` — the design keeps jwt auth so those guards survive, but declares NO identity entity and no register/login surface".into(),
            original: String::new(),
            suggested: "re-export including the auth schema (`supabase db dump --schema public,auth,storage`, plus data/auth.users.csv) and re-run, or wire the identity provider and its user surface by hand".into(),
            severity: Severity::Blocking,
        });
    }

    // The auth mapping reserves the `User` entity (generated `users` module).
    // A public table that would also produce it (public.users) can't be
    // modeled mechanically — merging its columns into the auth-derived User is
    // agent judgment. Blocking gap + skip, not a hard abort.
    build.entities.retain(|(k, e)| {
        if auth_users && e.name == "User" {
            gaps.push(GapItem {
                kind: GapKind::UnmappedType,
                source: k.clone(),
                location: "schema.sql".into(),
                reason: "table maps to the entity name `User`, which the auth mapping reserves for auth.users".into(),
                original: String::new(),
                suggested: "merge its extra columns into the users module's User entity by hand (and extend the seed mapping)".into(),
                severity: Severity::Blocking,
            });
            false
        } else {
            true
        }
    });

    // Any public-table RLS policy the recognizer won't certify is agent work —
    // gap it (never guessed). The table still gets fully-guarded CRUD.
    for policy in db
        .policies
        .iter()
        .filter(|p| p.table.starts_with("public."))
    {
        if let rls::Recognized::Gap { reason } = rls::recognize(policy) {
            gaps.push(GapItem {
                kind: GapKind::RlsPolicy,
                source: format!("{} policy \"{}\"", policy.table, policy.name),
                location: format!("schema.sql:{}", policy.line),
                reason,
                original: policy.original.clone(),
                suggested: "implement as a handler guard on the owning module".into(),
                severity: Severity::Blocking,
            });
        }
    }

    let entity_by_table: BTreeMap<String, Entity> = build
        .entities
        .iter()
        .map(|(k, e)| (k.clone(), e.clone()))
        .collect();
    let table_to_entity: BTreeMap<String, String> = build
        .entities
        .iter()
        .map(|(k, e)| (k.clone(), e.name.clone()))
        .collect();

    // Access-level honesty gaps (the translation must never silently change
    // the source's row visibility).
    for (tk, access) in &access_map {
        if !entity_by_table.contains_key(tk) {
            continue;
        }
        match access {
            // R3(b): the design contract has no per-user row scope and the
            // platform cannot yet generate User-as-tenant machinery — the
            // endpoints stay auth-guarded but are NOT row-scoped. Without a
            // hand-written guard every logged-in user could read every row,
            // so this is blocking agent work, never a silent translation.
            TableAccess::OwnerAsUserTenant { owner_column } => gaps.push(GapItem {
                kind: GapKind::RlsPolicy,
                source: format!("{tk} owner scope"),
                location: "schema.sql".into(),
                reason: format!(
                    "owner scoping (`{owner_column} = auth.uid()`) has no design representation without org tenancy — endpoints are auth-guarded but not row-scoped"
                ),
                original: String::new(),
                suggested: format!(
                    "add a handler guard filtering rows by `{owner_column}` = current user before exposing this module"
                ),
                severity: Severity::Blocking,
            }),
            // R3(a): an owner filter folded into tenant scoping widens row
            // visibility from the row owner to every tenant member — advisory.
            TableAccess::Tenant { .. } => {
                let owner_relaxed = db
                    .policies
                    .iter()
                    .filter(|p| &p.table == tk)
                    .any(|p| match rls::recognize(p) {
                        rls::Recognized::Scopes(scopes) => {
                            scopes.iter().any(|s| matches!(s, rls::Scope::Owner { .. }))
                        }
                        rls::Recognized::Gap { .. } => false,
                    });
                if owner_relaxed {
                    gaps.push(GapItem {
                        kind: GapKind::RlsPolicy,
                        source: format!("{tk} owner filter"),
                        location: "schema.sql".into(),
                        reason: "an owner-only filter was subsumed by tenant scoping — every tenant member can now reach rows the source limited to the row owner".into(),
                        original: String::new(),
                        suggested: "add a per-user handler filter if owner-only visibility must be preserved".into(),
                        severity: Severity::Advisory,
                    });
                }
            }
            // Resolved ambiguity #6: RLS disabled in the source → endpoints are
            // guarded by default here, which is STRICTER than the source.
            TableAccess::NoRls => gaps.push(GapItem {
                kind: GapKind::RlsPolicy,
                source: format!("{tk} (no RLS)"),
                location: "schema.sql".into(),
                // M3: "stricter" holds only while there IS an auth model to guard
                // with. An export with no auth at all migrates to an auth-less app,
                // so those endpoints are as open as the source — say which it is.
                reason: if auth_model {
                    "the source table has row-level security disabled; the migrated endpoints require auth by default (stricter than the source)".into()
                } else {
                    "the source table has row-level security disabled and the export declares no auth at all (no `auth.users`, no RLS anywhere), so the migrated endpoints are UNGUARDED — as open as the source".to_string()
                },
                original: String::new(),
                suggested: "mark reads public in the design if this data really is open".into(),
                severity: Severity::Advisory,
            }),
            _ => {}
        }
    }

    let tenant_entity: Option<String> = det.tenant_table.as_ref().map(|tt| {
        let short = tt.strip_prefix("public.").unwrap_or(tt);
        entities::entity_name(short)
    });

    // Auth (M3): the MODEL whenever the source authenticates at all, the `users`
    // MODULE only when the export carries the `auth.users` it translates.
    let auth_out = auth_model.then(|| authmap::build_auth(&det.member_roles, &providers));

    // Modules: users first (when there is one), then FK-graph groups (hub = tenant table).
    let mut modules: Vec<ModuleDesign> = auth_out
        .iter()
        .filter(|_| auth_users)
        .map(|a| a.users_module.clone())
        .collect();
    let entity_tables: Vec<String> = build.entities.iter().map(|(k, _)| k.clone()).collect();
    let mut edges = Vec::new();
    for (k, _) in &build.entities {
        if let Some(t) = db.tables.get(k) {
            for fk in &t.fks {
                if fk.ref_table != *k && entity_by_table.contains_key(&fk.ref_table) {
                    edges.push((k.clone(), fk.ref_table.clone()));
                }
            }
        }
    }
    let mut hubs = BTreeSet::new();
    if let Some(tt) = &det.tenant_table {
        hubs.insert(tt.clone());
    }
    // `users` is taken by the generated auth module; a table-prefix group with
    // that name (users_settings, …) gets a deterministic rename.
    let groups: Vec<(String, Vec<String>)> = grouping::group_modules(&entity_tables, &edges, &hubs)
        .into_iter()
        .map(|(name, tables)| {
            if auth_users && name == "users" {
                ("users-tables".to_string(), tables)
            } else {
                (name, tables)
            }
        })
        .collect();

    let mut modules_by_table: BTreeMap<String, String> = BTreeMap::new();
    let mut endpoint_map: Vec<(String, String)> = Vec::new();
    // #144: a NAME-keyed view of every detected entity, so `strip_public`'s
    // tenant-owned test can walk the `belongs_to` chain transitively (matching the
    // framework's `Design::tenant_path`) — `entity_by_table` is keyed by TABLE, but
    // `belongs_to.entity` names an ENTITY. Built once; the `Design` this reasons
    // about is not assembled until later in the pipeline, so we cannot call
    // `tenant_path` here.
    let entities_by_name: BTreeMap<String, &Entity> = entity_by_table
        .values()
        .map(|e| (e.name.clone(), e))
        .collect();
    for (mod_name, tables) in groups {
        let mut m_entities = Vec::new();
        let mut m_endpoints = Vec::new();
        for (i, tk) in tables.iter().enumerate() {
            let Some(entity) = entity_by_table.get(tk) else {
                continue;
            };
            m_entities.push(entity.clone());
            modules_by_table.insert(tk.clone(), mod_name.clone());
            let short = tk.strip_prefix("public.").unwrap_or(tk);
            let prefix = if i == 0 {
                String::new()
            } else {
                format!("/{short}")
            };
            let access = access_map.get(tk).unwrap_or(&TableAccess::NoRls);
            // Postgres default-denies commands with no policy; the translation
            // omits their endpoints (advisory below — never silent).
            let covered = tenancy::covered_commands(&db, tk, access);
            let omitted: Vec<&str> = crud::all_commands()
                .difference(&covered)
                .map(|c| match c {
                    pgmodel::PolicyCommand::Select => "select",
                    pgmodel::PolicyCommand::Insert => "insert",
                    pgmodel::PolicyCommand::Update => "update",
                    pgmodel::PolicyCommand::Delete => "delete",
                    pgmodel::PolicyCommand::All => "all",
                })
                .collect();
            if !omitted.is_empty() {
                gaps.push(GapItem {
                    kind: GapKind::RlsPolicy,
                    source: format!("{tk} uncovered commands"),
                    location: "schema.sql".into(),
                    reason: format!(
                        "no RLS policy covers [{}] — Postgres denies them, so no endpoint was emitted",
                        omitted.join(", ")
                    ),
                    original: String::new(),
                    suggested: "add the endpoint(s) by hand if the operation should exist"
                        .into(),
                    severity: Severity::Advisory,
                });
            }
            let mut eps = crud::endpoints_for(&entity.name, access, &covered);
            // M3: an auth-less design has no session to require, and a guarded
            // endpoint without an auth model fails validation. Only reachable when
            // the source itself had no auth AND no RLS (`auth_needed` keeps the
            // model otherwise), so this matches the source instead of widening it.
            if !auth_model {
                for e in &mut eps {
                    e.auth_required = false;
                    e.required_roles.clear();
                }
            }
            // questions.rs forbids public on a tenant-owned entity: downgrade + advise.
            // #144: tenant ownership is TRANSITIVE (a grandchild is tenant-owned
            // through its parent chain), matching the framework's `Design::tenant_path`
            // — the earlier direct-`belongs_to`-only test let a transitively-tenant-
            // owned public-SELECT source leak through. The tenant's OWN table is NOT
            // tenant-owned (`tenant_path(tenant)` is `None`), so exclude it explicitly.
            let tenant_owned = tenant_entity.as_ref().is_some_and(|te| {
                &entity.name != te
                    && reaches_tenant(&entity.name, te, &entities_by_name, &mut BTreeSet::new())
            });
            if tenant_owned && eps.iter().any(|e| e.public) {
                crud::strip_public(&mut eps);
                gaps.push(GapItem {
                    kind: GapKind::RlsPolicy,
                    source: format!("{tk} public-read policy"),
                    location: "schema.sql".into(),
                    reason: "public read on a tenant-owned entity would leak across tenants".into(),
                    original: String::new(),
                    suggested: "downgraded to auth-required; re-model as a public non-tenant entity if truly public".into(),
                    severity: Severity::Advisory,
                });
            }
            crud::prefix_paths(&mut eps, &prefix);
            m_endpoints.extend(eps);
            let new_path = if i == 0 {
                format!("/{mod_name}")
            } else {
                format!("/{mod_name}/{short}")
            };
            endpoint_map.push((format!("/rest/v1/{short}"), new_path));
        }
        modules.push(ModuleDesign {
            name: mod_name,
            mount: None,
            description: None,
            entities: m_entities,
            endpoints: m_endpoints,
            subroutes: vec![],
            dependencies: vec![],
        });
    }

    // Dependencies: auth (+oauth) + db (tenancy/realtime/storage all need it).
    let mut dep_set: BTreeSet<String> = auth_out
        .iter()
        .flat_map(|a| a.dependencies.iter().cloned())
        .collect();
    dep_set.insert("db".into());
    let dependencies: Vec<String> = dep_set.into_iter().collect();

    let tenancy = tenant_entity.clone().map(|entity| Tenancy {
        entity,
        member_roles: det.member_roles.clone(),
    });

    // Realtime. A `FOR ALL TABLES` publication resolves to every public table
    // now that the whole schema has folded.
    let mut publications = db.publications.clone();
    if db.publications_for_all_tables.contains("supabase_realtime") {
        let entry = publications.entry("supabase_realtime".into()).or_default();
        entry.extend(
            db.tables
                .keys()
                .filter(|k| k.starts_with("public."))
                .cloned(),
        );
        entry.sort();
        entry.dedup();
    }
    let realtime = if publications.contains_key("supabase_realtime") {
        let rt = realtimemap::build_realtime(&publications, &table_to_entity);
        gaps.extend(rt.gaps);
        // M3: changes delivery is scope-filtered by the authenticated principal,
        // which an auth-less design has none of — drop it, loudly.
        if !auth_model && !rt.changes.is_empty() {
            gaps.push(GapItem {
                kind: GapKind::RealtimeChannel,
                source: "supabase_realtime publication".into(),
                location: "schema.sql".into(),
                reason: "realtime change delivery is scope-filtered by the authenticated principal, but the export has no `auth.users` — the design declares no auth model, so no `realtime` block was emitted".into(),
                original: String::new(),
                suggested: "re-export including the auth schema (`--schema public,auth,storage`) and re-run".into(),
                severity: Severity::Blocking,
            });
        }
        (auth_model && !rt.changes.is_empty()).then_some(RealtimeDesign {
            changes: rt.changes,
            broadcast: vec![],
            presence: vec![],
        })
    } else {
        None
    };

    // Storage. M3: the bucket owner is the `User` identity entity, which only the
    // `auth.users` translation declares — without it there is nothing to own the
    // folder-per-user policies, so the block is gapped rather than owner-less.
    let storage = if let Some(json) = &fe.buckets_json {
        if auth_users {
            let so = storagemap::build_storage(json, &db, "User")?;
            let design = so.to_design();
            gaps.extend(so.gaps);
            design
        } else {
            gaps.push(GapItem {
                kind: GapKind::RlsPolicy,
                source: "storage.buckets".into(),
                location: "storage/buckets.json".into(),
                reason: "storage buckets are owned by the `User` identity entity (uploads/deletes are always guarded, folder-per-user policies scope by it), but the export has no `auth.users` to declare it — no `storage` block was emitted".into(),
                original: String::new(),
                suggested: "re-export including the auth schema (`--schema public,auth,storage`) and re-run".into(),
                severity: Severity::Blocking,
            });
            None
        }
    } else {
        None
    };

    // Jobs (cron).
    let mut jobs = Vec::new();
    if let Some(cron) = &fe.cron_sql {
        let jo = cronmap::build_jobs(cron);
        jobs = jo.jobs;
        gaps.extend(jo.gaps);
    }

    // Everything the translator will not guess → the gap queue.
    for f in &db.functions {
        gaps.push(GapItem {
            kind: GapKind::PgFunction,
            source: f.name.clone(),
            location: format!("schema.sql:{}", f.line),
            reason: "plpgsql function bodies are ported by the agent".into(),
            original: f.sql.clone(),
            suggested: "port to a Rust handler or job task".into(),
            severity: Severity::Advisory,
        });
    }
    for t in &db.triggers {
        gaps.push(GapItem {
            kind: GapKind::PgTrigger,
            source: t.name.clone(),
            location: format!("schema.sql:{}", t.line),
            reason: "triggers are separate work items — re-express as handler/job logic".into(),
            original: t.sql.clone(),
            suggested: "implement the trigger's effect in the owning handler".into(),
            severity: Severity::Advisory,
        });
    }
    for name in &fe.edge_names {
        gaps.push(GapItem {
            kind: GapKind::EdgeFunction,
            source: format!("edge function `{name}`"),
            location: format!("functions/{name}"),
            reason: "Edge Function (Deno) bodies are ported by the agent".into(),
            original: String::new(),
            suggested: "re-implement as a jerrycan handler or job task".into(),
            severity: Severity::Blocking,
        });
    }
    for (sql, line) in &db.unparsed {
        gaps.push(GapItem {
            kind: GapKind::PgFunction,
            source: "unparsed statement".into(),
            location: format!("schema.sql:{line}"),
            reason: "statement not understood by the translator — review".into(),
            original: sql.clone(),
            suggested: "translate by hand if it carries behavior; ignore if it is noise".into(),
            severity: Severity::Advisory,
        });
    }

    let name = opts.name.clone().unwrap_or_else(|| {
        kebab(
            opts.out_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("app"),
        )
    });

    let mut design = Design {
        name,
        contract_version: 2,
        description: None,
        // No app-level mount prefix for an import (routes serve at the root).
        base_path: None,
        // No CORS policy inferred from an import; add a `cors` block post-migration
        // if the migrated app serves a cross-origin SPA (issue #21).
        cors: None,
        auth: auth_out.as_ref().map(|a| a.auth.clone()),
        dependencies,
        tenancy,
        jobs,
        storage,
        realtime,
        // A Supabase export carries no app-level rate-limit config; add a
        // `rate_limit` block post-migration if the app needs one (#83).
        rate_limit: None,
        modules,
    };

    // Normalize the tenant entity's own detail routes (`/{id}` → `/{tenant_fk}`) — the
    // AUTHORED load paths do this in `Design::from_path`, but the migrator builds the
    // design in memory and hands it straight to `scaffold`. Without it, a migrated
    // tenant-declaring module's own `GET /workspaces/{id}` classifies `PathScoped` but
    // the membership guard looks for `workspace_id` while the router captured `id` →
    // first-membership fallback → a cross-tenant READ (residual #78 on the migration
    // path). Idempotent, and MUST run before `scaffold` writes design.json so the file
    // and the generated code agree (no migrate-vs-regenerate drift).
    design.normalize_tenant_detail_routes();

    // public_read reconcile (#105, spec §E): a PublicRead source table whose
    // entity lands PER-USER OWNED in the design (identity fk to auth.users, no
    // tenancy — `Design::entity_is_per_user_owned`, the shared classifier) gets
    // `public_read: true`. Without the flag the emitted `public: true` GETs sat
    // on a per-user entity whose repo has no unscoped read and whose handler has
    // no session user — the unimplementable stub §E closes — so the migrated
    // feed could never be implemented as generated. With it, the generator
    // produces the real public-read/owner-write shape the source RLS declared
    // (anyone reads, only the owner writes). Classified against the ASSEMBLED
    // design (post-tenancy), so a tenant-owned public-read table is never
    // flipped — that path keeps the strip_public downgrade + advisory above.
    let public_read_tables: BTreeSet<&String> = access_map
        .iter()
        .filter(|(_, a)| matches!(a, TableAccess::PublicRead { .. }))
        .map(|(tk, _)| tk)
        .collect();
    let flip: Vec<String> = design
        .modules
        .iter()
        .flat_map(|m| m.entities.iter())
        .filter(|e| {
            table_to_entity
                .iter()
                .any(|(tk, name)| name == &e.name && public_read_tables.contains(tk))
                && design.entity_is_per_user_owned(e)
        })
        .map(|e| e.name.clone())
        .collect();
    for m in &mut design.modules {
        for e in &mut m.entities {
            if flip.contains(&e.name) {
                e.public_read = true;
            }
        }
    }

    // Same gate `jerrycan new` runs — the translator must produce a valid design.
    let questions = crate::platform::questions::validate(&design);
    if !questions.is_empty() {
        let list = questions
            .iter()
            .map(|q| format!("{} — {}", q.id, q.question))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!(
            "translator bug — produced an invalid design: {list}"
        ));
    }

    // Scaffold + derived schema (the normal generate handoff).
    let mut created = crate::platform::scaffold::scaffold(&opts.out_dir, &design)?;
    if let Some(rel) = crate::platform::schema::write_schema(&opts.out_dir, &design)? {
        created.push(rel);
    }

    // Seed pass (streamed). Offline streams the export CSVs; live (v1) does not
    // stream rows — it emits an empty seed + a blocking gap directing the offline
    // export for data (resolved ambiguity #9: bytes/rows are an offline step).
    let seed_summary = if let Some(export) = fe.seed {
        write_seed(
            &opts.out_dir,
            export,
            &db,
            &entity_by_table,
            &build.renames,
            det.membership_table.as_deref(),
            tenant_entity.as_deref(),
            opts.bulk_threshold,
            &mut gaps,
        )?
    } else {
        SeedWriter::new(&opts.out_dir, opts.bulk_threshold, 500).finish()?;
        gaps.push(GapItem {
            kind: GapKind::UnmappedType,
            source: "live-mode data seed".into(),
            location: "(--live)".into(),
            reason:
                "`--live` translates the schema only; table rows and object bytes are not streamed"
                    .into(),
            original: String::new(),
            suggested: "produce an offline export and run the offline migration to generate seed/"
                .into(),
            severity: Severity::Blocking,
        });
        SeedSummary {
            tables: 0,
            bulk_tables: 0,
            rows: 0,
        }
    };

    // Gap items carry verbatim source snippets (policies, function/cron
    // bodies) which routinely embed service keys — e.g. the pg_net +
    // Authorization-Bearer cron pattern. Redact every text field to
    // placeholders so the report stays useful, the migration proceeds, and
    // the assert_clean gate below stays a translator-bug detector instead of
    // failing on real-world exports.
    for g in &mut gaps {
        for field in [
            &mut g.source,
            &mut g.reason,
            &mut g.original,
            &mut g.suggested,
        ] {
            let (clean, n) = redact::redact_text(field);
            if n > 0 {
                *field = clean;
            }
        }
    }

    // Gap report + MIGRATION.md.
    let mut sorted_gaps = gaps.clone();
    let report = gaps::render_gap_report(&mut sorted_gaps);
    std::fs::write(opts.out_dir.join("gap-report.json"), &report).map_err(|e| e.to_string())?;
    created.push("gap-report.json".into());

    let md = migrationmd::render(
        &design,
        &sorted_gaps,
        &seed_summary,
        &providers,
        &endpoint_map,
    );
    std::fs::write(opts.out_dir.join("MIGRATION.md"), &md).map_err(|e| e.to_string())?;
    created.push("MIGRATION.md".into());

    // Hard gate: no secret survives into config/design/report/migration doc,
    // or the seed manifest (its table/column names and blob keys come from the
    // export). Seed DATA files are exempt by design — a secret-looking cell is
    // user data, flagged as a suspected_secret advisory above, never gated.
    let clean_targets: Vec<PathBuf> = [
        "design.json",
        "gap-report.json",
        "MIGRATION.md",
        "jerrycan.toml",
        "seed/manifest.json",
    ]
    .iter()
    .map(|r| opts.out_dir.join(r))
    .collect();
    redact::assert_clean(&clean_targets)?;

    created.sort();
    created.dedup();
    Ok(MigrateOutput {
        design,
        gaps: sorted_gaps,
        created,
        seed: seed_summary,
    })
}

/// `--live`: read Postgres catalogs into the shared IR, then translate + emit.
/// Never streams table rows (the seed is an offline step). Never used in CI.
pub async fn run_migrate_live(conn: &str, opts: &MigrateOptions) -> Result<MigrateOutput, String> {
    let read = live::read_live(conn).await?;
    let fe = FrontendInputs {
        providers: read.providers,
        buckets_json: read.buckets_json,
        cron_sql: None,
        edge_names: vec![],
        seed: None,
    };
    emit_from_db(read.db, opts, fe)
}

fn providers_from_export(export: &export::Export) -> Vec<String> {
    let Some((_, _, path)) = export
        .data_files
        .iter()
        .find(|(schema, table, _)| schema == "auth" && table == "identities")
    else {
        return Vec::new();
    };
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let reader = seed::CsvReader::new(file);
    let Some(idx) = reader.headers().iter().position(|h| h == "provider") else {
        return Vec::new();
    };
    authmap::providers_from_identities(reader.filter_map(|r| r.ok()), idx)
}

#[allow(clippy::too_many_arguments)]
fn write_seed(
    out_dir: &Path,
    export: &export::Export,
    db: &pgmodel::PgDatabase,
    entity_by_table: &BTreeMap<String, Entity>,
    renames: &BTreeMap<String, BTreeMap<String, String>>,
    membership_table: Option<&str>,
    tenant_entity: Option<&str>,
    bulk_threshold: usize,
    gaps: &mut Vec<GapItem>,
) -> Result<SeedSummary, String> {
    let mut writer = SeedWriter::new(out_dir, bulk_threshold, 500);
    let mut tables = 0usize;
    let mut bulk_tables = 0usize;
    let mut total_rows = 0usize;
    // The membership CSV is seeded LAST (after its tenant table exists), because
    // `data_files` is sorted and `{tenant}_members` sorts before the tenant table
    // whose row the membership FK requires. Deferred until after the main loop.
    let mut membership_seed: Option<&Path> = None;

    for (schema, table, path) in &export.data_files {
        let key = format!("{schema}.{table}");
        // Determine target table + columns + optional projection.
        let (target, columns, projection): (String, Vec<SeedColumn>, Option<Vec<usize>>) = if schema
            == "public"
            && entity_by_table.contains_key(&key)
        {
            let headers = read_headers(path)?;
            // Only columns the generated schema will have: entity fields +
            // belongs_to fk columns. A column the entity DROPPED (unmapped
            // type) would make every INSERT in this file fail at
            // `jerrycan db seed` time.
            let entity = &entity_by_table[&key];
            let allowed: BTreeSet<String> = entity
                .fields
                .iter()
                .map(|f| f.name.clone())
                .chain(entity.belongs_to.iter().map(|b| b.fk_column()))
                .collect();
            let mut cols = Vec::new();
            let mut idxs = Vec::new();
            let mut dropped = Vec::new();
            let column_renames = renames.get(&key);
            for (i, h) in headers.iter().enumerate() {
                // A renamed source column seeds under its entity name: the key
                // `code` is seeded as `id`, a foreign key `country_code` as `country_id`.
                let target = column_renames
                    .and_then(|r| r.get(h))
                    .map(String::as_str)
                    .unwrap_or(h.as_str());
                if allowed.contains(target) {
                    cols.push(SeedColumn {
                        name: target.to_string(),
                        ty: seed_type_of(db, &key, h),
                    });
                    idxs.push(i);
                } else {
                    dropped.push(h.clone());
                }
            }
            if !dropped.is_empty() {
                gaps.push(GapItem {
                        kind: GapKind::SeedData,
                        source: format!("{key} columns [{}]", dropped.join(", ")),
                        location: path.display().to_string(),
                        reason: "these CSV columns are not part of the modeled entity — their data is NOT seeded".into(),
                        original: String::new(),
                        suggested: "model the columns (see their unmapped_type gaps) and re-run, or carry the data by hand".into(),
                        severity: Severity::Advisory,
                    });
            }
            if cols.is_empty() {
                continue;
            }
            let projection = (idxs.len() != headers.len()).then_some(idxs);
            (table.clone(), cols, projection)
        } else if schema == "auth" && table == "users" {
            let headers = read_headers(path)?;
            let mapping = authmap::user_seed_mapping();
            let mut cols = Vec::new();
            let mut idxs = Vec::new();
            for (src, dst) in mapping {
                if let Some(i) = headers.iter().position(|h| h == src) {
                    let ty = if *dst == "id" {
                        SeedType::Uuid
                    } else {
                        SeedType::Text
                    };
                    cols.push(SeedColumn {
                        name: (*dst).to_string(),
                        ty,
                    });
                    idxs.push(i);
                }
            }
            ("users".to_string(), cols, Some(idxs))
        } else if Some(key.as_str()) == membership_table {
            // Tenant membership rows seed the generated `{tenant}_members` table so
            // migrated users keep their tenant membership (login + tenancy work).
            // Deferred to after the loop: the membership FK needs the tenant table's
            // rows, which sort AFTER `{tenant}_members` in `data_files`.
            membership_seed = Some(path.as_path());
            continue;
        } else if schema == "storage" && table == "objects" {
            gaps.push(GapItem {
                    kind: GapKind::SeedData,
                    source: "storage.objects rows".into(),
                    location: path.display().to_string(),
                    reason: "storage object metadata rows are not auto-seeded; exported object bytes are staged under seed/blobs/ but `jerrycan db seed` does not upload them".into(),
                    original: String::new(),
                    suggested: "upload seed/blobs/<bucket>/<key> files to the configured storage backend, then remove this gap".into(),
                    severity: Severity::Blocking,
                });
            continue;
        } else {
            continue;
        };

        // Pass 1: count rows + flag suspected secrets (advisory, never redacted).
        let mut count = 0usize;
        let mut flagged: BTreeSet<usize> = BTreeSet::new();
        for row in seed::CsvReader::new(std::fs::File::open(path).map_err(|e| e.to_string())?) {
            let row = row?;
            count += 1;
            for (ci, cell) in row.iter().enumerate() {
                if flagged.contains(&ci) {
                    continue;
                }
                if let Some(v) = cell
                    && let Some(hit) = redact::scan(v).into_iter().next()
                {
                    flagged.insert(ci);
                    gaps.push(GapItem {
                        kind: GapKind::SuspectedSecret,
                        source: format!("{key} column #{ci}"),
                        location: path.display().to_string(),
                        reason: "a data cell looks like a secret (jwt/key/conn string) — verify before exposing".into(),
                        original: hit.preview,
                        suggested: "confirm it is legitimate user data; rotate if it is a leaked key".into(),
                        severity: Severity::Advisory,
                    });
                }
            }
        }

        // Pass 2: stream to the seed writer.
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let reader = seed::CsvReader::new(file);
        if let Some(idxs) = projection {
            let rows = reader.filter_map(|r| r.ok()).map(move |row| {
                idxs.iter()
                    .map(|&i| row.get(i).cloned().flatten())
                    .collect::<Vec<_>>()
            });
            writer.write_table(&target, &columns, rows, count)?;
        } else {
            let rows = reader.filter_map(|r| r.ok());
            writer.write_table(&target, &columns, rows, count)?;
        }

        tables += 1;
        total_rows += count;
        if count > bulk_threshold {
            bulk_tables += 1;
        }
    }

    // Deferred: seed tenant membership into the generated `{tenant}_members` table
    // now that the tenant table's rows exist. Columns are mapped by the generated
    // names (user_id, the tenant fk, role); user_id/role render as quoted text
    // (their generated columns are TEXT), the fk follows the tenant key type. A
    // source missing one of those columns falls back to a blocking gap so no user
    // is silently un-membered.
    if let Some(path) = membership_seed {
        let key = membership_table.expect("membership_seed implies a membership table");
        match tenant_entity {
            Some(tenant) => {
                let target = format!("{}_members", Design::to_snake(tenant));
                let fk = Design::fk_column(tenant);
                let headers = read_headers(path)?;
                let wanted = ["user_id", fk.as_str(), "role"];
                let mut cols = Vec::new();
                let mut idxs = Vec::new();
                let mut missing = Vec::new();
                for w in wanted {
                    if let Some(i) = headers.iter().position(|h| h == w) {
                        // The generated members table types user_id and role as
                        // TEXT unconditionally — render them as quoted text even
                        // if the source column was numeric (an unquoted integer
                        // literal would be rejected by a Postgres TEXT column).
                        // Only the tenant fk follows the source/design key type.
                        let ty = if w == fk.as_str() {
                            seed_type_of(db, key, w)
                        } else {
                            SeedType::Text
                        };
                        cols.push(SeedColumn {
                            name: w.to_string(),
                            ty,
                        });
                        idxs.push(i);
                    } else {
                        missing.push(w.to_string());
                    }
                }
                if missing.is_empty() {
                    // Pass 1: count + suspected-secret scan (mirrors the main loop).
                    let mut count = 0usize;
                    let mut flagged: BTreeSet<usize> = BTreeSet::new();
                    for row in
                        seed::CsvReader::new(std::fs::File::open(path).map_err(|e| e.to_string())?)
                    {
                        let row = row?;
                        count += 1;
                        for (ci, cell) in row.iter().enumerate() {
                            if flagged.contains(&ci) {
                                continue;
                            }
                            if let Some(v) = cell
                                && let Some(hit) = redact::scan(v).into_iter().next()
                            {
                                flagged.insert(ci);
                                gaps.push(GapItem {
                                    kind: GapKind::SuspectedSecret,
                                    source: format!("{key} column #{ci}"),
                                    location: path.display().to_string(),
                                    reason: "a data cell looks like a secret (jwt/key/conn string) — verify before exposing".into(),
                                    original: hit.preview,
                                    suggested: "confirm it is legitimate user data; rotate if it is a leaked key".into(),
                                    severity: Severity::Advisory,
                                });
                            }
                        }
                    }
                    // Pass 2: stream the projected columns into the members table.
                    let reader =
                        seed::CsvReader::new(std::fs::File::open(path).map_err(|e| e.to_string())?);
                    let rows = reader.filter_map(|r| r.ok()).map(move |row| {
                        idxs.iter()
                            .map(|&i| row.get(i).cloned().flatten())
                            .collect::<Vec<_>>()
                    });
                    writer.write_table(&target, &cols, rows, count)?;
                    tables += 1;
                    total_rows += count;
                    if count > bulk_threshold {
                        bulk_tables += 1;
                    }
                } else {
                    gaps.push(GapItem {
                        kind: GapKind::SeedData,
                        source: format!("{key} rows"),
                        location: path.display().to_string(),
                        reason: format!(
                            "membership columns [{}] were not found in the export — rows not auto-seeded",
                            missing.join(", ")
                        ),
                        original: String::new(),
                        suggested: format!(
                            "insert these rows into the generated `{target}` table (user_id, {fk}, role) by hand"
                        ),
                        severity: Severity::Blocking,
                    });
                }
            }
            None => gaps.push(GapItem {
                kind: GapKind::SeedData,
                source: format!("{key} rows"),
                location: path.display().to_string(),
                reason: "tenant membership rows have no resolved tenant entity to seed into".into(),
                original: String::new(),
                suggested: "insert these rows into the generated `<tenant>_members` table by hand"
                    .into(),
                severity: Severity::Blocking,
            }),
        }
    }

    // Spec §6: storage.objects → seed + byte copy. Stage every exported object
    // byte-for-byte under seed/blobs/<bucket>/<key> and record it in the
    // manifest, so the Supabase project can be decommissioned without losing
    // the files (uploading them to the configured backend is the agent's step,
    // gap-reported above when storage.objects rows exist).
    for dir in &export.object_dirs {
        let bucket = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        if bucket.is_empty() {
            continue;
        }
        let mut files = Vec::new();
        collect_files(dir, &mut files)?;
        files.sort();
        for f in &files {
            let key = f
                .strip_prefix(dir)
                .map_err(|e| e.to_string())?
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let rel = format!("seed/blobs/{bucket}/{key}");
            let dest = out_dir.join(&rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::copy(f, &dest).map_err(|e| format!("copy {}: {e}", f.display()))?;
            writer.add_blob(&bucket, &key, &rel);
        }
    }

    writer.finish()?;
    Ok(SeedSummary {
        tables,
        bulk_tables,
        rows: total_rows,
    })
}

/// Recursively collect regular files under `dir` (deterministic: caller sorts).
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn read_headers(path: &Path) -> Result<Vec<String>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    Ok(seed::CsvReader::new(file).headers().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mini_export(root: &std::path::Path) {
        std::fs::write(
            root.join("schema.sql"),
            r#"
create table auth.users (id uuid primary key, email text);
create table public.workspaces (id uuid primary key, name text not null);
create table public.workspace_members (
    workspace_id uuid not null references public.workspaces(id) on delete cascade,
    user_id uuid not null, role text not null check (role in ('owner','member')),
    primary key (workspace_id, user_id));
create table public.customers (
    id uuid primary key,
    workspace_id uuid not null references public.workspaces(id) on delete cascade,
    email text not null unique);
alter table public.customers enable row level security;
create policy m on public.customers using
    (workspace_id in (select workspace_id from public.workspace_members where user_id = auth.uid()));
create function public.audit() returns trigger as $$ begin return new; end; $$ language plpgsql;
create publication supabase_realtime for table public.customers;
"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(
            root.join("data/public.customers.csv"),
            "id,workspace_id,email\n",
        )
        .unwrap();
    }

    fn ent(name: &str, parents: &[&str]) -> Entity {
        Entity {
            name: name.into(),
            table: None,
            belongs_to: parents
                .iter()
                .map(|p| super::super::design::BelongsTo {
                    entity: (*p).into(),
                    on_delete: Default::default(),
                    r#as: None,
                })
                .collect(),
            public_read: false,
            unique: vec![],
            fields: vec![],
        }
    }

    #[test]
    fn reaches_tenant_walks_the_belongs_to_chain_transitively() {
        // #144: Org (tenant) <- Account <- Contact (grandchild); Widget is unowned.
        // The migrator's tenant-owned test must be as DEEP as the framework's
        // `Design::tenant_path` — a grandchild is tenant-owned through its chain.
        let (org, account, contact, widget) = (
            ent("Org", &[]),
            ent("Account", &["Org"]),
            ent("Contact", &["Account"]),
            ent("Widget", &[]),
        );
        let by_name: BTreeMap<String, &Entity> = [&org, &account, &contact, &widget]
            .into_iter()
            .map(|e| (e.name.clone(), e))
            .collect();
        let r = |name: &str| reaches_tenant(name, "Org", &by_name, &mut BTreeSet::new());
        assert!(r("Account"), "a DIRECT child reaches the tenant");
        assert!(
            r("Contact"),
            "a GRANDCHILD reaches the tenant transitively (#144)"
        );
        assert!(!r("Widget"), "an UNOWNED table does not reach the tenant");
        assert!(
            r("Org"),
            "the tenant reaches itself (base case; the caller excludes the root)"
        );
        // A `belongs_to` cycle (malformed export) must TERMINATE, not hang or
        // falsely reach an unrelated tenant.
        let (a, b) = (ent("A", &["B"]), ent("B", &["A"]));
        let cyc: BTreeMap<String, &Entity> =
            [&a, &b].into_iter().map(|e| (e.name.clone(), e)).collect();
        assert!(
            !reaches_tenant("A", "Org", &cyc, &mut BTreeSet::new()),
            "a belongs_to cycle must terminate"
        );
    }

    #[test]
    fn run_migrate_emits_a_question_free_v2_design_plus_artifacts() {
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        mini_export(&export_dir);
        let out_dir = tmp.path().join("app");
        let out = run_migrate(&MigrateOptions {
            export_dir: export_dir.clone(),
            out_dir: out_dir.clone(),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .expect("pipeline runs");
        assert_eq!(out.design.contract_version, 2);
        assert!(
            crate::platform::questions::validate(&out.design).is_empty(),
            "translator output must be question-free: {:?}",
            crate::platform::questions::validate(&out.design)
        );
        assert_eq!(out.design.tenancy.as_ref().unwrap().entity, "Workspace");
        for rel in [
            "design.json",
            "gap-report.json",
            "MIGRATION.md",
            "seed/manifest.json",
        ] {
            assert!(out_dir.join(rel).exists(), "{rel}");
        }
        let gaps = std::fs::read_to_string(out_dir.join("gap-report.json")).unwrap();
        assert!(gaps.contains("pg_function") && gaps.contains("audit"));

        let out_dir2 = tmp.path().join("app2");
        run_migrate(&MigrateOptions {
            export_dir,
            out_dir: out_dir2.clone(),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .unwrap();
        for rel in ["design.json", "gap-report.json", "MIGRATION.md"] {
            assert_eq!(
                std::fs::read(out_dir.join(rel)).unwrap(),
                std::fs::read(out_dir2.join(rel)).unwrap(),
                "{rel} deterministic"
            );
        }
    }

    /// #105 (spec §E close-the-residual): a Supabase feed table — SELECT public
    /// (`using (true)`), writes owner-scoped (`user_id = auth.uid()`), with a
    /// real fk to auth.users — must migrate to the public-read/owner-write
    /// shape: `public_read: true` on the entity. Before this, the migrator
    /// emitted `public: true` GETs on a per-user entity, whose scaffold was the
    /// unimplementable stub (the repo has no unscoped read and the handler no
    /// session user) — a migrated feed could never be implemented as generated.
    #[test]
    fn a_public_read_owner_table_migrates_to_the_public_read_entity_shape() {
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        std::fs::write(
            export_dir.join("schema.sql"),
            r#"
create table public.posts (
    id uuid primary key,
    user_id uuid not null references auth.users(id) on delete cascade,
    title text not null);
alter table public.posts enable row level security;
create policy posts_read on public.posts for select using (true);
create policy posts_insert on public.posts for insert with check (user_id = auth.uid());
create policy posts_update on public.posts for update using (user_id = auth.uid());
create policy posts_delete on public.posts for delete using (user_id = auth.uid());
"#,
        )
        .unwrap();
        let out = run_migrate(&MigrateOptions {
            export_dir,
            out_dir: tmp.path().join("app"),
            name: Some("feed".into()),
            bulk_threshold: 5000,
        })
        .expect("a public-read owner table must migrate");
        assert!(
            crate::platform::questions::validate(&out.design).is_empty(),
            "the migrated design must be question-free: {:?}",
            crate::platform::questions::validate(&out.design)
        );
        let post = out
            .design
            .modules
            .iter()
            .flat_map(|m| m.entities.iter())
            .find(|e| e.name == "Post")
            .expect("Post entity");
        assert!(
            post.public_read,
            "the source's public-SELECT + owner-write RLS must become the \
             public_read entity flag (not bare public GETs on a per-user entity, \
             which scaffold an unimplementable stub)"
        );
        let posts_module = out
            .design
            .modules
            .iter()
            .find(|m| m.entities.iter().any(|e| e.name == "Post"))
            .unwrap();
        let ep = |op: &str| {
            posts_module
                .endpoints
                .iter()
                .find(|e| e.operation_id == op)
                .unwrap_or_else(|| panic!("{op} endpoint"))
        };
        // Reads stay public on the wire; writes stay guarded — the generator's
        // shared predicate does the rest (unguarded GET handlers, owner-scoped
        // writes, no security stanza, no 401 probe on the reads).
        assert!(ep("list_posts").public && !ep("list_posts").auth_required);
        assert!(ep("get_post").public && !ep("get_post").auth_required);
        for op in ["create_post", "update_post", "delete_post"] {
            assert!(
                ep(op).auth_required && !ep(op).public,
                "{op} must stay owner-gated"
            );
        }
    }

    #[test]
    fn a_public_users_table_gaps_and_the_module_name_is_disambiguated() {
        // Extremely common in the wild: a public.users profile table. Its
        // entity name collides with the auth-reserved User, and its prefix
        // group collides with the generated `users` module — previously the
        // whole migration aborted with "translator bug".
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        std::fs::write(
            export_dir.join("schema.sql"),
            r#"
create table auth.users (id uuid primary key, email text);
create table public.users (id uuid primary key, handle text not null);
create table public.users_settings (id uuid primary key, theme text not null);
"#,
        )
        .unwrap();
        let out = run_migrate(&MigrateOptions {
            export_dir,
            out_dir: tmp.path().join("app"),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .expect("public.users must not abort the migration");
        assert!(
            out.gaps.iter().any(|g| g.source == "public.users"
                && g.severity == Severity::Blocking
                && g.reason.contains("reserves")),
            "blocking gap for the reserved-name table"
        );
        let names: Vec<&str> = out.design.modules.iter().map(|m| m.name.as_str()).collect();
        assert!(names.contains(&"users"), "auth module keeps its name");
        assert!(
            names.contains(&"users-tables"),
            "prefix group renamed: {names:?}"
        );
    }

    /// A primary key named other than `id` becomes the entity key `id` with its
    /// values kept, a foreign key to it follows the key (`country_code` →
    /// `country_id`), and every rename is reported. Parents loaded in the wrong
    /// order keep their children: the key values, not a new counter, are the ids.
    #[test]
    fn a_non_id_primary_key_becomes_the_id_and_child_fks_follow() {
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(export_dir.join("data")).unwrap();
        std::fs::write(
            export_dir.join("schema.sql"),
            r#"
create table public.countries (code text not null primary key, name text not null);
create table public.posts (id uuid primary key, country_code text not null references public.countries(code));
create table public.lists (list_id bigint primary key, name text not null);
create table public.rows (id bigint primary key, list_id bigint not null references public.lists(list_id), name text not null);
"#,
        )
        .unwrap();
        std::fs::write(
            export_dir.join("data/public.countries.csv"),
            "code,name\nDE,Germany\n",
        )
        .unwrap();
        std::fs::write(
            export_dir.join("data/public.posts.csv"),
            "id,country_code\naaaaaaaa-0000-0000-0000-000000000001,DE\n",
        )
        .unwrap();
        std::fs::write(
            export_dir.join("data/public.lists.csv"),
            "list_id,name\n2,second\n1,first\n",
        )
        .unwrap();
        std::fs::write(
            export_dir.join("data/public.rows.csv"),
            "id,list_id,name\n1,2,this row is in second\n",
        )
        .unwrap();
        let out_dir = tmp.path().join("app");
        let out = run_migrate(&MigrateOptions {
            export_dir,
            out_dir: out_dir.clone(),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .expect("a non-id primary key must migrate");
        assert!(
            crate::platform::questions::validate(&out.design).is_empty(),
            "translator output must be question-free: {:?}",
            crate::platform::questions::validate(&out.design)
        );

        let entity = |name: &str| {
            out.design
                .modules
                .iter()
                .flat_map(|m| m.entities.iter())
                .find(|e| e.name == name)
                .unwrap_or_else(|| panic!("{name} entity"))
        };
        // The source key is the entity key `id`; no synthetic id, no plain `code`.
        let country = entity("Country");
        assert!(
            country
                .fields
                .iter()
                .any(|f| f.name == "id" && f.field_type == FieldType::String),
            "code must become the string key `id`"
        );
        assert!(!country.fields.iter().any(|f| f.name == "code"));
        // The child's fk to the key is kept as the default relation, not lost.
        let post = entity("Post");
        assert!(
            post.belongs_to
                .iter()
                .any(|b| b.entity == "Country" && b.fk_column() == "country_id"),
            "country_code must become `belongs_to Country` with the column country_id"
        );
        assert!(!post.fields.iter().any(|f| f.name == "country_code"));
        // `GET /countries/{id}` is generated: the primary entity of its module is
        // served at `/{id}`, a secondary one under its table prefix.
        assert!(
            out.design
                .modules
                .iter()
                .flat_map(|m| m.endpoints.iter())
                .any(|e| e.operation_id == "get_country"
                    && e.method == crate::platform::design::HttpMethod::GET
                    && (e.path == "/{id}" || e.path == "/countries/{id}")),
            "get_country must exist so /countries/{{id}} is served"
        );

        // Seeded values: the key values become the ids, the fk values follow them.
        let mut inline = String::new();
        for entry in std::fs::read_dir(out_dir.join("seed/inline")).unwrap() {
            inline.push_str(&std::fs::read_to_string(entry.unwrap().path()).unwrap());
        }
        assert!(
            inline.contains("INSERT INTO countries (id, name) VALUES ('DE', 'Germany');"),
            "{inline}"
        );
        assert!(
            inline.contains(
                "INSERT INTO posts (id, country_id) VALUES ('aaaaaaaa-0000-0000-0000-000000000001', 'DE');"
            ),
            "{inline}"
        );
        assert!(!inline.contains("country_code"), "{inline}");
        // Parents in the wrong order: list 2 keeps id 2, so the child (list_id 2)
        // still points at `second`.
        assert!(
            inline.contains("INSERT INTO lists (id, name) VALUES (2, 'second'), (1, 'first');"),
            "{inline}"
        );
        assert!(
            inline.contains(
                "INSERT INTO rows (id, list_id, name) VALUES (1, 2, 'this row is in second');"
            ),
            "{inline}"
        );

        // One report item per renamed table and per renamed fk, naming old and new.
        let key_item = out
            .gaps
            .iter()
            .find(|g| g.source == "public.countries" && g.severity == Severity::Advisory)
            .expect("the renamed countries key is reported");
        assert!(key_item.reason.contains("`code`") && key_item.reason.contains("`id`"));
        assert!(out.gaps.iter().any(|g| g.source == "public.lists"
            && g.severity == Severity::Advisory
            && g.reason.contains("`list_id`")));
        assert!(out.gaps.iter().any(|g| g.kind == GapKind::ForeignKey
            && g.source == "public.posts.country_code"
            && g.reason.contains("country_id")));
    }

    #[test]
    fn seed_drops_columns_the_entity_dropped_and_says_so() {
        // A `point` column gaps out of the entity; the CSV still carries it.
        // Seeding it would make every INSERT fail against the generated schema.
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(export_dir.join("data")).unwrap();
        std::fs::write(
            export_dir.join("schema.sql"),
            "create table public.stores (id uuid primary key, name text not null, location point);",
        )
        .unwrap();
        std::fs::write(
            export_dir.join("data/public.stores.csv"),
            "id,name,location\naaaaaaaa-0000-0000-0000-000000000001,Alpha,\"(1,2)\"\n",
        )
        .unwrap();
        let out_dir = tmp.path().join("app");
        let out = run_migrate(&MigrateOptions {
            export_dir,
            out_dir: out_dir.clone(),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .unwrap();
        let inline = std::fs::read_to_string(out_dir.join("seed/inline/001_stores.sql")).unwrap();
        assert!(
            inline.contains("INSERT INTO stores (id, name)") && !inline.contains("location"),
            "dropped column must not be seeded: {inline}"
        );
        assert!(inline.contains("Alpha"), "kept columns still seed");
        assert!(
            out.gaps.iter().any(|g| g.kind == GapKind::SeedData
                && g.source.contains("location")
                && g.severity == Severity::Advisory),
            "dropping data is never silent"
        );
    }

    #[test]
    fn membership_rows_are_seeded_uuid_users_and_storage_objects_stay_a_blocking_gap() {
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(export_dir.join("data")).unwrap();
        mini_export(&export_dir);
        std::fs::write(
            export_dir.join("data/public.workspace_members.csv"),
            "workspace_id,user_id,role\naaaaaaaa-0000-0000-0000-000000000001,11111111-1111-1111-1111-111111111111,owner\n",
        )
        .unwrap();
        std::fs::write(
            export_dir.join("data/storage.objects.csv"),
            "id,bucket_id,name,owner\no1,avatars,u/a.png,u\n",
        )
        .unwrap();
        let out_dir = tmp.path().join("app");
        let out = run_migrate(&MigrateOptions {
            export_dir,
            out_dir: out_dir.clone(),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .unwrap();
        // Membership rows are now SEEDED (uuid user_id lands in the TEXT user_id
        // column), never a blocking gap — a migrated user keeps their tenancy.
        assert!(
            !out.gaps.iter().any(|g| g.kind == GapKind::SeedData
                && g.source.contains("workspace_members")
                && g.severity == Severity::Blocking),
            "membership rows must NOT be a blocking gap anymore: {:?}",
            out.gaps.iter().map(|g| &g.source).collect::<Vec<_>>()
        );
        // The generated seed carries an INSERT into the members table with the uuid
        // user id (mapped user_id, workspace fk, role — in that column order).
        let manifest = std::fs::read_to_string(out_dir.join("seed/manifest.json")).unwrap();
        assert!(
            manifest.contains("\"table\": \"workspace_members\""),
            "membership table is in the seed manifest: {manifest}"
        );
        let members_sql = std::fs::read_dir(out_dir.join("seed/inline"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("workspace_members.sql"))
            })
            .map(|p| std::fs::read_to_string(p).unwrap())
            .expect("a workspace_members inline seed file exists");
        assert!(
            members_sql
                .contains("INSERT INTO workspace_members (user_id, workspace_id, role) VALUES"),
            "membership seed maps columns to the generated table: {members_sql}"
        );
        assert!(
            members_sql.contains("'11111111-1111-1111-1111-111111111111'")
                && members_sql.contains("'aaaaaaaa-0000-0000-0000-000000000001'")
                && members_sql.contains("'owner'"),
            "membership seed carries the uuid user id, workspace fk, and role: {members_sql}"
        );
        // Storage object metadata rows still require the agent (bytes are staged,
        // not uploaded) — a blocking gap, unchanged.
        assert!(
            out.gaps.iter().any(|g| g.kind == GapKind::SeedData
                && g.source.contains("storage.objects")
                && g.severity == Severity::Blocking),
            "storage object rows must remain a blocking gap"
        );
    }

    /// SECURITY: membership CSV cells (user_id/role) are attacker-shaped text
    /// rendered into the generated seed SQL. A cell carrying a statement
    /// breakout (`'); DROP TABLE …;--`), quotes, and newlines must land INSIDE
    /// one SQL string literal: applying the emitted seed against a live db (the
    /// exact `execute_unprepared` path `jerrycan db seed` uses) must not execute
    /// the smuggled statement, and the hostile value must round-trip verbatim
    /// (lossless — it IS the user's id, however ugly).
    #[test]
    fn hostile_membership_csv_cannot_break_out_of_the_seed_sql() {
        use jerrycan_db::sea_orm::{ConnectionTrait, Statement};

        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(export_dir.join("data")).unwrap();
        mini_export(&export_dir);
        let evil_uid = "'); DROP TABLE workspaces;--\nx'x";
        std::fs::write(
            export_dir.join("data/public.workspace_members.csv"),
            format!(
                "workspace_id,user_id,role\naaaaaaaa-0000-0000-0000-000000000001,\"{evil_uid}\",own'er\n"
            ),
        )
        .unwrap();
        let out_dir = tmp.path().join("app");
        run_migrate(&MigrateOptions {
            export_dir,
            out_dir: out_dir.clone(),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .unwrap();

        // The GENERATED sqlite migration owning workspaces + workspace_members.
        let members_ddl = std::fs::read_dir(out_dir.join("crates/routes"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path().join("migrations/sqlite/0001_create_tables.sql"))
            .filter(|p| p.exists())
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .find(|s| s.contains("workspace_members"))
            .expect("a generated migration creates workspace_members");
        let members_sql = std::fs::read_dir(out_dir.join("seed/inline"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("workspace_members.sql"))
            })
            .map(|p| std::fs::read_to_string(p).unwrap())
            .expect("a workspace_members inline seed file exists");

        // `run_migrate` drove its own runtime (block_on) above, so open a fresh
        // one HERE for the apply — proving the emitted seed is safe on the exact
        // `execute_unprepared` path `jerrycan db seed` uses against a live db.
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = jerrycan_db::Db::connect("sqlite::memory:").await.unwrap();
            db.conn().execute_unprepared(&members_ddl).await.unwrap();
            // The membership FK requires its workspace row (seeded first in the
            // real flow — the deferral exists precisely for this ordering).
            db.conn()
                .execute_unprepared(
                    "INSERT INTO workspaces (id, name) VALUES ('aaaaaaaa-0000-0000-0000-000000000001', 'Acme')",
                )
                .await
                .unwrap();
            db.conn()
                .execute_unprepared(&members_sql)
                .await
                .expect("the hostile seed applies as plain data");

            // The DROP did not execute: workspaces still exists (the query
            // succeeds) and its seeded row is intact (the table was not dropped
            // and re-created, which would have lost the row).
            let backend = db.conn().get_database_backend();
            let n = db
                .conn()
                .query_one(Statement::from_string(
                    backend,
                    "SELECT COUNT(*) AS n FROM workspaces".to_owned(),
                ))
                .await
                .expect("workspaces table must survive the breakout attempt")
                .unwrap();
            assert_eq!(n.try_get::<i64>("", "n").unwrap(), 1);

            // Exactly one membership row, hostile cells verbatim (lossless).
            let rows = db
                .conn()
                .query_all(Statement::from_string(
                    backend,
                    "SELECT user_id, role FROM workspace_members".to_owned(),
                ))
                .await
                .unwrap();
            assert_eq!(rows.len(), 1, "one membership row, no smuggled inserts");
            assert_eq!(rows[0].try_get::<String>("", "user_id").unwrap(), evil_uid);
            assert_eq!(rows[0].try_get::<String>("", "role").unwrap(), "own'er");
        });
    }

    /// The generated members table types user_id as TEXT unconditionally, so a
    /// source whose membership user_id is NUMERIC must still seed a quoted text
    /// literal — Postgres rejects `INSERT … VALUES (7, …)` into a TEXT column
    /// (sqlite would silently coerce, hiding the mismatch until pg).
    #[test]
    fn a_numeric_membership_user_id_still_seeds_as_quoted_text() {
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(export_dir.join("data")).unwrap();
        std::fs::write(
            export_dir.join("schema.sql"),
            r#"
create table auth.users (id uuid primary key, email text);
create table public.workspaces (id uuid primary key, name text not null);
create table public.workspace_members (
    workspace_id uuid not null references public.workspaces(id) on delete cascade,
    user_id bigint not null, role text not null check (role in ('owner','member')),
    primary key (workspace_id, user_id));
create table public.customers (
    id uuid primary key,
    workspace_id uuid not null references public.workspaces(id) on delete cascade,
    email text not null unique);
alter table public.customers enable row level security;
create policy m on public.customers using
    (workspace_id in (select workspace_id from public.workspace_members where user_id = auth.uid()));
"#,
        )
        .unwrap();
        std::fs::write(
            export_dir.join("data/public.customers.csv"),
            "id,workspace_id,email\n",
        )
        .unwrap();
        std::fs::write(
            export_dir.join("data/public.workspace_members.csv"),
            "workspace_id,user_id,role\naaaaaaaa-0000-0000-0000-000000000001,7,owner\n",
        )
        .unwrap();
        let out_dir = tmp.path().join("app");
        run_migrate(&MigrateOptions {
            export_dir,
            out_dir: out_dir.clone(),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .unwrap();
        let members_sql = std::fs::read_dir(out_dir.join("seed/inline"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("workspace_members.sql"))
            })
            .map(|p| std::fs::read_to_string(p).unwrap())
            .expect("a workspace_members inline seed file exists");
        assert!(
            members_sql.contains("'7'"),
            "numeric user_id renders as a quoted TEXT literal: {members_sql}"
        );
    }

    #[test]
    fn exported_object_bytes_are_staged_into_seed_blobs_with_manifest_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        mini_export(&export_dir);
        let obj_dir = export_dir.join("storage/objects/avatars/u1");
        std::fs::create_dir_all(&obj_dir).unwrap();
        std::fs::write(obj_dir.join("a.png"), b"png-bytes").unwrap();
        let out_dir = tmp.path().join("app");
        run_migrate(&MigrateOptions {
            export_dir,
            out_dir: out_dir.clone(),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .unwrap();
        let staged = out_dir.join("seed/blobs/avatars/u1/a.png");
        assert_eq!(
            std::fs::read(&staged).unwrap(),
            b"png-bytes",
            "bytes staged verbatim"
        );
        let manifest = std::fs::read_to_string(out_dir.join("seed/manifest.json")).unwrap();
        assert!(
            manifest.contains("\"bucket\": \"avatars\"")
                && manifest.contains("\"key\": \"u1/a.png\""),
            "manifest records the blob: {manifest}"
        );
    }

    #[test]
    fn a_service_key_inside_a_function_or_cron_body_is_redacted_not_fatal() {
        // The canonical Supabase pattern: a cron job calling net.http_post with
        // an Authorization: Bearer <service-role JWT> header, and a plpgsql
        // function doing the same. Their bodies land in gap-report `original`
        // fields — the secret must be redacted to a placeholder (migration
        // proceeds), never emitted and never a hard failure.
        const JWT: &str = "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJub3RlIjoiamVycnljYW4gdGVzdCBmaXh0dXJlLCBub3QgYSByZWFsIHNlY3JldCJ9.amVycnljYW4tZml4dHVyZS1zaWduYXR1cmUtcGxhY2Vob2xkZXItMDAw";
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        std::fs::write(
            export_dir.join("schema.sql"),
            format!(
                r#"
create table public.todos (id uuid primary key, title text not null);
create function public.notify() returns void as $$
begin
  perform net.http_post('https://x.functions.supabase.co/digest',
    headers := '{{"Authorization": "Bearer {JWT}"}}'::jsonb);
end;
$$ language plpgsql;
"#
            ),
        )
        .unwrap();
        std::fs::write(
            export_dir.join("cron.sql"),
            format!(
                "select cron.schedule('digest', '0 3 * * *', $$select net.http_post('https://x', headers := '{{\"Authorization\": \"Bearer {JWT}\"}}'::jsonb)$$);\n"
            ),
        )
        .unwrap();
        let out_dir = tmp.path().join("app");
        let out = run_migrate(&MigrateOptions {
            export_dir,
            out_dir: out_dir.clone(),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .expect("a secret in a source body must not abort the migration");
        assert!(
            out.gaps
                .iter()
                .any(|g| g.original.contains("<REDACTED:jwt>")),
            "placeholder marks the redaction"
        );
        for rel in ["design.json", "gap-report.json", "MIGRATION.md"] {
            let text = std::fs::read_to_string(out_dir.join(rel)).unwrap();
            assert!(
                redact::scan(&text).is_empty(),
                "{rel} must scan clean after redaction"
            );
            assert!(!text.contains(JWT), "{rel} must not carry the secret");
        }
    }

    #[test]
    fn owner_only_apps_get_a_blocking_owner_scope_gap_not_a_silent_unscoped_app() {
        // R3(b): without org tenancy the design cannot express per-user row
        // scoping. Migrating must succeed BUT flag every owner-scoped table as
        // blocking agent work — otherwise each logged-in user reads all rows.
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        std::fs::write(
            export_dir.join("schema.sql"),
            r#"
create table public.todos (id uuid primary key, user_id uuid not null, title text not null);
alter table public.todos enable row level security;
create policy own on public.todos using (user_id = auth.uid());
"#,
        )
        .unwrap();
        let out = run_migrate(&MigrateOptions {
            export_dir,
            out_dir: tmp.path().join("app"),
            name: Some("todos".into()),
            bulk_threshold: 5000,
        })
        .expect("owner-only export migrates");
        assert!(out.design.tenancy.is_none());
        let gap = out
            .gaps
            .iter()
            .find(|g| g.source.contains("public.todos") && g.reason.contains("owner scoping"))
            .expect("blocking owner-scope gap");
        assert_eq!(gap.severity, Severity::Blocking);
        // The endpoints exist and are guarded (auth), never public.
        let todos_module = out
            .design
            .modules
            .iter()
            .find(|m| m.name == "todos")
            .unwrap();
        assert!(
            todos_module
                .endpoints
                .iter()
                .all(|e| e.auth_required && !e.public)
        );
    }

    /// M3: the `users` module + jwt auth are a TRANSLATION of `auth.users`, not a
    /// default. A source with no auth must not grow a User entity and a
    /// register/login surface it never had (an unrequested auth surface is the
    /// same "guess" the translator refuses everywhere else) — and the inverse must
    /// not happen either: an export that RESTRICTS rows by the auth identity while
    /// omitting `auth.users` keeps its guards and gets a blocking gap naming the
    /// mismatch, never a silently unguarded API.
    #[test]
    fn the_users_module_follows_auth_users_and_a_dangling_auth_reference_is_a_blocking_gap() {
        // (a) No auth anywhere in the source → an auth-less app.
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        std::fs::write(
            export_dir.join("schema.sql"),
            "create table public.todos(id bigserial primary key, title text);\n",
        )
        .unwrap();
        let out = run_migrate(&MigrateOptions {
            export_dir,
            out_dir: tmp.path().join("app"),
            name: Some("todo-app".into()),
            bulk_threshold: 5000,
        })
        .expect("a table-only export migrates");
        assert!(
            out.design.auth.is_none(),
            "no auth schema in the export ⇒ no auth block, got {:?}",
            out.design.auth
        );
        assert!(
            !out.design.dependencies.contains(&"auth".to_string()),
            "no auth dependency: {:?}",
            out.design.dependencies
        );
        let entities: Vec<&str> = out
            .design
            .modules
            .iter()
            .flat_map(|m| m.entities.iter())
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            entities,
            vec!["Todo"],
            "one source table ⇒ one entity — no invented User"
        );
        assert!(
            !out.design.modules.iter().any(|m| m.name == "users"),
            "no register/login surface for a source that has none"
        );
        assert!(
            out.design
                .modules
                .iter()
                .flat_map(|m| m.endpoints.iter())
                .all(|e| !e.is_guarded()),
            "with no auth model there is no session to require"
        );

        // (c) The same table, now restricted by the auth identity, with `auth.users`
        // still missing: the guards must survive (auth model kept, no identity
        // surface invented) and the mismatch must be BLOCKING, not dropped.
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        std::fs::write(
            export_dir.join("schema.sql"),
            r#"
create table public.todos(id bigserial primary key, user_id uuid, title text);
alter table public.todos enable row level security;
create policy own on public.todos using (user_id = auth.uid());
"#,
        )
        .unwrap();
        let out = run_migrate(&MigrateOptions {
            export_dir,
            out_dir: tmp.path().join("app"),
            name: Some("todo-app".into()),
            bulk_threshold: 5000,
        })
        .expect("a dangling auth reference gaps, it does not abort");
        assert!(
            !out.design.modules.iter().any(|m| m.name == "users"),
            "still no users module — the export carries no auth.users to translate"
        );
        assert!(
            out.design.auth.is_some(),
            "the source authenticates (auth.uid()), so the model stays — dropping it would unguard every restricted table"
        );
        assert!(
            out.design
                .modules
                .iter()
                .flat_map(|m| m.endpoints.iter())
                .all(|e| e.auth_required && !e.public),
            "the source's restriction survives as a guard"
        );
        let gap = out
            .gaps
            .iter()
            .find(|g| g.source.contains("auth.users") && g.severity == Severity::Blocking)
            .expect("blocking gap naming the missing auth.users");
        assert!(
            gap.reason.contains("identity entity") && gap.suggested.contains("re-export"),
            "the gap says what is missing and how to fix it: {gap:?}"
        );
    }

    #[test]
    fn an_owner_filter_folded_into_tenant_scope_is_an_advisory_gap() {
        // R3(a): owner-scoped table carrying the tenant fk translates to tenant
        // scoping — visibility widens from row owner to tenant members, and the
        // plan requires an advisory saying so.
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        std::fs::write(
            export_dir.join("schema.sql"),
            r#"
create table auth.users (id uuid primary key, email text);
create table public.workspaces (id uuid primary key, name text not null);
create table public.workspace_members (
    workspace_id uuid not null references public.workspaces(id) on delete cascade,
    user_id uuid not null, role text not null check (role in ('owner','member')),
    primary key (workspace_id, user_id));
create table public.customers (
    id uuid primary key,
    workspace_id uuid not null references public.workspaces(id) on delete cascade,
    email text not null);
alter table public.customers enable row level security;
create policy m on public.customers using
    (workspace_id in (select workspace_id from public.workspace_members where user_id = auth.uid()));
create table public.drafts (
    id uuid primary key,
    workspace_id uuid not null references public.workspaces(id) on delete cascade,
    user_id uuid not null, body text not null);
alter table public.drafts enable row level security;
create policy own on public.drafts using (user_id = auth.uid());
"#,
        )
        .unwrap();
        let out = run_migrate(&MigrateOptions {
            export_dir,
            out_dir: tmp.path().join("app"),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .expect("migrates");
        assert!(
            out.gaps.iter().any(|g| g.source.contains("public.drafts")
                && g.reason.contains("subsumed by tenant scoping")
                && g.severity == Severity::Advisory),
            "owner→tenant relaxation must be advised: {:?}",
            out.gaps
                .iter()
                .map(|g| (&g.source, &g.reason))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn migration_md_carries_the_rotation_checklist_and_endpoint_mapping() {
        let tmp = tempfile::tempdir().unwrap();
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        mini_export(&export_dir);
        let out_dir = tmp.path().join("app");
        run_migrate(&MigrateOptions {
            export_dir,
            out_dir: out_dir.clone(),
            name: Some("acme".into()),
            bulk_threshold: 5000,
        })
        .unwrap();
        let md = std::fs::read_to_string(out_dir.join("MIGRATION.md")).unwrap();
        assert!(
            md.contains("## Secret rotation"),
            "rotation checklist present"
        );
        assert!(
            md.contains("/rest/v1/customers") && md.contains("/customers"),
            "endpoint mapping present"
        );
        let migrate_at = md.find("jerrycan db migrate").expect("db migrate step");
        let seed_at = md.find("jerrycan db seed").expect("db seed step");
        assert!(migrate_at < seed_at, "migrate then seed, in order");
    }
}

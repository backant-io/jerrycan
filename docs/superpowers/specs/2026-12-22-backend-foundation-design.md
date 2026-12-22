# Backend foundation: closed access, exact contract, complete handlers, changes after day one

**Date:** 2026-12-22
**Status:** Proposed. The owner asked for decisions without questions. The decisions that the owner can change are at the end.
**Ships as:** parts 1 and 2 are 0.8.0, because they break the public API. Each other part comes with the step of the roadmap that needs it.
**Depends on:** step 0 of the roadmap (`2026-12-22-backend-migration-graphql-roadmap.md`)
**Existing work inside this scope:** #292, #319

## Intent

`jerrycan new` gives an app in which each data endpoint answers 500. The agent then writes the same few lines for each endpoint, and each line can have a scope fault.
After the first change of the design, the gate is green although the code did not change.
This work makes day one complete and day two safe. The migration and GraphQL need the same parts.

## Goals

1. After `jerrycan new`, each standard CRUD endpoint, `register` and `login` work. The agent writes only custom logic.
2. A read or a write outside of the scope does not compile, or a generated test finds it.
3. The contract can hold money, a date, a relation that can be NULL, and each JSON name of a source API.
4. A list has a limit, a cursor, filters and a sort order.
5. `jerrycan check` is red when the design, the code and the migrations do not agree.

## Non-goals

Mail and the account life cycle (verify, reset, invite), OpenTelemetry, search, bulk write, admin UI, cache, feature flags, audit log, HTTP idempotency keys. Votes and competitors: see the roadmap.

## Anti-goals

- A complete handler that hides a rule from the agent. The text stays in the agent-owned `handlers.rs`.
- A green test for a handler that does not use the database.
- A list that is cut without a signal.

## What we measured

| Question | Result |
|---|---|
| Can the generator write each CRUD body from `design.json`? | Yes. Spike B reads only `design.json` and the signatures: 56 of 56 in a design with each tenant and owner shape, 8 of 8 in `todo-api`, 11 of 18 in the reference slice (the other 7 are custom). Spike A reads the stub, the repo and the model: 1,195 of 1,195 in 7 migrated apps without auth. |
| Do the generated tests pass with these bodies? | Spike A: 280 of 289. The 9 failures are 5 tests of custom endpoints and jobs, and 4 tests with a fault in the test generator. Spike B: 130 of 130. |
| Do these tests prove the behaviour? | No. Five handlers that never use the database pass 10 of 10. |
| How much of the repo designs is standard CRUD? | 83 of 90 endpoints in the 13 designs in `conformance/`. |
| What do users ask for? | Votes on open and closed items of 29 public trackers: schema change 2,929; lists 2,683; exact types 1,761; external identity 1,287; mail 570; OpenTelemetry 519. |
| Where do agents fail? | Schema change: 62% pass. Additive change: 85%. (Vals VCB 1-100, 15 models.) |
| What must a contract hold, so that a real API can move? | A Django app moved from end to end (372 recorded calls and probes). With the facts of 0.7.31, 2 are equal. With JSON names, client defaults, decimals, real keys and a partial `PATCH`: 48. With the error form and the time form of the old API: 294. The rest is in the migration design. |
| Can these facts stay outside of the contract, only in `model.rs`? | No. The judge had 0 findings, but 0 of 61 generated tests passed, and `openapi.json` had the wrong names. |
| How large is the sqlx upgrade? | Two independent copies: about 40 renames in the runtime crates and 58 in the CLI. All tests that ran are green. Not run: the heavy suite, replication, Redis, S3. |

## Approaches

The choices are in bold.

**Complete handlers**

| | For | Against |
|---|---|---|
| Better stub comments | No change in the tests | The agent still writes each line. The product stays red at the start. |
| A generic CRUD handler in the framework (`crud::<Lead>()`) | Little text in the app | The first special rule needs a different way. The agent does not see the scope. |
| **The generator writes the text into `handlers.rs` one time** | The file is the file that a good agent writes. The generator already writes complete handlers in the tool-owned `members.rs`. | Many pinned tests change. |

**Names of a source API**

| | For | Against |
|---|---|---|
| `json_case` for the design and `column` for a relation | Short text in the design | Two mechanisms. They still lose names: 15 of 1,314 camelCase names do not come back from snake_case, and Django shows `created_by` for the column `created_by_id`. |
| **One key `json` on a field or a relation: the exact name** | One rule for each source. A generator writes it, so the length is no problem. | A design with camelCase names is longer. |

**Form of a list**

| | For | Against |
|---|---|---|
| `{"items": [...], "next_cursor": "..."}` | Usual form | Changes each present list, its tests and its OpenAPI type. |
| **An array, and the header `x-next-cursor`** | `list: true` stays an array. PostgREST and GitHub do the same. | A client must read a header. |

**Contract**

| | For | Against |
|---|---|---|
| `contract_version: 3` | One clear step | Each design must move. |
| **Optional keys in the present version** | An absent key gives the same bytes as today. `rate_limit` came in this way. | An old CLI refuses the new key. This is correct. |

## Part 1: sqlx 0.9 and sea-orm 2.0 (M)

This removes RUSTSEC-2026-0459 and the `rsa` exception. It comes first, because each later part changes generated code.

- Remove the ignore entries that step 0 adds, and the entries for RUSTSEC-2023-0071 and RUSTSEC-2026-0173 in `templates.rs`.
- `Db::query_builder()` goes away. Only its own test calls it.
- `sea-query` gets the feature `option-postgres-use-serial`, so the DDL of the keys does not change.
- `repo.rs`, `crates/shared/src/lib.rs` and SQL that the agent wrote need the rename `query_one`, `query_all`, `execute` to `*_raw`. The changelog gives one search and replace list. No codemod command.
- Measure the SQLite speed before the merge (sqlx issue 4599).
- Run the heavy suite, replication, Redis and S3 on the new versions.
- `pub mod platform` in the crate `jerrycan` becomes `#[doc(hidden)]`. It is the inside of the CLI and not a library. After this, a repair of the migrator is not a break. Then #309 and #313 can land.

## Part 2: closed access (M)

1. In a design with auth, each endpoint states its access: `auth_required`, `required_roles`, `public: true`, a signature check, or it reads a `public_read` entity. If not, the CLI asks (a new JC code). The reference slice gets the statements that it does not have.
2. The repo of a tenant-owned entity has only scoped methods.
3. One generated function `check_parents(scope, &item)` checks the parents of a write (#292), and each id of a `many_to_many` list. An absent parent and a parent outside of the scope give the same answer.
4. The parent ids in a path are conditions of the query.
5. `owner: true` on a relation makes an aliased user relation (`author`, `sender`) the owner. Without it, the owner is the relation with the key `{auth.identity}_id`, as today. The CLI asks for `true` or `false` if the entity has relations to the user but none with this key, or if it also has a tenant. An entity has at most one owner. On a tenant-owned entity the owner condition comes in addition to the tenant condition. A child gets the owner through its parent.
6. An entity with two ways to the tenant is permitted, and JC0545 goes away. `tenant_path` becomes a list. A way never goes through the user entity. Each way that is not NULL must be in the scope, and one way must exist. A row with no way is visible to nobody. A write that makes such a row is 422.
7. The user entity follows the owner rule. The request body has only the fields that the caller can change.
8. A field with the name of a secret is `write_only`, unless the design says `"write_only": false`. One function has the list of names, and the migrator uses it too. This changes the decision of #112 and the text in `00-designing.md`: a `share_token` then needs `false`. The rule is only for fields of an entity, not for an inline body (JC0567).
9. JL0006 uses the type of the repo.
10. Each entity with a tenant or an owner gets a read test and a write test for isolation. If a test is not possible, the file has one `AGENT TODO` line with the reason.
11. Repo, realtime, OpenAPI and tests read the tenant and the owner from one function.

## Part 3: contract keys (S each; `decimal`, `many_to_many`, `soft_delete`, `success.envelope` and the error form are M)

A key comes with the first source that needs it. Each key goes into `design-schema.json` in the same pull request.
A name or a status of the old API is always in the contract, never only in the app, because the tests, OpenAPI and GraphQL read the contract.

| Key | Meaning | Who needs it |
|---|---|---|
| `belongs_to.required: false` | The key can be NULL. `Option` in the model, the DTO and OpenAPI. Default `true`, but `false` with `on_delete: set_null` (as today). A key that can be NULL can also cascade. | 400 keys in 26 of 38 real schemas; each tree |
| `json` (field, relation) | The exact name in JSON. The model, the DTO, OpenAPI, the tests, realtime and GraphQL read it. Default: the present name. | Each camelCase API; Django relations; a primary key with a different name |
| `"endpoints": []` | An explicit empty list is an answer: no operations. Today it is a question. | Each table that the old API does not show |
| `tenancy.member_routes: false` | No generated member endpoints. Default `true`. | Each old API without these routes |
| `"writable": true` next to `default` | The client can send the field. If it is absent, a create uses the default and an update keeps the stored value. Without this key, the server owns the field, as today. | Each literal default of a source: 9 in the Django sample |
| `read_only: true` (field) | The field is in the answers and in no request body. With `write_only` too, it is in no answer and no body. If such a field cannot be NULL and has no default, the create endpoint stays a stub. | `read_only` fields of a serializer; each column that the old API does not show |
| `many_to_many: [{"name": "tags", "entity": "Tag", "through": "TaskTag"}]` | In JSON a list of ids. A write that has the list replaces the links in the same transaction. `"required": true` refuses an absent or empty list. A list of rows needs one more statement, not one for each row. | Django, Rails, Prisma |
| `items: {"type": "string", "max_len": 30}` on type `json` | The value is a list, and each item follows the rule. `"min_items": 1` refuses an empty list. | 133 array columns in 15 schemas |
| `"on_update": "now"` | The server sets the time at each write. The field is in no request body. | 630 tables in 27 schemas (`updated_at`) |
| `unique` with one relation | A group can have one column if it is a relation key | 63 one-to-one keys in 14 schemas |
| `values` | Each text that is not empty. Each generator writes it as an escaped literal. `member_roles` keep the present rule. | `in progress`, `Europe/Berlin` |
| type `date` | `YYYY-MM-DD`, checked, OpenAPI `format: date` | 70 columns in 16 schemas |
| type `decimal`, with `digits` and `scale` | `jerrycan::Decimal`, a small type around `rust_decimal` with its own read and write code. `NUMERIC(digits, scale)` on Postgres. Text on SQLite, where each compare, sort and `CHECK` uses `CAST(x AS NUMERIC)`. A string in JSON with exactly `scale` places: 2.5 becomes `"2.50"`. | 48 columns in 14 schemas |
| `"default": "uuid"` | On type `uuid`, and on an `id` of type `string` (Prisma, better-auth): the server makes the value. Other text that is not a UUID is refused, for example `gen_random_uuid()`. | 86 columns |
| `soft_delete: "deleted_at"` (entity) | `DELETE` writes the time, or `true` in a boolean field. The field is in no request body. Each read, write and parent check skips the deleted rows. | 29 tables in 14 schemas |
| `success.envelope: "results"` | The body is an object, and the row or the list is in this key. A list also has `next_cursor` in the body. The handler can add more keys. | Django REST pages, Laravel (`data`), RealWorld |
| `auth.login` | The login field of the user entity. It must be `unique`. Default `email`. | Django (`username`) |
| `auth.active: {"field": "is_active", "is": true}` | `login` and each guard refuse a user with no row or with a different value. The cost is one statement for each request with a login. | Each source that reads the state on each request (Django) |
| `error_status: {"401": 403, "422": 400, "409": 400}` | The status that the API gives in place of the status of jerrycan. The tests and OpenAPI read it. | Django REST framework |
| `time_digits` | The digits of a second in the JSON form of a `datetime`: `3` (JavaScript, Rails), `6` (Laravel), or `"auto"`: 6 digits, or none if they are all zero (Python). Default `"auto"`. | Each source |
| `auth.register_role` | The role that `register` gives. If a design with roles does not have this key, the CLI asks. The generator never takes a role from a list. | Each design with `register` |

`datetime` stays RFC 3339 text in UTC. The server checks it and stores each value with 6 digits of a second, because SQLite compares text. `now_rfc3339()` gives 6 digits too; today it gives none, so new rows and loaded rows have a different form.
Arrays stay `json`, with `items`. A composite primary key stays out: use an `id` and a composite `unique`.

**Error form (M).** Today a wrong body gives the first fault only, as a text of `serde`. The function that changes the error body (`map_error_body`) gets no details and no method, and it cannot change the status.

- A generated table for each request body checks the JSON before `serde` reads it, and collects all wrong fields: `details.fields = [{"field": "name", "code": "max_len", "limit": 200}]`. The codes are `required`, `null`, `type`, `max_len`, `min_len` (`limit: 1` is an empty text), `min`, `max`, `min_items`, `values`, `digits` and `date`. Then `check_parents` adds `missing_parent` to the same list. A failed write gives `unique`; for a pair, `fields` has the two names in place of `field`. A form in a browser needs the same list.
- `App::map_error` gets one value with the status, the code, the message, the details and the method, and returns the body. `map_error_body` stays and calls it. If the design has `error_status`, the generated `main.rs` gives this map to `App::error_status` and calls `.map_error(errors::error)`. If not, `main.rs` does not change, because an old `errors.rs` has only `error_body`.
- The prototype for Django has 160 lines and 22 texts (`assets/2026-12-22/django-changes.diff`, `check.rs`).

## Part 4: complete handlers (M + M)

`crud_body(module, endpoint, design) -> Option<String>` near `success_body` (`genroute.rs:610`). `None` keeps the stub. The shapes are in `assets/2026-12-22/crud-bodies-spike.py` (reads only `design.json` and the signatures).

**Step 1 (M): `jerrycan migrate` writes complete bodies.** `jerrycan new` gives the same bytes as today.
**Step 2 (M): `jerrycan new` does the same**, with the change of the pinned tests, `expected_failing` and the docs.

- No body calls a method without a scope on an entity that has a tenant or an owner. One test of the generator checks each shape.
- `register` and `login` have a standard shape: an inline body with the login field and `password`; the user entity has `password_hash`. `register` gives 201 and the user. `login` gives 200 and `{"token": "..."}` for `jwt`, or 200, the user and `Set-Cookie` for `session`. The reference slice and the migrator move to this shape. A different shape stays a stub.
- Hash and check run on a blocking thread. Not more of them run at the same time than the memory limit of the generated Kubernetes file holds (128 MiB today; one hash of our own form needs 19 MiB). A design with `login` and without `rate_limit` is a question of the CLI.
- The generated workspace compiles the hash crates and `jerrycan-auth` with `opt-level = 3` in a dev build. One check of a Django hash took 9 s in a debug build and 0.4 s with this setting.
- `PUT` and `PATCH` have one path: one scoped `UPDATE` writes only the fields that the client sent. An absent field keeps its value, and `null` clears it. `PUT` also needs each required field. Thus two clients that change two different fields at the same time lose nothing. The prototype wrote all columns and lost one of the two changes.
- One lifecycle test for each entity: create; detail has the sent values; the list has the id; update changes one value; delete; detail gives 404.
- The tests for `register` check the stored row and the answer, not only the status.
- The list isolation tests read the array (in the envelope, if the design has one) and fail when it is absent.
- `expected_failing` counts only custom endpoints. "Red first" stays for these. The gate still refuses a package with an open stub.

## Part 5: lists (M)

Each generated list has a limit and a cursor. Filters and sort order need a key on the endpoint:

```json
"list": { "filter": ["status", "customer_id", "created_at"], "sort": ["created_at"], "default": 50, "max": 100 }
```

```
GET /leads?status=open,won&created_at.gte=2026-01-01T00:00:00Z&sort=-created_at&limit=20
200  x-next-cursor: eyJ2Ijoi...
```

- `limit`: the `default` of the design, or 50. Above `max` (or 100): 400 JC0400, as each query fault today.
- Filters: equal, a comma list, `.gte`, `.lt`, `.null`. Ranges only for numbers, `date` and times. An unknown query key is 400, never ignored.
- A `write_only` field in `filter` or `sort` is an error of the design.
- The cursor holds the sort value and the id. A cursor that does not decode is 400. `x-next-cursor` is absent on the last page. With `success.envelope`, `next_cursor` is also in the body. Thus a REST client always sees that a list is cut. A GraphQL client sees it only with `success.envelope`. If the design has `cors`, the generated `main.rs` exposes this header to browsers.
- The scope is always part of the query. A filter can only make the result smaller.
- The DDL gets one index for each filter and sort field. Its first column is the tenant key, the owner key, or the key of the parent that leads to it.
- Tests: the filter gives only matching rows; a walk with the cursor gives each row one time; a filter never shows a row of a different tenant.

## Part 6: changes after day one (M)

1. A new function reads only the database: declared type, NOT NULL, unique, foreign key, index and each `CHECK` (from `sqlite_master`, with `sqlparser`, which is in the CLI already). `derive_schema` calls it and adds the facts of the design. Today it takes the type and the enum values from the design (`schema.rs:304`), so it cannot see a difference.
2. `check` runs this function on the DDL of the design (`migration_ddl`) and on the migration files. A fact of the design that is not in the migrations is red. More columns or indexes in the migrations are permitted. The Postgres files get the same check through the parser of the migrator, which must first learn `ADD`, `DROP`, `RENAME` and `ALTER COLUMN`.
3. `check` compares the fields of each entity with the struct in `model.rs`.
4. The diagnostic contains the SQL for each database and the line for the struct. The agent writes it into a new migration file. A new required field needs a `default` or `required: false`, because old rows exist. A `CHECK` gets the name `ck_{table}_{column}`, so it can change later. For a changed type on SQLite, the text removes the indexes of the column, adds a new column, copies the values, removes the old column and renames the new one. It never uses `DROP TABLE`, because SQLite then deletes the child rows of each key with `on_delete: cascade` (#326).
5. `_jerrycan_migrations` stores a checksum. An edited applied file is an error. The first run fills the checksum of old rows. The checksum ignores line ends.
6. `generate route` adds what is new and does not touch old text: the body for a new standard endpoint, a stub for a new custom endpoint, and the code and the SQL for a new entity in a present module. A new module works today. The `Cargo.toml` of a route crate keeps each dependency that the agent added; today the tool writes the file again.
7. A diagnostic for a removed or renamed field asks for a decision. It never proposes a reset of the database.

The tool writes the `ALTER` file itself in a later release (the "contract diff" epic of the earlier plan).

## An app from 0.7

`repo.rs`, `handlers.rs`, `model.rs` and `crates/shared/src/lib.rs` are written one time, so an upgrade does not change them. `openapi.json` and the tests are made again.
The changelog gives the way for each module: if a file has no own code, delete it and run `jerrycan generate route <module>`; if it has own code, copy the new methods. The command does not write `crates/shared/src/lib.rs` again: take this file from a new app with the same design. JL0006 is red for each call that is not permitted after part 2.

## Separate issues, not part of this design

OpenAPI (`servers`, `enum`, errors, `links`), `HEAD` and the `Allow` header of a 405, logs and metrics, jobs, the memory database, tokens of an external provider (#301), `statement_timeout` below the handler timeout, a transaction across two repos, database errors as 422 or 503, `/readyz`. The numbers are in the roadmap. The last four have no issue yet.

## Order

1 and 2 (0.8.0). Then with the first framework: the keys that it needs from 3, and step 1 of 4. Then 6. Then step 2 of 4, and 5. Each part is one or more pull requests with green CI.

## Gates

- A new conformance design with each tenant, owner and parent shape. All its generated tests are green without agent code. The gate compares the list of test names too, so an absent test is red.
- A mutant check: the handlers of one module are replaced by handlers that do not use the database. The suite must be red.
- The change test: add a field, an enum value, an entity and an endpoint to a scaffolded app. `check` is red until the text of the diagnostic is applied.
- The reference evaluation (`conformance/eval`) runs again. The number of agent edits and the time to green are in the changelog.
- Designs without the new keys give the same files, except for the access rules (part 2), the bodies (part 4), the lists (part 5), the `datetime` check, and the names of `CHECK` rules in new migrations (part 6).

## Left to the builder

The names of new JC codes, the SQL text, the encoding of the cursor, the split into pull requests, and the text of the changelog.

## Decisions that the owner can change

1. Complete bodies go into the agent-owned `handlers.rs`. The other way is a tool-owned file that a generate run can repair later.
2. A list is an array with a header, not an object.
3. Part 6 comes before 1.0. Reason: a migrated app has live data on its first day, and the gate gives a wrong green today.
4. Old designs with an endpoint that states no access stop at a question (part 2, item 1).
5. A field with the name of a secret is hidden without a flag (part 2, item 8). This reverses #112.
6. `PUT` keeps an absent field that is not required, as Django, Rails and Laravel do. The other way is a full replacement: then an old client with a short `PUT` clears fields.

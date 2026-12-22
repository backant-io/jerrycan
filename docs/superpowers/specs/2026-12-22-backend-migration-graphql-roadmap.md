# Roadmap: better backend, migration from other frameworks, GraphQL

**Date:** 2026-12-22 · **Base:** 0.7.31 on main · **Status:** proposal. The owner decides.

| Subject | Answer | Design |
|---|---|---|
| Migration | One command for all frameworks that use PostgreSQL. The dump gives tables, rows and users. A short script in the old app gives the rules that the database does not have. A profile names the old endpoints. A judge compares the old and the new backend call by call. Django is first. | `2026-12-22-migrate-from-postgres-design.md` |
| GraphQL | Now: a small gateway reads our `openapi.json`, with no Rust code. Later: the same schema in the app, when a user cannot keep the second process. In the two ways, each field calls the REST endpoint, so no access rule exists two times. The prototypes of the two ways work. | `2026-12-22-graphql-design.md` |
| Backend | Correct what is wrong today, close the access rules, make the CRUD handlers complete, then make a change of the schema safe | `2026-12-22-backend-foundation-design.md` |

## Order

| Step | Release | Content | Size | Reason |
|---|---|---|---|---|
| 0 | 0.7.x | Corrections with no break of the API: the gate is green for a new app; `db migrate` and `db seed` work on Postgres; each lost fact is a gap item | L in total, each part S or M | Each present user has these faults today. Each new source gets them too. |
| 1 | 0.8.0 | The parts that break the API: sqlx 0.9 and sea-orm 2.0; closed access; the inside of the CLI is no longer a public API, then #309 and #313; #301 | M + M | The migration must not open data |
| 1b | with 1 | GraphQL by a gateway: `links` and `servers` in `openapi.json`, one gateway file, one manual page, one CI job | S | The wish of the owner, without a new engine |
| 1c | any time | The judge script and the reader of a dump (slices 1 and 2 of the migration design) | S + M | They need nothing from step 1. The reader needs the first repair of step 0. |
| 2 | 0.9.0 | Django from end to end: profile, facts, rules, the contract keys that it needs, the error form, complete bodies, password format | L | The first result that an owner can show |
| 3 | 0.9.x | One framework for each release: Prisma and Drizzle (Next.js, Express, NestJS); FastAPI and Flask; Laravel; Rails | S to M each | The same path. Each one is a data entry, a sample app and a page. |
| 4 | 0.10.0 | Changes after day one; complete bodies in `jerrycan new`; lists | M + M + M | A migrated app now has live data and real clients |
| 5 | on demand | GraphQL in the app | M + M | A user of step 1b cannot keep the second process |
| later | | Discovery, mail and account life cycle, native time types, one database for the old and the new app | | |

## The first step

0.7.31 is merged and not published. Each new app with a database has a red gate today, so this step comes before the publication. One pull request:
`cargo update`; the minimum versions that the audit asks for; an ignore entry with a reason and an end date for RUSTSEC-2026-0459 in the two policy templates (#319). Step 1 removes the entry.

Step 0 also has security repairs. Their text comes with the release.

Then the issues of step 0, in this order. A migrated app must pass `db migrate` first, then `db seed`, then the creates.

| Order | Issue | Fault | Size |
|---|---|---|---|
| 1 | #320 | `db migrate` stops on Postgres when a child table comes before its parent | S |
| 2 | #321 | seed: names without quotes | S |
| 3 | #322 | seed: names with capital letters lose their data | S |
| 4 | #323 | seed: two forms of a date in one column | S |
| 5 | #324 | seed: the next create gives a duplicate key | S |
| 6 | #325 | seed: a second database gets no rows | S |
| 7 | #326 | SQLite: a table rebuild deletes the child rows | S |
| 8 | #327 | a primary key with a different name | M |
| 9 | #328 | a tenant key that can be NULL does not compile | S |
| 10 | #329 | a key between modules is only a comment | M |
| 11 | #330 | valid schemas stop the tool | M |
| 12 | #331 | `--live` stops with a panic | S |
| 13 | #332 | a `COPY` block in `schema.sql` hides the next table | S |
| 14 | #333 | lost facts without a gap item | M |
| 15 | #334 | the most usual RLS rule gives a blocking item | S |
| 16 | #335 | wrong entity names | S |
| 17 | #336 | the gate hides later test classes | S |
| 18 | #337 | tests for a relation to `User` without auth | S |
| 19 | #338 | the memory database loses its tables | S |
| 20 | #339 | `Allow` on a 405, and `HEAD` | S |
| 21 | #340 | `generate route` removes a dependency | S |
| 22 | #341 | manual: roles on a tenant route | S |

A repair that removes a public item or adds a field to a public struct of the migrator waits for 0.8.0. In 0.7.x the fact goes to `PgDatabase::unparsed`, so it is a gap item and not lost.

Later steps repair these:

| Issue | Fault | Step |
|---|---|---|
| #346 | jobs: guard and lease | 0.7.x, the stored error in 0.8.0 |
| #344 | `openapi.json`: base path, enum, errors, operation ids | 1b |
| #345 | logs and metrics of framework answers | 1 |
| #342 | tests that pass for wrong handlers | 2 and 4 (foundation, part 4) |
| #343 | the gate does not see a difference between design and database | 4 (foundation, part 6) |

## Reasons

- **The platform must be true first.** We tested real dumps of five framework databases. None gives a usable new database today. A second source on the same pipeline gives the same faults to more users.
- **The full path works.** A Django app moved with all rows and passwords, and 372 of 372 recorded calls and probes are equal after the work of an agent. 23 of the 27 changes by hand are general, so the tool can make them. The run also corrected the plan: the largest class of differences was the error form of the old API (174 of 372), which no design had before.
- **One framework first, not all.** The path is generic, so the first framework does not make the next one more expensive. It shows the faults of the plan early.
- **Closed by default.** A dump shows tables, not an API. The Django sample gets 46 operations if each table has CRUD; its old API has 18.
- **The judge.** 46% of the operations of a real API are custom. No translator can do them. A judge shows an agent what is still different. It found 16 of 16 seeded faults; a status check found 5.
- **GraphQL without a new engine first.** Its demand is the same as for an admin UI (425 and 439 votes; lists have 2,683). The small step shows who needs more.

## Conflict with the earlier plan

The earlier plan was a proposal. The owner did not decide it. It was: 0.8.0 with #301, #304, #292, #309, #313 and a stability promise for the core API; then Discovery; 0.9 with mail and account life cycle; 1.0 with contract-diff migrations.

| Point | Earlier | Now | Reason |
|---|---|---|---|
| 0.8.0 | Five issues | #292, #301, #309, #313, and parts 1 and 2 of the foundation. #304 goes to step 2 with the user table. | The sqlx upgrade breaks the API in any case. One break is better than two. |
| Stability promise | 0.8.0 | It stays in 0.8.0, after the last breaking part | The later steps only add to the core |
| Changes of the schema | 1.0 | The check in step 4, the writer later | The gate is green today when the design and the code differ. It is also the change where agents fail most (62% pass). |
| Discovery | Next | After step 4 | The owner asked for migration as the most important subject |
| Mail and account life cycle | 0.9 | Later | 570 votes, less than schema changes, lists and types |

## Evidence

- 38 public schemas from 7 frameworks: 30 migrate today, 8 stop. 7 real products and 9 sample apps with a prototype of the rules.
- Nine research reports and nine reviews by different agents. The most important faults were repeated by hand with the 0.7.31 CLI.
- Prototypes: one full Django migration, 2 judges, 2 for complete handlers, 1 for the rules, 1 for the reader of a dump, the GraphQL crate, and the gateway. They are in `assets/2026-12-22/`, except the older one for complete handlers. The most important runs (Django scores, 135 access checks, gateway test) were repeated with the same result.
- Votes: reactions on the most-voted open and closed items of 29 public trackers, titles only, read on 2026-12-22. On open items only: schema change 2,295, lists 1,952, GraphQL 67. They count TypeScript users more than Rust users.
- Less demand than lists and schema changes, and the owner did not ask for them: HTTP idempotency keys, feature flags, audit log, admin UI, cache.

## Decisions for the owner

1. The order above, against the earlier plan (Discovery next).
2. GraphQL: is the gateway sufficient as the first step? The other way is the crate directly after step 4, without a user who asks.
3. The repairs of #292 and #304. The earlier plan wanted to design them with the owner. The designs contain a proposal.

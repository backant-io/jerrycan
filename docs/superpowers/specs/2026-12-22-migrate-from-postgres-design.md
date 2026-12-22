# Migrate from each PostgreSQL backend, with the old backend as the judge

**Date:** 2026-12-22
**Status:** Proposed. The owner asked for decisions without questions. The decisions that the owner can change are at the end.
**Depends on:** the backend foundation (`2026-12-22-backend-foundation-design.md`): parts 1 and 2, step 1 of part 4, and the keys of part 3 that the framework needs. The parity judge depends on nothing.
**Order:** `2026-12-22-backend-migration-graphql-roadmap.md`

## Intent

A small team has a running backend in Django, Rails, Laravel, FastAPI, Express, NestJS or Next.js, and an agent.
They want the same API in jerrycan, with their data, their users and their passwords.
They must be able to prove that the new backend gives the same answers before they switch.

## Goals

1. One command for all frameworks: `jerrycan migrate --from postgres dump.sql --out app`.
2. No silent loss. Each fact of the source is in the design or in `gap-report.json`.
3. Closed access. The new app has only the endpoints that the old API has. No row is visible outside of its tenant or its owner.
4. Users keep their passwords.
5. A judge compares the old and the new backend and gives a list of differences that an agent can work on.
6. A public score for each framework: the share of equal recorded calls before and after the agent work, measured with the sample app of the framework.

## Non-goals

- A parser for the source code of a framework or an ORM.
- A MySQL parser. `pgloader` moves MySQL to PostgreSQL first.
- Translation of business logic. The agent does this work, and the judge checks it.
- The new app on the old database (see "Later").
- Firebase, Hasura, Directus, PocketBase (see "Later").
- A proxy for the switch.

## Anti-goals (a failure, although it works)

- The report says `0 gap items` and data or a rule is absent.
- The new app shows a row that the old app did not show.
- A plugin system for frameworks.

## What we measured

| Question | Result |
|---|---|
| Does a real app move from end to end? | Yes. A Django REST framework app (10 tables, 18 operations, 4 logins) moved with 52 of 52 rows, and the old passwords work. 372 of 372 recorded calls and probes are equal after the work of an agent, with one accepted text and a repair of 12 lines in the framework. |
| Where are the differences? | Equal calls and probes after each step, of 372: generated app 0; plus the facts of the old app 2; plus the contract keys 48; plus the error form 294; plus the rules of the old API 370; plus the repair of the 405 answer 371; plus the accepted text 372. |
| Who can do this work? | 27 changes by hand. 23 are general: the migrator 8, the framework 6, the contract 5, the generator 4. Two stay for an agent. The sample app has no business logic, so a real app needs more. |
| Does the dump of a Django app have all facts? | No. It has no default, no delete rule and no value list. A script of 28 lines in the old app prints 22 defaults, 15 delete rules, 6 `updated_at` rules, 3 value lists, 2 many-to-many fields, the routes and the JSON names. |
| Can one PostgreSQL path carry all frameworks? | Yes, with a prototype: ten rules and a profile in front of the unchanged 0.7.31 CLI. 7 real products gave 509 of 509 tables, 5,395 of 5,554 columns, and 962 of 989 keys as relations in `design.json`. 9 sample apps gave all tables. |
| And without the rules? | 3 of 8 real products stop. Prisma, TypeORM, Sequelize and EF Core lose all foreign keys. |
| Does the structure show the owner of a row? | For 433 of 509 tables: 394 reach the tenant table, 39 reach only the user table. For 199 of the 394, a person gave the membership table first. |
| Is each of these tables a part of the old API? | No. The Django sample has 9 tables of its own and an API for 3. In the 7 products, 20 of the 39 user tables have the name of a security table (password reset, second factor, token), and 84 of the 394 tenant tables have a name for rights, secrets or money. |
| How much of an API is CRUD? | 54% of 6,799 operations in 16 public OpenAPI files. The range is 7% to 75%. |
| Can users keep their passwords? | Yes for Django, Flask, FastAPI, Rails, Laravel, better-auth and ASP.NET Core. Today only bcrypt and argon2 work. |
| Can a replay judge a migration? | Yes. It finds 16 of 16 seeded faults in a RealWorld backend (text keys, tokens) and 7 of 7 in the Django sample (integer keys). A status check finds 5 of the 16, status and shape find 9. |
| Is a simple replay sufficient? | No. Without binding of ids and tokens, 128 of 157 pairs differ on the same backend. With binding: 0. |
| Who asks for this? | Stack Overflow 2026, persons who use the source, want to leave it, want Rust and use agents: Next.js 208, Express 185, Flask 128, FastAPI 127, Firebase 113, Django 107, Supabase 104, Spring Boot 80, ASP.NET Core 80, NestJS 57, Laravel 50, Rails 35. |

## Approaches

| | Idea | For | Against |
|---|---|---|---|
| 1 | One translator for each framework that reads its source code | Sees validations, routes and roles | One parser for each language and each version. Prisma 8 changes its file format. The rules in Python, Ruby or PHP code are programs. |
| 2 | Only a guide. The agent reads the old code and writes the design. | No code in jerrycan | Not deterministic. The agent can forget a table, and nothing finds it. |
| **3** | **One PostgreSQL front end, a small data file for each framework, the old routes from the agent, and the old backend as the judge** | One parser. Each framework costs one data entry and one test dump. The judge also finds faults that the agent makes. | Custom logic stays work for the agent. |

**Choice: 3.** The database has the same form for all frameworks. The API is the only place where the old logic is visible without a parser, so we test it from the outside.

Where do the endpoints come from? A dump does not show them.

| | For | Against |
|---|---|---|
| CRUD for each table with an owner | No input | It opens data that the old API never showed. The Django sample gets 46 operations, the old API has 18. |
| The OpenAPI file of the old app | Exact | Many apps have none, or it has no `security`. |
| **The profile names each table that the old API shows** | Closed by default. The agent has the old routes in front of it, and for some frameworks a script prints them. | One line for each resource |

## The user sees (example)

```console
$ pg_dump --no-owner "$OLD_DATABASE_URL" > dump.sql
$ python manage.py shell -v 0 < django-facts.py > facts.json        # optional, from the manual page
$ jerrycan migrate --from postgres dump.sql --facts facts.json --out app
detected: django (table django_migrations)
wrote profile.json. Replace each "?", then run the command again with --profile profile.json:
  user     auth_user             login: username, password: password, active: is_active
  tenant   tracker_organization  members: tracker_membership, role: role (owner 2, admin 1, member 2)
                                 admin_role: ?  read_roles: ?  write_roles: ?
  api      (from facts.json)     project: scope ?    task: scope ?, soft_delete ?    tag: scope tenant
$ jerrycan migrate --from postgres dump.sql --facts facts.json --out app --profile profile.json
11 tables, 3 with endpoints, 10 gap items (0 blocking)
$ cd app && jerrycan db migrate && jerrycan db seed --from ../dump.sql
11 tables: 68 of 68 rows
$ python3 parity.py --recording .jerrycan/parity/old.har --actors .jerrycan/parity/actors.json \
    --old http://127.0.0.1:8000 --new http://127.0.0.1:8080 --reset-old ../reset-old.sh --reset-new ../reset-new.sh
372 pairs, 294 equal, 9 findings
```

## Part 1: the input

One plain `pg_dump` file has the schema, the rows (`COPY` blocks) and the sequence values. There is no CSV step, and `\N` keeps NULL and an empty text apart. A custom format file (`pg_dump -Fc`, Replit, Lovable) becomes a plain file with `pg_restore -f dump.sql`.
`--from supabase` stays. Its access comes from the policies (part 4), and it uses the same reader, rules and report. Its CSV files go away with slice 2.

- A splitter takes each `COPY` block out of the file before the SQL parser runs. It works on statements (quotes, dollar quotes and comments are skipped), because a text value or a function body can contain the line `COPY x FROM stdin;`. Proof: `assets/2026-12-22/copy-reader-spike.py`. Rows with NULL, empty text, tab, newline, backslash, JSON and arrays are equal to the database.
- The tool reads the file two times and does not keep the rows in memory. Pass 1 gives the schema, the constraints and the number of rows. Pass 2 gives the rows, because the constraints come after them in the file.
- An `INSERT` statement stops the run: `make the dump without --inserts`.
- `--live <url>` runs `pg_dump` and uses the same path. `migrate/live.rs` (522 lines) goes away. This closes #314.
- MySQL: `pgloader` v4 (a pre-release: pin its checksum) with one cast rule (`type bigint when unsigned to bigint drop typemod`), then `pg_dump`. Tested with 24 tables and 18 foreign keys. The Docker image 3.6.10 moved no table.
- The dump contains personal data and password hashes. The tool never writes a row into the app or into the report. It refuses a dump that is in a Git repository and not ignored.

**Facts (optional).** Django, Rails and the JavaScript tools keep many rules in code: defaults, delete rules, value lists, lengths, names in JSON, routes. The database does not have them, so no dump can show them.
The manual page of each framework has one short script. The user runs it in the old app, and it prints the metadata of the framework as `facts.json`. It is not a parser of source code. The form of the file is the same for all frameworks, and the CLI reads only this form. The prototype for Django has 28 lines (`assets/2026-12-22/django-facts.py`). The product script also prints the name of a default that is a function (`uuid4`, `timezone.now`) in place of its value, skips proxy models, and prints each route that has no serializer.
With `facts.json`, the tool fills the routes of `api`, the JSON names, the defaults, the delete rules, the values and the many-to-many fields. A field that the old API only reads becomes `read_only`. A column that it does not show is in no answer and no body (`read_only` and `write_only`), and one item for each table names these columns.
Without `facts.json`, the report has one blocking item for a framework that keeps these rules in code: `Django does not write defaults and delete rules to the database. Run the script, or accept this item.`

## Part 2: the profile

`profile.json` has data only. The tool proposes it, and the agent completes it from the old code. The same files always give the same app. The profile wins over the facts. The dump wins for types, NULL and unique rules.

```json
{
  "framework": "django",
  "user":   { "table": "auth_user", "login": "username", "password": "password", "active": "is_active", "register": false },
  "tenant": { "table": "tracker_organization", "members": "tracker_membership", "role": "role",
              "admin_role": "owner", "read_roles": "members", "write_roles": "members" },
  "base_path": "/api",
  "api": {
    "tracker_project": { "routes": ["GET,POST /projects", "GET,PUT,PATCH,DELETE /projects/{id}"], "scope": "tenant" },
    "tracker_task":    { "routes": ["GET,POST /tasks", "GET,PUT,PATCH,DELETE /tasks/{id}"], "scope": "tenant", "soft_delete": false },
    "tracker_tag":     { "routes": ["GET,POST /tags", "GET,PUT,PATCH,DELETE /tags/{id}"], "scope": "tenant" }
  }
}
```

- A `"?"` is an open question. A run with a `"?"` exits with code 2 and prints each one with its possible answers (the rule in `docs/contracts/cli-ux.md`: no prompts).
- **Framework.** A marker table proposes it, or `--framework` names it: 4 of our 9 sample dumps have no marker, because the tool made the tables without migrations. An entry has the marker, the tables of the framework to skip, the user table, the rule for JSON names, the error form and the form of a time. The tested entries are in `assets/2026-12-22/profiles.json`. They become one constant table in the CLI. No plugin, no trait.
- **Skipped table.** With rows, it gives one item with its name and its row count. A table that a kept table points to is not skipped (`django_content_type`).
- **User.** The login column must have a unique rule and a value in each row. `password` can name a column of a different table (`account.password` in better-auth).
- **Tenant.** A membership candidate has one key to the user table, one key to a different table, and a unique rule on exactly these two. If one candidate reaches the most tables, the tool proposes it. If not, `tenant` is `"?"` and the proposal lists all candidates. `null` is an answer: no tenant. For `user` it is not an answer: without a user table the run stops, and an app with an external login waits for #301.
- **Roles.** The proposal prints each value and its number of rows. A number gets a name: `"roles": {"0": "member", "1": "admin"}`. The tool never takes a role from the order of an enum and never invents one. No role column: each member has the role `member`.
- **State.** If the framework entry does not name it, and the user table, the tenant table or the membership table has a column with a name such as `status`, `is_active`, `accepted`, `revoked_at`, `deleted_at` or `banned_until`, `active` is `"?"`. The answer is a boolean column, a column with a value (`{"column": "revoked_at", "is": null}`), or `"all"`.

## Part 3: the rules

Each rule is generic. Each change of a name or a type is one line in the report. The first prototype tested rules 1 and 7. The Django run tested rules 1, 3, 4, 5 and 8 to 11, some of them by hand.

1. **Names** become snake_case in Rust and SQL (`organizationId` to `organization_id`). A map in the app keeps the source name for the data. The API keeps the old name with the key `json`. The framework entry gives the rule: the name of the column, the relation without `_id` (Django), or camelCase (Drizzle, EF Core).
2. **A foreign key column** becomes `{alias}_id`. The relation is never lost. The key to the tenant becomes `{tenant}_id`. A second key to the tenant, and a key to the membership table, stay normal fields with one item.
3. **The primary key** becomes `id` and keeps its type and its values. The key `json` keeps the old name. A table with a composite key or no key gets a new `id`, and the old key becomes a `unique` rule. A primary key that is also a foreign key (not to the user table, see rule 7): a new `id`, and the relation gets a `unique` rule. A text key that the old app makes in its code (`cuid()` in the facts) gets `"default": "uuid"`. Without facts, it gives one item.
4. **Types.** `numeric(p, s)` to `decimal` with the same `digits` and `scale`, `date` to `date`. Until these types exist, both become `string` with one item, so no digit is lost. `numeric` without digits or with more than 28 stays `string` with one item. A number that has names in the facts (a Rails enum) becomes text with `values`, and the load writes the name. Arrays to `json`, and their text `{a,b}` becomes `["a","b"]`. `inet`, `citext`, `interval` and `time` to `string` with an item. `bytea`, `vector` and geometry: blocking item.
5. **Checks and defaults.** `now()` and uuid functions become `default`: the server makes the value. A literal becomes `default` with `"writable": true`, because without this key the app drops the value that the client sends and answers 201. If the facts say `read_only`, only the server writes the field. Without facts, one item lists the fields with a literal default, because each client can set them (`is_verified`, `credits`). `IN` lists, also in the `= ANY (ARRAY[...])` form of `pg_dump`, become `values`. Comparisons with a number become `min` or `max`. `varchar(n)` becomes `max_len`. A `CHECK` that the contract cannot hold goes to rule 9.
6. **Nullable keys** stay nullable (`required: false`). A row with NULL in the only key to its tenant is visible to nobody, and one item gives the number of such rows.
7. **Reserved names** get a suffix (`App` to `AppRecord`) and keep the table name. A table whose primary key is a key to the user table (Supabase `profiles` or `users`) becomes a part of `User` (#304) if it is not in `api`. In `api` it stays its own entity, so no answer has a column of the user table.
8. **Unique rules** stay, also on one relation key and on more than one column. Never a wider rule (#309, #313).
9. **Order and real keys.** Parents come before children. On PostgreSQL each module has one more file, `0001_keys.sql`: the keys of a cycle, the keys to other modules, and with their new names each index and each `CHECK` that the contract cannot hold (one item each). `db migrate` sorts by file and then by module, so this file runs after all tables and before each later change. (Today it sorts by module first.) All keys are `DEFERRABLE`, so a tree loads in one transaction. A key that is not possible gives one item: the `user_id` of the member table is text. On SQLite each key in a module is real, also in a cycle. A key to a different module stays a comment there, because the generated tests do not make its parent.
10. **Delete rules.** Django and Rails keep most of them in the code: 0 of 25 and 1 of 12 keys in our samples have `ON DELETE`. The facts give them. One item lists each key without a known rule.
11. **Many to many.** A table with exactly two keys and no other data becomes `many_to_many` on the side that the facts name. Without facts, it stays a table and gives one item.
12. **Deleted rows.** A column `deleted_at`, `discarded_at` or `is_deleted` in a table of `api` is a question: does the old API hide these rows? The answer is in the entry of the table: `"soft_delete": "deleted_at"`, or `false`.
13. **All other facts** (views, triggers, functions, comments, generated columns, other schemas, tables with no data target): one item each. The fold is total: a match arm that drops a fact is not permitted.

A table that the contract refuses becomes a blocking item. It never stops the run.
`jerrycan check` is red while `gap-report.json` has a blocking item without `"accepted": "<reason>"`.

**The error form.** This was the largest class of differences in the Django run: 174 of 372 calls differ only in the status or the body of an error. The framework entry has the form, for example `drf`: 401 becomes 403, 422 and 409 become 400, the body is `{"detail": text}` or `{field: [text]}`, and each error code has its old text (22 texts).
The status map goes into the contract (`error_status`). The body goes into `crates/app/src/errors.rs`, which the agent can change. A framework without an entry keeps the form of jerrycan, and the report has one item.

## Part 4: access

**A table that is not in `api` gets an entity, a repo and all its rows, but no endpoint.** There is no exception. The tenant table and the membership table follow this rule too: the generated member endpoints are off (`member_routes: false`) until the profile names them.

A table in `api` gets exactly its `routes`, after `base_path`. The facts and the profile have the same form of a route. A route that is not CRUD gives a stub and one item. The module only selects the crate.

| `scope` | Meaning | The tool proposes it when |
|---|---|---|
| `tenant` | Each member of the tenant reads the row | There is exactly one way to the tenant, and neither the table nor a parent on the way has a key to the user |
| `own` | Only the owner reads the row (and only in the tenant, if there is one) | There is exactly one key to the user and no way to the tenant |
| `own:<column>` | As `own`, if there are two keys to the user | Never |
| `login` | Each user with a login reads the row | Never |
| `public_read` | Each person reads, the owner writes | Never |
| `role:<name>` | Only this role of the app. `role` in the `user` entry names its column. | Never |

The scope becomes `owner: true` or `owner: false` on the relation, `public_read` or `required_roles` in the design.
In all other cases `scope` is `"?"`, and the text names the ways: "`tracker_project` has a key to the tenant (`organization_id`) and to the user (`created_by_id`). Can each member read a row, or only this user?"

- A way to the tenant never goes through the user table or the membership table.
- `read_roles` and `write_roles` name the roles that can read and write, for example `["owner", "admin"]`. One value in `tenant` is the default for all tables below the tenant, and a table can have its own. `"members"` is each member. No value is `"?"`. They become `required_roles`. Only `admin_role` can change or delete the tenant.
- A pair of a type and an id without a foreign key (`content_type_id` and `object_id` in Django, `x_type` and `x_id` in Rails and Laravel) is always `"?"`. The tool cannot check such a parent, so its endpoints stay stubs.
- The proposal puts tables with the name of a security function (`token`, `session`, `password`, `otp`, `api_key`, `audit`) at the end of the candidates, with a mark.
- Fields with the name of a secret are `write_only` (foundation, part 2).
- A dump with policies for `anon` or `authenticated` (Supabase): the policies and the grants decide. A command with no policy or no grant gets no endpoint.

The tool proves the scope of a row. It cannot prove a role rule or a rule in code. The judge finds such a rule only if the recording contains a request that the old backend refused. The manual page tells the agent to record one refused request for each role.
The new app can be stricter than the old one. A usual Django REST serializer lets a user write into a foreign organization. The new app refuses this write, and the judge shows it as a question, not as a fault.

## Part 5: users and passwords

- The user table becomes `User`: `id` (source type), the login column, `password_hash`, and all other columns. No column is dropped without an item. It has no endpoint, except `login`. `register` comes only with `"register": true`, because an internal tool has no public registration.
- A user who is not active stays in the table, because other rows need the user. `auth.active` names the column, so `login` and each guard refuse the user, also with a token from before. The member table of jerrycan has only the user, the tenant and the role. So a member who is not active is not loaded, and also no member of a tenant that is not active. Each other column of the old table (`created_at`) gives one item. The report gives the numbers.
- `verify_password` reads the format of the source and `needs_rehash` is true for it, so the first login replaces the hash. Each format comes with the page of its framework: Django (pbkdf2, argon2, bcrypt_sha256, scrypt) first, then Werkzeug and passlib, better-auth (needs Unicode NFKC), Devise and Laravel (bcrypt works today), ASP.NET Identity.
- An empty, absent or unknown hash is a wrong password (401), never 500. One item for each format gives the number of users. An unknown format, `md5` and plain text are blocking, and these values are not loaded.
- The cost comes from the stored text, so it has a maximum: 2,000,000 rounds for pbkdf2 and 128 MiB for scrypt and argon2. Above it: blocking item. The generated memory limit holds one check or more, and not more checks run at the same time than it holds. One Django check took 0.4 to 0.6 s, so the check runs on a blocking thread, and each refused login answers after the same time.
- Users with a second factor (a table or a column with `otp`, `totp`, `two_factor` or `mfa`): one blocking item with their number, because the new login does not ask for it.
- Tables with provider accounts (`account`, `auth.identities`) stay entities without endpoints. One item names the table `linked_identity` in `docs/ai/16-auth-advanced.md`.
- Cognito gives no hash. Its users must reset the password. The report says this.

## Part 6: rows

`jerrycan db seed --from dump.sql` reads the rows from the dump and writes them into the database. No row goes into the app.

- It loads parents first, quotes each name, writes dates as RFC 3339 in UTC, and sets each sequence to the highest id.
- The load is one transaction into empty tables, so it needs no state. A stopped load leaves no row. If a table of the map has rows, the load stops with exit 1 and changes nothing.
- A second run with a newer dump into an empty database is the load for the switch. The map of the names is `seed/map.json`. If a column of the map is absent in the new database, the load stops with its name.
- Before the end of the transaction it compares the row count of each table with the dump. A difference is exit 1, and no row stays.

## Part 7: the parity judge

The old backend is the specification. The judge plays a recording against the two backends and compares the answers.
It is a Python script without dependencies in `conformance/parity/`. When two frameworks have 0 findings, it becomes `jerrycan parity check` in Rust.

**The recording** is a HAR file. A script of the agent that calls each route is the best source, because it is complete. `mitmdump --mode reverse:http://127.0.0.1:8000 --set hardump=old.har` writes the file. A browser can also export it. We write no recorder.
The manual page has two warnings. Chrome removes cookies and `Authorization` from the file unless the user changes this. The test suites of Django, Rails, Laravel and FastAPI call the app inside the process, so a proxy sees nothing.

**Logins.** The judge does not log in. `actors.json` has one entry for each credential of the recording, with the id of the user. The judge writes the list, and the agent adds the ids. A credential is the full set of `authorization`, `cookie`, `x-api-key` and the CSRF header. A migrated app has `auth.model: jwt`. For the new backend the judge signs a token in the form of `jerrycan_auth::jwt` (`id`, `role`, `exp`) with the secret of the development app. An entry has `role` if the app has roles. Thus no password is necessary, and the two backends can have different logins. An entry with `"user_id": null` is a login that must fail. A recording without a credential, or with a credential that is not in the file, stops the run.

**A run**

1. Old backend, fresh database (`--reset-old`): play the recording and the probes. The answers are the truth.
2. Old backend, fresh database: each value that is different now is noise, for this answer only.
3. New backend, fresh database (`--reset-new`): compare.

For the Django sample, all runs on the old backend took 2 minutes, and a run on the new one takes 1 second.

**Rules**

- *Bind.* The answer of a create binds the old id to the new id, together with its resource: (`projects`, 17). A number is an id only in the path, or below a key such as `id`, `project`, `project_id` or `projectId`. A long random text (token, uuid, slug) is bound by its value. A loaded row keeps its id.
- *Compare* the status, keys, types, values, null against absent, the form of a time, and the error body. Rows of a list are compared by `id`. The order counts only if one key explains it in each old answer of the route. If not, the report says so. A header counts only if the old answer has it: `content-type`, `location`, `www-authenticate`, `cache-control`, `content-disposition`, and `allow` for a 405.
- *Probe.* Each request with a login is sent again without a login, and each request by id also as each other user. The answer of the old backend is correct. Before a write probe, the judge reads the same row as the same user. If the user can read it, the write probably changes data, so the judge does not send it, and the report lists it as not tested. If the old backend accepts a write probe in spite of this, the judge drops the probe and starts step 1 again.
- *Cover.* The report gives each operation of the new `openapi.json` that the recording does not call, and the number of probes of each type. Zero probes is a finding.
- *Old 5xx.* This is not a truth. The judge does not send the request and gives one line.
- *Stricter.* If the new backend refuses what the old one permits, the kind is `stricter`, with the question `Who can read this row?`. The text never says `open it`.

**The report** has one group for each cause, the largest first. A difference that comes from an earlier failed write is `blocked` by this write. If the new backend gives what the old one refused (401, 403, 404), or shows a row that the old one did not show, the kind is `open`. It is first in the report. `parity.accept.json` has the accepted differences, each with kind, route, status, text and reason. It cannot accept the kind `open`. An entry that matches nothing is an error. Exit 0: no findings. Exit 1: findings. Exit 2: an input is absent.

**Safety**

- Without the two reset commands, a recording with a write stops with exit 2, except for the routes in `--safe 'POST /login'`. There are no write probes.
- The judge uses only the requests to the origin of the recording, and sends them only to `--old` and `--new`. It follows no redirect, and without a flag it calls only this computer.
- The manual page tells the user to start the old backend with a copy of the database and with test keys for mail, payment and webhooks.
- The recording, `actors.json` and the report contain personal data. They are in `.jerrycan/parity/` with its own `.gitignore`, and only the user can read them (mode 0600). The judge refuses a recording or an `actors.json` that is in a Git repository and not ignored. The report gives the path, the type and the length of a value, not the value (`--show-values` only in the terminal).
- A later MCP tool has no reset commands, no other computers and no writes.

**If the old backend cannot run**, the recording is the truth. There are no probes, and the report says so.

**Not tested yet:** the new Django app on SQLite, a file from a browser, a login inside a recording with integer keys, pages, filters, file upload, and a write by a user who can only read.
The two scripts are in `assets/2026-12-22/`: `parity-spike.py` (text keys and tokens) and `parity-django-spike.py` (integer keys and logins). The product must find the seeded faults of both: 16 (`parity-mutate-spike.py`, with a new RealWorld recording) and 7 (a row of a foreign member, one space, one digit of a time, one microsecond, one lost link, a lost cascade, a wrong sequence).

## Part 8: the switch

`MIGRATION.md` gets these steps, with the real names of the app:
record; migrate; judge until 0 findings; stop writes on the old backend; last dump; `jerrycan db migrate` on an empty database; `jerrycan db seed --from last.sql`; the judge with a recording of reads only, on this computer; start the new app with its own secret; change the route in the proxy (one example for Caddy, nginx and Cloudflare); keep the old backend and its database until the user is satisfied.
The way back is the same route change. New rows in the new database do not go back to the old one. The file says this.

## Order of work

**Django, from end to end (L in total)**

| Slice | Content | Size | Done when |
|---|---|---|---|
| 1 | The judge script, the Django sample app with rows and a recording, and a RealWorld recording | S | It finds the 16 and the 7 seeded faults. The old backend against itself gives 0 findings. |
| 2 | The reader, `db seed --from`, the map of names. The Supabase source uses them first. | M | A Supabase dump with rows arrives in an empty Postgres and in an empty SQLite. A second run changes nothing. |
| 3 | Profile, facts, rules, closed access, the keys `endpoints: []` and `member_routes` | M | The app has the 18 operations of the old API with the same methods and URLs. None of the 38 schemas stops the tool. |
| 4 | The other keys that Django needs: `required: false`, `json`, `writable`, `read_only`, `items`, `on_update`, `date`, `auth.login`, `error_status`, `time_digits`, `decimal`, `many_to_many`. The error form (foundation, part 3). | M + M + M | The generated tests are green with the old names and statuses |
| 5 | Complete bodies in `migrate` (foundation, part 4, step 1), the Django password formats, `auth.active`, the manual page | M | See below |

Slice 1 can start at once. Slice 2 starts when the order of the tables is correct (#320).
Django is complete when the same app has 0 findings (`stricter` is not counted) and a green `jerrycan check`, all rows are there, an old password works, and an inactive user cannot log in. In the prototype these two gates did not agree, so the pair is the important test.

**Then one framework for each release (S to M each):** Prisma and Drizzle (Next.js, Express, NestJS), FastAPI and Flask, Laravel, Rails. Each one is an entry, a facts script, a sample app with a recording, its password format, its contract keys and a page.
**After the second framework:** the judge in the CLI (M).

## Tests

- The nine sample dumps are our own work: `assets/2026-12-22/dumps/`. They have no rows. Each framework slice adds rows and moves its dump to `conformance/fixtures/`. The prototype of the rules: `assets/2026-12-22/normalize-spike.py`. Schemas of real products stay outside the repository, because their licences differ.
- The 38 public schemas are a script that downloads them, not a CI gate.

## Later, with the condition that starts it

- **`--openapi old.json`** fills `api` from the file of the old app. It only proposes: an operation without `security` is a question, never a public endpoint. Start when an agent cannot make `api` from the old routes.
- **The new app on the old database** (no copy, switch route by route). It needs native `timestamptz`, `uuid` and `int4` columns, the source name of each column in the design, and a baseline for `_jerrycan_migrations`. Start when a user cannot stop writes for the time of a copy.
- **RealWorld** as a test of the agent with custom logic. Each of its answers has an envelope, so no operation is plain CRUD. `c4ffein/realworld-django-ninja` (MIT) passes its suite. Start when two sample apps have 0 findings.
- **Hasura, Directus, PocketBase.** Their rules are data, so a tool can translate them. Hasura clients need GraphQL first.
- **Firebase.** High demand, but it has no schema. It needs its own reader that finds tables in documents, and its hash format has four parameters. Start with one real project.

## Left to the builder

The module layout, the diagnostics codes, the exact text of the report and of the questions, and the form of `parity.accept.json`.

## Decisions that the owner can change

1. A table gets an endpoint only if the profile names it. The other way is CRUD for each table with an owner. That way is faster for a demo and opens data.
2. The judge is a Python script until two frameworks have 0 findings. Then it becomes `jerrycan parity check` in Rust. The other way: Rust first.
3. The user runs a short script in the old app (facts). The other way is only the dump, and the agent finds the rules in the code.
4. The load of the rows is one transaction. A stopped load starts again. The other way is a table with the state, so a very large load can continue.
5. Django is the first framework. Reason: our sample needs the fewest new contract keys. The demand for Next.js and Express (Prisma, Drizzle) is higher, so they are the second.

# GraphQL: a second face of the same endpoints

**Date:** 2026-12-22
**Status:** Proposed. The owner asked for decisions without questions. The decisions that the owner can change are at the end.
**Depends on:** step 1 needs only part 1 of this document. Step 2 needs the backend foundation (`2026-12-22-backend-foundation-design.md`), parts 2 and 5.
**Order:** `2026-12-22-backend-migration-graphql-roadmap.md`

## Intent

A front end team wants GraphQL. The owner of the backend wants one place for each access rule.
Thus a GraphQL field is a call of a declared REST endpoint, with the credential of the caller.
GraphQL adds no rule, no SQL and no code to the app.

## Goals

1. A caller gets by GraphQL exactly what the caller gets by REST. This is true for the rules that the agent wrote by hand too.
2. A nested query is one request of the client.
3. The agent writes nothing.
4. The limits are on by default.

## Non-goals

- Tables or columns that have no REST endpoint.
- A Hasura form of the API (`where`, `_and`, `_gte`).
- Subscriptions, federation, persisted queries, file upload, login by GraphQL.

## Anti-goals

- A second copy of a tenant, owner or role rule.
- An app without GraphQL compiles one crate more.

## Two steps

| | Step 1: gateway | Step 2: in the app |
|---|---|---|
| What | A maintained GraphQL library reads our `openapi.json`. The generator adds `links`, so the library knows the relations. | The crate `jerrycan-graphql` gives `POST /graphql` from the same `openapi.json` |
| Our code | About 50 lines in the generator, one file of 85 lines, one manual page, one CI job | One crate (about 1,150 lines) and about 190 lines in `jerrycan-core` |
| The user runs | A second process in Node.js (45 MB of packages) | Nothing more |
| It cannot do | Exact integers above 2^53; arguments on a list of children; it needs 101 network calls for 100 rows with 100 different parents | Subscriptions |
| Size | S | M + M |
| Start | With 0.8.0 | When a user of step 1 cannot keep the second process, or needs one of the points above |

The two steps give the same field names and lists, because these are the names of REST. When the owner goes from step 1 to step 2, a client changes only the types of its variables (`BigInt!` to `ID!`), and an absent row is then `null` without an error.

## What we measured

| Question | Result |
|---|---|
| Does the gateway work on a real app? | Yes. The reference app with 0.7.31, no Rust code: 16 of 16 comparisons with REST are equal (list with parent, parent with children, three levels, create, 401, 403, 404, 409, 422, foreign tenant, API key). A second app with a base path, nested routes and empty keys: 12 of 12. |
| Does it work today? | No. Without `links` the schema is flat, and an app with a `base_path` gives 404 for each call. A prototype of the generator rule has 71 lines. |
| Is a gateway without our rules sufficient? | No. 100 rows with one parent made 101 calls (now 2). An empty key, an error and the size of the answers each need a rule. With 512 MB of REST answers for one query, the process used 868 MB of memory (now 190 MB, because it stops at 8 MiB). |
| Does GraphQL in the app work? | Yes. One program has the reference app, the schema from `openapi.json`, the engine and the REST calls in process. 135 of 135 checks are equal to REST, on SQLite and on Postgres: no login, wrong role, foreign tenant, empty id, base path, a panic, the body limit, the rate limit with the address of the client. |
| What does it cost? | 100 parents with their lists on Postgres: 44 ms with 4 calls at the same time, 108 ms one after the other. SQLite: 10 ms. One parent: 0.3 ms on SQLite, 3 ms on Postgres. |
| How many database statements? | 20 rows with 20 parents: 21. If the endpoint reads the membership too: 41. |
| Which engine is correct? | Public corpus of 2,751 cases, reference `graphql-js`. `apollo-compiler` 1.34: 2,742 (its parser refuses the schema of the other 9). `juniper` 0.18.0: 2,666. `async-graphql` 7.2.1 with a schema that is made at run time: 1,441. |
| Do we need our own executor? | No. We wrote one (849 lines). It gives the same score and the same times as the executor of the library. |
| Do the limits hold? | Yes. 115 large documents at the limits below end in less than 20 ms each (SQLite). |
| Who asks for GraphQL? | 425 votes in 29 public trackers, 67 of them on open items. Lists have 2,683 and 1,952. |

## Approaches for step 2

| | Reads | For | Against |
|---|---|---|---|
| A. Engine with its own SQL and a generated spec | One statement for each level: 4 statements for 3 or for 43 orders | Fastest | It needs a copy of the tenant, owner, role, `public_read` and `write_only` rules. A read rule that the agent wrote by hand is not visible to it. |
| B. Generated resolvers that call the repos | One call for each row | Typed Rust code | The repos are private and agent-owned. The rules in the handler are skipped. |
| **C. Each field calls the REST endpoint in process** | One call for each address | One place for each rule. No code in the app. | More database statements than A |

**Choice: C.** The product promise is safe data access. In approach A each new rule must be written two times, and an error is a data leak. In approach C an error is a slow query.
46% of the operations of a real API are custom. Approach A also needs a REST call for these, so it has two mechanisms.
One research report recommended A, because it needs fewer statements. The price that stays is one call for each parent in a list of children (see "Ceiling").

## The user sees (example)

```graphql
query {
  list_leads(status: "open", limit: 20) {
    id
    title
    workspace { id name }
  }
}
```

```json
{ "data": { "create_lead": null },
  "errors": [ { "message": "not a member of this workspace", "path": ["create_lead"],
                "extensions": { "code": "JC0403", "status": 403 } } ] }
```

## Part 1: the contract (step 1 and step 2)

**`links`.** OpenAPI has a standard place for relations. The generator writes it on each answer that is one row of an entity. The library adds the fields to the type, so the rows of a list have them too.

```json
"links": {
  "club":     { "operationId": "show_club",     "parameters": { "club_id": "$response.body#/club_id" } },
  "chapters": { "operationId": "list_chapters", "parameters": { "club_id": "$response.body#/club_id", "book_id": "$response.body#/id" } }
}
```

- **To the parent:** one link for each `belongs_to`. The name is the alias, or the entity in snake_case. The target is the `GET` that gives one row of the parent and whose path ends with a parameter. If there are two, the one with fewer parameters, then the first in the alphabet. No such endpoint: no link.
- **To the children:** one link for each list of the child that has the key in its path or in its filter. The name is the plural of the child. Two keys to the same parent: `{plural}_by_{alias}`. The tenant entity also has `members`. The filter on a key is one value in OpenAPI, not an array, because a link cannot fill an array. When lists have `limit` (foundation, part 5), the link has the fixed value `limit: <max>`.
- **Other path parameters** come from a field of the row with the same name, or from the path of the same request (`$request.path.club_id`). If this is not possible, there is no link.
- **A name that is already a field** of the row: the link gets the operation id of its target.
- **An empty or absent key:** the field is null, and there is no call. The address with an empty key is the address of the list, so a call gives a wrong row.
- A field from a link can always be null, because the target has its own guard.
- **`"graphql": false`** on an endpoint of the design keeps it outside of GraphQL. The file then has `"x-graphql": false` on the operation, and no link goes to it. Use it for `logout` (its cookie does not come back) and for each path that a proxy protects, for example `/admin`.

**Names.** The field is the operation id (`list_leads`). Arguments and fields have the JSON names of REST.
**Types.** The type of a field is the type of the REST answer. A list is a list. If the design has `success.envelope`, the envelope is in the answer, with `next_cursor`, so a client can read pages by GraphQL.

The file also needs `servers` with the `base_path`, `enum`, a schema name for the member endpoints, a request type without the `readOnly` fields, an answer type without the `writeOnly` fields, and operation ids that are unique in the full design (today only in a module).

## Part 2: the gateway (step 1)

`graphql-yoga` 6.2.0 and `@omnigraph/openapi` 0.113.2 (both MIT, 168 packages, exact versions with a lock file). A third package, `@escape.tech/graphql-armor` 3.2.1 (MIT), gives some of the limits. The folder `examples/graphql-gateway/` has `gateway.mjs`, `package.json` and `package-lock.json`, and for the CI job `test.mjs` and `ci.sh`. The prototype is in `assets/2026-12-22/graphql-gateway/`. `gateway.mjs` has these rules:

- An empty key makes no call.
- Equal calls of one request run one time. A write clears the stored answers.
- 300 REST calls and 8 MiB of answers for each request, 20 calls at the same time, 10 s for each call, no redirect. Depth 6, 1,000 tokens, 15 aliases, 100 kB.
- Only `authorization`, `cookie` and `x-api-key` go to the app.
- Only `POST` with `application/json`, and no CORS. In production no introspection and no GraphiQL.
- A write without a login (`login`, `register`, webhook) and an operation with `"x-graphql": false` are not in the schema.
- An error has the text, the path, the code, the status and the details of REST, and nothing else. A 5xx has only the text `internal error`.

```console
$ cp openapi.json gateway/ && cd gateway && npm ci
$ NODE_ENV=production APP_URL=http://127.0.0.1:8000 npm start
GraphQL: http://127.0.0.1:4000/graphql
```

The manual page names the limits. Login, logout, upload and events stay REST. The rate limit of the app sees only the address of the gateway, so the proxy in front limits each client. A rule of a proxy for a path does not apply to GraphQL: use `"graphql": false`. A list of children has no arguments, and from part 5 of the foundation on it has at most `max` rows, so the page then shows the other way (`list_loans(club_id: 1, limit: 100)`). HTTPS goes in front.
One CI job with Node.js scaffolds the reference app and runs one query with three levels. It is red when the links are absent, and when an empty key makes a call. One run took 65 s with a ready CLI: 49 s of it were the build of the app and all its dependencies.
We tested Hive Gateway 3.3.0 too. It works, but it has 706 packages (463 MB), and `npm` needs four `overrides` to install it.

## Part 3: the crate (step 2)

**The call.** `jerrycan-core` gets the extractor `Internal` with `call(method, pattern, path values, query, body)`. It runs the route for the caller of the outer request: middleware, guard, extractors, handler.

- The call has the address of the client and all headers of the outer request, except `content-length`, `transfer-encoding`, `connection` and `upgrade`. The type is `application/json`.
- Path values are encoded. An empty value is 422 without a call. The pattern of the found route must be the pattern of the operation, or the answer is 404.
- The body limit of the route applies. A panic is JC0500 for this field only.
- The result is the error of the route (code, status, details), before the app changes its form.
- `App::expect_route` stops the app at the start if an operation has no route, and prints the list. `/graphql` is never in the schema.
- Each call counts for the rate limit, as by REST. Its log line has the request id of the outer request.

**The engine.** `apollo-compiler` 1.34 (MIT or Apache-2.0) parses, checks and executes. It adds 33 crates, only behind the feature `graphql`. Its asynchronous function cannot run in a normal handler (its future is not `Send`). So we use the other function, `execute_sync`, in passes:

1. The query runs. A field with a REST answer gives it. A field without an answer notes its REST call and is skipped (`SkipForPartialExecution`, a documented value of the library).
2. The noted calls run, 4 at the same time. Each answer, also an error, goes into the store of this request.
3. The query runs again, until no call is open.

A query with three levels of REST calls runs four times. One run at the cost limit takes 5 ms. Equal calls run one time. A mutation document runs one root field at a time, each with an empty store, so a read after a write is new.

| Way to run the query | For | Against |
|---|---|---|
| **`execute_sync` in passes** | No thread. 4 calls at the same time. | The query runs again for each level |
| `execute_async` on a pool of local threads | 33 lines less | One call after the other: 108 ms in place of 44 ms |
| `execute_async` on a blocking thread | The least code | Under load it stops: 0 of 600 requests ended when the REST handler also needs a blocking thread (a password hash) |
| Our own executor | We can change it | 849 more lines, the same times |
| `juniper` | A complete library | The schema is Rust code, so the generator writes types into each app. This is the fallback. |

**The schema** comes from `openapi.json` when the app starts. A `GET` is a query field, all others are mutations. An answer with 204 is `Boolean`, and each field that makes a call can be null: an error in a field that cannot be null removes the full `data`, although the earlier mutations are stored. `jerrycan generate` lists each operation that is not in the schema, with the reason: no answer type, a type without a name, a write without a login, upload, stream, redirect, or `"graphql": false`.

**Errors.** An error of an endpoint is one entry in `errors` with `path`, and with `code`, `status` and `details` in `extensions`. A 5xx has only the text `internal error`. A `GET` by id that gives 404 is `null` without an error, so a foreign row and an absent row are equal. The HTTP status is 200 when the query ran, 400 when the document cannot be read, 422 for each other refusal. The type is `application/graphql-response+json`.

**Limits.** All checks run before the first REST call. A builder method changes each number.

| Limit | Value |
|---|---|
| Method and type | Only `POST` (405) with `application/json` (415). This also stops a form of a foreign site. |
| Body, tokens, nesting | 256 KiB, 15,000, 64 levels |
| Depth | 8 levels of fields |
| Cost | 20,000. A field counts 1. A list counts its `limit`, or the default 50, times its fields. |
| REST calls | 101 for each request: one list and one call for each of 100 rows. The next one is null with an error. |
| Answers | 8 MiB for all REST answers, and 8 MiB for the GraphQL answer |
| Time | 90% of the handler timeout. Then each open field is null with JC0503, the finished fields are in `data`, and no new call starts. |
| Introspection | Only if `JERRYCAN_ENV` is `dev`, `development`, `test` or `local`. An absent value is off. `schema.graphql` is in the repository. |

**Ceiling.** Each different parent and each list of children is one REST call. 100 parents take 44 ms on a Postgres on the same computer, and 144 ms if each packet needs 0.5 ms more. Four calls use four connections: with a pool of 5 under full load, a REST request waits 53 ms in place of 16 ms. The next step for a measured app is one list call for all parents of a level (`?id=1,2,3`). The passes know these calls together, so only the call changes. For lists of children this is not sufficient, because `limit` counts the rows of all parents together.

**Tests.** The public corpus (`jbellenger/graphql-conformance`, MIT, commit 56bb1f7) through the passes: 2,742 or more. Each access case by REST and by GraphQL with the same code and status, on SQLite and Postgres, with and without a base path, also with hand-written rules. A read after a write. A failed mutation between two others. 600 requests at the same time whose handler needs a blocking thread. A timeout with finished fields. A set of large documents, each with a time limit.

## Order of work

| Step | Slice | Content | Size | Done when |
|---|---|---|---|---|
| 1 | a | `links`, `servers`, `"graphql": false` and the other points of part 1 in `openapi.rs` | S | One CI test makes a client with `openapi-typescript` |
| 1 | b | `examples/graphql-gateway/`, the manual page, the CI job, the text in four places | S | The CI job is green, and red without the links |
| 2 | a | `Internal` and `App::expect_route` in `jerrycan-core`, the crate `jerrycan-graphql` | M | The tests above are green |
| 2 | b | The CLI: `"graphql"` in `dependencies`, `jerrycan add graphql`, one line in `main.rs`, `schema.graphql` and its check, the generated tests | M | The reference app has no GraphQL code of its own, and its suite is green |
| later | | Subscriptions. A change is only a signal, and the row is read again by REST for each subscriber. | L | A user asks |

The licence lists of generated apps (`DENY_TOML`, `DENY_TOML_DB`) must permit `Apache-2.0 WITH LLVM-exception` for step 2.
The prototype of step 2 is in `assets/2026-12-22/graphql/`. It uses camelCase names and pages with `nodes`. The product uses the names and the lists of REST, so the mapping becomes smaller.

The manual (`docs/SKILL.md`, its embedded copy, the skill file) and `README.md` say today that GraphQL is out of scope. Step 1 changes these four places.

## Left to the builder

The module layout, the names of the scalars, and the text of the CLI output.

## Decisions that the owner can change

1. The gateway comes first, and the crate waits for a user. The other way: build the crate directly after the lists (0.10.0).
2. Names are the names of REST (`list_leads`, `created_at`), not camelCase. Reason: one rule for the gateway and the crate, no plural forms, the same name in each log. A design with camelCase names (`json`) keeps them.
3. Introspection is off in production.
4. The library executes the query. The other way is our own executor: 849 more lines for the same score and the same times.

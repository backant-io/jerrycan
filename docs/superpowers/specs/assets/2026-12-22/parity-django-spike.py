"""THROWAWAY PROTOTYPE, 2026-12-22: the second judge (integer keys, logins, safe write probes).
parity-django-spike.py IN.jsonl BASE_URL OUT.jsonl --actors actors.json --side old|new
  old, fresh database : --probes --skip skip.json            OUT = the truth (repeat if the old backend accepts a write probe)
  old, fresh database : IN = truth  --learn noise.json       must give 0 findings
  new, fresh database : IN = truth  --noise noise.json --report r.json
Changed after the run with integer keys (Django). In the spike each of these points made wrong findings or sent wrong requests:
  actors   A user is a set of credential headers. actors.json gives the headers for the two backends. The judge does not log in.
  bind     Only the answer of a create binds an id, and only for its own resource ("projects", "6"). Loaded rows keep their id.
  rows     A list of objects is compared by `id`, not by position. The order is compared only if one key explains it in each old answer of the route.
  noise    Learned for each answer and each value, not for each route. Thus a wrong time in a loaded row is a finding.
  headers  `allow` only for 405. The other headers only when the old answer has them.
  cause    A row whose create, change or delete gave a different result is `blocked` by that request.
  probes   A write probe goes out only if the same user cannot read the row.
  5xx      The old answer is not a truth. The request is not sent to the new backend."""
import sys, json, re, http.client, argparse, collections, os
from urllib.parse import urlsplit, quote, unquote
ap = argparse.ArgumentParser(); [ap.add_argument(x) for x in ("inp", "base", "out")]
for f in ("actors", "skip", "learn", "noise", "report", "refs", "accept"): ap.add_argument("--" + f)
ap.add_argument("--side", required=True, choices=["old", "new"]); ap.add_argument("--probes", action="store_true"); a = ap.parse_args(); B = urlsplit(a.base)
HDR = ("content-type", "location", "www-authenticate", "cache-control", "content-disposition"); CRED = ("authorization", "cookie", "x-api-key", "x-csrftoken")
TIME = re.compile(r"^\d{4}-\d\d-\d\d[T ]\d\d:\d\d(:\d\d(\.\d+)?)?(Z|[+-]\d\d(:?\d\d)?)?$")
load = lambda p, d: json.load(open(p)) if p and os.path.exists(p) else d
ACT = load(a.actors, []); ACC = load(a.accept, []); noise = set(load(a.noise, [])); skip = {tuple(x) for x in load(a.skip, [])}
REFS = dict(x.split("=") for x in (a.refs or "").split(",") if x)   # a key whose name does not show its resource: parent=tasks,assignee=users
bind, taint, found, stats, learned, accepted, untested, order = {}, {}, collections.OrderedDict(), collections.Counter(), set(), set(), set(), {}

def js(t):
    try: return json.loads(t)
    except Exception: return None
def hget(hs, n): return next((h["value"] for h in hs if h["name"].lower() == n), None)
def actor(hs):
    c = {h["name"].lower(): h["value"] for h in hs if h["name"].lower() in CRED}
    return next((x for x in ACT if x["old"] == c), None) or sys.exit(f"a credential is not in {a.actors}: {sorted(c)}") if c else None
isid = lambda s: s.isdigit() or bool(re.fullmatch(r"[0-9a-f]{8}-[0-9a-f-]{27}|[0-9a-zA-Z_-]{20,}", s))
def target(path):   # /api/projects/6/ -> ("projects", "6");  /api/projects/ -> ("projects", None)
    p = [unquote(x) for x in path.split("/") if x]
    return (p[-2], p[-1]) if len(p) > 1 and isid(p[-1]) else (p[-1] if p else "", None)
def res_of(key):    # the resource that a key of a body or of an answer names: project, project_id, projectId, tags
    k = re.sub(r"(_id|Id|_ids|Ids)$", "", key); return REFS.get(k) or REFS.get(key) or (k if k.endswith("s") else k + "s")
def new_id(res, v): return bind.get((res, str(v)), v)
def tr(v, key=None):    # an old value -> the value for the new backend
    if isinstance(v, dict): return {k: tr(x, k) for k, x in v.items()}
    if isinstance(v, list): return [tr(x, key) for x in v]
    if key is None or isinstance(v, bool) or v is None or not isid(str(v)): return v
    n = new_id(res_of(key), v); return type(v)(n) if n != v else v
def ty(v): return "null" if v is None else "bool" if isinstance(v, bool) else "number" if isinstance(v, (int, float)) else {str: "string", list: "array", dict: "object"}[type(v)]
shape = lambda s: re.sub(r"\d", "9", s)
rows = lambda v: isinstance(v, list) and v and all(isinstance(x, dict) and "id" in x for x in v)

def walk(o, n, p, res, key, d, exact):   # p: the path for the report; exact: the path with the id of the row, for the noise
    if ty(o) != ty(n): d.append(("type", p, f"{ty(o)} -> {ty(n)}")); return
    if isinstance(o, dict):
        for k in o:
            if k not in n: d.append(("null_dropped" if o[k] is None else "missing_key", f"{p}.{k}", "present -> absent"))
            else: walk(o[k], n[k], f"{p}.{k}", res, k, d, f"{exact}.{k}")
        for k in n:
            if k not in o: d.append(("extra_key", f"{p}.{k}", "absent -> present"))
    elif isinstance(o, list):
        if o != n and sorted(map(str, o)) == sorted(map(str, n)): d.append(("order", p, "same items, other order"))
        elif len(o) != len(n): d.append(("length", p, f"{len(o)} -> {len(n)}"))
        else: [walk(x, y, p + "[*]", res, key, d, f"{exact}[{i}]") for i, (x, y) in enumerate(zip(o, n))]
    else:
        want = new_id(res, o) if key == "id" else tr(o, key)
        if isinstance(o, str) and TIME.match(o) and shape(o) != shape(n): d.append(("time_format", p, f"{shape(o)} -> {shape(n)}"))
        elif want != n: d.append(("value", p, f"{str(o)[:50]!r} -> {str(n)[:50]!r}") if a.learn or exact not in noise else ("noise", p, "")); learned.add(exact)

def accept(x, status, route):    # parity.accept.json: each finding that the user accepts, with a reason
    f = next((f for f in ACC if f["kind"] == x[0] and f["route"] == route and f["status"] == status and f["text"] in x[2]), None)
    if f: f["n"] = f.get("n", 0) + 1
    return f
def compare(i, key, res, rid, e, ne):
    o, n, m = e["response"], ne["response"], e["request"]["method"]; jo, jn = js(o["content"]["text"]), js(n["content"]["text"]); ok = lambda s: s < 400; d, cause = [], None
    if m == "POST" and ok(o["status"]) and ok(n["status"]) and isinstance(jo, dict) and isinstance(jn, dict) and "id" in jo and "id" in jn: bind[(res, str(jo["id"]))] = jn["id"]
    used = [(res, rid)] + [(res_of(k), str(v)) for k, x in (js(e["request"].get("postData", {}).get("text", "")) or {}).items() for v in (x if isinstance(x, list) else [x])] if not isinstance(js(e["request"].get("postData", {}).get("text", "")), list) else [(res, rid)]
    cause = next((taint[u] for u in used if u in taint), None)
    if o["status"] != n["status"]:
        d.append(("status", "", f"{o['status']} -> {n['status']}"))
        if m not in ("GET", "HEAD") and ok(o["status"]) != ok(n["status"]):    # the two databases are different from here on
            if rid: taint.setdefault((res, rid), key)
            elif ok(o["status"]): taint[(res, str((jo or {}).get("id")))] = key
            elif isinstance(jn, dict): taint[("new " + res, str(jn.get("id")))] = key
    else:
        for h in HDR + (("allow",) if o["status"] == 405 else ()):
            x, y = (hget(r["headers"], h) or "" for r in (o, n))
            if h == "content-type": x, y = [z.split(";")[0].strip().lower() for z in (x, y)]
            if h == "allow": x, y = [", ".join(sorted(set(re.findall(r"[A-Z]+", z)) - {"HEAD", "OPTIONS"})) for z in (x, y)]
            if x and x != y: d.append(("header", h, f"{x} -> {y or None}"))
        if o["status"] >= 400:
            if jo != jn: d.append(("error_text" if isinstance(jo, dict) and isinstance(jn, dict) and jo.keys() == jn.keys() else "error_body", "$", f"{o['content']['text'][:80]} -> {n['content']['text'][:80]}"))
        elif rows(jo) or rows(jn):
            N = {str(x["id"]): x for x in jn}; seen = set()
            for x in jo:
                y = N.get(str(new_id(res, x["id"]))); b = []; seen.add(str(new_id(res, x["id"])))
                if y is None: b = [("missing_row", "$", "a row of the old answer is absent")]
                else: walk(x, y, "$[*]", res, None, b, f"{i} {x['id']}")
                by = taint.get((res, str(x["id"]))); d += [("blocked", by, "")] if by and [z for z in b if z[0] != "noise"] else b
            d += [("blocked", taint[("new " + res, k)], "") if ("new " + res, k) in taint else ("extra_row", "$", "the new answer has a row that the old answer does not have") for k in N if k not in seen]
            A, C = [str(new_id(res, x["id"])) for x in jo], [str(x["id"]) for x in jn]; A, C = [x for x in A if x in C], [x for x in C if x in A]
            col = lambda k: [x.get(k) for x in jo]     # the keys that explain the order in EACH old answer of this route; short lists explain nothing alone
            why = {(k, s) for k in (jo[0] if jo else {}) for s in (False, True) if all(isinstance(v, (int, float, str)) for v in col(k)) and len({type(v) for v in col(k)}) == 1 and len(set(map(str, col(k)))) == len(jo) and col(k) == sorted(col(k), reverse=s)}
            q = order.setdefault(re.sub(r"  \[.*", "", key), [None, []]); q[0] = why if q[0] is None else q[0] & why if jo else q[0]; q[1] += [i] if A != C else []
        elif jo is not None and jn is not None: walk(jo, jn, "$", res, None, d, f"{i}")
        elif (o["content"]["text"] or "") != (n["content"]["text"] or ""): d.append(("body", "$", f"{o['content']['text'][:40]!r} -> {n['content']['text'][:40]!r}"))
    d = [x for x in d if x[0] != "noise" and not accept(x, o["status"], re.sub(r"  \[.*", "", key))]; stats["pairs"] += 1; stats["differ"] += bool(d); stats["rec"] += "_probe" not in e; stats["recdiff"] += bool(d) and "_probe" not in e
    for k, p, w in dict.fromkeys(d):
        if cause and cause != key: k, p, w = "blocked", cause, ""
        route = re.sub(r"  \[.*", "", key)
        fp = {"blocked": (k, p), "status": (k, w) if o["status"] >= 400 else (k, w, route), "error_body": (k, o["status"]), "error_text": (k, o["status"], w[:60]), "header": (k, p, w), "missing_row": (k, res), "extra_row": (k, res)}.get(k, (k, p.replace("[*]", "").split(".")[-1], w if k in ("type", "time_format") else ""))
        f = found.setdefault(fp, {"kind": k, "path": p, "example": w, "count": 0, "routes": [], "pairs": []}); f["count"] += 1; f["pairs"].append(i)
        if route not in f["routes"]: f["routes"].append(route)

def do(i, e, kind=None, who="same"):
    rq = e["request"]; u = urlsplit(rq["url"]); m = rq["method"]; who = actor(rq["headers"]) if who == "same" else who; seg = u.path.split("/")
    path = "/".join(quote(str(new_id(seg[j - 1], unquote(s))), safe=":@!$&'()*+,;=~.") if j and isid(unquote(s)) else s for j, s in enumerate(seg)) + (f"?{u.query}" if u.query else "")
    body = rq.get("postData", {}).get("text"); jb = js(body) if body else None; nb = body if jb is None else json.dumps(tr(jb), ensure_ascii=False)
    plain = {h["name"].lower(): h["value"] for h in rq["headers"] if h["name"].lower() not in CRED + ("host", "content-length", "accept-encoding", "connection")}
    c = http.client.HTTPConnection(B.hostname, B.port, timeout=60); c.request(m, path, body=nb.encode() if nb is not None else None, headers={**plain, **(who[a.side] if who else {})}); r = c.getresponse(); t = r.read().decode("utf-8", "replace")
    res, rid = target(u.path); key = f"{m} {'/'.join('{}' if isid(unquote(s)) else s for s in seg)}" + (f"  [{kind}]" if kind else "")
    return key, res, rid, {"request": {**rq, "headers": [{"name": k, "value": v} for k, v in {**plain, **(who["old"] if who else {})}.items()]}, "response": {"status": r.status, "headers": [{"name": k, "value": v} for k, v in r.getheaders()], "content": {"mimeType": r.getheader("content-type") or "", "text": t}}, **({"_probe": kind} if kind else {})}

out = open(a.out, "w"); W = lambda e: out.write(json.dumps(e, ensure_ascii=False) + "\n")
for i, line in enumerate(open(a.inp)):
    e = json.loads(line); me = actor(e["request"]["headers"]); m = e["request"]["method"]
    if e.get("_old_error"): stats["old5xx"] += 1; W(e); continue
    if a.probes and me and me.get("valid", True) and e["response"]["status"] != 405:   # negative space: the old backend is the oracle
        rid = target(urlsplit(e["request"]["url"]).path)[1]; route = re.sub(r"\d+", "{}", urlsplit(e["request"]["url"]).path)
        for kind, who in [("no credential", None)] + [("as " + x["name"], x) for x in ACT if rid and x is not me and x.get("valid", True)]:
            if (m, route, me["name"], kind) in skip: stats["dropped"] += 1; continue
            if who and m not in ("GET", "HEAD", "OPTIONS"):      # a write goes out only if this user cannot read the row. If the user can read it, the write is probably permitted and changes the data
                g = {"request": {**e["request"], "method": "GET"}}; g["request"].pop("postData", None)
                if do(i, g, kind, who)[3]["response"]["status"] < 400: untested.add((m, route, kind)); continue
            pe = do(i, e, kind, who)[3]; W(pe); stats["probes"] += 1
            if pe["response"]["status"] < 400 and m not in ("GET", "HEAD", "OPTIONS"): accepted.add((m, route, me["name"], kind))   # it changed the data: the truth is wrong from here on
    key, res, rid, ne = do(i, e, e.get("_probe"))
    if a.side == "old" and ne["response"]["status"] >= 500: ne["_old_error"] = True
    elif not a.probes: compare(i, key, res, rid, e, ne)
    W(ne)
for r_, (why, bad) in order.items():
    if why and bad: found[("order", r_)] = {"kind": "order", "path": "$", "example": f"the old order follows {sorted(why)}", "count": len(bad), "routes": [r_], "pairs": bad}
free = [r_ for r_, (why, bad) in order.items() if bad and not why]
if a.skip: json.dump(sorted(skip | accepted), open(a.skip, "w"))
if a.learn: json.dump(sorted(learned), open(a.learn, "w")); found = {k: f for k, f in found.items() if f["kind"] != "value"}
if a.probes: print(f"write probes that the old backend accepts: {len(accepted)} new, {len(skip)} known   probes {stats['probes']} made, {stats['dropped']} dropped   not tested, because the user can read the row: {len(untested)}"); sys.exit()
P, D = stats["pairs"], stats["differ"]; stats["blocked"] = sum(f["count"] for f in found.values() if f["kind"] == "blocked"); real = [f for f in found.values() if f["kind"] != "blocked"]
if a.learn: print(f"pairs {P}   values that are not stable {len(learned)}   other findings {len(found)}")
else: print(f"score {P - D} of {P} equal = {100 * (P - D) / P:.1f}%   (recorded {stats['rec'] - stats['recdiff']} of {stats['rec']}, probes {P - stats['rec'] - D + stats['recdiff']} of {P - stats['rec']})   findings {len(real)}   old 5xx, not sent {stats['old5xx']}" + (f"\n  no key explains the old order, so it is not compared: {free}" if free else ""))
for f in sorted(found.values(), key=lambda f: (f["kind"] == "blocked", -f["count"])):
    print(f"  {f['count']:>3}x {f['kind']:<12} {f['routes'][0] if len(f['routes']) == 1 else '(' + str(len(f['routes'])) + ' routes)':<32} {f['path']:<24} {f['example']}   #{f['pairs'][0]}")
for f in ACC: print(f"  accepted {f.get('n', 0)}x {f['kind']} {f['route']}: {f['reason']}")
if a.report: json.dump({"score": [P - D, P], "recorded": [stats["rec"] - stats["recdiff"], stats["rec"]], "findings": list(found.values())}, open(a.report, "w"), indent=1, ensure_ascii=False)

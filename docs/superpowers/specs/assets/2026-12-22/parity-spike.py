"""parity-spike.py IN.jsonl BASE_URL OUT.jsonl [--learn noise.json | --noise noise.json] [--probes] [--naive] [--report r.json]
One verb. IN and OUT are HAR entries, one per line.
  old backend, fresh state : replay R1 --probes --learn noise  => R2 (truth) + noise paths. Must have no other difference.
  new backend, fresh state : replay R2 --noise noise           => parity report.
Rules: bind server-made values (do not ignore them), learn noise from old-vs-old, group by fingerprint."""
import sys, json, re, http.client, argparse, collections
from datetime import datetime, timezone
from urllib.parse import urlsplit, quote, unquote, parse_qsl, urlencode
ap = argparse.ArgumentParser(); ap.add_argument("inp"); ap.add_argument("base"); ap.add_argument("out")
ap.add_argument("--level", default="full", choices=["status", "shape", "full"])
for f in ("learn", "noise", "report", "against", "skip"): ap.add_argument("--" + f)
for f in ("probes", "naive"): ap.add_argument("--" + f, action="store_true")
a = ap.parse_args(); B = urlsplit(a.base)
HDR = ["content-type", "location", "www-authenticate", "allow", "cache-control", "content-disposition"]   # allowlist: all other headers are ignored
CRED = ("authorization", "cookie", "x-api-key")
TIME = re.compile(r"^\d{4}-\d\d-\d\d[T ]\d\d:\d\d(:\d\d(\.\d+)?)?(Z|[+-]\d\d:?\d\d)?$")
noise = {tuple(x) for x in json.load(open(a.noise))} if a.noise else set(); learned = set()
bind, client, server, dead, inbody = {}, set(), set(), {}, set()   # old->new value; values the client sent first; values the server made; server values that the new side never produced
found, out = collections.OrderedDict(), open(a.out, "w"); stats = collections.Counter()

def hget(hs, n): return next((h["value"] for h in hs if h["name"].lower() == n), None)
def js(t):
    try: return json.loads(t)
    except Exception: return None
def scalars(v):
    if isinstance(v, (dict, list)):
        for x in (v.values() if isinstance(v, dict) else v): yield from scalars(x)
    elif isinstance(v, (str, int, float)) and not isinstance(v, bool): yield str(v)
IDKEY = re.compile(r"(^|[._])(id|uuid|slug|token)$|Id$|_id$")
def opaque(s): return len(s) >= 6 or s.isdigit()
def sub(v):
    if isinstance(v, dict): return {k: sub(x) for k, x in v.items()}
    if isinstance(v, list): return [sub(x) for x in v]
    if isinstance(v, str): return bind.get(v, v)
    return v
def subtok(s): return "".join(bind.get(p, p) for p in re.split(r"([\s;=,]+)", s))
def ty(v): return "null" if v is None else "bool" if isinstance(v, bool) else "number" if isinstance(v, (int, float)) else "string" if isinstance(v, str) else "array" if isinstance(v, list) else "object"
def shape(s): return re.sub(r"\d", "9", s)
def route(path):
    return "/".join("{}" if (unquote(p) in inbody and opaque(unquote(p))) or p.isdigit() else p for p in path.split("/"))
def walk(o, n, p, d):
    if ty(o) != ty(n): d.append(("type", p, f"{ty(o)} -> {ty(n)}")); return
    if isinstance(o, dict):
        for k in o:
            if k not in n: d.append(("null_dropped" if o[k] is None else "missing_key", f"{p}.{k}", "null -> absent" if o[k] is None else "present -> absent"))
            else: walk(o[k], n[k], f"{p}.{k}", d)
        for k in n:
            if k not in o: d.append(("extra_key", f"{p}.{k}", "absent -> present"))
    elif isinstance(o, list):
        if len(o) != len(n): d.append(("length", p, f"{len(o)} -> {len(n)}")); return
        if o != n and all(isinstance(x, (str, int, float)) for x in o + n) and sorted(map(str, o)) == sorted(map(str, n)): d.append(("order", p, "same items, other order")); return
        for x, y in zip(o, n): walk(x, y, p + "[*]", d)
    elif o != n:
        so, sn = str(o), str(n)
        if isinstance(o, str) and TIME.match(o) and TIME.match(n):
            d.append(("time", p, "value") if shape(o) == shape(n) else ("time_format", p, f"{shape(o)} -> {shape(n)}")); return
        idlike = bool(IDKEY.search(p.split(".")[-1])) or (isinstance(o, str) and len(so) >= 20 and " " not in so)
        if idlike and so in bind:
            if bind[so] != sn: d.append(("id_mismatch", p, f"bound to {bind[so][:24]} but got {sn[:24]}"))
            return                                   # the same old id is the same new id: correct
        if idlike and so in server and so not in client: bind[so] = sn; d.append(("generated", p, "value")); return
        d.append(("value", p, f"{so[:50]!r} -> {sn[:50]!r}"))

AG = iter([json.loads(l) for l in open(a.against)]) if a.against else None
def send(m, path, hs, body):
    if AG: r = next(AG)["response"]; return r["status"], r["headers"], r["content"].get("text") or ""
    c = http.client.HTTPConnection(B.hostname, B.port, timeout=30)
    c.request(m, path, body=body, headers=hs); r = c.getresponse(); b = r.read().decode("utf-8", "replace")
    return r.status, [{"name": k, "value": v} for k, v in r.getheaders()], b

def do(e, kind=None, cred="same"):
    rq, rs = e["request"], e["response"]; u = urlsplit(rq["url"]); m = rq["method"]
    body = rq.get("postData", {}).get("text"); jb = js(body) if body else None
    used = [unquote(p) for p in u.path.split("/")] + (list(scalars(jb)) if jb is not None else []) + re.split(r"[\s;=,]+", hget(rq["headers"], "authorization") or "")
    inbody.update(scalars(jb))
    client.update(x for x in list(scalars(jb)) + [v for _, v in parse_qsl(u.query)] + [unquote(p) for p in u.path.split("/")] if x not in server)
    key = f"{m} {route(u.path)}" + (f"  [{kind}]" if kind else "")
    path = u.path if a.naive else "/".join(quote(bind.get(unquote(p), unquote(p)), safe=":@!$&'()*+,;=~") for p in u.path.split("/"))
    q = u.query if a.naive else urlencode([(k, bind.get(v, v)) for k, v in parse_qsl(u.query, keep_blank_values=True)])
    hs = {h["name"]: (h["value"] if a.naive else subtok(h["value"])) for h in rq["headers"] if h["name"].lower() not in ("host", "content-length", "accept-encoding", "connection")}
    if cred is None: hs = {k: v for k, v in hs.items() if k.lower() not in CRED}
    elif cred != "same": hs = {**{k: v for k, v in hs.items() if k.lower() not in CRED}, "Authorization": subtok(cred)}
    nb = body if (a.naive or jb is None) else json.dumps(sub(jb))
    st, nh, nt = send(m, path + ("?" + q if q else ""), hs, nb.encode() if nb else None)
    sent = {"method": m, "url": f"{B.scheme}://{B.netloc}{path}" + ("?" + q if q else ""), "httpVersion": "HTTP/1.1", "headers": [{"name": k, "value": v} for k, v in hs.items()],
            "queryString": [], **({"postData": {"mimeType": rq["postData"].get("mimeType", ""), "text": nb}} if nb else {})}
    ne = {"startedDateTime": datetime.now(timezone.utc).isoformat(), "request": sent, "response": {"status": st, "statusText": "", "headers": nh, "content": {"size": len(nt), "mimeType": hget(nh, "content-type") or "", "text": nt}}, **({"_probe": kind} if kind else {})}
    return key, used, ne

def compare(key, used, e, ne):
    o, n = e["response"], ne["response"]; jo, jn = js(o["content"].get("text") or ""), js(n["content"].get("text") or "")
    if jo is not None: inbody.update(scalars(jo)); server.update(x for x in scalars(jo) if x not in client)
    stats["pairs"] += 1; d = []
    lost = next((dead[x] for x in used if x in dead), None)
    if a.naive:
        if o["status"] != n["status"] or (o["content"].get("text") or "") != (n["content"].get("text") or ""): stats["differ"] += 1
        return
    if o["status"] != n["status"]:
        d.append(("status", "", f"{o['status']} -> {n['status']}"))
        if jo is not None and o["status"] < 400: [dead.setdefault(x, key) for x in scalars(jo) if x in server and x not in bind and opaque(x)]
    else:
        for h in HDR:
            x, y = hget(o["headers"], h), hget(n["headers"], h)
            if h == "content-type": x, y = [(z or "").split(";")[0].strip().lower() for z in (x, y)]
            if (x or "") != (y or ""): d.append(("header", h, f"{x} -> {y}"))
        if jo is not None and jn is not None:
            b = []; walk(jo, jn, "$", b)
            real = [x for x in b if x[0] not in ("time", "generated")]
            if o["status"] >= 400 and real: b = [("error_body", "$", f"{json.dumps(jo)[:70]} -> {json.dumps(jn)[:70]}")]
            d += b
        elif (o["content"].get("text") or "") != (n["content"].get("text") or ""): d.append(("body", "$", f"{(o['content'].get('text') or '')[:40]!r} -> {(n['content'].get('text') or '')[:40]!r}"))
    if a.level == "status": d = [x for x in d if x[0] == "status"]
    if a.level == "shape": d = [x for x in d if x[0] in ("status", "missing_key", "extra_key", "null_dropped", "type")]
    rt = key.split("  [")[0]; bad = False
    for k, p, w in d:
        if k in ("time", "generated"):
            learned.add((rt, p))
            if a.noise and (rt, p) not in noise: k = "unstable_new"      # stable in the old backend, not stable in the new one
            else: continue
        elif (rt, p) in noise and k == "value": continue
        bad = True
        field = ".".join(p.replace("[*]", "").split(".")[-2:]); multi = k in ("extra_key", "missing_key", "null_dropped", "type", "time_format")
        if multi and not (lost and lost != key):
            f = found.setdefault((k, field, w), {"kind": k, "route": set(), "path": "*." + field, "example": w, "count": 0, "first_pair": stats["pairs"]}); f["count"] += 1; f["route"].add(rt); continue
        fp = ("blocked", lost, "", "") if lost and lost != key else (k, key if k != "error_body" else "(all routes)", re.sub(r"\[\d+\]", "[*]", p) if k != "error_body" else str(o["status"]), w if k in ("status", "type", "time_format", "header") else "")
        f = found.setdefault(fp, {"kind": fp[0], "route": fp[1], "path": fp[2], "example": w, "count": 0, "first_pair": stats["pairs"]}); f["count"] += 1
    stats["differ"] += bad

import os
skip = {tuple(x) for x in json.load(open(a.skip))} if a.skip and os.path.exists(a.skip) else set(); accepted = set()
creds = []
for idx, line in enumerate(open(a.inp)):
    e = json.loads(line); cr = hget(e["request"]["headers"], "authorization")
    if a.probes and cr and "_probe" not in e:                 # negative space: the OLD backend is the oracle
        other = next((c for c in reversed(creds) if c != cr), None)
        byid = any(unquote(p) in server for p in urlsplit(e["request"]["url"]).path.split("/"))
        for kind, cred in (("no credential", None), ("other user", other if byid else None)):
            if (kind == "other user" and cred is None) or (idx, kind) in skip: continue
            _, _, ne = do(e, kind, cred); out.write(json.dumps(ne, ensure_ascii=False) + "\n"); stats["probes"] += 1
            # a write that the old backend ACCEPTS changes the state: drop this probe and make the truth file again
            if ne["response"]["status"] < 400 and e["request"]["method"] not in ("GET", "HEAD", "OPTIONS"): accepted.add((idx, kind))
    if cr and cr not in creds: creds.append(cr)
    k, us, ne = do(e, e.get("_probe"), "same"); compare(k, us, e, ne)
    out.write(json.dumps(ne, ensure_ascii=False) + "\n")
if a.skip: json.dump(sorted(skip | accepted), open(a.skip, "w")); print("accepted write probes, now dropped:", len(accepted))
if a.learn: json.dump(sorted(learned), open(a.learn, "w"), indent=0)
print(f"pairs {stats['pairs']}  probes {stats['probes']}  pairs with a difference {stats['differ']}  distinct findings {len(found)}")
for f in found.values():
    if isinstance(f["route"], set): f["route"] = sorted(f["route"])[0] if len(f["route"]) == 1 else f"({len(f['route'])} routes)"
for f in sorted(found.values(), key=lambda f: -f["count"]): print(f"  {f['count']:>3}x {f['kind']:<13} {f['route']:<48} {f['path']:<34} {f['example']}")
if a.report: json.dump(list(found.values()), open(a.report, "w"), indent=1)

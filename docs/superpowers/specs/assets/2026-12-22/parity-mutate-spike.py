"""parity-mutate-spike.py : negative control for the parity judge. One seeded defect at a time in the answers of a correct backend.
Prints which comparison level finds the defect, with and without the negative probes.
Input: out/{truth,oldagain}.jsonl and out/noise.json from parity-spike.py (the recording is not in this repository)."""
import json, copy, re, subprocess, sys, os
W = os.path.dirname(os.path.abspath(__file__)); O = W + "/out"
T = [json.loads(l) for l in open(O + "/truth.jsonl")]; G = [json.loads(l) for l in open(O + "/oldagain.jsonl")]
def path(e): return e["request"]["url"].split("/api", 1)[1].split("?")[0]
def body(e): 
    try: return json.loads(e["response"]["content"]["text"])
    except Exception: return None
def put(e, b, **k): e["response"]["content"]["text"] = json.dumps(b, **k)
def each(b, f):
    if isinstance(b, dict): f(b); [each(x, f) for x in b.values()]
    elif isinstance(b, list): [each(x, f) for x in b]
def on(e, m=None, p=None): return (m is None or e["request"]["method"] == m) and (p is None or re.search(p, path(e)))
def fields(fn):
    def g(e):
        b = body(e)
        if b is not None: each(b, fn); put(e, b)
    return g
def lost(e):
    if on(e, "DELETE", r"/favorite$"): e["response"]["status"] = 404; put(e, {"detail": "Not Found"})
def st(m, p, a, b):
    def g(e):
        if on(e, m, p) and e["response"]["status"] == a: e["response"]["status"] = b
    return g
def d_type(d):
    if "favoritesCount" in d: d["favoritesCount"] = str(d["favoritesCount"])
def d_leak(d):
    if "following" in d: d["email"] = "leak@test.com"
def d_miss(d):
    if "following" in d: d.pop("bio", None)
def d_null(d):
    for k in [k for k, v in d.items() if v is None]: d.pop(k)
def d_val(d):
    if d.get("favorited") is True: d["favorited"] = False
def d_count(d):
    if d.get("favoritesCount"): d["favoritesCount"] = 0
def d_time(d):
    for k in ("createdAt", "updatedAt"):
        if k in d: d[k] = d[k].replace("Z", "+00:00")
def order(e):
    b = body(e)
    if b and isinstance(b.get("articles"), list) and len(b["articles"]) > 1: b["articles"].reverse(); put(e, b)
def page(e):
    b = body(e)
    if b and "limit=" in e["request"]["url"] and b.get("articles"): b["articles"] = b["articles"][:-1]; put(e, b)
def wronguser(e):
    b = body(e)
    if on(e, "GET", r"^/user$") and b and "user" in b: b["user"]["username"] = "somebody_else"; put(e, b)
def ctype(e):
    for h in e["response"]["headers"]:
        if h["name"].lower() == "content-type" and on(e, None, r"^/tags"): h["value"] = "text/html"
def noauth(e):       # the guard of one route is lost: the anonymous call gets the answer of the real user
    if e.get("_none") and on(e, "GET", r"^/articles/feed$"): e["response"]["status"] = 200; put(e, {"articles": [], "articlesCount": 0})
def idor(e):         # object-level check is lost: another user can delete a comment
    if e.get("_other") and on(e, "DELETE", r"/comments/\d+$") and e["response"]["status"] == 403: e["response"]["status"] = 204; e["response"]["content"]["text"] = ""
def format_only(e):  # NOT a defect: other key order, spaces, escapes. The judge must stay silent.
    b = body(e)
    if b is not None: e["response"]["content"]["text"] = json.dumps(b, sort_keys=True, ensure_ascii=True, indent=2)
def newtoken(e): pass
D = [("lost route (404)", lost), ("status 201 becomes 200", st("POST", r"/comments$", 201, 200)), ("status 422 becomes 400", st("POST", r"^/users$", 422, 400)),
     ("field missing", fields(d_miss)), ("number becomes string", fields(d_type)), ("private field leaks", fields(d_leak)), ("null field is dropped", fields(d_null)),
     ("boolean value always false", fields(d_val)), ("counter always 0", fields(d_count)), ("list order reversed", order), ("page has one item less", page), ("answer of the wrong user", wronguser),
     ("time format Z becomes +00:00", fields(d_time)), ("content type is html", ctype), ("anonymous call accepted", noauth), ("other user can delete", idor),
     ("CONTROL: only key order, spaces, escapes", format_only)]
probe = [e.get("_probe") for e in T]
def run(name, fn, level, keep, happy=False):
    t, g = [], []
    for i, (a, b) in enumerate(zip(T, G)):
        if not keep and probe[i]: continue
        if happy and not probe[i] and a['response']['status'] >= 400: continue   # normal user traffic: only calls that succeeded
        b = copy.deepcopy(b); b["_none"] = not any(h["name"].lower() == "authorization" for h in b["request"]["headers"]); b["_other"] = True
        fn(b); t.append(a); g.append(b)
    for n, x in (("mt", t), ("mg", g)): open(f"{O}/{n}.jsonl", "w").writelines(json.dumps(y) + "\n" for y in x)
    r = subprocess.run([sys.executable, W + "/parity-spike.py", O + "/mt.jsonl", "http://x:1", "/dev/null", "--against", O + "/mg.jsonl", "--noise", O + "/noise.json", "--level", level], capture_output=True, text=True).stdout.splitlines()
    return int(r[0].split()[-1])
print(f"{'seeded defect':<44}{'status only':>12}{'+ shape':>9}{'+ values':>10}{'values, no probes':>19}")
tot = [0] * 4
for name, fn in D:
    c = [run(name, fn, "status", True), run(name, fn, "shape", True), run(name, fn, "full", True), run(name, fn, "full", False)]
    if not name.startswith("CONTROL"): tot = [x + (y > 0) for x, y in zip(tot, c)]
    print(f"{name:<44}" + "".join(f"{('found' if y else '-'):>{w}}" for y, w in zip(c, (12, 9, 10, 19))) + f"   ({c[2]} finding)")
print(f"{'found, of ' + str(len(D) - 1):<44}" + "".join(f"{x:>{w}}" for x, w in zip(tot, (12, 9, 10, 19))))

print("\nrecording = only successful calls (normal user traffic)")
for name, fn in D:
    if name in ("anonymous call accepted", "other user can delete", "lost route (404)", "private field leaks", "CONTROL: only key order, spaces, escapes"):
        print(f"{name:<44} no probes: {'found' if run(name, fn, 'full', False, True) else '-':<8} with probes: {'found' if run(name, fn, 'full', True, True) else '-'}")
n = sum(1 for i, e in enumerate(T) if not probe[i] and e["response"]["status"] < 400)
print("successful calls:", n, " probes:", sum(1 for x in probe if x))

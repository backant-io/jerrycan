"""Prototype of the generator rule: write OpenAPI links from the relations in design.json.
Usage: python3 -I links.py design.json openapi.json > openapi.gateway.json"""
import json, re, sys

design, api = (json.load(open(p)) for p in sys.argv[1:3])
schemas = api["components"]["schemas"]
snake = lambda s: re.sub(r"(?<!^)(?=[A-Z])", "_", s).lower()
name_of = lambda schema: schema.get("$ref", "").rsplit("/", 1)[-1]
json_of = lambda part: part.get("content", {}).get("application/json", {}).get("schema", {})

def plural(w):  # design.rs: pluralize()
    if re.search(r"(ch|sh|s|x|z)$", w): return w + "es"
    return w[:-1] + "ies" if re.search(r"[^aeiou]y$", w) else w + "s"

def without(schema, mark):
    props = schema["properties"]
    return {**schema, "properties": {k: v for k, v in props.items() if not v.get(mark)}, "required": [k for k in schema.get("required", []) if not props[k].get(mark)]}

entities = {}
def walk(m):
    entities.update((e["name"], e) for e in m.get("entities", []))
    for s in m.get("subroutes", []): walk(s)
for m in design["modules"]: walk(m)

ops = []  # every operation that answers with rows of an entity
for path, methods in api["paths"].items():
    for method, op in methods.items():
        body, answer = json_of(op.get("requestBody", {})), next((r for s, r in op["responses"].items() if s[0] == "2"), {})
        if name_of(body) in entities:  # a request has no readOnly field (`id`)
            schemas[name_of(body) + "Input"] = without(schemas[name_of(body)], "readOnly"); body["$ref"] += "Input"
        rows = json_of(answer); is_list = rows.get("type") == "array"
        ops.append({"id": op["operationId"], "get": method == "get", "list": is_list, "path": path, "answer": answer, "entity": name_of(rows["items"] if is_list else rows),
                    "in": {p["name"]: p["in"] for p in op.get("parameters", [])}})
for e in entities.keys() & schemas.keys(): schemas[e] = without(schemas[e], "writeOnly")  # an answer has no writeOnly field

def detail(entity):  # the GET of one row: the path ends with a parameter; the shortest path wins
    return min((o for o in ops if o["get"] and not o["list"] and o["entity"] == entity and o["path"].endswith("}")), key=lambda o: (len(o["in"]), o["path"]), default=None)

def fill(target, key, value, columns, source):
    """The parameters of the target, or None if one path parameter has no source."""
    out = {key: value}
    for p in (p for p, where in target["in"].items() if p != key and where == "path"):
        if p in columns: out[p] = f"$response.body#/{p}"
        elif source["in"].get(p) == "path": out[p] = f"$request.path.{p}"
        else: return None
    return out

tenant = (design.get("tenancy") or {}).get("entity")
for o in ops:
    if o["list"] or o["entity"] not in entities: continue  # links go on each answer with ONE row
    columns, links = schemas[o["entity"]]["properties"], {}
    def add(name, target, key, value):
        params = fill(target, key, value, columns, o)
        if params: links[target["id"] if name in columns or name in links else name] = {"operationId": target["id"], "parameters": params}
    for b in entities[o["entity"]].get("belongs_to", []):  # to each parent
        name, target = b.get("as") or snake(b["entity"]), detail(b["entity"])
        if target: add(name, target, re.search(r"{(\w+)}$", target["path"])[1], f"$response.body#/{name}_id")
    for child in entities.values():  # to each child list with the key in its path or in its filter
        keys = [b for b in child.get("belongs_to", []) if b["entity"] == o["entity"]]
        for b in keys:
            key = (b.get("as") or snake(b["entity"])) + "_id"
            for l in ops:
                if l["get"] and l["list"] and l["entity"] == child["name"] and key in l["in"]:
                    add(plural(snake(child["name"])) + (f"_by_{b['as']}" if len(keys) > 1 and b.get("as") else ""), l, key, "$response.body#/id")
    if o["entity"] == tenant:  # the generated member list
        for l in ops:
            if l["id"] == f"list_{snake(tenant)}_members": add("members", l, f"{snake(tenant)}_id", "$response.body#/id")
    if links: o["answer"]["links"] = links
if (design.get("base_path") or "/") != "/": api["servers"] = [{"url": design["base_path"]}]
json.dump(api, sys.stdout, indent=2)
print({o["id"]: list(o["answer"]["links"]) for o in ops if "links" in o["answer"]}, file=sys.stderr)

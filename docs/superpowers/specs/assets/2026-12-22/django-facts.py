# PROTOTYPE, 2026-12-22. The facts that a dump does not have. Run in the environment of the old app:  python manage.py shell -v 0 < django-facts.py > facts.json
import json
from django.apps import apps
from django.db.models import F, UniqueConstraint
from rest_framework.schemas.generators import EndpointEnumerator
T, R = {}, {}
def value(f):
    v = f.get_default(); return v if isinstance(v, (str, int, bool, list, dict)) else str(v)
for m in apps.get_models(include_auto_created=True):
    cols = {}
    for f in m._meta.local_fields:
        c = cols[f.column] = {"type": f.get_internal_type(), "null": f.null}
        if f.is_relation: c.update(to=f.related_model._meta.db_table, on_delete=f.remote_field.on_delete.__name__.lower())
        if f.choices: c["values"] = [v for v, _ in f.choices]
        if f.has_default(): c["default"] = value(f)
        elif f.blank and f.empty_strings_allowed and not f.null: c["default"] = ""
        if getattr(f, "auto_now", False): c["on_update"] = "now"
        if getattr(f, "auto_now_add", False) or getattr(f, "auto_now", False): c["default"] = "now"
        if getattr(f, "base_field", None): c["items"] = {"type": f.base_field.get_internal_type(), "max_length": f.base_field.max_length}
        for k in ("max_length", "max_digits", "decimal_places"):
            if getattr(f, k, None): c[k] = getattr(f, k)
    T[m._meta.db_table] = {"columns": cols, "unique": [[m._meta.get_field(n).column for n in u] for u in m._meta.unique_together] + [[m._meta.get_field(n).column for n in u.fields] for u in m._meta.constraints if isinstance(u, UniqueConstraint) and not u.condition],
        "many": [{"name": f.name, "through": f.remote_field.through._meta.db_table, "own": f.m2m_column_name(), "other": f.m2m_reverse_name(), "to": f.related_model._meta.db_table} for f in m._meta.local_many_to_many]}
for path, method, cb in EndpointEnumerator().get_api_endpoints():
    s = getattr(cb.cls, "serializer_class", None)
    if not s or not getattr(s, "Meta", None): continue
    r = R.setdefault(s.Meta.model._meta.db_table, {"routes": [], "fields": {n: {"source": f.source, "read_only": f.read_only, "required": f.required, "allow_null": f.allow_null} for n, f in s().fields.items()}}); r["routes"].append([method, path])
print(json.dumps({"tables": T, "api": R}, indent=1))

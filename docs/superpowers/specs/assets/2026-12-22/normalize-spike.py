"""Spike: generic PostgreSQL front end + a data-only profile -> the Supabase-shaped schema.sql
that the UNCHANGED jerrycan 0.7.31 migrator already understands.
usage: normalize.py <db> <name> <profile-json>
profile keys (all data, no code): internal (regex), user (table), email (col), password (col) or password_table
"""
import json, re, subprocess, sys, os
db, name, prof = sys.argv[1], sys.argv[2], json.loads(sys.argv[3])
R = './'

def q(sql):
    o = subprocess.run(['docker', 'exec', os.environ.get('PG_CONTAINER', 'pg'), 'psql', '-U', 'postgres', '-d', db, '-Atc', "select coalesce(json_agg(x),'[]') from (" + sql + ") x"], capture_output=True, text=True)
    if o.returncode: raise SystemExit(o.stderr)
    return json.loads(o.stdout)

cols = q("select table_name t,column_name c,udt_name u,data_type ty,udt_schema us,is_nullable='YES' n from information_schema.columns where table_schema='public' and table_name in (select table_name from information_schema.tables where table_schema='public' and table_type='BASE TABLE') order by ordinal_position")
cons = q("""select c.relname t,co.contype::text k,(select json_agg(a.attname order by x.o) from unnest(co.conkey) with ordinality x(n,o) join pg_attribute a on a.attrelid=co.conrelid and a.attnum=x.n) cols, rc.relname rt, co.confdeltype::text del, pg_get_constraintdef(co.oid) def from pg_constraint co join pg_class c on c.oid=co.conrelid join pg_namespace n on n.oid=c.relnamespace left join pg_class rc on rc.oid=co.confrelid where n.nspname='public' and co.contype in ('p','u','f','c')""")
uidx = q("""select c.relname t,(select json_agg(a.attname order by k.o) from unnest(ix.indkey) with ordinality k(n,o) join pg_attribute a on a.attrelid=c.oid and a.attnum=k.n) cols, ix.indpred is not null part from pg_index ix join pg_class c on c.oid=ix.indrelid join pg_namespace n on n.oid=c.relnamespace where n.nspname='public' and ix.indisunique and not ix.indisprimary""")
enums = q("select t.typname name,(select json_agg(e.enumlabel order by e.enumsortorder) from pg_enum e where e.enumtypid=t.oid) labels from pg_type t join pg_namespace n on n.oid=t.typnamespace where n.nspname='public' and t.typtype='e'")
ENUM = {e['name']: e['labels'] for e in enums}

def snake(s):  # R1: organizationId -> organization_id, teamID -> team_id, AspNetUsers -> asp_net_users
    s = re.sub(r'([A-Z]+)([A-Z][a-z])', r'\1_\2', s)
    s = re.sub(r'([a-z0-9])([A-Z])', r'\1_\2', s)
    return re.sub(r'_+', '_', s.lower()).strip('_')

RESERVED = {'app', 'apps', 'result', 'results', 'error', 'errors', 'path', 'paths', 'json', 'option', 'options', 'dep', 'user_sessions'}  # R6 (short list; the CLI has the full one)
INTERNAL = re.compile(prof['internal'])
user_t = prof['user']
tabs = [t for t in dict.fromkeys(c['t'] for c in cols) if not INTERNAL.match(t)]
STRIP = re.compile(prof.get('strip') or r'(?!)')
def tname(t):
    if t == user_t: return 'auth.users'
    s = STRIP.sub('', snake(t))
    if s in RESERVED or s in ('user', 'users'): s = s + '_records'
    return 'public.' + s
fk = {}
for k in cons:
    if k['k'] == 'f' and len(k['cols']) == 1: fk.setdefault((k['t'], k['cols'][0]), k)
def cname(t, c):  # R2: a foreign-key column must end in _id
    s = snake(c)
    if (t, c) in fk and not s.endswith('_id'): s += '_id'
    return s
TY = {'int2': 'integer', 'int4': 'integer', 'int8': 'bigint', 'varchar': 'text', 'bpchar': 'text', 'text': 'text', 'citext': 'text', 'bool': 'boolean', 'timestamp': 'timestamp', 'timestamptz': 'timestamptz', 'date': 'date', 'numeric': 'numeric', 'float4': 'real', 'float8': 'double precision', 'uuid': 'uuid', 'json': 'json', 'jsonb': 'jsonb'}
def ctype(c):  # R4: arrays -> jsonb; types with no design type -> text
    if c['u'].startswith('_') or c['u'] in ('vector', 'halfvec'): return 'jsonb'
    if c['u'] in ENUM: return 'text'
    return TY.get(c['u'], 'text')
pk = {k['t']: k['cols'] for k in cons if k['k'] == 'p'}
uid_type = next((TY.get(c['u'], 'text') for c in cols if c['t'] == user_t and [c['c']] == pk.get(user_t)), 'text')

def checks(t):  # R5: undo the pg_dump rewrite  col = ANY (ARRAY['a'::text, ...])  ->  values
    out = {}
    for k in cons:
        if k['k'] == 'c' and k['t'] == t and k['cols'] and len(k['cols']) == 1 and '= ANY' in k['def']:
            out[k['cols'][0]] = re.findall(r"'((?:[^']|'')*)'::", k['def'])
    return out

# R7: membership = a table with a user fk, a non-user fk, both together unique (pk/unique) ; prefer one with a role column
cand = []
for t in tabs:
    if t == user_t: continue
    ufk = [c for (tt, c), k in fk.items() if tt == t and k['rt'] == user_t]
    ofk = [(c, k['rt']) for (tt, c), k in fk.items() if tt == t and k['rt'] not in (user_t, t) and not INTERNAL.match(k['rt'])]
    pairs = [set(pk.get(t) or [])] + [set(u['cols'] or []) for u in uidx if u['t'] == t and not u['part']] + [set(k['cols']) for k in cons if k['k'] == 'u' and k['t'] == t]
    for uc in ufk:
        for oc, ot in ofk:
            if True:
                role = next((c['c'] for c in cols if c['t'] == t and re.search(r'role', c['c'], re.I)), None)
                # weight: how many tables reach the candidate tenant by foreign keys
                reach = {ot}; grow = True
                while grow:
                    grow = False
                    for (tt, c), k in fk.items():
                        if k['rt'] in reach and tt not in reach and tt in tabs: reach.add(tt); grow = True
                cand.append((len(reach), bool(role), {uc, oc} in pairs, len([c for c in cols if c['t'] == t]) * -1, t, uc, oc, ot, role))
cand.sort(reverse=True)
cand = [(c[1], c[0]) + c[4:] for c in cand]
forced = prof.get('membership')
if forced: cand.sort(key=lambda c: c[2] != forced)
mem = cand[0] if cand else None

# R9: tables with more than one foreign-key path to the tenant. The design contract refuses them (JC0545)
def singular(x):
    if x.endswith('ies'): return x[:-3] + 'y'
    if x.endswith('ses'): return x[:-2]
    return x[:-1] if x.endswith('s') and not x.endswith('ss') else x
anchor_renames = 0
_t0 = tname
def _bare(t): return _t0(t).split('.')[1]
if mem:
    _ten = _bare(mem[5]); _canon = singular(_ten) + '_id'; _pre = singular(_ten) + '_'
    def tname(t, _t0=_t0):
        n = _t0(t)
        if t != mem[5] and n.startswith('public.' + _pre): n = 'public.' + n[len('public.' + _pre):] + '_of_' + singular(_ten)
        return n
    _c0 = cname
    def cname(t, c, _c0=_c0):
        k = fk.get((t, c))
        if k and k['rt'] == mem[5] and t != mem[5] and (t, c) not in cut: return _canon
        return _c0(t, c)
cut = {}; diamonds = []
if mem:
    ten = mem[5]
    def reaches(t, seen=frozenset()):
        if t == ten: return True
        if t in seen or t in (user_t, mem[2]) or t not in tabs: return False
        return any(reaches(k['rt'], seen | {t}) for (tt, c), k in fk.items() if tt == t and k['rt'] != t)
    owned = [t for t in tabs if t not in (ten, user_t, mem[2]) and reaches(t)]
    adddirect = set()
    def nchains(t, seen=frozenset()):
        fks = [(c, k) for (tt, c), k in fk.items() if tt == t and k['rt'] != t]
        if t in adddirect or any(k['rt'] == ten for _, k in fks): return 1
        if t in seen or t in (user_t, mem[2]) or t not in tabs: return 0
        return sum(nchains(k['rt'], seen | {t}) for _, k in fks if k['rt'] in tabs and k['rt'] not in (user_t, mem[2]))
    changed = True
    while changed:  # parents first: a table is corrected only when each parent has one path
        changed = False
        for t in owned:
            if t in adddirect or nchains(t) < 2: continue
            if all(nchains(k['rt']) < 2 for (tt, c), k in fk.items() if tt == t and k['rt'] not in (t, ten, user_t, mem[2]) and k['rt'] in tabs):
                adddirect.add(t); diamonds.append(t); changed = True
        if not changed:
            rest = [t for t in owned if t not in adddirect and nchains(t) > 1]
            if rest: adddirect.add(rest[0]); diamonds.append(rest[0]); changed = True
    for t in owned:  # a second foreign key to the tenant in one table: only one can be the anchor
        two = sorted(c for (tt, c), k in fk.items() if tt == t and k['rt'] == ten)
        nn = {c['c'] for c in cols if c['t'] == t and not c['n']}
        two.sort(key=lambda c: (c not in nn, c))
        for c in two[1:]: cut[(t, c)] = ten
else: owned = []
memref = []
out = ['create schema auth;', 'create table auth.users (id uuid primary key, email text, encrypted_password text);']
kept = dict(tables=0, surrogate=0, uniqueN=0)
for t in tabs:
    if t == user_t: continue
    p = pk.get(t) or []
    lines = []
    idcol = p[0] if len(p) == 1 else None
    if idcol is None or snake(idcol) != 'id':  # R3: composite/none/natural key -> surrogate id + UNIQUE
        lines.append('id bigint primary key'); kept['surrogate'] += 1
    ck = checks(t)
    single_u = {u['cols'][0] for u in uidx if u['t'] == t and u['cols'] and len(u['cols']) == 1 and not u['part']}
    for c in [c for c in cols if c['t'] == t]:
        n = cname(t, c['c'])
        if n == 'id' and idcol != c['c']: n = 'id_value'
        ty = ctype(c)
        k = fk.get((t, c['c']))
        if k and k['rt'] == user_t: ty = 'uuid'
        s = f'{n} {ty}'
        if c['c'] == idcol and n == 'id': s += ' primary key'
        elif not c['n']: s += ' not null'
        if c['c'] in single_u or ([c['c']] == p and n != 'id'): s += ' unique'
        vals = (ENUM.get(c['u']) or ck.get(c['c'])) if ty == 'text' else None
        if vals: s += ' check (%s in (%s))' % (n, ','.join("'" + v.replace("'", "''") + "'" for v in vals))
        if k and mem and k['rt'] == mem[2]: memref.append((t, c['c']))
        if k and (k['rt'] in tabs) and (t, c['c']) not in cut and not (mem and k['rt'] == mem[2]):
            dele = {'c': ' on delete cascade', 'n': ' on delete set null'}.get(k['del'], '')
            s += f" references {tname(k['rt'])}(id){dele}"
        lines.append(s)
    if mem and t in adddirect: lines.append(f'{_canon} {ctype(next(c for c in cols if c["t"] == mem[5] and c["c"] == (pk[mem[5]] or ["id"])[0]))} not null references {tname(mem[5])}(id) on delete cascade')
    comp = [p] if len(p) > 1 else []
    comp += [u['cols'] for u in uidx if u['t'] == t and u['cols'] and len(u['cols']) > 1 and not u['part']]
    for u in comp:
        lines.append('unique (' + ', '.join(cname(t, x) for x in u) + ')'); kept['uniqueN'] += 1
    out.append(f'create table {tname(t)} (\n  ' + ',\n  '.join(lines) + '\n);'); kept['tables'] += 1
if mem:
    _, reach_n, mt, uc, oc, ot, role = mem
    M, U, O = tname(mt), cname(mt, uc), cname(mt, oc)
    sub = f'(select {O} from {M} where {U} = auth.uid())'
    out.append(f'alter table {tname(ot)} enable row level security;\ncreate policy tenant_self on {tname(ot)} for select using (id in (select {O} from {M} where {U} = auth.uid()));')
    for (tt, c), k in fk.items():
        if k['rt'] == ot and tt in tabs and tt not in (mt, ot) and cname(tt, c) == O:
            out.append(f'alter table {tname(tt)} enable row level security;\ncreate policy tenant_{snake(tt)} on {tname(tt)} for all using ({O} in {sub});')
    for tt in sorted(adddirect):
        out.append(f'alter table {tname(tt)} enable row level security;\ncreate policy tenant_{snake(tt)} on {tname(tt)} for all using ({_canon} in {sub});')
os.makedirs(R + 'dumps', exist_ok=True)
open(R + f'dumps/n_{name}.sql', 'w').write('\n'.join(out) + '\n')
json.dump(dict(membership=mem, candidates=cand[:6], kept=kept, uid_type=uid_type, app_tables=len(tabs), owned=len(owned), diamonds=diamonds, cut=len(cut), memref=len(memref), direct=sum(1 for (t, c), k in fk.items() if mem and k['rt'] == mem[5] and t in owned), app_cols=sum(1 for c in cols if c['t'] in tabs), app_fks=sum(1 for (t, c), k in fk.items() if t in tabs), user_table=user_t), open(R + f'dumps/n_{name}.json', 'w'), indent=1)
print(name, 'membership:', (mem[2], 'user fk', mem[3], 'tenant fk', mem[4], '->', mem[5], 'role col', mem[6], 'reach', mem[1]) if mem else None, '| other candidates:', [(x[2], x[5], x[1]) for x in cand[1:5]], kept, 'user id type', uid_type, '| tenant-owned tables', len(owned), 'diamonds', len(diamonds), 'of', len(tabs))

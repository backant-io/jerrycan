# Proof: split one plain pg_dump file into statements and COPY rows.
import json, re, sys
ESC = {'b': '\b', 'f': '\f', 'n': '\n', 'r': '\r', 't': '\t', 'v': '\v'}
def cell(c): return None if c == '\\N' else re.sub(r'\\(.)', lambda m: ESC.get(m[1], m[1]), c, flags=re.S)
def split(text):
    # Statement level: quotes, dollar quotes and comments are skipped, so a text value cannot look like a COPY block.
    sql, tables, i, start = [], {}, 0, 0
    tok = re.compile(r"'(?:[^']|'')*'|\"(?:[^\"]|\"\")*\"|--[^\n]*|/\*.*?\*/|\$([A-Za-z_]\w*)?\$|;", re.S)
    while m := tok.search(text, i):
        i = m.end()
        if m[0][0] == '$': i = text.index(m[0], i) + len(m[0]); continue
        if m[0] != ';': continue
        st = text[start:i]; c = re.search(r'^COPY (\S+) \((.*)\) FROM stdin;\Z', st, re.M)
        if not c: sql.append(st); start = i; continue
        i = text.index('\n', i) + 1; end = text.index('\\.\n', i) if text.startswith('\\.\n', i) else text.index('\n\\.\n', i) + 1
        rows = text[i:end].split('\n')[:-1]
        tables[c[1]] = {'cols': [x.strip().strip('"') for x in c[2].split(',')], 'rows': [[cell(v) for v in r.split('\t')] for r in rows]}
        i = start = end + 3
    return ''.join(sql) + text[start:], tables
sql, t = split(open(sys.argv[1], newline='', encoding='utf-8').read())
open(sys.argv[2], 'w').write(sql); truth = json.load(open(sys.argv[3])); p = t['public.posts']
got = [dict(zip(p['cols'], r)) for r in p['rows']]
print({k: len(v['rows']) for k, v in t.items()}, '| posts equal to the database:', got == truth); print('setval lines:', re.findall(r"setval\('([^']+)', (\d+)", sql))
if got != truth:
    for a, b in zip(got, truth):
        if a != b: print(a, '\n', b)

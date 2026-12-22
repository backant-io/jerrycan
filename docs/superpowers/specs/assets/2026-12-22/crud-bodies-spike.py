"""Prototype: write the full body of each standard CRUD handler from design.json only.
Usage: crud-bodies-spike.py <app dir>   (reads design.json + the stub signatures)
The product writes only scoped methods. `create_for` is new in the foundation design (part 2).
It never reads repo.rs: every call it writes comes from the design. That is the proof that
the generator has the data."""
import json,re,sys,pathlib
app=pathlib.Path(sys.argv[1])
d=json.load(open(app/'design.json'))
RT={'string':'String','datetime':'String','uuid':'String','integer':'i64','float':'f64','boolean':'bool','json':'serde_json::Value'}
def snake(n): return ''.join(('_' if i and c.isupper() else '')+c.lower() for i,c in enumerate(n))
def fk(b): return (b['as']+'_id') if b.get('as') else snake(b['entity'])+'_id'
ents={}
def walk(m,pre=''):
    base=pre+(m.get('mount') or '/'+m['name']).rstrip('/')
    yield m,base
    for s in m.get('subroutes',[]): yield from walk(s,base)
mods=[x for m in d['modules'] for x in walk(m)]
for m,_ in mods:
    for e in m.get('entities',[]): ents[e['name']]=e
db='db' in d.get('dependencies',[]); auth=d.get('auth',{}).get('model','none')!='none'
ident=d.get('auth',{}).get('identity','User') if auth else None
ten=d.get('tenancy',{}).get('entity')
def keyty(n):
    e=ents.get(n); f=next((f for f in e['fields'] if f['name']=='id'),None) if e else None
    return RT[f['type']] if f else 'i64'
def tpath(n,seen=()):           # chain of parents to the tenant
    if not ten or n==ten or n in seen: return None
    for b in ents[n].get('belongs_to',[]):
        if b['entity']==ten: return []
    for b in ents[n].get('belongs_to',[]):
        p=tpath(b['entity'],seen+(n,))
        if p is not None: return [b]+p
    return None
guard=lambda ep: ep.get('auth_required') or ep.get('required_roles')
def path_fks(ent):
    cols=[]
    for b in ents[ent].get('belongs_to',[]):
        c=fk(b)
        for m,base in mods:
            for ep in m['endpoints']:
                if (ep.get('request_body') or {}).get('entity')==ent and '{'+c+'}' in base+ep['path']: cols.append(c)
    return set(cols)
def creator(m,ep):              # design.rs endpoint_repo_entity_strict: collection creator
    coll=re.sub(r'/?\{[^}]*\}$','',ep['path']) or '/'
    for o in m['endpoints']:
        if o['method']=='POST' and o['path'].rstrip('/')==coll.rstrip('/') and (o.get('request_body') or {}).get('entity'): return o['request_body']['entity']
stats={'full':[],'manual':[]}
def body_for(m,base,ep,params,ret):
    op=ep['operation_id']; meth=ep['method']; suc=ep['success']
    rb=ep.get('request_body') or {}
    ent=suc.get('entity') or rb.get('entity') or (creator(m,ep) if meth=='DELETE' else None)
    pps=re.findall(r'\{([^}]+)\}',ep['path'])
    if rb.get('fields') or not ent: return None
    if ent==ident and meth=='POST': return None        # the identity create owns credentials + role
    e=ents[ent]; full=base+ep['path']; used=set()
    std={'GET':('list' if suc.get('list') else 'show'),'POST':'create','PUT':'update','PATCH':'update','DELETE':'delete'}[meth]
    segs=[s for s in ep['path'].split('/') if s]
    # a standard shape has no static segment AFTER a param, and no static-only action
    if std=='create' and (not rb.get('entity') or pps and not any(p in path_fks(ent) for p in pps)): return None
    if std in('show','update','delete') and not (segs and segs[-1].startswith('{')): return None
    if std=='list' and segs and segs[-1].startswith('{'): return None
    # the last param must be the pk of the entity (never a slug or a code)
    if std in('show','update','delete') and pps[-1] not in ('id',snake(ent)+'_id'): return None
    tp=tpath(ent); tfk=snake(ten)+'_id' if ten else None
    pathscoped=ten and (tp is not None or ent==ten) and ('{'+tfk+'}' in full)
    flat=tp is not None and not pathscoped
    has_ident=auth and any(fk(b)==snake(ident)+'_id' for b in e.get('belongs_to',[]))
    peruser=has_ident and tp is None
    public=e.get('public_read') and peruser and meth=='GET' and not ep.get('required_roles')
    grand=bool(tp)
    P=pps[-1] if pps else None
    idv=P if std!='list' and std!='create' else None
    L=[]; roles=ep.get('required_roles') or []
    rl=', '.join(f'"{r}"' for r in roles)
    uidty=keyty(ident) if auth else 'i64'
    def uid():
        used.add('user')
        if peruser: L.append('let uid: i64 = user.0.id.parse().map_err(|_| Error::unauthorized())?;' if uidty=='i64' else 'let uid = user.0.id.clone();')
    if roles:
        if pathscoped: used.add('tenant'); L.append(f'tenant.require_role({rl})?;' if len(roles)==1 else f'tenant.require_any_role(&[{rl}])?;')
        elif flat and std!='create': used.add('user'); L.append(f'repo.require_membership_role(user.0.id.clone(), {idv}, &[{rl}]).await?;')
        elif flat: return None                          # no repo primitive for a flat role-gated create
        else: used.add('user'); L.append(f'jerrycan::auth::require_role(&user.0.role, {rl})?;' if len(roles)==1 else f'if ![{rl}].contains(&user.0.role.as_str()) {{ return Err(Error::forbidden()); }}')
    # scoped names
    if ent==ten:
        scope=None
        if std=='list' and guard(ep): used.add('user'); getall='repo.all_for_member(user.0.id.clone())'
        elif std=='list': getall='repo.all()'
        if std in('show','update','delete') and 'tenant' in params: used.add('tenant'); tid='tenant.id()'
        else: tid=idv
        get=f'repo.get({tid})'; upd=lambda it:f'repo.update({tid}, {it})'; rem=f'repo.remove({tid})'
        ins=lambda it:f'repo.create_with_membership(user.0.id.clone(), {it})'
        idv2=tid
        if std=='create': used.add('user')
    elif pathscoped:
        used.add('tenant'); getall='repo.all_for(tenant.id())'; get=f'repo.get_for(tenant.id(), {idv})'; upd=lambda it:f'repo.update_for(tenant.id(), {idv}, {it})'; rem=f'repo.remove_for(tenant.id(), {idv})'
        ins=(lambda it:f'repo.create_for(tenant.id(), {it})') if grand else (lambda it:f'repo.insert({it})'); idv2=idv
    elif flat:
        used.add('user'); u='user.0.id.clone()'
        getall=f'repo.all_for_memberships({u})'; get=f'repo.get_for_memberships({u}, {idv})'; upd=lambda it:f'repo.update_for_memberships({u}, {idv}, {it})'; rem=f'repo.remove_for_memberships({u}, {idv})'; ins=lambda it:f'repo.create_for_memberships({u}, {it})'; idv2=idv
    elif peruser and not public:
        uid(); cl='' if uidty=='i64' else '.clone()'
        getall=f'repo.all_for(uid{cl})'; get=f'repo.get_for(uid{cl}, {idv})'; upd=lambda it:f'repo.update_for(uid{cl}, {idv}, {it})'; rem=f'repo.remove_for(uid{cl}, {idv})'; ins=lambda it:f'repo.insert({it})'; idv2=idv
    else:
        getall='repo.all()'; get=f'repo.get({idv})'; upd=lambda it:f'repo.update({idv}, {it})'; rem=f'repo.remove({idv})'; ins=lambda it:f'repo.insert({it})'; idv2=idv
    aw='.await?' if db else ''
    used.add('repo')
    if P and idv and not (ent==ten and 'tenant' in params): used.add(P)
    var=snake(ent)
    pk=next((f for f in e['fields'] if f['name']=='id'),None); srv_id=db and (pk is None or pk['type']=='integer')
    if std=='list': L.append(f'Ok(Json({getall}{aw}))')
    elif std=='show': L.append(f'{get}{aw}.map(Json).ok_or_else(Error::not_found)')
    elif std=='delete':
        ok='Ok(NoContent)' if 'NoContent' in ret else None
        if not ok: return None
        L.append(f'if {rem}{aw} {{ {ok} }} else {{ Err(Error::not_found()) }}')
    else:
        used.add('body'); bt=re.search(r'Json<(\w+)>',params['body'][1]).group(1)
        dto=bt!=ent; pf=path_fks(ent) if db else set(); item='body'
        if dto:
            keep_def=bt.endswith('UpdateRequest'); vals=[]; need_old=False
            decl=[f['name'] for f in e['fields']]
            if std=='create': vals.append('id: body.id' if pk and not srv_id else 'id: 0')
            else: vals.append('id' if idv2=='id' and (srv_id or not pk) else f'id: {idv2}' + ('.clone()' if pk and not srv_id and idv2==idv else ''))
            for b in e.get('belongs_to',[]):
                c=fk(b)
                if has_ident and c==snake(ident)+'_id' and guard(ep):
                    if std=='create':
                        if peruser: vals.append(f'{c}: uid'+('' if uidty=='i64' else '.clone()'))
                        else: used.add('user'); vals.append(f'{c}: user.0.id'+('.parse().map_err(|_| Error::unauthorized())?' if uidty=='i64' else '.clone()'))
                    else: need_old=True; vals.append(f'{c}: old.{c}')
                elif c in pf:
                    if c==tfk and pathscoped: vals.append(f'{c}: tenant.id()')
                    elif std=='create' : used.add(c); vals.append(c)
                    else: need_old=True; vals.append(f'{c}: old.{c}')
                else: vals.append(f'{c}: body.{c}')
            for f in e['fields']:
                n=f['name']
                if n=='id': continue
                df=f.get('default')
                if df=='now' and f['type']=='datetime':
                    if std=='create': vals.append(f'{n}: '+('now_rfc3339()' if f.get('required',True) else 'Some(now_rfc3339())'))
                    else: need_old=True; vals.append(f'{n}: old.{n}')
                elif df is not None and not keep_def and std=='create':
                    lit=json.dumps(df)+('.to_string()' if isinstance(df,str) else '')
                    vals.append(f'{n}: '+(lit if f.get('required',True) else f'Some({lit})'))
                else: vals.append(f'{n}: body.{n}')
            if need_old: L.append(f'let old = {get}{aw}.ok_or_else(Error::not_found)?;')
            L.append(f'let {var} = {ent} {{ {", ".join(vals)} }};'); item=var
        elif std=='update' and db: L.append(f'let {var} = {ent} {{ '+('id' if idv2=='id' and srv_id else f'id: {idv2}'+('.clone()' if pk and not srv_id and idv2==idv else ''))+', ..body };'); item=var
        elif db: L.append(f'let {var} = body;'); item=var
        wrap={'Created':'Created','Json':'Json'}
        w=next((k for k in ('Created','Json','NoContent') if ret.startswith(k)),None)
        if w is None: return None
        if std=='create':
            if db and srv_id: L.append(f'let id = {ins(item+".clone()")}{aw};'); L.append(f'Ok({w}({ent} {{ id, ..{item} }}))')
            else: L.append(f'{ins(item+".clone()")}{aw};'); L.append(f'Ok({w}({item}))')
        else:
            okv=f'Ok({w}({item}))' if w!='NoContent' else 'Ok(NoContent)'
            L.append(f'if {upd(item+".clone()")}{aw} {{ {okv} }} else {{ Err(Error::not_found()) }}')
    return L,used,std,ent
def split_params(s):
    out=[];depth=0;cur=''
    for ch in s:
        if ch in '(<': depth+=1
        if ch in ')>': depth-=1
        if ch==',' and depth==0: out.append(cur.strip()); cur=''
        else: cur+=ch
    if cur.strip(): out.append(cur.strip())
    return out
for m,base in mods:
    top=next(t for t in d['modules'] if any(x is m for x,_ in walk(t)))
    cand=[p for p in (app/'crates/routes'/top['name']/'src').rglob('handlers.rs')]
    for p in cand:
        src=p.read_text(); orig=src
        for ep in m['endpoints']:
            rx=re.compile(r'pub\(crate\) async fn '+ep['operation_id']+r'\((.*?)\) -> Result<(.*?)> \{\n(.*?)\n\}\n',re.S)
            mm=rx.search(src)
            if not mm or 'not implemented' not in mm.group(3): continue
            ps=split_params(mm.group(1)); params={}
            for x in ps:
                n,t=x.split(':',1); nm=re.sub(r'^(Json|Path)\(+','',n).strip('() _').split(',')[0].strip(' _'); params[nm]=(n,t.strip())
            r=body_for(m,base,ep,params,mm.group(2))
            if r is None: stats['manual'].append(ep['operation_id']); continue
            L,used,std,ent=r; stats['full'].append(f"{ep['operation_id']} ({std} {ent})")
            np=[]
            for x in ps:
                n,t=x.split(':',1)
                n2=re.sub(r'_([a-z]\w*)',lambda k: k.group(1) if k.group(1) in used else k.group(0),n)
                np.append(f'{n2}:{t}')
            new=f"pub(crate) async fn {ep['operation_id']}({', '.join(np)}) -> Result<{mm.group(2)}> {{\n    "+'\n    '.join(L)+'\n}\n'
            src=src[:mm.start()]+new+src[mm.end():]
        if src!=orig: p.write_text(src)
print(json.dumps({'full':len(stats['full']),'manual':len(stats['manual']),'full_ops':stats['full'],'manual_ops':stats['manual']},indent=1))

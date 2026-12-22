"""Audit an existing reviewed free-camera pilot. No game input or automatic labels."""
from pathlib import Path
from statistics import median
import argparse,collections,hashlib,json,math,shutil,tempfile

def load(p):
    return json.loads(p.read_bytes())

def require(ok, reason):
    if not ok:
        raise ValueError(reason)

def sha(p):
    return hashlib.sha256(p.read_bytes()).hexdigest()

def visual(key):
    if key=='neutral_rat' or key.startswith('summon_rat_'):
        return 'rat'
    if key.startswith(('walker_', 'base_sentry_', 'summon_')):
        return key.removesuffix('_amber').removesuffix('_sapphire')
    return key

def select_classes(names,counts):
    targets=set((Path(__file__).parent/'src'/'targets.txt').read_text().splitlines())
    blocked={'neutral_sinners_sacrifice','summon_bishop','summon_queen'}
    large={k for k in names if visual(k) in {'walker','base_sentry','neutral_midboss'}
           or k.startswith(('guardian_','base_guardian_','patron_','shrine_'))}
    require(not blocked.intersection(counts),'definition and replay conflict')
    require(not targets.intersection(large|blocked),'conflicting NPC targets')
    keep=[k for k in names if k.startswith('hero_') or (k in targets and counts.get(k,0)>0)]
    pending=set(names)-set(keep)-blocked-large
    return keep,sorted(pending),sorted(blocked),sorted(large)

def grid(box,w,h):
    l,t,r,b=box
    require(0<=l<r<=w and 0<=t<b<=h,'invalid box')
    return (t+b)*3//(2*h)*3+(l+r)*3//(2*w)

def iou(a,b):
    def area(x):
        return max(0,x[2]-x[0])*max(0,x[3]-x[1])
    n=area([max(a[0],b[0]),max(a[1],b[1]),min(a[2],b[2]),min(a[3],b[3])])
    return n/(area(a)+area(b)-n)

def relatives(p,box):
    return [(v-p[axis])*p['depth_m'] for v,axis in zip(box,'xyxy')]

def predict(p,template,w,h):
    b=[v/p['depth_m']+p[k] for v,k in zip(template,'xyxy')]
    return [max(0,b[0]),max(0,b[1]),min(w,b[2]),min(h,b[3])]

def encounters(hits):
 last={}
 seen=set()
 for m,h in hits:
  if h["team"]!=4 or not h["class"].startswith("neutral_"): continue
  key=(m,h['class'],h['hero']['id'],h['hero']['serial'],h['unit']['id'],h['unit']['serial'])
  if h['bullet']:last[key]=h
  if h['hero_attacks'] or key not in last:continue
  start=last[key]
  if key in seen or not 0<h['tick']-start['tick']<=128 or h['net']-start['net']!=h['tick']-start['tick']: continue
  seen.add(key)
  yield dict(match=m,kind=h['class'],hero=h['hero'],unit=h['unit'],shot=start['tick'],retaliation=h['tick'])

def study(a,src,manifest,out):
    require(not out.exists(),'use a new folder')
    rows=[json.loads(l) for l in (src/'audit.jsonl').read_text().splitlines()]
    names=load(src/'classes.json')
    require(len(names)==len(set(names)), 'duplicate classes')
    groups={s:{r['clock']['match_id'] for r in rows if r['split']==s} for s in ['train','val']}
    require(groups['train'] and groups['val'] and groups['train'].isdisjoint(groups['val']), 'match leakage')
    require(all(r['split'] in groups and r['view']=='fly' and r['evidence']=='reviewed' and r['source_dimensions']==[2560,1440] and not r['pooled'] for r in rows),'unsupported input')
    require(len({r['input'] for r in rows})==len(rows),'duplicate images')
    demo={r['clock']['match_id']:r['clock']['demo_sha256'] for r in rows}
    reports={m:load(a/f'{m}.json') for m in sorted(groups['train'])}
    require(len({(v['units'],v['client']) for v in reports.values()})==1,'mixed builds')
    for m,v in reports.items():
        require(m==v['match_id'] and v['demo']==demo[m], 'different replay')
        for h in v['hits']:
            require(v['play']['start']<=h['tick']<v['play']['end_exclusive'] and h['lost']>0 and h['bullet']==(h['hero_attacks'] and h['kind']==1),'bad damage record')
    hits=[(m,h) for m,v in reports.items() for h in v['hits']]
    source_counts=collections.Counter(h['class'] for m,h in hits if h['bullet'])
    counts=collections.Counter()
    for key,n in source_counts.items():
        counts[visual(key)]+=n
    keep,pending,blocked,large=select_classes(names,counts)
    ids={k:i for i,k in enumerate(keep)}
    traces={}
    for name in load(manifest):
        for x in load(manifest.parent/name)['samples']:
            p=Path(x['origin']['file']).with_name('evidence.json')
            if p not in traces:
                traces[p]=load(p)
    g={(v['demo'],f['frame_sha256']):f for v in traces.values() for f in v['frames']}
    matches=[]
    scenes=[]
    placement={s:[0]*9 for s in groups}
    ray={k:[0,0,0] for k in (1,5,15,25,35)}
    seen=set()
    for r in rows:
        require(r.get('hud_view')!='inset_clear','legacy study requires full source viewport')
        key=r['id']
        require(key.isalnum() and key not in seen,'unexpected image id')
        seen.add(key)
        c=r['clock']
        f=g[c['demo_sha256'],r['input']]
        require(c['demo_sha256']==demo[c['match_id']] and f['tick']==c['tick'] and f['engine']==c['engine'] and f['dimensions']==r['source_dimensions'] and r['input']==c['frame_sha256'],'stale evidence')
        w,h=r['source_dimensions']
        objects={x['id']:x for x in r['objects']}
        candidates={p['id']:p for p in f['geometry_only']}
        require(len(objects)==len(r['objects']) and len(candidates)==len(f['geometry_only']),'repeated entity')
        reasons=sorted({x['class'] for x in objects.values() if x['class'] not in ids})
        scenes.append((r,reasons))
        for i,x in objects.items():
            zone=grid(x['bbox'],w,h)
            if not reasons:
                placement[r['split']][zone]+=1
            if i in candidates and candidates[i]['clear']>=15:
                p=candidates[i]
                require(visual(p['class'])==x['class'] and p['depth_m']>0,'actor conflict')
                if not reasons:
                    matches.append((r,x,p))
        if reasons:
            continue
        eligible={i:p['clear'] for i,p in candidates.items() if visual(p.get('class') or '') in ids}
        for k,bins in ray.items():
            found={i for i,clear in eligible.items() if clear>=k}
            bins[0]+=len(found&objects.keys())
            bins[1]+=len(found-objects.keys())
            bins[2]+=len(objects.keys()-found)
    # Learn a rough size and offset only from training. Never use a validation
    # rectangle to predict another. This measures placement given known identity.
    train=collections.defaultdict(list)
    for r,x,p in matches:
        if r['split']=='train':
            train[x['class']].append(relatives(p,x['bbox']))
    templates={k:list(map(median,zip(*values))) for k,values in train.items()}
    predictions=[]
    for r,x,p in matches:
        if r['split']=='val' and x['class'] in templates:
            b=predict(p,templates[x['class']],*r['source_dimensions'])
            predictions.append(dict(frame=r['id'],key=x['class'],bbox=b,iou=iou(b,x['bbox'])))
    pairs=[p for p in encounters(hits) if p['kind'] in ids]
    summary=dict(placement=placement,ray_matches_extra_missed=ray,classes=keep,
                 hold=pending,excluded=blocked,out_of_scope=large,
                 source_bullet_messages=dict(source_counts),bullet_messages={k:n for k,n in counts.items() if k in ids},
                 pairs_by_class=dict(collections.Counter(p['kind'] for p in pairs)),
                 templates=templates,validation=predictions)
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
        base=Path(tmp)/'pilot'
        base.mkdir()
        (base/'report.json').write_text(json.dumps(summary,indent=2))
        (base/'exchanges.json').write_text(json.dumps(pairs,indent=2))
        (base/'classes.json').write_text(json.dumps(keep,indent=2))
        held={}
        for r,reasons in scenes:
            stem=r['id']
            s=r['split']
            if reasons:
                held[stem]=reasons
                continue
            image=Path('images')/s/(stem+'.png')
            label=Path('labels')/s/(stem+'.txt')
            require(sha(src/image)==r['output'] and sha(src/label)==r['label_sha256'],'modified input')
            lines=(src/label).read_text().splitlines()
            require(len(lines)==len(r['objects']),'wrong label count')
            new=[]
            for line,x in zip(lines,r['objects']):
                n,coords=line.split(' ',1)
                require(names[int(n)]==x['class'] and int(n)>=0,'wrong class')
                l,t,rr,bb=x['bbox']
                ref=[(l+rr)/5120,(t+bb+1120)/5120,(rr-l)/2560,(bb-t)/2560]
                values=list(map(float,coords.split()))
                require(len(values)==4 and all(abs(v-y)<1e-6 for v,y in zip(values,ref)),'coordinate mismatch')
                new.append(str(ids[x['class']])+' '+coords+'\n')
            for path in (image,label):
                (base/path).parent.mkdir(parents=True,exist_ok=True)
            shutil.copyfile(src/image,base/image)
            require(sha(base/image)==r['output'],'copy failed')
            (base/label).write_bytes(''.join(new).encode())
        (base/'held.json').write_text(json.dumps(held,indent=2))
        (base/'data.yaml').write_text('path: '+json.dumps(out.resolve().as_posix())+'\ntrain: images/train\nval: images/val\nnames:\n'+''.join(f'  {i}: {k}\n' for i,k in enumerate(keep)))
        require(not out.exists(),'output appeared')
        base.rename(out)
    print(len(keep),'classes',len(rows)-len(held),'retained frames',len(pairs),'pairs',ray,placement)
    print('held',held)
    scores=[x['iou'] for x in predictions]
    if scores: print('validation box IoU',len(scores),median(scores),[sum(v>=q for v in scores) for q in [.5,.75,.85,.9]])

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    for key in ['reports','dataset','manifest','out']:
        parser.add_argument(key,type=Path)
    opt=parser.parse_args()
    study(opt.reports,opt.dataset,opt.manifest,opt.out)

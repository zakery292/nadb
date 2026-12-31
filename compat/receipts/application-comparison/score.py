"""Summarise a complete replay without counting tied OpenCart images as wrong rows."""
import json,math,csv,sys
from collections import Counter
control='--innodb' in sys.argv
prefix='innodb-' if control else ''
runs=json.load(open('innodb.json' if control else 'results.json'))
probes=json.load(open('probes.json'))
summary={}
def percentile(x,p):
    return round(sorted(x)[math.ceil(len(x)*p)-1],3) if x else None
def status(e):
    if not e['ok']:return 'refused'
    if not e['labels']:return 'column labels'
    if e['write'] and not e['ids']:return 'insert ID'
    if e['same']:return 'match'
    if e.get('bag'):return 'order only'
    return 'count' if e['write'] else 'different rows'
with open(prefix+'statements.csv','w') as f:
    w=csv.writer(f)
    w.writerow(['application','line','phase','operation','result','MySQL error','NADB error','MySQL rows','NADB rows','target state equal','captured SQL'])
    for app in (['opencart'] if control else ['wordpress','opencart']):
        data=json.load(open(app+'.json'))
        audit=runs[app+'0']
        events=audit['events']
        assert len(events)==len(data['trace'])
        checks={c['at']:c for c in audit['checks'] if isinstance(c['at'],int)}
        for e,(_,sql) in zip(events,data['trace']):
            w.writerow([app,e['line'],e['phase'],e['op'],status(e),e['m'].get('err'),e['n'].get('err'),*[e[k].get('rows',e[k].get('count')) for k in ('m','n')],checks.get(e['line'],{}).get('same'),sql])
        timed=[v for v in runs.values() if v['app']==app and v['round']]
        s=summary[app]=dict(total=len(events),operations=Counter(e['op'] for e in events),
           outcomes=Counter(status(e) for e in events),target_checks=len(checks),
           errors=Counter(e['n']['err'] for e in events if 'err' in e['n']),
           state_differences=sum(not x['same'] for r in [audit]+timed for x in r['checks']),
           checked_tables=sum(x['at']=='start' for x in audit['checks']),
           repeat_differences=sum([status(x) for x in r['events']]!=[status(x) for x in events] for r in timed))
        for group in ['SELECT','write']:
            pool=[e for r in timed for e in r['events'] if (e['write'] if group=='write' else e['op']=='SELECT') and e['ok'] and (e['same'] or e.get('bag'))]
            s[group]={'samples':len(pool)}
            for k in ['m','n']:
                ms=[e[k]['ms'] for e in pool]
                s[group][{'m':'mysql','n':'nadb'}[k]]=[percentile(ms,p) for p in [.5,.95,.99]]
summary['controls']={'transaction_assertions':[sum(x['pass'] for x in p[4:14]) for p in probes],
                     'same_errors':[x['label'] for x,y in zip(*probes) if x.get('state') and x['label'] in ('duplicate key','missing column','missing table','invalid SQL') and (x['got'],x['state'])==(y['got'],y['state'])],
                     'image_tiebreaker':all(x['tieBreak']==y['tieBreak'] for x,y in zip(*probes) if 'tieBreak' in x)}
json.dump(summary,open(prefix+'summary.json','w'),indent=2)
print(json.dumps(summary))

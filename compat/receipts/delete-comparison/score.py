import json,csv,collections,re,os
expr=open('not-worse.txt').read().splitlines()
assert len(expr)==26214
names=[x for x in ['my','na','ti','ma','mastrict','pg'] if os.path.exists(x+'.json')]
obs={n:json.load(open(n+'.json')) for n in names}
assert all(len(o)==len(expr) for o in obs.values())
summary={}
for n,o in obs.items():
 c=collections.Counter(refused=0,accepted=0)
 for i,(err,ids,msg) in enumerate(o):
  c['refused' if err else 'accepted']+=1
  c['rows_deleted']+=len(ids)
  c['all7']+=len(ids)==7
  if 'my' in obs:
   ref,expected,_=obs['my'][i]
   extra=set(ids)-set(expected)
   missing=set(expected)-set(ids)
   c['extra_cases']+=bool(extra)
   c['extra_rows']+=len(extra)
   c['missing_cases']+=bool(missing)
   c['missing_rows']+=len(missing)
   c['all7_vs_fewer']+=len(ids)==7 and len(expected)<7
   c['all7_vs_refusal']+=len(ids)==7 and bool(ref)
   c['both_refused']+=bool(err and ref)
   c['only_engine_refused']+=bool(err and not ref)
   c['only_mysql_refused']+=bool(ref and not err)
   c['deleted_when_mysql_refused']+=bool(ref and ids)
   c['both_accepted_extra']+=bool(not err and not ref and extra)
   c['both_accepted_different']+=bool(not err and not ref and ids!=expected)
   c['different_including_error_code']+=(ref,expected)!=(err,ids)
   c['different_ignoring_error_code']+=(bool(ref),expected)!=(bool(err),ids)
 c['codes']=dict(collections.Counter(x[0] for x in o if x[0]))
 summary[n]=dict(c);print(n,dict(c))
json.dump(summary,open('summary.json','w'),indent=2)
with open('outcomes.csv','w') as f:
 w=csv.writer(f);w.writerow(['line','predicate']+[n+'_'+k for n in names for k in ['error','deleted_ids']])
 for i,e in enumerate(expr):w.writerow([i+1,e]+[x for n in names for x in obs[n][i][:2]])

# Counts the table of docs/unusual-statements.md again from the raw answers: python3 recount.py
import csv, gzip, os
R = list(csv.DictReader(gzip.open(os.path.join(os.path.dirname(os.path.abspath(__file__)), 'outcomes.csv.gz'), 'rt', newline='')))
print(len(R),'cases')
for e in ['my','na','ti','ma','mastrict','pg']:
    c=dict(refused=0,diff=0,runs_where_refused=0,refuses_where_runs=0,both_run_diff=0,extra_cases=0,extra_when_refused=0,extra_both=0,extra_rows=0,missing_cases=0,all7ref=0,rows=0)
    for r in R:
        me,mi=r['my_error'],set(r['my_deleted_ids']); ee,ei=r[e+'_error'],set(r[e+'_deleted_ids'])
        assert not(ee and ei)
        c['refused']+=bool(ee); c['rows']+=len(ei)
        d=(bool(me)!=bool(ee)) or mi!=ei
        c['diff']+=d
        c['runs_where_refused']+=bool(me) and not ee; c['refuses_where_runs']+=bool(ee) and not me
        c['both_run_diff']+=(not me and not ee and mi!=ei)
        x=ei-mi
        c['extra_cases']+=bool(x); c['extra_rows']+=len(x); c['extra_when_refused']+=bool(x) and bool(me); c['extra_both']+=bool(x) and not me
        c['missing_cases']+=bool(mi-ei); c['all7ref']+=bool(me) and len(ei)==7
    print(e,c)

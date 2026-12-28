#!/usr/bin/env bash
# Prove that CI Success is strict, that the same-run release gate is wired, that
# the release waits for CI Success at least as long as CI can take, and that
# every test split by scripts/ci-test-split.sh runs both of its parts in CI.
set -euo pipefail
repo_root="${1:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)}"
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
body="$work/body.sh"; jobs_out="$work/jobs.txt"
CG_ROOT="$repo_root" CG_BODY="$body" CG_JOBS="$jobs_out" python3 <<'PY'
from pathlib import Path
import os,re,sys
try: import yaml
except ImportError: print('check-ci-gate: ERROR: PyYAML is required',file=sys.stderr); raise SystemExit(2)
root=Path(os.environ['CG_ROOT']); failures=[]
def die(msg): print(f'check-ci-gate: ERROR: {msg}',file=sys.stderr); raise SystemExit(2)
def fail(area,msg): failures.append((area,msg))
def load(path):
    try: data=yaml.safe_load(path.read_text(encoding='utf-8'))
    except Exception as e: die(f'cannot parse {path.name}: {e}')
    if not isinstance(data,dict): die(f'{path.name} is not a mapping')
    return data
ci=load(root/'.github/workflows/ci.yml'); rel=load(root/'.github/workflows/release.yml'); cov=load(root/'codecov.yml')
ci_jobs=ci.get('jobs')
if not isinstance(ci_jobs,dict): die('ci.yml has no jobs')
gate=ci_jobs.get('ci-success')
if not isinstance(gate,dict): die('ci-success is missing')
if gate.get('name')!='CI Success': fail('identity',f"name is {gate.get('name')!r}")
if str(gate.get('if','')).strip() not in ('always()','${{ always() }}'): fail('gate-always','ci-success must use if: always()')
needs=gate.get('needs'); needs=[needs] if isinstance(needs,str) else needs
if not isinstance(needs,list) or not needs: die('ci-success needs is empty')
actual=sorted(map(str,needs)); expected=sorted(set(ci_jobs)-{'ci-success','coverage'})
if actual!=expected: fail('gate-needs',f'needs={actual}, expected every blocking job={expected}')
status=((cov.get('coverage') or {}).get('status') or {})
for name,cfg in status.items():
    default=(cfg or {}).get('default') if isinstance(cfg,dict) else None
    if not isinstance(default,dict) or default.get('informational') is not True:
        fail('coverage',f'codecov {name} is not informational')
steps=gate.get('steps') or []; run_steps=[s for s in steps if isinstance(s,dict) and isinstance(s.get('run'),str)]
if len(run_steps)!=1: die(f'ci-success must have one run step, got {len(run_steps)}')
step=run_steps[0]; env=step.get('env') or {}
if not re.match(r'^\$\{\{\s*toJSON\(\s*needs\s*\)\s*\}\}$',str(env.get('NEEDS_JSON','')).strip()):
    fail('gate-shape','ci-success must read env.NEEDS_JSON from toJSON(needs)')
if re.search(r'needs\.[A-Za-z0-9_-]+\.result',step['run']): fail('gate-shape','gate body hard-codes a job result')
Path(os.environ['CG_BODY']).write_text(step['run']+'\n',encoding='utf-8')
Path(os.environ['CG_JOBS']).write_text('\n'.join(actual)+'\n',encoding='utf-8')
rel_jobs=rel.get('jobs')
if not isinstance(rel_jobs,dict): die('release.yml has no jobs')
for job in ('release-please','source-gate','verify-ci','verify','build-binaries','upload-assets','publish-release'):
    if job not in rel_jobs: fail('release-shape',f'{job} is missing')
def needset(job):
    value=(rel_jobs.get(job) or {}).get('needs',[]); return {value} if isinstance(value,str) else set(map(str,value or []))
def runs(job):
    return '\n'.join(str(s.get('run','')) for s in ((rel_jobs.get(job) or {}).get('steps') or []) if isinstance(s,dict))
def ci_runs(job):
    spec=ci_jobs.get(job); steps=spec.get('steps') if isinstance(spec,dict) else None
    return '\n'.join(str(s.get('run','')) for s in (steps or []) if isinstance(s,dict))
# make check, or one of the two parts CI runs it in (check-ci-main, check-ci-long).
make_check_re=re.compile(r'(?:^|[\s;&|])make\s+(?:--no-print-directory\s+)?(check|check-ci-main|check-ci-long)(?=$|[\s;&|])',re.M)
def make_checks(text): return {m.group(1) for m in make_check_re.finditer(text)}
if 'release-please' not in needset('source-gate'): fail('release-gate','source-gate must need release-please')
if 'scripts/check-workspace-versions.sh' not in runs('source-gate'): fail('release-gate','source-gate does not run the first-Cargo version gate')
if 'release-please' not in needset('verify-ci'): fail('release-gate','verify-ci must need release-please')
verify_ci_steps=[s for s in ((rel_jobs.get('verify-ci') or {}).get('steps') or []) if isinstance(s,dict)]
exact_ci=[s for s in verify_ci_steps if 'inputs.ci_run_id' not in str(s) and 'event=push' in str(s.get('run',''))]
if len(exact_ci)!=1: fail('release-gate',f'verify-ci needs one exact-SHA push-run wait step, found {len(exact_ci)}')
else:
    verify_ci_body=str(exact_ci[0].get('run',''))
    if 'select(.name == "CI Success")' not in verify_ci_body or 'conclusion' not in verify_ci_body or '= success' not in verify_ci_body:
        fail('release-gate','verify-ci does not require exact-SHA CI Success')
    if str(exact_ci[0].get('if','')).strip() not in ('',"steps.pr_ci.outputs.accepted != 'true'"):
        fail('release-gate',f"the exact-SHA wait step is skipped by {exact_ci[0].get('if')!r}")
for step in verify_ci_steps:
    if 'inputs.ci_run_id' in str(step) and "github.event_name == 'workflow_dispatch'" not in str(step.get('if','')):
        fail('release-gate',f"verify-ci step {step.get('name')!r} reads inputs.ci_run_id outside workflow_dispatch")
verify_ci_job=rel_jobs.get('verify-ci') or {}
if (verify_ci_job.get('permissions') or {}).get('pull-requests')!='read': fail('release-gate','verify-ci lacks pull-requests: read for the PR-CI step')
if str((verify_ci_job.get('outputs') or {}).get('pr_ci_accepted','')).replace(' ','')!='${{steps.pr_ci.outputs.accepted}}':
    fail('release-gate','verify-ci does not expose pr_ci_accepted from the pr_ci step')
if 'verify-ci' not in needset('publish-release'): fail('release-gate','publish-release must need verify-ci')
publish_steps=[s for s in ((rel_jobs.get('publish-release') or {}).get('steps') or []) if isinstance(s,dict)]
recheck=[i for i,s in enumerate(publish_steps) if str(s.get('if','')).strip()=="needs.verify-ci.outputs.pr_ci_accepted == 'true'"]
publish=[i for i,s in enumerate(publish_steps) if '--publish' in str(s.get('run',''))]
if len(recheck)!=1 or not publish or recheck[0]>publish[0]:
    fail('release-gate','publish-release does not re-check exact-SHA CI before publishing after the PR-CI fallback')
else:
    recheck_body=str(publish_steps[recheck[0]].get('run',''))
    if 'event=push' not in recheck_body or 'select(.name == "CI Success")' not in recheck_body or '= success' not in recheck_body:
        fail('release-gate','the publish-time re-check does not require CI Success of the exact-SHA push run')
if not {'release-please','source-gate'} <= needset('verify'): fail('release-gate','verify must need release-please and source-gate')
if 'check' not in make_checks(runs('verify')): fail('release-gate','verify does not run the complete local gate')
# The CI test split: a job that runs one part of a scope's tests needs a job
# CI Success requires that runs the other part, or CI drops those tests.
split={}
for job in sorted(ci_jobs):
    text=ci_runs(job)
    for target in make_checks(text):
        if target!='check': split.setdefault('make check',{}).setdefault(target[len('check-ci-'):],set()).add(job)
    for m in re.finditer(r'ci-test-split\.sh\s+(?:run|print)\s+(main|long)\b([^\n>|;&]*)',text):
        split.setdefault('ci-test-split.sh '+' '.join(m.group(2).split()),{}).setdefault(m.group(1),set()).add(job)
for scope,parts in sorted(split.items()):
    for part in ('main','long'):
        if part not in parts: fail('ci-split',f'{scope}: no ci.yml job runs the {part} part, so CI drops its tests')
        for job in sorted(parts.get(part,())):
            if job not in actual: fail('ci-split',f'{scope}: job {job} runs the {part} part but CI Success does not need it')
if not {'release-please','source-gate'} <= needset('build-binaries'): fail('release-gate','build-binaries bypasses source-gate')
if not {'release-please','source-gate','verify-ci','verify','build-binaries'} <= needset('upload-assets'): fail('release-gate','upload-assets bypasses a required predecessor')
if not {'release-please','upload-assets'} <= needset('publish-release'): fail('release-gate','publish-release must need upload-assets')
if '--verify-only' not in runs('upload-assets') or '--exact' not in runs('upload-assets'): fail('release-gate','upload-assets lacks exact remote verification')
if '--publish' not in runs('publish-release') or '--exact' not in runs('publish-release'): fail('release-gate','terminal publish lacks exact remote re-verification')
# Release wait: the exact-SHA wait must cover CI's slowest required chain, the
# longest needs path of job limits ending at ci-success (an unset limit counts as
# GitHub's default 360), and each enclosing job limit must cover its own work.
limits={}
def minutes(where,jobs,job):
    if (where,job) not in limits:
        spec=jobs.get(job); value=spec.get('timeout-minutes',360) if isinstance(spec,dict) else 360
        ok=not isinstance(value,bool) and re.fullmatch(r'[0-9]+',str(value)) is not None
        if not ok: fail('release-wait',f'{where} job {job} has timeout-minutes {value!r}, not a whole number')
        limits[(where,job)]=int(value) if ok else 360
    return limits[(where,job)]
chains={}
def chain(job,path=()):
    if job in path: die(f'ci.yml needs form a cycle through {job}')
    if not isinstance(ci_jobs.get(job),dict): die(f'ci.yml needs the undefined job {job}')
    if job not in chains:
        deps=ci_jobs[job].get('needs') or []; deps=[deps] if isinstance(deps,str) else deps
        own=minutes('ci.yml',ci_jobs,job); longest=max((chain(str(d),path+(job,)) for d in deps),default=(0,()))
        chains[job]=(longest[0]+own,longest[1]+(f'{job} {own}',))
    return chains[job]
chain_total,chain_jobs=chain('ci-success'); chain_text=' + '.join(chain_jobs)+f' = {chain_total}'
wait=verify_ci_limit=None
if len(exact_ci)==1:
    raw=(exact_ci[0].get('env') or {}).get('CI_WAIT_MINUTES'); wait_body=str(exact_ci[0].get('run',''))
    if isinstance(raw,bool) or not re.fullmatch(r'[1-9][0-9]*',str(raw)):
        fail('release-wait',f"the exact-SHA wait step needs CI_WAIT_MINUTES, whole minutes covering CI's slowest required chain ({chain_text}), got {raw!r}")
    else:
        wait=int(raw); verify_ci_limit=minutes('release.yml',rel_jobs,'verify-ci')
        if wait<chain_total: fail('release-wait',f"CI_WAIT_MINUTES={wait} is shorter than CI's slowest required chain ({chain_text})")
        if verify_ci_limit<wait+15: fail('release-wait',f'verify-ci timeout-minutes {verify_ci_limit} is under CI_WAIT_MINUTES + 15 = {wait+15}')
    if re.search(r'\bseq\b',wait_body): fail('release-wait','the exact-SHA wait step polls a fixed seq count instead of within CI_WAIT_MINUTES')
# verify runs the whole make check in one job; CI may run it whole or in parts
# (check-ci-main, check-ci-long) in parallel jobs, so verify needs the limit of
# a whole run and at least the sum of the parts' limits.
by_target={}
for j in sorted(ci_jobs):
    for t in make_checks(ci_runs(j)): by_target.setdefault(t,{})[j]=minutes('ci.yml',ci_jobs,j)
verify_limit=minutes('release.yml',rel_jobs,'verify')
make_check_terms=[]
if 'check' in by_target:
    j=max(by_target['check'],key=lambda k:(by_target['check'][k],k)); make_check_terms.append([(j,by_target['check'][j])])
parts=[t for t in ('check-ci-main','check-ci-long') if t in by_target]
if parts:
    make_check_terms.append([max(by_target[t].items(),key=lambda kv:(kv[1],kv[0])) for t in parts])
make_check_need=max((sum(m for _,m in term) for term in make_check_terms),default=0)
make_check_text=' or '.join(' + '.join(f'{j} {m}' for j,m in term)+(f' = {sum(m for _,m in term)}' if len(term)>1 else '') for term in make_check_terms)
if not make_check_terms: fail('release-wait','no ci.yml job runs make check or a part of it for the release verify limit to match')
elif verify_limit<make_check_need:
    fail('release-wait',f'verify timeout-minutes {verify_limit} is shorter than make check in sequence ({make_check_text})')
if failures:
    for area,msg in failures: print(f'check-ci-gate: MISMATCH [{area}]: {msg}',file=sys.stderr)
    print(f'check-ci-gate: FAIL: {len(failures)} problem(s)',file=sys.stderr); raise SystemExit(1)
print('check-ci-gate: structure OK')
print('  required jobs      : '+', '.join(actual))
print('  excluded            : coverage (informational)')
print('  release topology    : source-gate + exact-SHA CI -> verify/build -> upload -> exact publish')
print(f'  release wait        : CI_WAIT_MINUTES {wait} >= {chain_text}; verify-ci {verify_ci_limit} >= {wait} + 15; verify {verify_limit} >= make check {make_check_text}')
for scope,parts in sorted(split.items()):
    print(f'  test split          : {scope}: main in '+', '.join(sorted(parts['main']))+'; long in '+', '.join(sorted(parts['long'])))
PY
required=()
while IFS= read -r job || [ -n "$job" ]; do required+=("$job"); done <"$jobs_out"
needs_json() {
  local base=$1 override=${2:-} value=${3:-} out='{}' job result
  for job in "${required[@]}"; do
    result=$base; [ -n "$override" ] && [ "$job" = "$override" ] && result=$value
    out=$(jq -cn --argjson acc "$out" --arg k "$job" --arg v "$result" '$acc + {($k): {result: $v}}')
  done
  printf '%s' "$out"
}
run_case() {
  local label=$1 want=$2 payload=$3 rc
  set +e; NEEDS_JSON="$payload" bash "$body" >"$work/out" 2>&1; rc=$?; set -e
  if { [ "$want" = zero ] && [ "$rc" -ne 0 ]; } || { [ "$want" = nonzero ] && [ "$rc" -eq 0 ]; }; then
    echo "check-ci-gate: truth-table failure: $label (exit $rc)" >&2; cat "$work/out" >&2; return 1
  fi
  printf '  %-42s exit %s OK\n' "$label" "$rc"
}
run_case 'all success' zero "$(needs_json success)"
first=${required[0]}
for value in failure cancelled skipped neutral timed_out unknown ''; do
  run_case "$first = ${value:-<empty>}" nonzero "$(needs_json success "$first" "$value")"
done
for job in "${required[@]}"; do run_case "$job = cancelled" nonzero "$(needs_json success "$job" cancelled)"; done
run_case 'empty context' nonzero ''
run_case 'empty object' nonzero '{}'
run_case 'malformed context' nonzero 'not-json'
run_case 'missing result key' nonzero '{"x":{}}'
echo 'check-ci-gate: OK (only all-success exits zero)'

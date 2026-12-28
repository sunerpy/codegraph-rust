#!/usr/bin/env bash
set -euo pipefail
root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
gate="$root/scripts/check-ci-gate.sh"
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
pass=0; fail=0
fixture() {
  local name=$1
  local dir="$work/$name"
  mkdir -p "$dir/.github/workflows"
  cp "$root/.github/workflows/ci.yml" "$dir/.github/workflows/ci.yml"
  cp "$root/.github/workflows/release.yml" "$dir/.github/workflows/release.yml"
  cp "$root/codecov.yml" "$dir/codecov.yml"
  printf '%s' "$dir"
}
mutate() {
  CG_FILE=$1 CG_OLD=$2 CG_NEW=$3 python3 - <<'PY'
import os
p=os.environ['CG_FILE']; old=os.environ['CG_OLD']; new=os.environ['CG_NEW']
s=open(p,encoding='utf-8').read()
if old not in s: raise SystemExit(f'mutation anchor missing: {old!r}')
open(p,'w',encoding='utf-8').write(s.replace(old,new,1))
PY
}
run() { set +e; bash "$gate" "$2" >"$work/$1.out" 2>"$work/$1.err"; rc=$?; set -e; }
expect() {
  local name=$1 want=$2 regex=$3 ok=1
  [ "$want" != zero ] || [ "$rc" -eq 0 ] || ok=0
  [ "$want" != nonzero ] || [ "$rc" -ne 0 ] || ok=0
  grep -Eq -- "$regex" "$work/$name.out" "$work/$name.err" || ok=0
  if [ "$ok" -eq 1 ]; then echo "PASS: $name"; pass=$((pass+1));
  else echo "FAIL: $name (exit $rc)" >&2; cat "$work/$name.out" "$work/$name.err" >&2; fail=$((fail+1)); fi
}

run A_repository "$root"; expect A_repository zero 'only all-success exits zero'
B=$(fixture B_pristine); run B_pristine "$B"; expect B_pristine zero 'release topology'
C=$(fixture C_needs); mutate "$C/.github/workflows/ci.yml" $'      - windows-test\n      - windows-test-long\n' $'      - windows-test-long\n'; run C_needs "$C"; expect C_needs nonzero 'MISMATCH \[gate-needs\]'
D=$(fixture D_always); mutate "$D/.github/workflows/ci.yml" '    if: always()' '    if: success()'; run D_always "$D"; expect D_always nonzero 'MISMATCH \[gate-always\]'
E=$(fixture E_new_job); mutate "$E/.github/workflows/ci.yml" '  ci-success:' $'  fuzz:\n    name: Fuzz\n    runs-on: ubuntu-24.04\n    steps:\n      - run: echo fuzz\n\n  ci-success:'; run E_new_job "$E"; expect E_new_job nonzero 'fuzz'
F=$(fixture F_coverage); mutate "$F/codecov.yml" '        informational: true' '        informational: false'; run F_coverage "$F"; expect F_coverage nonzero 'MISMATCH \[coverage\]'
G=$(fixture G_source); mutate "$G/.github/workflows/release.yml" '        run: bash scripts/check-workspace-versions.sh' '        run: echo skipped'; run G_source "$G"; expect G_source nonzero 'first-Cargo version gate'
H=$(fixture H_verify); mutate "$H/.github/workflows/release.yml" '    needs: [release-please, source-gate]' '    needs: release-please'; run H_verify "$H"; expect H_verify nonzero 'verify must need release-please and source-gate'
I=$(fixture I_upload); mutate "$I/.github/workflows/release.yml" '    needs: [release-please, source-gate, verify-ci, verify, build-binaries]' '    needs: [release-please, source-gate, verify, build-binaries]'; run I_upload "$I"; expect I_upload nonzero 'upload-assets bypasses'
J=$(fixture J_exact_ci); mutate "$J/.github/workflows/release.yml" 'select(.name == "CI Success")] | last // {}' 'select(.name == "CI Maybe")] | last // {}'; run J_exact_ci "$J"; expect J_exact_ci nonzero 'verify-ci does not require exact-SHA CI Success'
K=$(fixture K_yaml); mutate "$K/.github/workflows/ci.yml" 'jobs:' 'jobs: [bad]\nignored:'; run K_yaml "$K"; expect K_yaml nonzero 'check-ci-gate: ERROR'
L=$(fixture L_pr_ci_on_push); mutate "$L/.github/workflows/release.yml" "if: github.event_name == 'workflow_dispatch' && inputs.ci_run_id != ''" "if: inputs.ci_run_id != ''"; run L_pr_ci_on_push "$L"; expect L_pr_ci_on_push nonzero 'reads inputs.ci_run_id outside workflow_dispatch'
M=$(fixture M_exact_skipped); mutate "$M/.github/workflows/release.yml" "if: steps.pr_ci.outputs.accepted != 'true'" "if: steps.pr_ci.outputs.accepted != 'false'"; run M_exact_skipped "$M"; expect M_exact_skipped nonzero 'exact-SHA wait step is skipped'
N=$(fixture N_pr_read); mutate "$N/.github/workflows/release.yml" $'      # commits/<sha>/pulls in the dispatch-only PR-CI step.\n      pull-requests: read\n' ''; run N_pr_read "$N"; expect N_pr_read nonzero 'lacks pull-requests: read'
O=$(fixture O_no_recheck); mutate "$O/.github/workflows/release.yml" "if: needs.verify-ci.outputs.pr_ci_accepted == 'true'" 'if: false'; run O_no_recheck "$O"; expect O_no_recheck nonzero 'does not re-check exact-SHA CI before publishing'
P=$(fixture P_publish_needs); mutate "$P/.github/workflows/release.yml" '    needs: [release-please, verify-ci, upload-assets]' '    needs: [release-please, upload-assets]'; run P_publish_needs "$P"; expect P_publish_needs nonzero 'publish-release must need verify-ci'
Q=$(fixture Q_wait_budget); mutate "$Q/.github/workflows/release.yml" '          CI_WAIT_MINUTES: "90"' '          CI_WAIT_MINUTES: "60"'; run Q_wait_budget "$Q"; expect Q_wait_budget nonzero 'MISMATCH \[release-wait\]: CI_WAIT_MINUTES=60 is shorter than .*windows-test(-long)? 60 \+ ci-success 5 = 75\)'
R=$(fixture R_windows_limit); mutate "$R/.github/workflows/ci.yml" '    timeout-minutes: 60' '    timeout-minutes: 100'; run R_windows_limit "$R"; expect R_windows_limit nonzero 'MISMATCH \[release-wait\]: CI_WAIT_MINUTES=90 is shorter than .*windows-test 100 \+ ci-success 5 = 115\)'
S=$(fixture S_verify_ci_limit); mutate "$S/.github/workflows/release.yml" '    timeout-minutes: 110' '    timeout-minutes: 35'; run S_verify_ci_limit "$S"; expect S_verify_ci_limit nonzero 'MISMATCH \[release-wait\]: verify-ci timeout-minutes 35 is under CI_WAIT_MINUTES \+ 15 = 105'
T=$(fixture T_verify_limit); mutate "$T/.github/workflows/release.yml" $'    # of theirs (45 + 45).\n    timeout-minutes: 90' $'    # of theirs (45 + 45).\n    timeout-minutes: 89'; run T_verify_limit "$T"; expect T_verify_limit nonzero 'MISMATCH \[release-wait\]: verify timeout-minutes 89 is shorter than make check in sequence \(linux 45 \+ linux-long 45 = 90\)'
T2=$(fixture T2_long_limit); mutate "$T2/.github/workflows/ci.yml" $'    name: Linux Long Tests\n    needs: workspace-version\n    runs-on: ubuntu-24.04\n    timeout-minutes: 45' $'    name: Linux Long Tests\n    needs: workspace-version\n    runs-on: ubuntu-24.04\n    timeout-minutes: 50'; run T2_long_limit "$T2"; expect T2_long_limit nonzero 'MISMATCH \[release-wait\]: verify timeout-minutes 90 is shorter than make check in sequence \(linux 45 \+ linux-long 50 = 95\)'
R2=$(fixture R2_windows_long_limit); mutate "$R2/.github/workflows/ci.yml" $'    name: Windows Long Tests\n    needs: workspace-version\n    runs-on: windows-2025\n    timeout-minutes: 60' $'    name: Windows Long Tests\n    needs: workspace-version\n    runs-on: windows-2025\n    timeout-minutes: 100'; run R2_windows_long_limit "$R2"; expect R2_windows_long_limit nonzero 'MISMATCH \[release-wait\]: CI_WAIT_MINUTES=90 is shorter than .*windows-test-long 100 \+ ci-success 5 = 115\)'
U=$(fixture U_fixed_polls); mutate "$U/.github/workflows/release.yml" $'          while [ "$polls" -gt 0 ]; do' $'          for _ in $(seq 1 120); do'; run U_fixed_polls "$U"; expect U_fixed_polls nonzero 'MISMATCH \[release-wait\]: the exact-SHA wait step polls a fixed seq count'
V=$(fixture V_verify_part); mutate "$V/.github/workflows/release.yml" $'      - name: Check\n        run: make check\n' $'      - name: Check\n        run: make check-ci-main\n'; run V_verify_part "$V"; expect V_verify_part nonzero 'verify does not run the complete local gate'
W=$(fixture W_linux_long_missing); mutate "$W/.github/workflows/ci.yml" '        run: make check-ci-long' '        run: make test-ci-long'; run W_linux_long_missing "$W"; expect W_linux_long_missing nonzero 'MISMATCH \[ci-split\]: make check: no ci.yml job runs the long part'
X=$(fixture X_windows_long_missing); mutate "$X/.github/workflows/ci.yml" 'ci-test-split.sh print long --workspace --exclude codegraph-bench' 'ci-test-split.sh print main --workspace --exclude codegraph-bench'; run X_windows_long_missing "$X"; expect X_windows_long_missing nonzero 'MISMATCH \[ci-split\]: ci-test-split.sh --workspace --exclude codegraph-bench: no ci.yml job runs the long part'
Y=$(fixture Y_windows_scope_drift); mutate "$Y/.github/workflows/ci.yml" 'ci-test-split.sh print long --workspace --exclude codegraph-bench' 'ci-test-split.sh print long --workspace'; run Y_windows_scope_drift "$Y"; expect Y_windows_scope_drift nonzero 'MISMATCH \[ci-split\]: ci-test-split.sh --workspace: no ci.yml job runs the main part'
Z=$(fixture Z_part_not_required); mutate "$Z/.github/workflows/ci.yml" $'      - linux\n      - linux-long\n' $'      - linux\n'; run Z_part_not_required "$Z"; expect Z_part_not_required nonzero 'MISMATCH \[ci-split\]: make check: job linux-long runs the long part but CI Success does not need it'

echo "ci-gate harness: $pass passed, $fail failed"
[ "$fail" -eq 0 ]

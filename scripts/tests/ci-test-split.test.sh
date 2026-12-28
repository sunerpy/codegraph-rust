#!/usr/bin/env bash
# scripts/ci-test-split.sh against a stand-in cargo that answers cargo metadata
# with a fixture workspace and records every other command, then against the
# real workspace's metadata.
set -euo pipefail
root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
split="$root/scripts/ci-test-split.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
pass=0 fail=0

cat >"$work/cargo" <<'SH'
#!/usr/bin/env bash
if [ "${1:-}" = metadata ]; then
  [ "$*" = "metadata --format-version 1 --no-deps --locked" ] || { echo "unexpected: $*" >&2; exit 97; }
  if [ -n "${FAKE_REAL_CARGO:-}" ]; then exec "$FAKE_REAL_CARGO" "$@"; fi
  exec cat "$FAKE_METADATA"
fi
printf '%s\n' "$*" >>"$FAKE_LOG"
if [ -n "${FAKE_FAIL:-}" ] && [ "$1" = "$FAKE_FAIL" ]; then exit 101; fi
exit 0
SH
chmod +x "$work/cargo"

# Two packages share the test target name "shared"; tools has an example and a
# bench, which cargo test builds or skips but never runs as tests.
cat >"$work/base.json" <<'JSON'
{"workspace_members":["id-cli","id-core","id-tools"],"packages":[
 {"id":"id-cli","name":"codegraph-rs","targets":[
  {"kind":["bin"],"name":"codegraph","test":true,"doctest":false,"required-features":[]},
  {"kind":["test"],"name":"sync_convergence","test":true,"doctest":false},
  {"kind":["test"],"name":"probes","test":true,"doctest":false},
  {"kind":["test"],"name":"cli_commands","test":true,"doctest":false},
  {"kind":["test"],"name":"shared","test":true,"doctest":false}]},
 {"id":"id-core","name":"codegraph-core","targets":[
  {"kind":["lib"],"name":"codegraph_core","test":true,"doctest":true},
  {"kind":["custom-build"],"name":"build-script-build","test":false,"doctest":false},
  {"kind":["test"],"name":"shared","test":true,"doctest":false},
  {"kind":["test"],"name":"api","test":true,"doctest":false}]},
 {"id":"id-tools","name":"codegraph-bench","targets":[
  {"kind":["lib"],"name":"codegraph_bench","test":true,"doctest":true},
  {"kind":["bin"],"name":"bench","test":true,"doctest":false},
  {"kind":["bench"],"name":"micro","test":false,"doctest":false},
  {"kind":["example"],"name":"abi_smoke","test":false,"doctest":false},
  {"kind":["test"],"name":"equivalence","test":true,"doctest":false}]}]}
JSON

variant() { # name jq-filter: a fixture derived from base.json
  jq "$2" "$work/base.json" >"$work/$1.json"
  printf '%s' "$work/$1.json"
}
# case name metadata want(zero|nonzero) regex [ci-test-split.sh args...]
case_() {
  local name=$1 metadata=$2 want=$3 regex=$4 rc ok=1
  shift 4
  : >"$work/$name.log"
  set +e
  CARGO="$work/cargo" FAKE_METADATA="$metadata" FAKE_LOG="$work/$name.log" \
    bash "$split" "$@" >"$work/$name.out" 2>"$work/$name.err"
  rc=$?
  set -e
  [ "$want" != zero ] || [ "$rc" -eq 0 ] || ok=0
  [ "$want" != nonzero ] || [ "$rc" -ne 0 ] || ok=0
  grep -Eq -- "$regex" "$work/$name.out" "$work/$name.err" || ok=0
  if [ "$ok" -eq 1 ]; then
    echo "PASS: $name"
    pass=$((pass + 1))
  else
    echo "FAIL: $name (exit $rc)" >&2
    cat "$work/$name.out" "$work/$name.err" >&2
    fail=$((fail + 1))
  fi
}
same() { # name expected-file actual-file
  if cmp -s "$2" "$3"; then
    echo "PASS: $1"
    pass=$((pass + 1))
  else
    echo "FAIL: $1" >&2
    diff "$2" "$3" >&2 || true
    fail=$((fail + 1))
  fi
}

base="$work/base.json"
case_ A_main "$base" zero '' print main --workspace
printf '%s\n' \
  'test --workspace --locked --lib --bins --test api --test cli_commands --test equivalence --test shared' \
  'test --workspace --locked --doc' \
  'build --workspace --locked --profile test --examples' >"$work/A.want"
same A_main_commands "$work/A.want" "$work/A_main.out"

case_ B_long "$base" zero '' print long --workspace
printf '%s\n' 'test --workspace --locked --test sync_convergence --test probes' >"$work/B.want"
same B_long_commands "$work/B.want" "$work/B_long.out"

# Windows' scope: the excluded package's tests, bin, doc tests and example go.
case_ C_exclude "$base" zero '' print main --workspace --exclude codegraph-bench
printf '%s\n' \
  'test --workspace --exclude codegraph-bench --locked --lib --bins --test api --test cli_commands --test shared' \
  'test --workspace --exclude codegraph-bench --locked --doc' >"$work/C.want"
same C_exclude_commands "$work/C.want" "$work/C_exclude.out"
case_ C_exclude_long "$base" zero '' print long --workspace --exclude codegraph-bench
printf '%s\n' 'test --workspace --exclude codegraph-bench --locked --test sync_convergence --test probes' >"$work/C2.want"
same C_exclude_long_commands "$work/C2.want" "$work/C_exclude_long.out"

# A test target added later joins the main part with no edit to the script.
D=$(variant D '.packages[0].targets += [{"kind":["test"],"name":"zz_new","test":true,"doctest":false}]')
case_ D_new_target "$D" zero '--test shared --test zz_new$' print main --workspace

# run executes the printed commands in order and passes test arguments to cargo test only.
case_ E_run "$base" zero '^\+ .*cargo build ' run main --workspace -- --list --format terse
sed 's/^test .*/& -- --list --format terse/' "$work/A.want" >"$work/E.want"
same E_run_commands "$work/E.want" "$work/E_run.log"
case_ E_run_long "$base" zero '' run long --workspace
same E_run_long_commands "$work/B.want" "$work/E_run_long.log"

# The first failing command stops the part with its status.
: >"$work/F_fail.log"
set +e
CARGO="$work/cargo" FAKE_METADATA="$base" FAKE_LOG="$work/F_fail.log" FAKE_FAIL=test \
  bash "$split" run main --workspace >/dev/null 2>&1
rc=$?
set -e
if [ "$rc" -eq 101 ] && [ "$(wc -l <"$work/F_fail.log" | tr -d ' ')" = 1 ]; then
  echo "PASS: F_first_failure_stops"
  pass=$((pass + 1))
else
  echo "FAIL: F_first_failure_stops (exit $rc, $(wc -l <"$work/F_fail.log") commands)" >&2
  fail=$((fail + 1))
fi

# Fail closed on what the split does not replicate or cannot find.
G=$(variant G 'del(.packages[0].targets[] | select(.name == "probes"))')
case_ G_long_missing "$G" nonzero 'codegraph-rs has no test target probes' print main --workspace
H=$(variant H '.packages[1].targets += [{"kind":["test"],"name":"probes","test":true,"doctest":false}]')
case_ H_long_name_elsewhere "$H" nonzero 'codegraph-core also has a test target probes' print long --workspace
case_ H_long_name_excluded "$H" zero '' print long --workspace --exclude codegraph-core
I=$(variant I '(.packages[1].targets[] | select(.name == "api") | .test) = false')
case_ I_test_false "$I" nonzero 'test target api sets test = false' print main --workspace
J=$(variant J '(.packages[2].targets[] | select(.name == "abi_smoke") | .test) = true')
case_ J_example_tested "$J" nonzero 'example target abi_smoke sets test = true' print main --workspace
K=$(variant K '(.packages[1].targets[] | select(.name == "api") | ."required-features") = ["x"]')
case_ K_required_features "$K" nonzero 'api has required-features' print main --workspace
L=$(variant L '(.packages[1].targets[] | select(.name == "codegraph_core") | .kind) = ["proc-macro"]')
case_ L_unknown_kind "$L" nonzero 'has kind proc-macro' print main --workspace
M=$(variant M '(.packages[1].targets[] | select(.name == "api") | .name) = "a pi"')
case_ M_unsafe_name "$M" nonzero 'name the commands cannot carry' print main --workspace
case_ N_no_workspace "$base" nonzero 'must start from --workspace' print main
case_ N_unknown_exclude "$base" nonzero '--exclude nope names no workspace package' print main --workspace --exclude nope
case_ N_excludes_long_package "$base" nonzero 'excludes codegraph-rs' print main --workspace --exclude codegraph-rs
case_ N_bad_part "$base" nonzero 'usage:' print other --workspace
case_ N_bad_flag "$base" nonzero 'usage:' print main --workspace -p codegraph-rs
case_ N_print_args "$base" nonzero 'print takes no test arguments' print main --workspace -- --list
case_ N_bad_metadata "$work/missing.json" nonzero 'cargo metadata failed' print main --workspace

# The real workspace: main and long partition its test targets in both CI scopes.
real_cargo=$(command -v cargo) || {
  echo "FAIL: cargo is required for the real-workspace case" >&2
  exit 1
}
(cd "$root" && "$real_cargo" metadata --format-version 1 --no-deps --locked) >"$work/real.json"
for scope in workspace exclude; do
  args=(--workspace)
  [ "$scope" = workspace ] || args=(--workspace --exclude codegraph-bench)
  jq -r --arg skip "$([ "$scope" = workspace ] || echo codegraph-bench)" '
    .workspace_members as $m | .packages[] | select(.id as $i | $m | index($i))
    | select(.name != $skip) | .targets[] | select(.kind == ["test"]) | .name' "$work/real.json" \
    | tr -d '\r' | LC_ALL=C sort -u >"$work/real-$scope.want"
  for part in main long; do
    (cd "$root" && CARGO="$work/cargo" FAKE_REAL_CARGO="$real_cargo" FAKE_LOG=/dev/null \
      bash "$split" print "$part" "${args[@]}") >"$work/real-$scope-$part.out"
    sed -n 1p "$work/real-$scope-$part.out" | tr ' ' '\n' \
      | awk 'p { print; p=0 } $0 == "--test" { p=1 }' >"$work/real-$scope-$part.got"
  done
  LC_ALL=C sort "$work/real-$scope-main.got" "$work/real-$scope-long.got" >"$work/real-$scope.got"
  same "R_real_partition_$scope" "$work/real-$scope.want" "$work/real-$scope.got"
  printf '%s\n' probes sync_convergence >"$work/real-long.want"
  LC_ALL=C sort "$work/real-$scope-long.got" >"$work/real-$scope-long.sorted"
  same "R_real_long_$scope" "$work/real-long.want" "$work/real-$scope-long.sorted"
done

echo "ci-test-split harness: $pass passed, $fail failed"
[ "$fail" -eq 0 ]

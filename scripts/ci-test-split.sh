#!/usr/bin/env bash
# Split `cargo test <scope>` in two parts for CI's parallel jobs: make
# check-ci-main and check-ci-long on Linux, the two Windows test jobs in ci.yml.
#   long  the test targets named in LONG_TESTS, codegraph-rs's two longest
#   main  everything else `cargo test` runs without target options: the unit
#         tests of every lib and bin, every other test target, the doc tests,
#         and the examples, which `cargo test` builds but does not run
# Together the parts run exactly what `cargo test <scope>` runs. Both keep its
# package selection, so Cargo resolves the same features and builds the same
# binaries. The targets come from cargo metadata, so a new test target joins
# main without an edit here.
#
# Usage: ci-test-split.sh run|print main|long --workspace [--exclude PKG]... [-- TEST-ARGS...]
#   run    run the part's cargo commands in order, stopping at the first failure;
#          TEST-ARGS go to each `cargo test` after `--`
#   print  print the commands one per line, without the leading `cargo`
# CARGO names the cargo binary (default: cargo).
set -euo pipefail

LONG_PACKAGE=codegraph-rs
LONG_TESTS="sync_convergence probes"

usage() {
  echo "usage: ci-test-split.sh run|print main|long --workspace [--exclude PKG]... [-- TEST-ARGS...]" >&2
  exit 2
}
die() {
  echo "ci-test-split: $*" >&2
  exit 1
}

[ "$#" -ge 2 ] || usage
action=$1 part=$2
shift 2
case "$action" in run | print) ;; *) usage ;; esac
case "$part" in main | long) ;; *) usage ;; esac

safe='^[A-Za-z0-9_-]+$'
scope="" excluded=" " workspace=0
test_args=() test_arg_count=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --workspace) workspace=1 ;;
    --exclude)
      [ "$#" -ge 2 ] || usage
      [[ $2 =~ $safe ]] || die "unsupported package name '$2'"
      scope="$scope --exclude $2" excluded="$excluded$2 "
      shift
      ;;
    --)
      [ "$action" = run ] || die "print takes no test arguments"
      shift
      test_args=("$@") test_arg_count=$#
      break
      ;;
    *) usage ;;
  esac
  shift
done
[ "$workspace" -eq 1 ] || die "the scope must start from --workspace, as cargo test's does"
scope="--workspace$scope"

CARGO=${CARGO:-cargo}
metadata=$("$CARGO" metadata --format-version 1 --no-deps --locked) || die "cargo metadata failed"
# One row per workspace target: package, kinds, name, test, doctest,
# required-features count. jq on Windows ends its lines with CR.
rows=$(printf '%s' "$metadata" | jq -r '
  .workspace_members as $members
  | .packages[] | select(.id as $id | $members | index($id)) | .name as $package
  | .targets[]
  | [$package, (.kind | join(",")), .name, (.test | tostring), (.doctest | tostring),
     ((.["required-features"] // []) | length | tostring)]
  | @tsv') || die "cannot read cargo metadata"
rows=$(printf '%s\n' "$rows" | tr -d '\r')

packages=" " main_tests="" long_found=" " has_lib=0 has_doc=0 has_bin=0 has_example=0
while IFS=$'\t' read -r package kinds name tested doctested required; do
  [ -n "$package" ] || continue
  case "$packages" in *" $package "*) ;; *) packages="$packages$package " ;; esac
  case "$excluded" in *" $package "*) continue ;; esac
  [[ $name =~ $safe ]] || die "$package target '$name' has a name the commands cannot carry"
  [ "$required" = 0 ] || die "$package target $name has required-features, which this split does not replicate"
  case "$kinds" in
    lib | bin | test)
      [ "$tested" = true ] || die "$package $kinds target $name sets test = false, which this split does not replicate"
      ;;
    example | bench)
      [ "$tested" = false ] || die "$package $kinds target $name sets test = true, which this split does not replicate"
      ;;
    custom-build) ;;
    *) die "$package target $name has kind $kinds, which this split does not replicate" ;;
  esac
  case "$kinds" in
    lib)
      has_lib=1
      if [ "$doctested" = true ]; then has_doc=1; fi
      ;;
    bin) has_bin=1 ;;
    example) has_example=1 ;;
    test)
      long=0
      for wanted in $LONG_TESTS; do
        if [ "$name" = "$wanted" ]; then long=1; fi
      done
      if [ "$long" -eq 1 ]; then
        [ "$package" = "$LONG_PACKAGE" ] || die "$package also has a test target $name; the long part selects test targets by name"
        long_found="$long_found$name "
      else
        main_tests="$main_tests$name"$'\n'
      fi
      ;;
  esac
done <<EOF
$rows
EOF

for name in $excluded; do
  case "$packages" in *" $name "*) ;; *) die "--exclude $name names no workspace package" ;; esac
done
case "$excluded" in *" $LONG_PACKAGE "*) die "the scope excludes $LONG_PACKAGE, whose test targets the long part runs" ;; esac
for wanted in $LONG_TESTS; do
  case "$long_found" in *" $wanted "*) ;; *) die "$LONG_PACKAGE has no test target $wanted" ;; esac
done

commands=()
if [ "$part" = long ]; then
  line="test $scope --locked"
  for wanted in $LONG_TESTS; do line="$line --test $wanted"; done
  commands+=("$line")
else
  # Two packages can share a test target name; one --test selects both.
  line="test $scope --locked"
  [ "$has_lib" -eq 0 ] || line="$line --lib"
  [ "$has_bin" -eq 0 ] || line="$line --bins"
  for name in $(printf '%s' "$main_tests" | LC_ALL=C sort -u); do line="$line --test $name"; done
  commands+=("$line")
  # cargo test cannot mix --doc with other target options.
  [ "$has_doc" -eq 0 ] || commands+=("test $scope --locked --doc")
  # Without target options cargo test builds the examples in the test
  # profile, not as tests; this builds the same units.
  [ "$has_example" -eq 0 ] || commands+=("build $scope --locked --profile test --examples")
fi

for line in "${commands[@]}"; do
  if [ "$action" = print ]; then
    printf '%s\n' "$line"
    continue
  fi
  read -r -a argv <<<"$line"
  if [ "${argv[0]}" = test ] && [ "$test_arg_count" -gt 0 ]; then
    argv+=(-- "${test_args[@]}")
  fi
  echo "+ $CARGO ${argv[*]}" >&2
  "$CARGO" "${argv[@]}"
done

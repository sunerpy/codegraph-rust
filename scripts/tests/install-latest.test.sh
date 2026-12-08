#!/usr/bin/env bash
# install.sh resolves "latest" from the github.com releases/latest redirect,
# read without following it, and only then asks the GitHub API, which answers
# 403 after 60 unauthenticated requests an hour per IP. A tag is checked
# before it reaches a URL, both failing ends in a hint to set
# CODEGRAPH_VERSION (not curl's raw 403), and a pinned version asks nothing.
# Every case runs with curl, GNU wget and busybox wget (Alpine's only
# download tool, which has no --max-redirect), and the releases/latest request
# gives up after 15 s with each. All three are local stand-ins answering from
# files, logging the time limit each request was given: no request leaves the
# machine.
set -euo pipefail
root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
installer="$root/scripts/install.sh"
repo=sunerpy/codegraph-rust
version=9.9.9
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
case "$(uname -s)" in Linux) os=unknown-linux-musl ;; Darwin) os=apple-darwin ;; *) exit 2 ;; esac
case "$(uname -m)" in x86_64 | amd64) arch=x86_64 ;; arm64 | aarch64) arch=aarch64 ;; *) exit 2 ;; esac
asset="codegraph-${version}-${arch}-${os}.tar.gz"
if command -v sha256sum >/dev/null 2>&1; then hasher=sha256sum; else hasher=shasum; fi
pass=0
fail=0

# The release as GitHub serves it: <release>/v9.9.9/{asset,SHA256SUMS}. Only
# that tag's directory exists, so a download under any other tag fails.
release="$work/release"
mkdir -p "$release/stage" "$release/v$version"
printf '#!/bin/sh\necho "codegraph %s"\n' "$version" >"$release/stage/codegraph"
chmod +x "$release/stage/codegraph"
tar -czf "$release/v$version/$asset" -C "$release/stage" codegraph
if [ "$hasher" = sha256sum ]; then
  (cd "$release/v$version" && sha256sum "$asset") >"$release/v$version/SHA256SUMS"
else
  (cd "$release/v$version" && shasum -a 256 "$asset") >"$release/v$version/SHA256SUMS"
fi

# What github.com and api.github.com answer, shared by both stand-ins. Sets
# status, location, body and body_file for a request to $req; logs nothing.
cat >"$work/answer.sh" <<'SH'
latest="https://github.com/$CG_REPO/releases/latest"
api="https://api.github.com/repos/$CG_REPO/releases/latest"
downloads="https://github.com/$CG_REPO/releases/download/"
status=404 location= body= body_file=
case $req in
"$latest")
  case $CG_WEB in
  redirect) status=302 location="https://github.com/$CG_REPO/releases/tag/$CG_WEB_TAG" ;;
  nolocation) status=200 body='<html>latest</html>' ;;
  error) status=500 ;;
  esac
  ;;
"$api")
  case $CG_API in
  ok) status=200 body="{\"url\": \"$api\", \"tag_name\": \"$CG_API_TAG\", \"name\": \"$CG_API_TAG\"}" ;;
  limited) status=403 body='{"message": "API rate limit exceeded for 127.0.0.1."}' ;;
  esac
  ;;
"$downloads"*)
  file="$CG_RELEASE/${req#"$downloads"}"
  if [ -f "$file" ]; then status=200; body_file=$file; fi
  ;;
https://github.com/*/releases/tag/*) status=200 body='<html>tag page</html>' ;;
esac
SH

# curl: -I is a HEAD, -L follows, -f turns >= 400 into exit 22 (with -S
# printing curl's own error), -o writes the body, -w prints after the transfer,
# and --max-time (-m) is logged with the request as timeout=<seconds>.
cat >"$work/curl" <<'SH'
#!/bin/sh
head=0 follow=0 failing=0 out= fmt= url= timeout=
while [ "$#" -gt 0 ]; do
  case $1 in
  -o) out=$2; shift 2 ;;
  -w) fmt=$2; shift 2 ;;
  -m | --max-time) timeout=$2; shift 2 ;;
  --connect-timeout | -A | --user-agent | -H | --header) shift 2 ;;
  --*) shift ;;
  -*)
    case $1 in *I*) head=1 ;; esac
    case $1 in *L*) follow=1 ;; esac
    case $1 in *f*) failing=1 ;; esac
    shift ;;
  *) url=$1; shift ;;
  esac
done
method=GET; [ "$head" -eq 1 ] && method=HEAD
echo "curl $method $url${timeout:+ timeout=$timeout}" >>"$CG_LOG"
req=$url
. "$CG_ANSWER"
effective=$url redirect=
case $status in
3*)
  if [ "$follow" -eq 1 ]; then
    effective=$location
    echo "curl $method $location" >>"$CG_LOG"
    req=$location
    . "$CG_ANSWER"
  else
    redirect=$location
  fi ;;
esac
if [ "$status" -ge 400 ] && [ "$failing" -eq 1 ]; then
  echo "curl: (22) The requested URL returned error: $status" >&2
  exit 22
fi
emit() {
  if [ "$head" -eq 1 ]; then
    printf 'HTTP/2 %s\r\n' "$status"
    [ -z "$redirect" ] || printf 'location: %s\r\n' "$redirect"
    printf '\r\n'
  elif [ -n "$body_file" ]; then cat "$body_file"
  else printf '%s' "$body"
  fi
}
if [ -n "$out" ]; then emit >"$out"; else emit; fi
if [ -n "$fmt" ]; then
  printf '%s' "$fmt" | sed -e "s|%{redirect_url}|$redirect|g" -e "s|%{url_effective}|$effective|g" -e "s|%{http_code}|$status|g"
fi
exit 0
SH

# wget: --help lists --max-redirect, --spider is a HEAD, -S prints the
# response headers to stderr, a redirect is followed unless --max-redirect=0,
# a 5xx is tried again (as a GET, as GNU wget's spider does) unless
# --tries=1, -O writes the body, -T or --timeout is logged with the request as
# timeout=<seconds>. A failed request prints its error to stderr
# even with -q, so the harness cannot miss a leaked one. Run as busybox
# (CG_WGET_AS=busybox, by the busybox stand-in below) it logs as busybox, and
# its --spider sends a GET, prints no "[following]" line and never retries,
# as busybox 1.36.1 does.
cat >"$work/wget" <<'SH'
#!/bin/sh
as=${CG_WGET_AS:-wget}
spider=0 show=0 maxred=20 tries=20 out= url= timeout=
while [ "$#" -gt 0 ]; do
  case $1 in
  --help)
    echo "GNU Wget 1.21.4, a non-interactive network retriever."
    echo "       --max-redirect              maximum redirections allowed per page"
    exit 0 ;;
  -O | -qO) out=$2; shift 2 ;;
  -S | --server-response) show=1; shift ;;
  --spider) spider=1; shift ;;
  --max-redirect=*) maxred=${1#*=}; shift ;;
  --tries=*) tries=${1#*=}; shift ;;
  --timeout=*) timeout=${1#*=}; shift ;;
  -T | --timeout) timeout=$2; shift 2 ;;
  -U | --user-agent | --header) shift 2 ;;
  -*) shift ;;
  *) url=$1; shift ;;
  esac
done
method=GET; [ "$spider" -eq 1 ] && [ "$as" = wget ] && method=HEAD
echo "$as $method $url${timeout:+ timeout=$timeout}" >>"$CG_LOG"
req=$url
. "$CG_ANSWER"
if [ "$show" -eq 1 ]; then
  echo "  HTTP/1.1 $status" >&2
  [ -z "$location" ] || echo "  Location: $location" >&2
fi
case $status in
3*)
  [ "$as" = busybox ] || echo "Location: $location [following]" >&2
  if [ "$maxred" -eq 0 ]; then
    echo "0 redirections exceeded." >&2
    exit 8
  fi
  echo "$as $method $location" >>"$CG_LOG"
  req=$location
  . "$CG_ANSWER" ;;
esac
if [ "$as" = wget ] && [ "$status" -ge 500 ] && [ "$tries" -ne 1 ]; then
  echo "wget GET $url" >>"$CG_LOG"
fi
if [ "$status" -ge 400 ]; then
  case $status in 403) reason=Forbidden ;; 404) reason='Not Found' ;; *) reason=Error ;; esac
  echo "wget: server returned error: HTTP/1.1 $status $reason" >&2
  exit 8
fi
[ "$spider" -eq 1 ] && exit 0
emit() { if [ -n "$body_file" ]; then cat "$body_file"; else printf '%s' "$body"; fi; }
if [ -z "$out" ] || [ "$out" = - ]; then emit; else emit >"$out"; fi
exit 0
SH

# busybox wget, as busybox 1.36.1 parses its options: --help prints its usage
# to stderr (no --max-redirect in it), and a long option it does not have
# (--max-redirect among them) is refused before any request, with exit 1.
# Anything else goes to the wget stand-in, run as busybox.
cat >"$work/busybox-wget" <<'SH'
#!/bin/sh
usage() {
  echo "BusyBox v1.36.1 multi-call binary."
  echo ""
  echo "Usage: wget [-cqS] [--spider] [-O FILE] [-o LOGFILE] [--header STR]"
  echo "	[--post-data STR | --post-file FILE] [-Y on/off]"
  echo "	[--no-check-certificate] [-P DIR] [-U AGENT] [-T SEC] URL..."
}
for arg in "$@"; do
  case $arg in
  --help) usage >&2; exit 0 ;;
  --spider | --header* | --post-data* | --post-file* | --no-check-certificate | --continue | --quiet) ;;
  --server-response | --output-document* | --output-file* | --directory-prefix* | --proxy*) ;;
  --user-agent* | --timeout* | --tries* | --method*) ;;
  --*)
    echo "wget: unrecognized option '$arg'" >&2
    usage >&2
    exit 1 ;;
  esac
done
CG_WGET_AS=busybox exec "$CG_WGET" "$@"
SH
chmod +x "$work/curl" "$work/wget" "$work/busybox-wget"

make_bin() { # <dir> <command name> <stand-in>
  local dir=$1 tool src
  mkdir -p "$dir"
  for tool in sh tar gzip uname sed head mktemp cut awk tr rm mkdir mv chmod cat "$hasher"; do
    src=$(command -v "$tool")
    ln -s "$src" "$dir/$tool"
  done
  ln -s "$work/$3" "$dir/$2"
}
make_bin "$work/bin-curl" curl curl
make_bin "$work/bin-wget" wget wget
make_bin "$work/bin-busybox" wget busybox-wget

latest_url="https://github.com/$repo/releases/latest"
api_url="https://api.github.com/repos/$repo/releases/latest"
rc=0 name='' out='' err='' log='' dest=''
run() { # <name> <tool> <web> <web tag> <api> <api tag> [pinned version]
  name="$2-$1"
  out="$work/$name.out" err="$work/$name.err" log="$work/$name.log" dest="$work/$name.dest"
  : >"$log"
  mkdir -p "$dest"
  set +e
  env -i PATH="$work/bin-$2" HOME="$work/home" CG_REPO="$repo" CG_RELEASE="$release" \
    CG_ANSWER="$work/answer.sh" CG_WGET="$work/wget" CG_LOG="$log" CG_WEB="$3" CG_WEB_TAG="$4" CG_API="$5" CG_API_TAG="$6" \
    CODEGRAPH_VERSION="${7:-}" CODEGRAPH_INSTALL_DIR="$dest" /bin/sh "$installer" >"$out" 2>"$err"
  rc=$?
  set -e
}
problems=
problem() { problems="$problems; $1"; }
installed() { [ "$rc" -eq 0 ] || problem "exit $rc"; [ -x "$dest/codegraph" ] || problem "codegraph not installed"; }
refused() {
  [ "$rc" -ne 0 ] || problem "exit 0"
  [ ! -e "$dest/codegraph" ] || problem "codegraph installed"
  grep -q -- 'CODEGRAPH_VERSION' "$err" || problem "no CODEGRAPH_VERSION hint on stderr"
  ! grep -Eqi -- '403|forbidden|rate limit' "$err" || problem "raw API error on stderr"
}
asked_first() { # the first request is to releases/latest, and the only one there
  local method=HEAD first
  [ "$tool" != busybox ] || method=GET # busybox's --spider sends a GET
  first=$(head -n 1 "$log")
  [ "${first% timeout=*}" = "$tool $method $latest_url" ] || problem "first request is not a $method of releases/latest"
  [ "$(grep -Fc -- " $latest_url" "$log")" -le 1 ] || problem "releases/latest asked more than once"
}
gives_up_in_15s() { # ...and gives up after 15 s
  case $(head -n 1 "$log") in
  *" $latest_url timeout=15") ;;
  *) problem "releases/latest asked without a 15 s limit" ;;
  esac
}
# The request lines without the time limit the stubs append, for exact matches.
requests() { sed 's/ timeout=[0-9]*$//' "$log"; }
asked_api() { requests | grep -Fqx -- "$tool GET $api_url" || problem "API not asked"; }
not_asked_api() { ! grep -Fq -- "$api_url" "$log" || problem "API asked"; }
not_followed() { # busybox wget has no --max-redirect: it follows the redirect once
  if [ "$tool" = busybox ]; then
    if [ "$(grep -Fc -- '/releases/tag/' "$log")" -ne 1 ] ||
      ! requests | grep -Fqx -- "busybox GET https://github.com/$repo/releases/tag/v$version"; then
      problem "busybox did not follow the redirect exactly once"
    fi
  else
    ! grep -Fq -- '/releases/tag/' "$log" || problem "redirect followed"
  fi
}
no_resolution() { ! grep -Eq -- 'releases/latest' "$log" || problem "latest release requested for a pinned version"; }
downloads() { # <tag or none>
  if [ "$1" = none ]; then
    ! grep -Fq -- '/releases/download/' "$log" || problem "an asset was downloaded"
  else
    requests | grep -Fqx -- "$tool GET https://github.com/$repo/releases/download/$1/$asset" || problem "no $1 asset download"
    other=$(grep -F -- '/releases/download/' "$log" | grep -Fv -- "/releases/download/$1/" || true)
    [ -z "$other" ] || problem "a download outside $1"
  fi
}
verdict() {
  if [ -z "$problems" ]; then
    echo "PASS: $name"
    pass=$((pass + 1))
  else
    echo "FAIL: $name (${problems#; })" >&2
    sed 's/^/  stderr: /' "$err" >&2
    sed 's/^/  request: /' "$log" >&2
    fail=$((fail + 1))
  fi
  problems=
}

for tool in curl wget busybox; do
  # The API is rate-limited; the redirect alone names the release.
  run redirect_with_api_refusing "$tool" redirect "v$version" limited -
  installed; asked_first; gives_up_in_15s; not_followed; not_asked_api; downloads "v$version"; verdict
  # The redirect has no Location: the API answers.
  run no_location_falls_back_to_api "$tool" nolocation - ok "v$version"
  installed; asked_first; gives_up_in_15s; asked_api; downloads "v$version"; verdict
  # The redirect request fails with a 500: the API answers.
  run redirect_error_falls_back_to_api "$tool" error - ok "v$version"
  installed; asked_first; gives_up_in_15s; asked_api; downloads "v$version"; verdict
  # Neither answers: a hint to pin the version, not the API's 403.
  run neither_answers "$tool" error - limited -
  refused; asked_first; gives_up_in_15s; asked_api; downloads none; verdict
  # A pinned version asks neither and installs that tag.
  run pinned_asks_nothing "$tool" error - limited - "v$version"
  installed; no_resolution; downloads "v$version"; verdict
  # A tag that is not a release version never reaches a URL.
  run malformed_tags_are_refused "$tool" redirect 'v1;rm' ok 'v1;rm'
  refused; asked_first; gives_up_in_15s; asked_api; downloads none; verdict
  # Nor is a tag that is a release version only past its start, or only up
  # to its suffix: from the API it stops the install with the hint...
  run api_tag_with_a_path_before_it_is_refused "$tool" error - ok '../v9.9.9'
  refused; asked_first; gives_up_in_15s; asked_api; downloads none; verdict
  run api_tag_with_a_path_in_its_suffix_is_refused "$tool" error - ok 'v9.9.9-a/../b'
  refused; asked_first; gives_up_in_15s; asked_api; downloads none; verdict
  # ...and from the redirect, whose tag stops at / ? # or a space, it counts
  # as no answer.
  run redirect_tag_with_a_bad_start_falls_back_to_api "$tool" redirect 'x;v9.9.9' limited -
  refused; asked_first; gives_up_in_15s; asked_api; downloads none; verdict
  run redirect_tag_with_a_bad_suffix_falls_back_to_api "$tool" redirect 'v9.9.9+a;b' limited -
  refused; asked_first; gives_up_in_15s; asked_api; downloads none; verdict
  # A malformed tag from the redirect is not used; the API's valid one is.
  run malformed_redirect_tag_falls_back_to_api "$tool" redirect 'v9.9.9%2F..' ok "v$version"
  installed; asked_first; gives_up_in_15s; asked_api; downloads "v$version"; verdict
done

echo "latest-release harness: $pass passed, $fail failed"
[ "$fail" -eq 0 ]

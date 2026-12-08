#!/bin/sh
# Install codegraph from a GitHub Release after mandatory SHA-256 verification.
#
# Environment:
#   CODEGRAPH_VERSION      release version, with or without v (default: latest)
#   CODEGRAPH_INSTALL_DIR  destination (default: $HOME/.local/bin)
set -eu

REPO="sunerpy/codegraph-rust"
BIN="codegraph"
SUMS="SHA256SUMS"

err() { printf 'error: %s\n' "$1" >&2; exit 1; }
info() { printf '%s\n' "$1" >&2; }

# redirect_of prints where a redirect points without following it (busybox
# wget follows it once, after printing where it points).
if command -v curl >/dev/null 2>&1; then
	download() { curl -fsSL "$1" -o "$2"; }
	fetch() { curl -fsSL "$1"; }
	redirect_of() { curl -sSI --max-time 15 -o /dev/null -w '%{redirect_url}' "$1"; }
elif command -v wget >/dev/null 2>&1; then
	download() { wget -qO "$2" "$1"; }
	fetch() { wget -qO - "$1"; }
	# busybox wget (Alpine's) has no --max-redirect, and its --help does not
	# list it; GNU wget's does.
	redirect_of() {
		case $(wget --help 2>&1) in
		*--max-redirect*) wget -S --spider --max-redirect=0 --tries=1 --timeout=15 "$1" 2>&1 ;;
		*) wget -S --spider -T 15 "$1" 2>&1 ;;
		esac | sed -n 's/^[[:space:]]*[Ll]ocation:[[:space:]]*//p' | head -1
	}
else
	err "curl or wget is required"
fi
command -v tar >/dev/null 2>&1 || err "tar is required"

if command -v sha256sum >/dev/null 2>&1; then
	sha256_of() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
	sha256_of() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
	err "sha256sum or shasum is required; refusing an unverified install"
fi

case "$(uname -s)" in
Linux) os_part="unknown-linux-musl" ;;
Darwin) os_part="apple-darwin" ;;
MINGW* | MSYS* | CYGWIN*)
	# A Windows POSIX shell (Git Bash, MSYS2, Cygwin): the Windows build is
	# installed by the PowerShell installer.
	info "codegraph: on Windows, open PowerShell and run:"
	info "  irm https://raw.githubusercontent.com/${REPO}/main/scripts/install.ps1 | iex"
	exit 1
	;;
*) err "unsupported OS: $(uname -s) (supported: Linux, Darwin)" ;;
esac
case "$(uname -m)" in
x86_64 | amd64) arch_part="x86_64" ;;
arm64 | aarch64) arch_part="aarch64" ;;
*) err "unsupported architecture: $(uname -m)" ;;
esac

# A tag read from the network becomes part of a URL only if it is a release
# version: vMAJOR.MINOR.PATCH with an optional pre-release or build suffix.
is_release_tag() {
	LC_ALL=C awk 'BEGIN { exit !(ARGV[1] ~ /^v?[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$/) }' "$1"
}

target="${arch_part}-${os_part}"
ext="tar.gz"
if [ -n "${CODEGRAPH_VERSION:-}" ]; then
	version=$(printf '%s' "$CODEGRAPH_VERSION" | sed 's/^v//')
else
	# github.com/<repo>/releases/latest redirects to .../releases/tag/<tag>.
	# The unauthenticated API allows 60 requests an hour per IP and then
	# answers 403, so it is only the fallback.
	info "Resolving latest release..."
	tag=$(redirect_of "https://github.com/${REPO}/releases/latest" 2>/dev/null |
		sed -n 's|.*/releases/tag/\([^/?#[:space:]]*\).*|\1|p' | head -1)
	if ! is_release_tag "$tag"; then
		api="https://api.github.com/repos/${REPO}/releases/latest"
		tag=$(fetch "$api" 2>/dev/null |
			sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -1)
	fi
	is_release_tag "$tag" ||
		err "could not resolve the latest release from GitHub; set CODEGRAPH_VERSION to the version to install and run the installer again"
	version=$(printf '%s' "$tag" | sed 's/^v//')
fi

asset="${BIN}-${version}-${target}.${ext}"
base_url="https://github.com/${REPO}/releases/download/v${version}"
install_dir="${CODEGRAPH_INSTALL_DIR:-$HOME/.local/bin}"
tmp=$(mktemp -d 2>/dev/null || mktemp -d -t codegraph)
trap 'rm -rf "$tmp"' EXIT INT TERM

info "Downloading ${asset}"
download "${base_url}/${asset}" "$tmp/$asset" || err "download failed: ${asset}"
download "${base_url}/${SUMS}" "$tmp/$SUMS" || err "could not download ${SUMS}; refusing an unverified install"

expected=$(tr -d '\r' <"$tmp/$SUMS" | awk -v want="$asset" '
	{ name=$2; sub(/^\*/, "", name); if (name == want) { print $1; exit } }')
[ -n "$expected" ] || err "${SUMS} has no entry for ${asset}; refusing an unverified install"
actual=$(sha256_of "$tmp/$asset")
[ "$actual" = "$expected" ] || err "checksum mismatch for ${asset}; refusing a corrupted or tampered archive"
info "sha256: OK (${actual})"

tar -xzf "$tmp/$asset" -C "$tmp" || err "failed to extract ${asset}"
[ -f "$tmp/$BIN" ] || err "archive did not contain ${BIN}"
mkdir -p "$install_dir"
mv "$tmp/$BIN" "$install_dir/$BIN"
chmod +x "$install_dir/$BIN"
info "Installed ${BIN} to ${install_dir}/${BIN}"
"$install_dir/$BIN" --version
case ":$PATH:" in
*":$install_dir:"*) ;;
*) info "Add ${install_dir} to PATH" ;;
esac

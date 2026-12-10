#!/bin/sh
# Errwise installer — https://github.com/klauslochmann/errwise
#   curl -fsSL https://raw.githubusercontent.com/klauslochmann/errwise/master/install.sh | sh
#
# Downloads the static (musl) binary for this machine from the latest GitHub
# release, verifies its SHA-256 and installs it. No root, no system libraries.
#
# Env: ERRWISE_VERSION    release tag to install (default: latest, e.g. v0.3.0)
#      ERRWISE_INSTALL_DIR  target directory (default: ~/.local/bin)
set -eu

REPO="klauslochmann/errwise"

os=$(uname -s)
arch=$(uname -m)
case "$os" in
  Linux) os_t="unknown-linux-musl" ;;
  Darwin) os_t="apple-darwin" ;;
  *) echo "errwise: unsupported OS: $os (Linux and macOS are supported)" >&2; exit 1 ;;
esac
case "$arch" in
  x86_64|amd64) arch_t="x86_64" ;;
  aarch64|arm64) arch_t="aarch64" ;;
  armv7l|armv7|armv6l)
    # The 32-bit ARM build exists for Linux only, as musleabihf.
    if [ "$os" != "Linux" ]; then
      echo "errwise: unsupported platform: $os $arch" >&2; exit 1
    fi
    arch_t="armv7"
    os_t="unknown-linux-musleabihf"
    ;;
  *) echo "errwise: unsupported architecture: $arch" >&2; exit 1 ;;
esac
target="${arch_t}-${os_t}"

# `latest` means the same as unset, as it does for the GitHub Action.
if [ -n "${ERRWISE_VERSION:-}" ] && [ "$ERRWISE_VERSION" != "latest" ]; then
  base="https://github.com/$REPO/releases/download/$ERRWISE_VERSION"
else
  base="https://github.com/$REPO/releases/latest/download"
fi

dir="${ERRWISE_INSTALL_DIR:-$HOME/.local/bin}"
name="errwise-$target"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "errwise: downloading $name ..."
curl -fsSL "$base/$name.tar.gz" -o "$tmp/$name.tar.gz"

# The checksum is mandatory: an unverified download is never installed.
fetch_checksum() {
  curl -fsSL "$base/$name.tar.gz.sha256" -o "$tmp/sum"
}
if ! fetch_checksum; then
  echo "errwise: checksum file $name.tar.gz.sha256 not found; refusing to install an unverified binary" >&2
  exit 1
fi
want=$(cut -d' ' -f1 < "$tmp/sum")
case "$want" in
  *[!0-9a-fA-F]*|'') echo "errwise: malformed checksum file" >&2; exit 1 ;;
esac
[ "${#want}" -eq 64 ] || { echo "errwise: malformed checksum file" >&2; exit 1; }
if command -v sha256sum >/dev/null 2>&1; then
  got=$(sha256sum "$tmp/$name.tar.gz" | cut -d' ' -f1)
elif command -v shasum >/dev/null 2>&1; then
  got=$(shasum -a 256 "$tmp/$name.tar.gz" | cut -d' ' -f1)
else
  echo "errwise: no SHA-256 tool found (need sha256sum or shasum)" >&2
  exit 1
fi
[ "$want" = "$got" ] || { echo "errwise: checksum mismatch for $name.tar.gz" >&2; exit 1; }
echo "errwise: checksum verified"

tar xzf "$tmp/$name.tar.gz" -C "$tmp"
mkdir -p "$dir"
install -m 755 "$tmp/$name/errwise" "$dir/errwise"
echo "errwise: installed to $dir/errwise"

case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "errwise: add $dir to your PATH" ;;
esac
echo "errwise: next — set OPENAI_API_KEY or OPENROUTER_API_KEY and run: errwise review diff --provider openai --model <model> --runs 1"

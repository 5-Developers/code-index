#!/bin/sh
# Downloads the code-index binary of the latest release for this machine.
#   curl -fsSL https://raw.githubusercontent.com/5-Developers/code-index/main/install.sh | sh
# CODE_INDEX_DIR names the folder to put it in (default ~/.local/bin), CODE_INDEX_VERSION a release tag.
set -eu

repo="5-Developers/code-index"
dir="${CODE_INDEX_DIR:-$HOME/.local/bin}"

case "$(uname -s)" in
  Darwin) os="apple-darwin" ;;
  Linux) os="unknown-linux-musl" ;;
  *) echo "code-index has no binary for $(uname -s); build it from source with cargo" >&2; exit 1 ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) arch="aarch64" ;;
  x86_64 | amd64) arch="x86_64" ;;
  *) echo "code-index has no binary for $(uname -m); build it from source with cargo" >&2; exit 1 ;;
esac
asset="code-index-$arch-$os.tar.gz"
if [ -n "${CODE_INDEX_VERSION:-}" ]; then
  base="https://github.com/$repo/releases/download/$CODE_INDEX_VERSION"
else
  base="https://github.com/$repo/releases/latest/download"
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "$base/$asset" -o "$tmp/$asset"
curl -fsSL "$base/$asset.sha256" -o "$tmp/$asset.sha256"
want=$(cut -d ' ' -f 1 "$tmp/$asset.sha256")
if command -v sha256sum >/dev/null 2>&1; then
  got=$(sha256sum "$tmp/$asset" | cut -d ' ' -f 1)
else
  got=$(shasum -a 256 "$tmp/$asset" | cut -d ' ' -f 1)
fi
[ "$want" = "$got" ] || { echo "checksum of $asset does not match" >&2; exit 1; }

tar -xzf "$tmp/$asset" -C "$tmp"
mkdir -p "$dir"
mv "$tmp/code-index" "$dir/code-index"
chmod +x "$dir/code-index"
echo "installed $dir/code-index"
case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "$dir is not on your PATH; add it, or call the binary by its full path" ;;
esac
echo "next, in the repo to index: code-index init, then code-index setup"

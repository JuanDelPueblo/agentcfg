#!/bin/sh
# Installs the latest agentcfg release into ~/.local/bin.
set -eu

repo=JuanDelPueblo/agentcfg
dir="${AGENTCFG_BIN_DIR:-$HOME/.local/bin}"

[ "$(uname -s)" = Linux ] || { echo "agentcfg runs on Linux only" >&2; exit 1; }
case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  aarch64 | arm64) arch=aarch64 ;;
  *) echo "no build for $(uname -m)" >&2; exit 1 ;;
esac

name="agentcfg-$arch-linux"
url="https://github.com/$repo/releases/latest/download"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "$url/$name" -o "$tmp/$name"
curl -fsSL "$url/$name.sha256" -o "$tmp/$name.sha256"
(cd "$tmp" && sha256sum -c "$name.sha256" >/dev/null)

mkdir -p "$dir"
# Renamed into place, because a running sync may be using the old file.
cp "$tmp/$name" "$dir/.agentcfg.new"
chmod 755 "$dir/.agentcfg.new"
mv "$dir/.agentcfg.new" "$dir/agentcfg"
echo "installed $("$dir/agentcfg" --version) to $dir/agentcfg"
case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "add $dir to your PATH" ;;
esac

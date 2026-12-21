#!/usr/bin/env bash
# Installs the real user timer and waits for it to pick up a commit.
# Usage: tests/systemd.sh <agentcfg binary>
# This writes to the real home directory, so run it only in CI.
set -euo pipefail

[ "${CI:-}" = true ] || { echo "This test changes your home directory. Run it in CI." >&2; exit 1; }
agentcfg=$(realpath "$1")
root=$(cd "$(dirname "$0")/.." && pwd)
repo=$(mktemp -d)
commit() { git -C "$repo" add -A && git -C "$repo" -c user.name=t -c user.email=t@t commit -qm "$1"; }

cp -R "$root/examples/config-repo/." "$repo"
git -C "$repo" init -q
commit first
"$agentcfg" init "$repo" --profile server --yes
grep -q 'server without a screen' ~/.claude/CLAUDE.md
systemd-analyze --user verify ~/.config/systemd/user/agentcfg.{service,timer}

# The interval is a setting, and installing the service again applies it.
sed -i 's/^interval = .*/interval = "5s"/' ~/.config/agentcfg/config.toml
"$agentcfg" install-service
echo 'polled by systemd' >>"$repo/common/AGENTS.md"
commit second
for _ in $(seq 60); do
  if grep -q 'polled by systemd' ~/.claude/CLAUDE.md; then
    echo "The timer applied the commit"
    "$agentcfg" status
    out=$("$agentcfg" doctor || true)
    echo "$out"
    grep -q 'Background sync is on' <<<"$out"
    exit 0
  fi
  sleep 1
done
echo "The timer didn't apply the commit" >&2
systemctl --user status agentcfg.timer agentcfg.service || true
journalctl --user -u agentcfg --no-pager || true
exit 1

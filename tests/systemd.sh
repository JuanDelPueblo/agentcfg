#!/usr/bin/env bash
# Installs the real user timer and waits for it to pick up a commit.
# Usage: tests/systemd.sh <agentcfg binary>. Writes to the real home, so run it only in CI.
set -euo pipefail

[ "${CI:-}" = true ] || { echo "this changes your home directory; run it in CI" >&2; exit 1; }
agentcfg=$(realpath "$1")
root=$(cd "$(dirname "$0")/.." && pwd)
repo=$(mktemp -d)
commit() { git -C "$repo" add -A && git -C "$repo" -c user.name=t -c user.email=t@t commit -qm "$1"; }

cp -R "$root/examples/config-repo/." "$repo"
git -C "$repo" init -q
commit first
"$agentcfg" init "$repo" --profile server --yes
grep -q 'headless server' ~/.claude/CLAUDE.md
systemd-analyze --user verify ~/.config/systemd/user/agentcfg.{service,timer}

# The interval is a setting; installing again picks it up.
sed -i 's/^interval = .*/interval = "5s"/' ~/.config/agentcfg/config.toml
"$agentcfg" install-service
echo 'polled by systemd' >>"$repo/common/AGENTS.md"
commit second
for _ in $(seq 60); do
  if grep -q 'polled by systemd' ~/.claude/CLAUDE.md; then
    echo "the timer applied the commit"
    "$agentcfg" status
    out=$("$agentcfg" doctor || true)
    echo "$out"
    grep -q 'timer is running' <<<"$out"
    exit 0
  fi
  sleep 1
done
echo "the timer did not apply the commit" >&2
systemctl --user status agentcfg.timer agentcfg.service || true
journalctl --user -u agentcfg --no-pager || true
exit 1

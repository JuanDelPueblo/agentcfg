#!/usr/bin/env bash
# Syncs a throwaway home, then asks the real CLIs what they loaded from it.
# Usage: tests/harnesses.sh <agentcfg binary>
# This needs claude, codex, opencode (version 2) and agy on PATH.
set -euo pipefail

agentcfg=$(realpath "$1")
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
export HOME="$work/home"
unset CLAUDE_CONFIG_DIR CODEX_HOME XDG_CONFIG_HOME OPENCODE_CONFIG_DIR
mkdir -p "$HOME"
cleanup() {
  opencode service stop >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

check() { # check <what> <expected text> <actual text>
  if grep -qF -- "$2" <<<"$3"; then
    echo "OK     $1"
  else
    echo "Error  $1. Expected '$2' in:"
    printf '%s\n' "$3" | head -30
  fi
}

# Use the example repo, but with MCP servers that need no network.
cp -R "$root/examples/config-repo" "$work/repo"
cat >"$work/repo/common/mcp.json" <<'JSON'
{ "mcpServers": {
  "context7": { "url": "http://127.0.0.1:9/mcp", "headers": { "Authorization": "Bearer ${TOKEN}" } },
  "localsrv": { "command": "true", "args": ["--flag"], "env": { "A": "b" } }
} }
JSON
git -C "$work/repo" init -q
git -C "$work/repo" add -A
git -C "$work/repo" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm init
mkdir -p "$HOME/.config/agentcfg"
(umask 077 && echo 'TOKEN=abcdef' >"$HOME/.config/agentcfg/secrets.env")
"$agentcfg" init "$work/repo" --yes --no-service >/dev/null
cd "$work"

check_claude() {
  out=$(timeout 60 claude plugin list 2>&1 || true)
  check "claude loads the plugin" "agentcfg@skills-dir" "$out"
  check "claude reports no plugin error" "loaded" "$(grep -A5 'agentcfg@skills-dir' <<<"$out")"
  out=$(timeout 60 claude mcp list 2>&1 || true)
  check "claude sees the remote server" "plugin:agentcfg:context7: http://127.0.0.1:9/mcp" "$out"
  check "claude sees the local server" "plugin:agentcfg:localsrv: true --flag" "$out"
  # Without a login the prompt fails, but the session and its hook have started by then.
  timeout 60 claude -p hi >/dev/null 2>&1 </dev/null || true
  check "claude runs the synced hook" " claude " "$(cat "$HOME/.local/state/agent-sessions/log" 2>&1 || true)"
}

check_codex() {
  out=$(timeout 60 codex mcp list 2>&1 || true)
  check "codex sees the remote server" "http://127.0.0.1:9/mcp" "$out"
  check "codex sends the header" "Bearer token" "$out"
  check "codex sees the local server" "localsrv" "$out"
  out=$( (printf '%s\n' \
  '{"id":1,"method":"initialize","params":{"clientInfo":{"name":"test","version":"0"}}}' \
  '{"method":"initialized"}' \
  '{"id":2,"method":"skills/list","params":{"cwds":["/"]}}'
    sleep 5) | timeout 30 codex app-server 2>/dev/null || true)
  check "codex finds the skill" '"name":"commit-message"' "$out"
}

check_opencode() {
  out=$(timeout 60 opencode debug config 2>&1 || true)
  check "opencode reads the settings" '"update": "notify"' "$out"
  # The first call starts OpenCode's background service, which needs a moment to read its config.
  for _ in 1 2 3 4 5 6; do
    out=$(timeout 60 opencode mcp list 2>&1 || true)
    grep -qF context7 <<<"$out" && break
    sleep 2
  done
  check "opencode sees the remote server" "context7" "$out"
  check "opencode sees the local server" "localsrv" "$out"
}

check_antigravity() {
  out=$(timeout 60 agy mcp list 2>&1 || true)
  check "antigravity sees the remote server" "context7" "$out"
  check "antigravity sees the local server" "localsrv" "$out"
}

for name in claude codex opencode antigravity; do
  "check_$name" >"$work/$name.log" 2>&1 &
done
wait
{
  out=$("$agentcfg" doctor 2>&1 || true)
  check "doctor finds every harness" "Found \`agy\`" "$out"
  check "doctor reports unapproved codex hooks" "Codex is skipping 1 new or changed hook" "$out"
  check "running the harnesses caused no drift" "Files match the last synced commit" "$out"
} >"$work/doctor.log"

cat "$work"/*.log
! grep -q '^Error  ' "$work"/*.log

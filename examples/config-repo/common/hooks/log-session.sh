#!/bin/sh
# Appends one line per agent session. The first argument names the harness.
dir="$HOME/.local/state/agent-sessions"
mkdir -p "$dir"
echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) $1 $PWD" >> "$dir/log"

#!/bin/sh
# Appends one line to a log file for each agent session. The first argument is the harness name.
dir="$HOME/.local/state/agent-sessions"
mkdir -p "$dir"
echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) $1 $PWD" >> "$dir/log"

#!/usr/bin/env bash
# A stand-in for the `stdgames` CLI, for the launcher's headless tests:
# STDG_BIN=crates/stdg-poc-slint/tests/stub-stdgames.sh. Only what the
# launcher still runs as a subprocess: `run` (launches) and `client start`
# (clients that need a terminal). The rest goes through the stdg-launcher
# API, faked in memory by src/fake.rs. It never launches anything.
#
# Failure on purpose: `run --game noita` (storage missing).
set -u

arg() { # arg --name "$@": the value after --name
    local name=$1; shift
    while [ $# -gt 0 ]; do [ "$1" = "$name" ] && { echo "$2"; return; }; shift; done
}
err() { echo "ERROR stdgames: $*" >&2; }

cmd="${1:-}"; sub="${2:-}"
case "$cmd" in
run)
    game=$(arg --game "$@"); mode=$(arg --mode "$@")
    echo "launching $game ($mode)"
    sleep 0.3
    if [ "$game" = noita ]; then
        err "planning game \`noita\` in mode \`$mode\`: invalid configuration: root: no usable location for storage \`shared\` in [\"/sgoinfre/\${env:USER}/stdgames\"]"
        exit 1
    fi
    echo "session: stub-$$"
    echo "command: /stub/games/$game/$game"
    echo ""
    trap 'echo "exited with signal: 15 (SIGTERM)"; exit 143' TERM
    while true; do sleep 0.1; done
    ;;
client)
    case "$sub" in
    start) sleep 0.3; echo "client $3: logged in"; echo "client $3: ready" ;;
    *) err "stub: unknown command $*"; exit 2 ;;
    esac
    ;;
*) err "stub: unknown command $*"; exit 2 ;;
esac

#!/bin/sh
# Polls rather than using cargo-watch or watchexec so `make dev` needs no extra install.
set -u

stamp=$(mktemp)
pid=

stop_server() {
    [ -n "$pid" ] || return 0
    kill "$pid" 2>/dev/null
    wait "$pid" 2>/dev/null
    pid=
}

# Building first keeps the previous server up when the new code does not compile.
restart_server() {
    cargo build || return
    stop_server
    target/debug/ai_knowledge serve "$@" &
    pid=$!
}

trap 'stop_server; rm -f "$stamp"' EXIT
trap 'exit 130' INT TERM

restart_server "$@"
while sleep 1; do
    if [ -n "$(find src Cargo.toml Cargo.lock -newer "$stamp" -print -quit)" ]; then
        touch "$stamp"
        restart_server "$@"
    fi
done

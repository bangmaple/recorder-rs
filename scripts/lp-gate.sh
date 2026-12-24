#!/usr/bin/env bash
# Portability gates for the Linux port. Usage: scripts/lp-gate.sh {win|winlink|linux|linuxtest|mac|tree|gpui|all}
#   win    Gate W: check --all-targets for x86_64-pc-windows-gnu, default features then --features mcp.
#   winlink  test --lib --no-run for x86_64-pc-windows-gnu: the Windows test binary links (not a runtime check).
#   linux  Gate L: until L0.9 only `cargo check --lib`; LP_LINUX_MODE=all runs `cargo check --all-targets`
#          (default `lib`; switch the default once L0.9 lands).
#   linuxtest  Gate L tests: runs the `cargo test` lines of scripts/lp-linux-tests.txt (needs ffmpeg on PATH).
#   mac    Gate M: check --all-targets for both Apple targets (compile only; no Mac here). Strict since M0.1;
#          LP_MAC_STRICT=0 makes it advisory.
#   tree   Gate T: no tokio|rmcp|schemars in the default-feature normal dependency tree.
#   gpui   The GPUI UI: clippy (release and test code), the library and headless UI tests on Linux, then check for
#          x86_64-pc-windows-gnu (compile only).
# Every cargo run is logged to $LP_DIR/gate-<name>-<timestamp>.log and fails the gate
# (LP_DIR defaults to $TMPDIR/recorder-rs-linux and is created if missing; the cargo target is $LP_DIR/target).
# on a non-zero exit, a `warning:` line or an `error` line.
set -euo pipefail

cd "$(dirname "$0")/.."
LOGDIR=${LP_DIR:-${TMPDIR:-/tmp}/recorder-rs-linux}
mkdir -p "$LOGDIR"
export CARGO_TARGET_DIR="$LOGDIR/target" CARGO_INCREMENTAL=0
STAMP=$(date +%Y%m%d-%H%M%S)
FAILED=0

# show_failures <log>: CI keeps no log files, so a failed run prints what failed.
show_failures() {
    grep -E -A12 '^(error|warning)|^---- |panicked at' "$1" | head -n 200 || true
}

# run_cargo <name> <cargo args...>: logs, scans for warnings/errors, prints wall time and the last line.
run_cargo() {
    local name=$1; shift
    local log="$LOGDIR/gate-$name-$STAMP.log" start rc=0 bad
    start=$(date +%s)
    echo ">> [$name] cargo $*"
    nice -n 10 cargo "$@" >"$log" 2>&1 || rc=$?
    bad=$(grep -cE 'warning:|^error|error(\[E[0-9]+\])?:' "$log" || true)
    echo "   wall: $(( $(date +%s) - start )) s, exit: $rc, warning/error lines: $bad"
    echo "   last: $(tail -n 1 "$log")"
    echo "   log:  $log"
    if [ "$rc" -ne 0 ] || [ "$bad" -ne 0 ]; then
        FAILED=1
        show_failures "$log"
        return 1
    fi
}

gate_win() {
    run_cargo win-default check --all-targets --target x86_64-pc-windows-gnu --locked || true
    run_cargo win-mcp check --all-targets --target x86_64-pc-windows-gnu --locked --features mcp || true
}

gate_winlink() {
    # Proves the Windows test binary links (no runtime claim: wine is not a gate, see the plan).
    run_cargo win-link test --lib --no-run --target x86_64-pc-windows-gnu --locked || true
}

gate_linux() {
    # Before L0.9 the binary and tests cannot compile on Linux, so the default is the library only.
    if [ "${LP_LINUX_MODE:-lib}" = all ]; then
        run_cargo linux-all check --all-targets --locked || true
    else
        run_cargo linux-lib check --lib --locked || true
    fi
}

gate_linuxtest() {
    # Gate L tests: every non-comment line of scripts/lp-linux-tests.txt is the argument list of one `cargo test`.
    # Test output legitimately contains "error"/"warning" text, so only the exit code decides here.
    local line n=0 start rc log
    while IFS= read -r line; do
        case "$line" in ''|'#'*) continue ;; esac
        n=$((n + 1)); rc=0; start=$(date +%s); log="$LOGDIR/gate-linux-test-$n-$STAMP.log"
        echo ">> [linux-test-$n] cargo test --locked --no-fail-fast $line"
        # shellcheck disable=SC2086
        nice -n 10 cargo test --locked --no-fail-fast $line >"$log" 2>&1 || rc=$?
        echo "   wall: $(( $(date +%s) - start )) s, exit: $rc, $(grep -E '^test result' "$log" | awk '{p+=$4; f+=$6; i+=$8} END{printf "passed %d failed %d ignored %d", p, f, i}')"
        echo "   log:  $log"
        if [ "$rc" -ne 0 ]; then
            FAILED=1
            show_failures "$log"
        fi
    done < scripts/lp-linux-tests.txt
}

gate_mac() {
    local before=$FAILED
    # whisper.cpp is C++ that needs Apple's SDK to compile: a cross-check from here leaves the feature off
    run_cargo mac-arm check --all-targets --target aarch64-apple-darwin --locked --no-default-features || true
    run_cargo mac-x86 check --all-targets --target x86_64-apple-darwin --locked --no-default-features || true
    if [ "${LP_MAC_STRICT:-1}" = 0 ]; then
        FAILED=$before
    fi
}

gate_tree() {
    local n out
    out=$(cargo tree -e normal 2>&1) || { echo "cargo tree failed"; echo "$out" | tail -n 5; FAILED=1; return; }
    n=$(echo "$out" | grep -cE 'tokio|rmcp|schemars' || true)
    echo ">> [tree] tokio|rmcp|schemars count in default-feature normal tree: $n"
    [ "$n" -eq 0 ] || FAILED=1
}

gate_gpui() {
    run_cargo gpui-clippy clippy --features gpui-ui --bin recorder-gpui --locked || true
    run_cargo gpui-clippy-test clippy --features gpui-test --bin recorder-gpui --profile test --locked || true
    # --lib too: the gpui features change shared dependencies (serde_json preserve_order).
    run_cargo gpui-linux test --features gpui-test --lib --bin recorder-gpui --locked || true
    run_cargo gpui-win check --features gpui-ui --bin recorder-gpui --target x86_64-pc-windows-gnu --locked || true
}

START=$(date +%s)
case "${1:-}" in
    win) gate_win ;;
    winlink) gate_winlink ;;
    linux) gate_linux ;;
    linuxtest) gate_linuxtest ;;
    mac) gate_mac ;;
    tree) gate_tree ;;
    gpui) gate_gpui ;;
    all) gate_win; gate_linux; gate_mac; gate_tree; gate_gpui ;;
    *) echo "usage: $0 {win|winlink|linux|linuxtest|mac|tree|gpui|all}" >&2; exit 2 ;;
esac
echo "total wall: $(( $(date +%s) - START )) s, result: $([ "$FAILED" -eq 0 ] && echo PASS || echo FAIL)"
exit "$FAILED"

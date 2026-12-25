#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Runs Roblox a few times with different settings and packs the logs into one
# file. Works on a copy of Tophat's settings, so yours stay as they are.
#
#   scripts/compare.sh slow   weak computer or old Intel graphics, 4 runs
#   scripts/compare.sh fast   strong computer, 3 runs
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
tophat=${TOPHAT:-$root/target/release/tophat}
case "${1:-}" in
slow) tests=("opengl fast" "opengl steady" "direct-vulkan steady" "direct-vulkan steady submit-thread") ;;
fast) tests=("direct-vulkan fast" "direct-vulkan steady" "opengl steady") ;;
*)
    echo "usage: $0 slow|fast" >&2
    exit 2
    ;;
esac
if [ ! -x "$tophat" ]; then
    echo "Build Tophat first: cargo build --release" >&2
    exit 1
fi

settings=${XDG_CONFIG_HOME:-$HOME/.config}/Tophat
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/config" "$work/results"
if [ -d "$settings" ]; then cp -r "$settings" "$work/config/Tophat"; fi

set_option() {
    XDG_CONFIG_HOME=$work/config "$tophat" config set "$1" "$2" >"$work/set.log" 2>&1 || {
        cat "$work/set.log" >&2
        exit 1
    }
}

# Nothing here names the player: only the computer and what is short on it.
{
    "$tophat" --version 2>/dev/null || true
    git -C "$root" log -1 --format="commit %h" 2>/dev/null || true
    uname -srm
    grep -m1 "model name" /proc/cpuinfo || true
    echo "governor: $(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo unknown)"
    echo "session: ${XDG_SESSION_TYPE:-unknown}"
    free -m
    echo "busiest programs before the first run:"
    ps -eo pcpu,pmem,comm --sort=-pcpu | head -8
} >"$work/results/computer.txt" 2>&1

echo "There are ${#tests[@]} runs. In each one:"
echo "  1. Join the SAME game and stand in the same place."
echo "  2. Set Graphics Quality to Manual, the same level every time."
echo "  3. Play for 4 minutes, then close the Roblox window."
number=0
for test in "${tests[@]}"; do
    read -r backend answers extra <<<"$test"
    number=$((number + 1))
    set_option graphics.backend "$backend"
    set_option performance.main_thread "$answers"
    set_option graphics.vsync off
    set_option graphics.frame_rate_limit 240
    echo
    read -rp "Run $number of ${#tests[@]} ($test). Close any open Roblox, then press Enter. "
    variables=("XDG_CONFIG_HOME=$work/config")
    if [ "$extra" = submit-thread ]; then variables+=(MESA_VK_ENABLE_SUBMIT_THREAD=1); fi
    log="$work/results/$number-${test// /-}.log"
    env "${variables[@]}" "$tophat" launch >"$log" 2>&1 || echo "  Roblox ended with an error; the log has it."
    free -m >>"$log"
    grep -oE "Minute [0-9]+ of the game: [0-9.]+ frames per second" "$log" | sed 's/^/  /' || echo "  No full minute in a game was recorded."
    read -rp "  How did it feel, and did anything look wrong? " feeling
    echo "Player: $feeling" >>"$log"
done

sed -i "s|$HOME|~|g" "$work"/results/*
result=$HOME/tophat-compare-$(date +%Y%m%d-%H%M).tar.gz
tar -czf "$result" -C "$work" results
echo
echo "Done. Please send this file: $result"

#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
#
# Checks from Linux that a change works on both systems: lints and tests for
# Linux, lints for Windows, and the Windows tests under Wine.
#
# Needs: rustup target add x86_64-pc-windows-gnu
#        gcc-mingw-w64-x86-64 and wine64 (Debian and Ubuntu names)
set -euo pipefail
cd "$(dirname "$0")/.."
target=x86_64-pc-windows-gnu
wine=${WINE:-/usr/lib/wine/wine64}
prefix=$(mktemp -d)
# Wine 9's own `wineserver -k` may abort, which must not replace the result.
trap 'env WINEPREFIX="$prefix" /usr/bin/wineserver -k 2>/dev/null || :; sleep 1; rm -rf "$prefix"' EXIT

cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --target "$target" -- -D warnings
cargo test --locked

# The program that `cargo` names last on this line: "Executable ... (path)".
cargo test --locked --no-run --target "$target"
program=$(cargo test --locked --no-run --target "$target" 2>&1 |
    sed -n 's/.*Executable.*(\(.*\.exe\))/\1/p' | tail -1)
loader=$(find "target/$target" -path '*x64*' -name WebView2Loader.dll | head -1)
if [[ -n "$loader" ]]; then
    cp "$loader" "$(dirname "$program")/"
fi
# Wine 9 aborts with a large environment.
env -i HOME="$HOME" PATH=/usr/bin:/bin WINEPREFIX="$prefix" WINEDEBUG=-all \
    "$wine" "$program"

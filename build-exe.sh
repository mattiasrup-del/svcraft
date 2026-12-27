#!/bin/sh
# Builds the Windows program into dist/. Works on macOS and Linux with Rust and mingw-w64, or on Windows with the gnu toolchain.
set -e
cd "$(dirname "$0")"
export RUSTFLAGS="--remap-path-prefix=$PWD=svcraft --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo --remap-path-prefix=$(rustc --print sysroot)=rust"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target-dist}"
cargo build --locked --profile dist --target x86_64-pc-windows-gnu -p vc-app
mkdir -p dist
cp "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/dist/vc-app.exe" dist/svcraft.exe
(shasum -a 256 dist/svcraft.exe 2>/dev/null || sha256sum dist/svcraft.exe) | cut -d' ' -f1 > dist/svcraft.exe.sha256
if strings -a dist/svcraft.exe | grep -F "$HOME" >/dev/null; then echo "the program contains the name of your home folder"; exit 1; fi
ls -l dist

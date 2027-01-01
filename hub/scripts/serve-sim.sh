#!/bin/sh
# 启动栖居中枢（模拟家居）：serve-sim.sh [端口，默认 8787]
PORT="${1:-8787}"
DIR="$(cd "$(dirname "$0")/.." && pwd)" || exit 1
cd "$DIR" || exit 1
exec ./target/release/dwelld --sim --bind "0.0.0.0:${PORT}"

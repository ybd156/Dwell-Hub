#!/usr/bin/env bash
# 构建飞牛 OS 原生应用包（.fpk）与独立更新包（dwell-hub-<版本>-linux-x86_64.tar.gz）。
# 用法：scripts/build-fnos.sh [--skip-cargo]
# 产物输出到 dist/：dwellhub_<版本>_x86.fpk、dwell-hub-<版本>-linux-x86_64.tar.gz 及各自 .sha256。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

SKIP_CARGO=0
[ "${1:-}" = "--skip-cargo" ] && SKIP_CARGO=1

# shellcheck disable=SC1091
source "$ROOT/hub/env.sh"
VER="$(sed -n 's/^version = "\(.*\)"$/\1/p' hub/Cargo.toml | head -n1)"
if [ -z "$VER" ]; then echo "无法读取 hub/Cargo.toml 的版本号" >&2; exit 1; fi
# semver 2027.1.1+1 -> 展示版本 2027.01.01.1（年份.月份.日.第几次修改）
IFS='.' read -r Y M D_BUILD <<<"$VER"
D="${D_BUILD%%+*}"
B="${D_BUILD#*+}"; [ "$B" = "$D_BUILD" ] && B=0
DISPLAY="$(printf '%04d.%02d.%02d.%d' "$Y" "$M" "$D" "$B")"
echo "==> 版本 v$DISPLAY"

if [ "$SKIP_CARGO" = "0" ]; then
  echo "==> cargo build --release -p dwelld --offline"
  (cd hub && cargo build --release -p dwelld --offline)
fi
BIN="$ROOT/hub/target/release/dwelld"
[ -x "$BIN" ] || { echo "缺少 $BIN，请先 cargo build --release -p dwelld" >&2; exit 1; }
BUILT="$("$BIN" --version | awk '{print $2}')"
[ "$BUILT" = "$DISPLAY" ] || { echo "二进制版本 $BUILT 与 Cargo 版本 $DISPLAY 不一致" >&2; exit 1; }

STAGE="$ROOT/.cache/fnos-stage"
rm -rf "$STAGE"; mkdir -p "$STAGE"
cp -a fnos/dwellhub "$STAGE/dwellhub"
mkdir -p "$STAGE/dwellhub/app/bin" "$STAGE/dwellhub/app/www"
cp "$BIN" "$STAGE/dwellhub/app/bin/dwelld"
chmod 755 "$STAGE/dwellhub/app/bin/dwelld"
cp index.html "$STAGE/dwellhub/app/www/"
cp -a assets "$STAGE/dwellhub/app/www/"
# manifest 版本以 Cargo 为准
sed -i "s/^version = .*/version = $DISPLAY/" "$STAGE/dwellhub/manifest"
find "$STAGE/dwellhub" -type d -exec chmod 755 {} +
find "$STAGE/dwellhub" -type f -exec chmod 644 {} +
chmod 755 "$STAGE/dwellhub/cmd/"*

mkdir -p dist
FPK="dist/dwellhub_${DISPLAY}_x86.fpk"
rm -f "$FPK"
if command -v fnpack >/dev/null 2>&1; then
  echo "==> fnpack build"
  (cd "$STAGE/dwellhub" && fnpack build --path . --output "$ROOT/$FPK") || {
    echo "fnpack 打包失败，回退为 tar.gz 归档" >&2; tar -czf "$FPK" -C "$STAGE/dwellhub" .; }
else
  echo "==> 未找到 fnpack，使用 tar.gz 归档 .fpk"
  tar --owner=0 --group=0 -czf "$FPK" -C "$STAGE/dwellhub" .
fi
(cd dist && sha256sum "$(basename "$FPK")" > "$(basename "$FPK").sha256")

UPD="dist/dwell-hub-${DISPLAY}-linux-x86_64.tar.gz"
USTAGE="$ROOT/.cache/update-stage"
rm -rf "$USTAGE"; mkdir -p "$USTAGE/www"
cp "$BIN" "$USTAGE/dwelld"; chmod 755 "$USTAGE/dwelld"
cp index.html "$USTAGE/www/"; cp -a assets "$USTAGE/www/"
tar --owner=0 --group=0 -czf "$UPD" -C "$USTAGE" dwelld www
(cd dist && sha256sum "$(basename "$UPD")" > "$(basename "$UPD").sha256")

echo "==> 产物"
ls -lh "$FPK" "$FPK.sha256" "$UPD" "$UPD.sha256"
echo "    $DISPLAY" > dist/VERSION

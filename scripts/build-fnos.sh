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
# 新版本方案：2027.102.1 = 年份.月日.当日第几次修改（1 月 2 日 → 102），天然是 fnOS/fnpack 要求的三段整数。
# 兼容旧版 Cargo semver：2027.1.1+1 -> 展示版本 2027.01.01.1。
if [[ "$VER" =~ ^[0-9]{4}\.[0-9]{3,4}\.[0-9]+$ ]]; then
  DISPLAY="$VER"
  FNOS_VERSION="$VER"
  FNPKG_VERSION="$VER"
else
  IFS='.' read -r Y M D_BUILD <<<"$VER"
  D="${D_BUILD%%+*}"; B="${D_BUILD#*+}"; [ "$B" = "$D_BUILD" ] && B=0
  DISPLAY="$(printf '%04d.%02d.%02d.%d' "$Y" "$M" "$D" "$B")"
  FNOS_VERSION="$((10#$Y))$(printf '%02d' "$((10#$M))")$(printf '%02d' "$((10#$D))").$((10#$B))"
  FNPKG_VERSION="$((10#$Y)).$((10#$M)).$((10#$B))"
fi
echo "==> 版本 v$DISPLAY（fnOS manifest $FNOS_VERSION）"

MUSL_TARGET="x86_64-unknown-linux-musl"
MUSL_CC="${DWELL_MUSL_CC:-$ROOT/.toolchain/musl/usr/bin/musl-gcc}"
if [ ! -x "$MUSL_CC" ]; then
  MUSL_CC="$(command -v musl-gcc || true)"
fi
if [ -z "$MUSL_CC" ] || [ ! -x "$MUSL_CC" ]; then
  echo "缺少 musl-gcc：飞牛系统不保证有构建机这么新的 glibc，dwelld 必须静态链接 musl。请安装 musl-tools，或用 DWELL_MUSL_CC 指定 musl-gcc。" >&2
  exit 1
fi
if [ ! -d "$(rustc --print target-libdir --target "$MUSL_TARGET")" ]; then
  echo "缺少 Rust 目标 $MUSL_TARGET 的标准库（rustup target add $MUSL_TARGET）。" >&2
  exit 1
fi
if [ "$SKIP_CARGO" = "0" ]; then
  echo "==> cargo build --release -p dwelld --target $MUSL_TARGET --offline（静态 musl）"
  (cd hub && CC_x86_64_unknown_linux_musl="$MUSL_CC" \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$MUSL_CC" \
    AR_x86_64_unknown_linux_musl="$(command -v ar)" \
    cargo build --release -p dwelld --target "$MUSL_TARGET" --offline)
fi
BIN="$ROOT/hub/target/$MUSL_TARGET/release/dwelld"
[ -x "$BIN" ] || { echo "缺少 $BIN，请先构建静态 musl 版 dwelld" >&2; exit 1; }
file "$BIN" | grep -qE 'statically linked|static-pie linked' || { echo "$BIN 不是静态链接二进制，不能打进 fnOS 安装包" >&2; exit 1; }
BUILT="$("$BIN" --version | awk '{print $2}')"
[ "$BUILT" = "$DISPLAY" ] || { echo "二进制版本 $BUILT 与 Cargo 版本 $DISPLAY 不一致" >&2; exit 1; }

STAGE="$ROOT/.cache/fnos-stage"
rm -rf "$STAGE"; mkdir -p "$STAGE"
cp -a fnos/dwellhub "$STAGE/dwellhub"
mkdir -p "$STAGE/dwellhub/app/bin" "$STAGE/dwellhub/app/www"
cp "$BIN" "$STAGE/dwellhub/app/bin/dwelld"
chmod 755 "$STAGE/dwellhub/app/bin/dwelld"
cp index.html "$STAGE/dwellhub/app/www/"
python3 "$ROOT/scripts/stamp-assets.py" "$DISPLAY" "$STAGE/dwellhub/app/www/index.html"
cp -a assets "$STAGE/dwellhub/app/www/"
# 先写入 fnpack 能接受的三段占位版本，打包完成后回填为正式版本
sed -i "s/^version = .*/version = $FNPKG_VERSION/" "$STAGE/dwellhub/manifest"
find "$STAGE/dwellhub" -type d -exec chmod 755 {} +
find "$STAGE/dwellhub" -type f -exec chmod 644 {} +
# 可执行文件必须在包内就保留 755：应用中心升级解包后若尚未执行 install_callback，
# 自更新进程拉起新 dwelld 时不应依赖回调补权限。
chmod 755 "$STAGE/dwellhub/cmd/"* "$STAGE/dwellhub/app/bin/dwelld"

mkdir -p dist
FPK="dist/dwellhub_${DISPLAY}_x86.fpk"
rm -f "$FPK"
# 必须用官方 fnpack 生成真正的外层结构（app.tgz + cmd/config/wizard/manifest），
# 直接把应用目录打成 tar.gz 会得到“同布局”的假包，飞牛安装时报“解压 app.tgz 失败”。
FNPACK="${DWELL_FNPACK:-}"
if [ -z "$FNPACK" ] && command -v fnpack >/dev/null 2>&1; then FNPACK="$(command -v fnpack)"; fi
if [ -z "$FNPACK" ]; then
  CACHED="$ROOT/.toolchain/bin/fnpack-1.3.3"
  if [ ! -x "$CACHED" ]; then
    echo "==> 下载官方 fnpack 1.3.3"
    mkdir -p "$(dirname "$CACHED")"
    curl -fsSL --max-time 180 -o "$CACHED.tmp" "https://static2.fnnas.com/fnpack/fnpack-1.3.3-linux-amd64" || {
      rm -f "$CACHED.tmp"
      echo "无法下载 fnpack。请手动下载 fnpack-1.3.3-linux-amd64 并用 DWELL_FNPACK=/path/to/fnpack 指定。" >&2; exit 1; }
    echo "1464d6aa9b995ebecb263c5ec60f0f4a7cbf45e0ce887836755fd65abd647d1e  $CACHED.tmp" | sha256sum -c - >/dev/null || {
      rm -f "$CACHED.tmp"; echo "fnpack 校验和不匹配，已中止。" >&2; exit 1; }
    chmod 755 "$CACHED.tmp"; mv "$CACHED.tmp" "$CACHED"
  fi
  FNPACK="$CACHED"
fi
echo "==> fnpack build（$("$FNPACK" 2>&1 | awk '/Version/{print $2; exit}')）"
rm -f "$STAGE/dwellhub.fpk"
( cd "$STAGE" && "$FNPACK" build --nosign -d "$STAGE/dwellhub" )
[ -f "$STAGE/dwellhub.fpk" ] || { echo "fnpack 未生成 dwellhub.fpk" >&2; exit 1; }
mv "$STAGE/dwellhub.fpk" "$FPK"
# fnpack 1.3.3 不接受 8 位日期版本号，这里原地回填外层 manifest 的 version 字段（其余成员原样保留）。
python3 - "$FPK" "$FNOS_VERSION" <<'PY'
import io, os, re, sys, tarfile
path, version = sys.argv[1], sys.argv[2]
tmp = path + ".tmp"
with tarfile.open(path, "r:gz") as src, tarfile.open(tmp, "w:gz", format=tarfile.GNU_FORMAT) as dst:
    for member in src.getmembers():
        data = src.extractfile(member).read() if member.isfile() else None
        if member.name == "manifest" and data is not None:
            text = data.decode("utf-8")
            text, n = re.subn(r"(?m)^version\s*=.*$", "version                    = " + version, text)
            if n != 1:
                sys.exit("未能回填 manifest version")
            data = text.encode("utf-8")
        dst.addfile(member, io.BytesIO(data) if data is not None else None)
os.replace(tmp, path)
PY
[ "$(tar -xzOf "$FPK" manifest | sed -n 's/^version[[:space:]]*=[[:space:]]*//p' | tr -d '\r')" = "$FNOS_VERSION" ] || { echo "fpk manifest 版本回填失败" >&2; exit 1; }
tar -tzf "$FPK" | grep -x 'app.tgz' >/dev/null || { echo "生成的 fpk 缺少 app.tgz" >&2; exit 1; }
(cd dist && sha256sum "$(basename "$FPK")" > "$(basename "$FPK").sha256")

UPD="dist/dwell-hub-${DISPLAY}-linux-x86_64.tar.gz"
USTAGE="$ROOT/.cache/update-stage"
rm -rf "$USTAGE"; mkdir -p "$USTAGE/www"
cp "$BIN" "$USTAGE/dwelld"; chmod 755 "$USTAGE/dwelld"
cp index.html "$USTAGE/www/"; cp -a assets "$USTAGE/www/"
python3 "$ROOT/scripts/stamp-assets.py" "$DISPLAY" "$USTAGE/www/index.html"
tar --owner=0 --group=0 -czf "$UPD" -C "$USTAGE" dwelld www
(cd dist && sha256sum "$(basename "$UPD")" > "$(basename "$UPD").sha256")

echo "==> 产物"
ls -lh "$FPK" "$FPK.sha256" "$UPD" "$UPD.sha256"
echo "    $DISPLAY" > dist/VERSION

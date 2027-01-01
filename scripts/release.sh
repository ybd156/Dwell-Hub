#!/usr/bin/env bash
# 发布新版本：校验版本号与 CHANGELOG → 构建 fpk 与更新包 → 打 tag → 创建 GitHub Release 并上传产物与版本说明。
# 用法：GITHUB_TOKEN=ghp_xxx scripts/release.sh [--skip-build]
# 版本号规则：年份.月份.日.第几次修改（2027.01.01.1）。Cargo 中写作 2027.1.1+1。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
REPO="${DWELL_REPO:-ybd156/Dwell-Hub}"
TOKEN="${GITHUB_TOKEN:-${GH_TOKEN:-}}"
[ -n "$TOKEN" ] || { echo "需要 GITHUB_TOKEN（repo 权限）" >&2; exit 1; }

VER="$(sed -n 's/^version = "\(.*\)"$/\1/p' hub/Cargo.toml | head -n1)"
IFS='.' read -r Y M D_BUILD <<<"$VER"; D="${D_BUILD%%+*}"; B="${D_BUILD#*+}"; [ "$B" = "$D_BUILD" ] && B=0
DISPLAY="$(printf '%04d.%02d.%02d.%d' "$Y" "$M" "$D" "$B")"
TAG="v$DISPLAY"
echo "==> 发布 $REPO $TAG"

mkdir -p .cache
python3 - "$DISPLAY" <<'PY'
import re,sys
ver=sys.argv[1]
s=open('CHANGELOG.md',encoding='utf-8').read()
m=re.search(r'^## \['+re.escape(ver)+r'\][^\n]*\n(.*?)(?=^## \[|\Z)',s,re.S|re.M)
if not m or not m.group(1).strip():
    sys.exit(f'CHANGELOG.md 缺少版本 {ver} 的小节或内容为空')
open('.cache/release-notes.md','w',encoding='utf-8').write(m.group(1).strip()+'\n')
PY

if [ "${1:-}" != "--skip-build" ]; then
  scripts/build-fnos.sh
fi
FPK="dist/dwellhub_${DISPLAY}_x86.fpk"
UPD="dist/dwell-hub-${DISPLAY}-linux-x86_64.tar.gz"
for f in "$FPK" "$UPD" "$FPK.sha256" "$UPD.sha256"; do [ -f "$f" ] || { echo "缺少产物 $f" >&2; exit 1; }; done

if ! git rev-parse -q --verify "refs/tags/$TAG" >/dev/null; then
  git tag -a "$TAG" -m "栖居 Dwell-Hub $DISPLAY"
fi
if [ "${SKIP_PUSH:-0}" != "1" ]; then
  git push origin HEAD:main
  git push origin "refs/tags/$TAG"
fi

API="https://api.github.com/repos/$REPO/releases"
REL_ID="$(curl -sS --noproxy '*' -H "Authorization: Bearer $TOKEN" -H "Accept: application/vnd.github+json" "$API/tags/$TAG" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d.get("id","") if isinstance(d,dict) else "")')"
if [ -z "$REL_ID" ]; then
  BODY="$(python3 -c 'import json; print(json.dumps({"tag_name":"'"$TAG"'","name":"栖居 Dwell-Hub '"$DISPLAY"'","body":open(".cache/release-notes.md",encoding="utf-8").read(),"draft":False,"prerelease":False}))')"
  REL_ID="$(curl -sS --noproxy '*' -X POST -H "Authorization: Bearer $TOKEN" -H "Accept: application/vnd.github+json" -d "$BODY" "$API" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d.get("id") or sys.exit("创建 Release 失败："+json.dumps(d,ensure_ascii=False)))')"
fi
echo "==> Release id $REL_ID"
UP="https://uploads.github.com/repos/$REPO/releases/$REL_ID/assets"
for f in "$UPD" "$UPD.sha256" "$FPK" "$FPK.sha256"; do
  name="$(basename "$f")"
  code="$(curl -sS --noproxy '*' -o /tmp/dwell-upload.json -w '%{http_code}' -X POST -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/octet-stream" --data-binary "@$f" "$UP?name=$name")"
  if [ "$code" != "201" ]; then
    if [ "$code" = "422" ] && grep -q 'already_exists' /tmp/dwell-upload.json; then echo "    已存在，跳过 $name"; continue; fi
    echo "上传 $name 失败：HTTP $code $(head -c 300 /tmp/dwell-upload.json)" >&2; exit 1
  fi
  echo "    已上传 $name"
done
rm -f /tmp/dwell-upload.json
echo "==> 完成：https://github.com/$REPO/releases/tag/$TAG"

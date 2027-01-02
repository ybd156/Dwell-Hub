#!/usr/bin/env python3
"""给 index.html 里的本地 CSS/JS 引用追加 ?v=<版本号>，避免升级后 WebView/浏览器继续用旧脚本。"""
import re
import sys
from pathlib import Path

if len(sys.argv) < 2:
    sys.exit("用法：scripts/stamp-assets.py <版本号> [index.html]")
version = sys.argv[1]
path = Path(sys.argv[2] if len(sys.argv) > 2 else "index.html")
html = path.read_text(encoding="utf-8")
pattern = re.compile(r'((?:src|href)="assets/[^"]+\.(?:css|js))(?:\?v=[^"]*)?"')
stamped, count = pattern.subn(lambda m: m.group(1) + "?v=" + version + '"', html)
if count == 0:
    sys.exit(f"{path} 中没有找到 assets/ 下的 CSS/JS 引用")
path.write_text(stamped, encoding="utf-8")
print(f"==> 已为 {path} 的 {count} 个静态资源写入 ?v={version}")

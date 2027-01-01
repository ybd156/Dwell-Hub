// 类名覆盖审计：找出模板里用了但样式表没定义的 class
import { launch, sleep } from './cdp.mjs';
import { readFileSync } from 'node:fs';
const ROOT = process.env.DWELL_URL || 'http://127.0.0.1:8787/index.html';
const css = readFileSync('assets/css/app.css', 'utf8') + readFileSync('assets/css/tokens.css', 'utf8') + readFileSync('assets/css/responsive.css', 'utf8');
const defined = new Set(); for (const m of css.matchAll(/\.([a-zA-Z_][\w-]*)/g)) defined.add(m[1]);
const b = await launch({ dpr: 1 });
await b.goto(ROOT + '#/home', 400);
const routes = ['#/home','#/room/living','#/room/master','#/room/kitchen','#/room/study','#/room/second','#/room/balcony','#/devices','#/device/l-light-main','#/device/l-light-strip','#/device/ac-living','#/device/ac-second','#/device/cur-living','#/device/plug-tv','#/device/sw-fish','#/device/sen-living','#/device/sen-door','#/device/sen-smoke','#/device/cam-living','#/device/cam-kitchen','#/device/nvr-home','#/device/l-light-balcony','#/smart','#/security','#/energy','#/messages','#/me','#/family','#/ecosystems','#/add'];
const used = {};
for (const r of routes) {
  await b.eval(`location.hash=${JSON.stringify(r)}`); await sleep(380);
  const cls = JSON.parse(await b.eval(`JSON.stringify([...new Set([...document.querySelectorAll('#view *')].flatMap(e => [...e.classList]))])`));
  for (const c of cls) if (!defined.has(c)) (used[c] = used[c] || []).push(r);
}
for (const [c, rs] of Object.entries(used)) console.log(c, '<-', [...new Set(rs)].join(' '));
await b.close(); process.exit(0);

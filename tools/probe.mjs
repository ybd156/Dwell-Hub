import { launch, sleep } from './cdp.mjs';
const ROOT = process.env.DWELL_URL || 'http://127.0.0.1:8787/index.html';
const b = await launch({ dpr: 1 });
await b.goto(ROOT + '#/device/cam-living', 600);
const r = await b.eval(`JSON.stringify((() => { const q = s => { const e = document.querySelector(s); if (!e) return null; const r = e.getBoundingClientRect(); const cs = getComputedStyle(e); return { top: Math.round(r.top), h: Math.round(r.height), pos: cs.position, bg: cs.backgroundColor, z: cs.zIndex, color: cs.color }; }; return { sb: q('.statusbar'), app: q('#app'), view: q('#view'), page: q('.page'), stage: q('.cam-stage'), appBg: getComputedStyle(document.getElementById('app')).backgroundImage, viewBg: getComputedStyle(document.getElementById('view')).backgroundColor, appCls: document.getElementById('app').className }; })())`);
console.log(JSON.parse(r));
await b.close();

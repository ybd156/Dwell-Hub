// 逐路由滚动截图：shots/r/<name>_<n>.png（每片 390x844，真实视口）
import { launch, sleep } from './cdp.mjs';
import { writeFileSync, mkdirSync } from 'node:fs';
const ROOT = process.env.DWELL_URL || 'http://127.0.0.1:8787/index.html';
const routes = process.argv.slice(2);
const b = await launch({ dpr: 1 });
await b.goto(ROOT + '#/home', 400);
mkdirSync('shots/r', { recursive: true });
for (const r of routes) {
  b.logs.length = 0;
  if (r.startsWith('js:')) { await b.eval(r.slice(3)); await sleep(450); console.log('js ok'); continue; }
  await b.eval(`location.hash = ${JSON.stringify(r)}`); await sleep(550);
  const name = r.replace(/[#/]+/g, '_').replace(/^_/, '');
  const h = await b.eval(`document.getElementById('view').firstElementChild.scrollHeight`);
  const files = [];
  for (let y = 0, i = 0; y < h - 40; y += 700, i++) {
    await b.eval(`document.getElementById('view').scrollTop = ${y}`); await sleep(260);
    const res = await b.send('Page.captureScreenshot', { format: 'png', fromSurface: true });
    const f = `shots/r/${name}_${i}.png`; writeFileSync(f, Buffer.from(res.data, 'base64')); files.push(f);
  }
  await b.eval(`document.getElementById('view').scrollTop = 0`);
  console.log(r, 'h=' + h, files.join(' '), b.logs.length ? 'LOGS ' + JSON.stringify(b.logs) : '');
}
await b.close(); process.exit(0);

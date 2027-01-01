// 三端（平板 / 电脑）宽屏巡检：每个视口遍历关键路由，检查 JS 异常、横向溢出、越界元素，并截图到 shots/w/
import { launch, sleep } from './cdp.mjs';
import { mkdirSync } from 'node:fs';
const ROOT = process.env.DWELL_URL || 'http://127.0.0.1:8787/index.html';
mkdirSync('shots/w', { recursive: true });

const VIEWPORTS = [
  { name: 'tablet-p', w: 768, h: 1024 },
  { name: 'tablet-l', w: 1024, h: 768 },
  { name: 'laptop', w: 1280, h: 800 },
  { name: 'desktop', w: 1440, h: 900 },
  { name: 'wide', w: 1920, h: 1080 },
];
const ROUTES = [
  ['home', '#/home'], ['room', '#/room/living'], ['devices', '#/devices'],
  ['light', '#/device/l-light-main'], ['ac', '#/device/ac-living'], ['curtain', '#/device/cur-living'],
  ['plug', '#/device/plug-tv'], ['sensor', '#/device/sen-living'], ['switch', '#/device/sw-fish'],
  ['camera', '#/device/cam-living'], ['nvr', '#/device/nvr-home'],
  ['smart', '#/smart'], ['security', '#/security'], ['energy', '#/energy'], ['messages', '#/messages'],
  ['me', '#/me'], ['family', '#/family'], ['ecosystems', '#/ecosystems'], ['add', '#/add'],
];
const only = process.argv[2] ? process.argv[2].split(',') : null;
const routes = only ? ROUTES.filter(r => only.includes(r[0])) : ROUTES;

let fails = 0;
for (const vp of VIEWPORTS) {
  const b = await launch({ port: 9320, width: vp.w, height: vp.h, dpr: 1, mobile: false });
  await b.goto(ROOT + '#/home', 500);
  for (const [name, r] of routes) {
    b.logs.length = 0;
    await b.eval(`location.hash = ${JSON.stringify(r)}`);
    await sleep(520);
    const info = await b.eval(`(() => {
      const v = document.getElementById('view'); const page = v.firstElementChild; const vr = v.getBoundingClientRect();
      const bad = [];
      if (page) for (const el of page.querySelectorAll('*')) {
        if (el.closest('.hscroll') || el.closest('svg') || el.closest('.cats') || el.matches('.hero-glow')) continue;
        const cs = getComputedStyle(el); if (cs.display === 'none' || cs.visibility === 'hidden') continue;
        const r = el.getBoundingClientRect();
        if (r.width && (r.right > vr.right + 1 || r.left < vr.left - 1)) bad.push(el.tagName + '.' + (el.getAttribute('class') || '') + ' ' + Math.round(r.left) + '→' + Math.round(r.right));
      }
      // 文本被裁剪检测：单行省略号/overflow hidden 且 scrollWidth 超出较多
      const clip = [];
      if (page) for (const el of page.querySelectorAll('*')) {
        if (el.closest('.hscroll') || el.closest('svg') || el.closest('.cats') || el.children.length) continue;
        const cs = getComputedStyle(el); if (cs.overflowX === 'visible') continue;
        if (el.scrollWidth > el.clientWidth + 2 && el.clientWidth > 0) clip.push(el.tagName + '.' + (el.getAttribute('class') || '') + ' ' + el.clientWidth + '<' + el.scrollWidth);
      }
      const missUse = []; for (const u of document.querySelectorAll('use')) { const id = (u.getAttribute('href') || '').slice(1); if (!id || !document.getElementById(id)) missUse.push(id || '(empty)'); }
      const sb = document.getElementById('sidebar'); const sbr = sb.getBoundingClientRect();
      return {
        vw: innerWidth, sbw: Math.round(sbr.width), sbN: sb.children.length, vr: [Math.round(vr.left), Math.round(vr.top), Math.round(vr.width), Math.round(vr.height)],
        docOvf: document.documentElement.scrollWidth - innerWidth, viewOvf: v.scrollWidth - v.clientWidth,
        pageH: page ? page.scrollHeight : 0, viewH: v.clientHeight,
        bad: bad.slice(0, 6), badN: bad.length, clip: clip.slice(0, 4), clipN: clip.length, missUse: [...new Set(missUse)],
        tabs: getComputedStyle(document.getElementById('tabbar')).display,
      };
    })()`);
    const logs = b.logs.filter(l => l.type === 'error' || l.type === 'exception').map(l => l.text.slice(0, 200));
    const issues = [];
    if (info.docOvf > 0) issues.push('DOC_OVF=' + info.docOvf);
    if (info.viewOvf > 0) issues.push('VIEW_OVF=' + info.viewOvf);
    if (info.badN) issues.push('BAD(' + info.badN + ') ' + info.bad.join(' | '));
    if (info.clipN) issues.push('CLIP(' + info.clipN + ') ' + info.clip.join(' | '));
    if (info.missUse.length) issues.push('MISS_ICON ' + info.missUse.join(','));
    if (info.tabs !== 'none') issues.push('TABBAR=' + info.tabs);
    if (info.sbN === 0) issues.push('SIDEBAR_EMPTY');
    if (logs.length) issues.push('LOGS ' + logs.join(' ; '));
    if (issues.length) fails++;
    console.log(`[${vp.name} ${vp.w}×${vp.h}] ${name.padEnd(10)} sb=${info.sbw} view=${info.vr.join(',')} h=${info.pageH}/${info.viewH} ${issues.length ? '❌ ' + issues.join('  ') : 'ok'}`);
    await b.shot(`shots/w/${vp.name}_${name}.png`);
  }
  await b.close();
}
console.log(fails ? `\n${fails} route(s) with issues` : '\nall clean');
process.exit(0);

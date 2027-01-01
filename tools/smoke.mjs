import { launch, sleep } from './cdp.mjs';
const ROOT = process.env.DWELL_URL || 'http://127.0.0.1:8787/index.html';
const b = await launch({ dpr: 1 });
await b.goto(ROOT + '#/home', 400);
const devs = JSON.parse(await b.eval(`JSON.stringify(QJ.store.devices.map(d => '#/device/' + d.id))`));
const routes = ['#/home', '#/room/living', '#/room/master', '#/room/second', '#/room/kitchen', '#/room/study', '#/room/balcony', '#/devices', ...devs, '#/smart', '#/security', '#/energy', '#/messages', '#/me', '#/family', '#/ecosystems', '#/add'];
const report = [];
for (const r of routes) {
  b.logs.length = 0;
  await b.eval(`location.hash = ${JSON.stringify(r)}`);
  await sleep(420);
  const info = await b.eval(`(() => {
    const v = document.getElementById('view'); const page = v.firstElementChild;
    let bad = [];
    if (page) for (const el of page.querySelectorAll('*')) {
      if (el.closest('.hscroll')) continue;
      const r = el.getBoundingClientRect();
      if (r.width && (r.right > window.innerWidth + 1 || r.left < -1) && !el.matches('.hero-glow')) bad.push(el.tagName + '.' + (el.getAttribute('class')||'') + ' ' + Math.round(r.left) + '→' + Math.round(r.right));
    }
    const missUse = []; for (const u of document.querySelectorAll('use')) { const id = (u.getAttribute('href')||'').slice(1); if (!id || !document.getElementById(id)) missUse.push(id || '(empty)'); }
    return { missUse: [...new Set(missUse)], h: page ? page.scrollHeight : 0, overflowX: document.documentElement.scrollWidth - window.innerWidth, bad: bad.slice(0, 4), textLen: v.innerText.length, tabs: document.getElementById('tabbar').style.display };
  })()`);
  const name = r.replace(/[#/]+/g, '_').replace(/^_/, '');
  if (!r.startsWith('#/device/')) await b.shot('shots/m/' + name + '.png');
  report.push({ r, ...info, logs: b.logs.map(l => l.type + ': ' + l.text.slice(0, 260)) });
}
for (const x of report) console.log([x.r, x.missUse.length ? 'MISSING_ICON ' + x.missUse.join(',') : '', 'h=' + x.h, 'text=' + x.textLen, 'tabs=' + x.tabs, 'ovf=' + x.overflowX, x.bad.length ? 'BAD ' + x.bad.join(' | ') : '', x.logs.length ? 'LOGS ' + x.logs.join(' || ') : ''].join('  '));
await b.close(); process.exit(0);

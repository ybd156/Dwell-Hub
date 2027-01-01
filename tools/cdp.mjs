// 极简 CDP 驱动：不依赖第三方包，用 Node 内置 WebSocket 驱动 Playwright 自带的 headless_shell
import { spawn } from 'node:child_process';
import { writeFileSync, mkdirSync, existsSync } from 'node:fs';
import { setTimeout as sleep } from 'node:timers/promises';

const SHELL = process.env.HOME + '/.cache/ms-playwright/chromium_headless_shell-1187/chrome-linux/headless_shell';

export async function launch({ port = 9333, width = 390, height = 844, dpr = 2, mobile = true } = {}) {
  const proc = spawn(SHELL, [
    '--headless', '--no-sandbox', '--disable-gpu', '--hide-scrollbars', '--mute-audio',
    '--allow-file-access-from-files', '--disable-dev-shm-usage', '--force-color-profile=srgb',
    `--remote-debugging-port=${port}`, 'about:blank',
  ], { stdio: ['ignore', 'ignore', 'ignore'] });

  let targets = null;
  for (let i = 0; i < 60; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/list`);
      targets = await r.json();
      if (targets.some(t => t.type === 'page')) break;
    } catch (e) { /* not ready */ }
    await sleep(150);
  }
  const page = targets && targets.find(t => t.type === 'page');
  if (!page) throw new Error('no page target');

  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
  let seq = 0;
  const pending = new Map();
  const listeners = [];
  const logs = [];
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.id && pending.has(msg.id)) {
      const { res, rej } = pending.get(msg.id); pending.delete(msg.id);
      if (msg.error) rej(new Error(msg.error.message)); else res(msg.result);
    } else if (msg.method) {
      if (msg.method === 'Runtime.exceptionThrown') {
        const d = msg.params.exceptionDetails;
        logs.push({ type: 'exception', text: (d.exception && d.exception.description) || d.text, url: d.url, line: d.lineNumber });
      } else if (msg.method === 'Runtime.consoleAPICalled' && (msg.params.type === 'error' || msg.params.type === 'warning')) {
        logs.push({ type: 'console.' + msg.params.type, text: msg.params.args.map(a => a.value ?? a.description ?? '').join(' ') });
      } else if (msg.method === 'Log.entryAdded' && msg.params.entry.level === 'error') {
        logs.push({ type: 'log', text: msg.params.entry.text + ' ' + (msg.params.entry.url || '') });
      }
      listeners.forEach(fn => fn(msg));
    }
  };
  const send = (method, params = {}) => new Promise((res, rej) => { const id = ++seq; pending.set(id, { res, rej }); ws.send(JSON.stringify({ id, method, params })); });
  const once = (method) => new Promise(res => { const fn = (m) => { if (m.method === method) { listeners.splice(listeners.indexOf(fn), 1); res(m.params); } }; listeners.push(fn); });

  await send('Page.enable'); await send('Runtime.enable'); await send('Log.enable');
  await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: dpr, mobile });
  await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

  const api = {
    logs, send, once,
    async metrics(m) { await send('Emulation.setDeviceMetricsOverride', Object.assign({ width, height, deviceScaleFactor: dpr, mobile }, m || {})); },
    async goto(url, wait = 500) {
      const loaded = once('Page.loadEventFired');
      await send('Page.navigate', { url });
      await Promise.race([loaded, sleep(4000)]);
      await sleep(wait);
    },
    async eval(expr) {
      const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
      if (r.exceptionDetails) throw new Error('eval: ' + (r.exceptionDetails.exception?.description || r.exceptionDetails.text));
      return r.result.value;
    },
    async click(sel) {
      const ok = await api.eval(`(() => { const el = document.querySelector(${JSON.stringify(sel)}); if (!el) return false; el.click(); return true; })()`);
      if (!ok) throw new Error('click: not found ' + sel);
      await sleep(180);
    },
    async tap(sel, index = 0) {
      const box = await api.eval(`(() => { const el = document.querySelectorAll(${JSON.stringify(sel)})[${index}]; if (!el) return null; el.scrollIntoView({block:'center'}); const r = el.getBoundingClientRect(); return {x:r.left+r.width/2, y:r.top+r.height/2}; })()`);
      if (!box) throw new Error('tap: not found ' + sel + ' #' + index);
      await api.tapAt(box.x, box.y);
    },
    async tapAt(x, y) {
      await send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] });
      await sleep(40);
      await send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await sleep(220);
    },
    async drag(sel, dx, dy, steps = 8) {
      const box = await api.eval(`(() => { const el = document.querySelector(${JSON.stringify(sel)}); if (!el) return null; const r = el.getBoundingClientRect(); return {x:r.left+r.width/2, y:r.top+r.height/2}; })()`);
      if (!box) throw new Error('drag: not found ' + sel);
      await send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: box.x, y: box.y }] });
      for (let i = 1; i <= steps; i++) {
        await send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: box.x + dx * i / steps, y: box.y + dy * i / steps }] });
        await sleep(20);
      }
      await send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await sleep(200);
    },
    async wheel(dy, x = width / 2, y = height / 2) {
      await send('Input.dispatchMouseEvent', { type: 'mouseWheel', x, y, deltaX: 0, deltaY: dy });
      await sleep(300);
    },
    async shot(file, opts = {}) {
      const r = await send('Page.captureScreenshot', Object.assign({ format: 'png', fromSurface: true }, opts));
      mkdirSync(file.replace(/\/[^/]+$/, ''), { recursive: true });
      writeFileSync(file, Buffer.from(r.data, 'base64'));
      return file;
    },
    async fullShot(file) {
      const h = await api.eval('Math.max(document.getElementById("view").scrollHeight, document.getElementById("app").scrollHeight)');
      const m = await send('Page.getLayoutMetrics');
      const cw = m.cssContentSize.width, ch = m.cssContentSize.height;
      const r = await send('Page.captureScreenshot', { format: 'png', fromSurface: true, captureBeyondViewport: true, clip: { x: 0, y: 0, width: cw, height: ch, scale: 1 } });
      mkdirSync(file.replace(/\/[^/]+$/, ''), { recursive: true });
      writeFileSync(file, Buffer.from(r.data, 'base64'));
      return { file, cw, ch };
    },
    async close() { try { await Promise.race([send('Browser.close'), sleep(600)]); } catch (e) {} proc.kill('SIGKILL'); },
  };
  return api;
}

export { sleep };

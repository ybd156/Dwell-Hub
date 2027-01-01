#!/usr/bin/env node
// 栖居中枢 · 模拟家居端到端验收
// 用法：node hub/scripts/e2e-sim.mjs [dwelld 可执行文件路径]
// 做的事：启动 `dwelld --sim`（回环模拟网关 + 真实协议适配器），通过 REST / WebSocket 验证：
//   1. 健康检查与三个生态适配器在线；6 台模拟设备全部上线且初始属性正确
//   2. 米家 / 美的 / 格力 三类命令都能下发并得到真实回执，设备影子随状态变化
//   3. 非法值、只读能力、未知设备、畸形请求返回正确的 4xx
//   4. WebSocket 首帧快照 + 状态推送 + 命令回执
//   5. 局域网命令往返延迟（P50 / P95 / 最大值），P95 目标 < 150 ms
//   6. 运行期该进程的所有网络套接字对端均为回环地址（模拟模式不触达外网）
// 注意：这是对**模拟网关**的验收，不代表真机已验证。

import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import fs from 'node:fs';
import net from 'node:net';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const bin = process.argv[2] ? path.resolve(process.argv[2]) : path.join(root, 'target/debug/dwelld');
const P95_TARGET_MS = 150;

const results = [];
let failed = 0;
function check(name, cond, detail = '') {
  results.push({ name, ok: !!cond, detail });
  if (!cond) failed++;
  console.log(`${cond ? '  ✓' : '  ✗'} ${name}${detail ? ' — ' + detail : ''}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.once('error', reject);
    s.listen(0, '127.0.0.1', () => {
      const p = s.address().port;
      s.close(() => resolve(p));
    });
  });
}

async function waitFor(fn, timeoutMs, interval = 80) {
  const deadline = Date.now() + timeoutMs;
  let last;
  while (Date.now() < deadline) {
    last = await fn();
    if (last) return last;
    await sleep(interval);
  }
  return last;
}

function pct(sorted, p) {
  if (!sorted.length) return NaN;
  const idx = Math.max(0, Math.ceil((p / 100) * sorted.length) - 1);
  return sorted[idx];
}

// ---------- /proc 套接字对端检查 ----------
function decodeAddr(hex, v6) {
  if (!v6) {
    const b = Buffer.from(hex, 'hex').reverse();
    return Array.from(b).join('.');
  }
  const words = hex.match(/.{8}/g) || [];
  const bytes = [];
  for (const w of words) bytes.push(...Buffer.from(w, 'hex').reverse());
  const groups = [];
  for (let i = 0; i < 16; i += 2) groups.push(((bytes[i] << 8) | bytes[i + 1]).toString(16));
  return groups.join(':');
}
function isLoopbackOrZero(ip) {
  return ip.startsWith('127.') || ip === '0.0.0.0' || ip === '0:0:0:0:0:0:0:0' || ip === '0:0:0:0:0:0:0:1' || ip.startsWith('0:0:0:0:0:ffff:7f');
}
function collectPeers(pid) {
  const inodes = new Set();
  for (const fd of fs.readdirSync(`/proc/${pid}/fd`)) {
    try {
      const l = fs.readlinkSync(`/proc/${pid}/fd/${fd}`);
      const m = /^socket:\[(\d+)\]$/.exec(l);
      if (m) inodes.add(m[1]);
    } catch {}
  }
  const peers = [];
  for (const f of ['tcp', 'tcp6', 'udp', 'udp6']) {
    let lines;
    try {
      lines = fs.readFileSync(`/proc/${pid}/net/${f}`, 'utf8').trim().split('\n').slice(1);
    } catch {
      continue;
    }
    for (const line of lines) {
      const cols = line.trim().split(/\s+/);
      if (cols.length < 10 || !inodes.has(cols[9])) continue;
      const v6 = f.endsWith('6');
      const [lHex, lPort] = cols[1].split(':');
      const [rHex, rPort] = cols[2].split(':');
      const localIp = decodeAddr(lHex, v6);
      const remoteIp = decodeAddr(rHex, v6);
      peers.push({
        proto: f,
        local: `${localIp}:${parseInt(lPort, 16)}`,
        remote: `${remoteIp}:${parseInt(rPort, 16)}`,
        state: cols[3],
        loopback: isLoopbackOrZero(localIp) && isLoopbackOrZero(remoteIp),
      });
    }
  }
  return peers;
}

// ---------- 启动 dwelld --sim ----------
if (!fs.existsSync(bin)) {
  console.error(`找不到 ${bin}，请先构建：cd hub && source ./env.sh && cargo build -p dwelld`);
  process.exit(2);
}
const port = await freePort();
const base = `http://127.0.0.1:${port}/api/v1`;
const logLines = [];
const child = spawn(bin, ['--sim', '--bind', `127.0.0.1:${port}`], {
  cwd: root,
  env: { ...process.env, RUST_LOG: process.env.RUST_LOG || 'info', NO_COLOR: '1' },
  stdio: ['ignore', 'pipe', 'pipe'],
});
child.stdout.on('data', (d) => logLines.push(...d.toString().split('\n').filter(Boolean)));
child.stderr.on('data', (d) => logLines.push(...d.toString().split('\n').filter(Boolean)));
let exited = false;
child.on('exit', () => (exited = true));

async function api(method, p, body) {
  const headers = {};
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  const res = await fetch(base + p, {
    method,
    headers,
    body: body === undefined ? undefined : typeof body === 'string' ? body : JSON.stringify(body),
  });
  let json = null;
  try {
    json = await res.json();
  } catch {}
  return { status: res.status, json };
}
const devPath = (id) => `/devices/${encodeURIComponent(id)}`;
async function command(device, capability, value) {
  const t0 = performance.now();
  const r = await api('POST', `${devPath(device)}/commands`, { capability, value });
  return { ...r, ms: performance.now() - t0 };
}
async function waitProp(device, key, expected, timeoutMs = 9000) {
  let last;
  const ok = await waitFor(async () => {
    const r = await api('GET', devPath(device));
    last = r.json?.properties?.[key];
    return JSON.stringify(last) === JSON.stringify(expected);
  }, timeoutMs);
  return { ok: !!ok, last };
}
async function expectCommand(device, capability, value, propKey, expected, timeoutMs = 9000) {
  const r = await command(device, capability, value);
  const okAck = r.status === 200 && r.json?.ok === true;
  if (!okAck) {
    check(`命令 ${device} ${capability}=${JSON.stringify(value)}`, false, `HTTP ${r.status} ${JSON.stringify(r.json)}`);
    return false;
  }
  const p = await waitProp(device, propKey, expected, timeoutMs);
  check(
    `命令 ${device} ${capability}=${JSON.stringify(value)} → ${propKey}=${JSON.stringify(expected)}`,
    p.ok,
    `${r.ms.toFixed(1)} ms${p.ok ? '' : `，实际 ${JSON.stringify(p.last)}`}`,
  );
  return p.ok;
}

let exitCode = 1;
try {
  const healthy = await waitFor(async () => {
    if (exited) return false;
    try {
      const r = await api('GET', '/health');
      return r.status === 200 && r.json?.status === 'ok';
    } catch {
      return false;
    }
  }, 15000, 100);
  if (!healthy) throw new Error('dwelld 未在 15s 内就绪');
  const health = await api('GET', '/health');
  console.log(`\ndwelld pid=${child.pid} bind=127.0.0.1:${port} version=${health.json.version}`);

  console.log('\n[1] 启动与设备发现');
  check('健康检查 ok', health.json.status === 'ok' && health.json.backend_ok === true, JSON.stringify(health.json));
  const adapters = await api('GET', '/adapters');
  check('三个生态适配器全部 connected', adapters.status === 200 && adapters.json.length === 3 && adapters.json.every((a) => a.connected), adapters.json.map((a) => `${a.eco}:${a.connected}`).join(' '));

  // 米家设备先以「上线、属性为空」出现，随后适配器按参考实现逐属性 proxy/get（同设备 ≥0.1s 间隔）补齐初始值；
  // 因此这里等到 6 台在线且米家三台的初始属性都已回填再断言。
  const snapReady = await waitFor(async () => {
    const s = await api('GET', '/snapshot');
    if (s.status !== 200 || s.json?.devices?.length !== 6 || !s.json.devices.every((d) => d.online)) return null;
    const required = {
      'mijia:100000000001': ['on', 'bri', 'ct'],
      'mijia:100000000002': ['on'],
      'mijia:100000000003': ['open'],
    };
    const xiaomiReady = Object.entries(required).every(([id, keys]) => {
      const d = s.json.devices.find((x) => x.id === id);
      return d && keys.every((k) => Object.prototype.hasOwnProperty.call(d.properties || {}, k));
    });
    return xiaomiReady ? s.json : null;
  }, 8000, 100);
  check('设备影子出现 6 台设备且全部在线', !!snapReady, snapReady ? snapReady.devices.map((d) => d.id).join(', ') : '超时');
  if (!snapReady) throw new Error('设备影子未就绪');
  const byId = Object.fromEntries(snapReady.devices.map((d) => [d.id, d]));
  check('米家台灯初始属性 on/bri/ct', byId['mijia:100000000001']?.type === 'light' && byId['mijia:100000000001'].properties.on === true && byId['mijia:100000000001'].properties.bri === 60 && byId['mijia:100000000001'].properties.ct === 4000, JSON.stringify(byId['mijia:100000000001']?.properties));
  check('客厅灯控初始 on=true', byId['mijia:100000000002']?.type === 'switch' && byId['mijia:100000000002'].properties.on === true, JSON.stringify(byId['mijia:100000000002']?.properties));
  check('阳台门窗初始 open=false（闭合）', byId['mijia:100000000003']?.type === 'sensor' && byId['mijia:100000000003'].properties.open === false, JSON.stringify(byId['mijia:100000000003']?.properties));
  check('美的空调初始属性', byId['midea:151234567890123']?.type === 'ac' && byId['midea:151234567890123'].properties.on === true && byId['midea:151234567890123'].properties.mode === 'cool' && byId['midea:151234567890123'].properties.target === 26 && byId['midea:151234567890123'].properties.indoor === 28.5, JSON.stringify(byId['midea:151234567890123']?.properties));
  check('美的热水器初始属性', byId['midea:151234567890124']?.type === 'water_heater' && byId['midea:151234567890124'].properties.on === true && byId['midea:151234567890124'].properties.target === 55 && byId['midea:151234567890124'].properties.water_temp === 42 && byId['midea:151234567890124'].properties.heating === true, JSON.stringify(byId['midea:151234567890124']?.properties));
  check('格力空调初始属性', byId['gree:00005e005301']?.type === 'ac' && byId['gree:00005e005301'].properties.on === true && byId['gree:00005e005301'].properties.target === 26 && byId['gree:00005e005301'].properties.mode === 'cool', JSON.stringify(byId['gree:00005e005301']?.properties));

  console.log('\n[2] WebSocket：首帧快照 / 状态推送 / 命令回执');
  const wsFrames = [];
  const ws = new WebSocket(`ws://127.0.0.1:${port}/api/v1/ws`);
  await new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error('ws open timeout')), 5000);
    ws.onopen = () => { clearTimeout(t); resolve(); };
    ws.onerror = (e) => { clearTimeout(t); reject(new Error('ws error ' + (e?.message || ''))); };
  });
  ws.onmessage = (ev) => {
    try { wsFrames.push(JSON.parse(ev.data)); } catch {}
  };
  const firstSnap = await waitFor(() => wsFrames.find((f) => f.type === 'snapshot'), 3000);
  check('WS 首帧为 snapshot，含 6 台设备', firstSnap?.snapshot?.devices?.length === 6, `seq=${firstSnap?.snapshot?.seq}`);

  await command('mijia:100000000002', 'power', true);
  const mjPush = await waitFor(() => wsFrames.find((f) => f.type === 'state_changed' && f.patch?.device_id === 'mijia:100000000002' && f.patch?.properties?.on === true), 3000);
  check('WS 收到米家 state_changed（网关属性推送）', !!mjPush, mjPush ? `source=${mjPush.patch.source} seq=${mjPush.seq}` : '未收到');
  check('WS 收到米家 command_ack', !!wsFrames.find((f) => f.type === 'command_ack' && f.ack?.device_id === 'mijia:100000000002' && f.ack?.ok === true));

  await command('midea:151234567890123', 'target_temp', 24);
  const mdPush = await waitFor(() => wsFrames.find((f) => f.type === 'state_changed' && f.patch?.device_id === 'midea:151234567890123' && f.patch?.properties?.target === 24), 9000);
  check('WS 收到美的 state_changed', !!mdPush, mdPush ? `source=${mdPush.patch.source} seq=${mdPush.seq}` : '9s 内未收到');

  await command('gree:00005e005301', 'target_temp', 24);
  const grPush = await waitFor(() => wsFrames.find((f) => f.type === 'state_changed' && f.patch?.device_id === 'gree:00005e005301' && f.patch?.properties?.target === 24), 13000);
  check('WS 收到格力 state_changed', !!grPush, grPush ? `source=${grPush.patch.source} seq=${grPush.seq}` : '13s 内未收到');
  ws.close();

  console.log('\n[3] 三生态命令闭环');
  await expectCommand('mijia:100000000001', 'power', false, 'on', false);
  await expectCommand('mijia:100000000001', 'brightness', 42, 'bri', 42);
  await expectCommand('mijia:100000000001', 'color_temp', 3200, 'ct', 3200);
  await expectCommand('mijia:100000000001', 'power', true, 'on', true);
  await expectCommand('mijia:100000000002', 'power', false, 'on', false);
  await expectCommand('midea:151234567890123', 'power', false, 'on', false);
  await expectCommand('midea:151234567890123', 'power', true, 'on', true);
  await expectCommand('midea:151234567890123', 'mode', 'heat', 'mode', 'heat');
  await expectCommand('midea:151234567890123', 'target_temp', 24, 'target', 24);
  await expectCommand('midea:151234567890124', 'target_temp', 60, 'target', 60);
  await expectCommand('midea:151234567890124', 'power', false, 'on', false);
  await expectCommand('gree:00005e005301', 'power', false, 'on', false);
  await expectCommand('gree:00005e005301', 'power', true, 'on', true);
  await expectCommand('gree:00005e005301', 'mode', 'heat', 'mode', 'heat');
  await expectCommand('gree:00005e005301', 'target_temp', 23, 'target', 23);

  console.log('\n[4] 异常输入');
  const badVal = await command('gree:00005e005301', 'target_temp', 99);
  check('越界值 → 422 invalid', badVal.status === 422 && badVal.json?.code === 'invalid', `${badVal.status} ${badVal.json?.code} ${badVal.json?.message ?? ''}`);
  const ro = await command('mijia:100000000003', 'power', true);
  check('只读传感器下发能力 → 422 unsupported', ro.status === 422 && ro.json?.code === 'unsupported', `${ro.status} ${ro.json?.code}`);
  const nf = await command('mijia:nope', 'power', true);
  check('未知设备 → 404', nf.status === 404, `${nf.status} ${nf.json?.error ?? ''}`);
  const mal = await api('POST', `${devPath('mijia:100000000001')}/commands`, '{"capability":');
  check('畸形 JSON → 400', mal.status === 400, `${mal.status}`);
  const mideaBad = await command('midea:151234567890124', 'target_temp', 5);
  check('美的热水器温度越界 → 422', mideaBad.status === 422 && mideaBad.json?.code === 'invalid', `${mideaBad.status} ${mideaBad.json?.message ?? ''}`);

  console.log('\n[5] 局域网命令延迟（串行，含协议往返与设备确认）');
  const lat = { mijia: [], midea: [], gree: [] };
  for (let i = 0; i < 30; i++) {
    const r = await command('mijia:100000000001', 'brightness', 30 + (i % 50));
    if (r.json?.ok) lat.mijia.push(r.ms);
  }
  for (let i = 0; i < 30; i++) {
    const r = await command('midea:151234567890123', 'target_temp', 20 + (i % 8));
    if (r.json?.ok) lat.midea.push(r.ms);
  }
  for (let i = 0; i < 30; i++) {
    const r = await command('gree:00005e005301', 'target_temp', 18 + (i % 8));
    if (r.json?.ok) lat.gree.push(r.ms);
  }
  const all = [];
  const summary = {};
  for (const [eco, arr] of Object.entries(lat)) {
    const s = [...arr].sort((a, b) => a - b);
    summary[eco] = { n: s.length, p50: +pct(s, 50).toFixed(1), p95: +pct(s, 95).toFixed(1), max: +s[s.length - 1].toFixed(1) };
    all.push(...arr);
    check(`${eco} 30 次命令全部 ok`, arr.length === 30, `P50 ${summary[eco].p50} ms / P95 ${summary[eco].p95} ms / max ${summary[eco].max} ms`);
  }
  const sortedAll = [...all].sort((a, b) => a - b);
  const overall = { n: sortedAll.length, p50: +pct(sortedAll, 50).toFixed(1), p95: +pct(sortedAll, 95).toFixed(1), max: +sortedAll[sortedAll.length - 1].toFixed(1) };
  check(`整体 P95 < ${P95_TARGET_MS} ms`, overall.p95 < P95_TARGET_MS, `P50 ${overall.p50} ms / P95 ${overall.p95} ms / max ${overall.max} ms（共 ${overall.n} 次）`);

  console.log('\n[6] 运行期套接字对端（模拟模式应全部为回环）');
  // 触发一次轮询窗口后再采集，覆盖 TCP / UDP（含 mDNS 组播、UDP 7000、TCP 6444、mTLS MQTT）
  await sleep(1200);
  const peers = collectPeers(child.pid);
  const nonLoop = peers.filter((p) => !p.loopback);
  const protos = [...new Set(peers.map((p) => p.proto))].sort().join('/');
  check('进程所有套接字对端均为回环/未指定地址', nonLoop.length === 0, `共 ${peers.length} 个套接字（${protos}）${nonLoop.length ? '，非回环：' + JSON.stringify(nonLoop) : ''}`);

  const report = {
    when: new Date().toISOString(),
    binary: bin,
    build: /release/.test(bin) ? 'release（cargo build --release -p dwelld）' : 'debug（cargo build -p dwelld）',
    version: health.json.version,
    devices: snapReady.devices.map((d) => `${d.id} ${d.type}`),
    latency: { perEco: summary, overall },
    wsEvents: wsFrames.map((f) => f.type),
    sockets: peers,
    checks: { total: results.length, failed },
  };
  const out = path.join(root, 'target', 'e2e-sim-report.json');
  fs.mkdirSync(path.dirname(out), { recursive: true });
  fs.writeFileSync(out, JSON.stringify(report, null, 2));
  console.log(`\n报告已写入 ${path.relative(root, out)}`);

  exitCode = failed === 0 ? 0 : 1;
} catch (e) {
  console.error('\n验收中断：', e?.stack || e);
  exitCode = 2;
} finally {
  child.kill('SIGTERM');
  const stopped = await waitFor(() => exited, 5000, 50);
  if (!stopped) child.kill('SIGKILL');
  if (exitCode !== 0) {
    console.error('\n--- dwelld 日志（末尾 25 行）---');
    console.error(logLines.slice(-25).join('\n'));
  }
  console.log(`\n结果：${results.filter((r) => r.ok).length}/${results.length} 项通过，${failed} 项失败${exitCode === 0 ? ' ✔' : ''}`);
  process.exit(exitCode);
}

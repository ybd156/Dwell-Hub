#!/usr/bin/env node
// 栖居中枢 · 真机接入体检 / 配置向导（无第三方依赖，Node 18+）
//
//   node scripts/real-doctor.mjs --init [--config hub.json]   生成真机配置模板（权限 0600，不覆盖已有文件）
//   node scripts/real-doctor.mjs --config hub.json            校验配置 + 探测设备可达性/证书
//
// 只读：除 --init 外不写任何文件；任何 token/key/私钥内容都不会打印。

import fs from 'node:fs';
import path from 'node:path';
import net from 'node:net';
import tls from 'node:tls';
import crypto from 'node:crypto';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const flag = (name) => args.includes(name);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : fallback;
};

function template() {
  return {
    home: { id: 'home-1', name: '我的家', timezone: 'Asia/Shanghai' },
    bind: '127.0.0.1:8787',
    static_dir: '..',
    data_dir: './data-real',
    xiaomi: {
      uid: '',
      virtual_did: '',
      group_id: '',
      client_cert_pem_file: './secrets/xiaomi/client.pem',
      client_key_pem_file: './secrets/xiaomi/client.key',
      ca_pem_file: './secrets/xiaomi/mijia-ca.pem',
      hub_ip: '',
      hub_port: 8883,
      request_timeout_ms: 10000,
    },
    midea: {
      poll_interval_ms: 10000,
      devices: [
        { id: '', ip: '', port: 6444, token_hex: '', key_hex: '', kind: 'ac', name: '美的空调', model: null },
        { id: '', ip: '', port: 6444, token_hex: '', key_hex: '', kind: 'e2', name: '美的热水器', model: null },
      ],
    },
    gree: {
      poll_interval_ms: 15000,
      devices: [{ mac: '', ip: '', port: 7000, key_hex: null, encryption: 'auto', name: '格力空调', model: null }],
    },
  };
}

const configArg = opt('--config', path.join(HERE, '..', 'hub.json'));
const configPath = path.resolve(process.cwd(), configArg);

if (flag('--init')) {
  if (fs.existsSync(configPath)) {
    console.error(`已存在配置文件，不覆盖：${configPath}`);
    process.exit(1);
  }
  fs.mkdirSync(path.dirname(configPath), { recursive: true });
  fs.writeFileSync(configPath, JSON.stringify(template(), null, 2) + '\n', { mode: 0o600 });
  console.log(`已生成真机配置模板：${configPath}（权限 0600，已加入 .gitignore 由你自行确认）`);
  console.log('下一步：填入家庭信息、设备 IP 与凭证，然后运行：');
  console.log(`  node scripts/real-doctor.mjs --config ${configArg}`);
  process.exit(0);
}

const findings = [];
const add = (level, eco, msg) => findings.push({ level, eco, msg });
const errors = () => findings.filter((f) => f.level === 'error');
const warnings = () => findings.filter((f) => f.level === 'warn');

function readConfig() {
  let text;
  try {
    text = fs.readFileSync(configPath, 'utf8');
  } catch (e) {
    add('error', 'config', `读取失败：${configPath}（${e.code || e.message}）。可先用 --init 生成模板`);
    return null;
  }
  try {
    return JSON.parse(text);
  } catch (e) {
    add('error', 'config', `JSON 解析失败：${e.message}`);
    return null;
  }
}

const cfg = readConfig();
if (!cfg) finish();

const base = path.dirname(configPath);
const resolve = (p) => (path.isAbsolute(p) ? p : path.resolve(base, p));
const isPlaceholder = (s) => typeof s !== 'string' || s.trim() === '' || /[<>{}]/.test(s);
const isIpv4 = (s) => typeof s === 'string' && /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.test(s) && s.split('.').every((n) => +n >= 0 && +n <= 255);
const hexBytes = (s) => {
  if (typeof s !== 'string') return null;
  const t = s.replace(/\s+/g, '');
  if (t.length === 0 || t.length % 2 !== 0 || !/^[0-9a-fA-F]+$/.test(t)) return null;
  return t.length / 2;
};

// ---------- 通用配置 ----------
if (cfg.home && typeof cfg.home.name === 'string' && cfg.home.name.trim() === '') add('error', 'config', 'home.name 不能为空');
if (cfg.bind !== undefined && !/^[0-9a-zA-Z.:[\]]+$/.test(String(cfg.bind))) add('error', 'config', 'bind 格式应类似 127.0.0.1:8787 或 0.0.0.0:8787');
const staticDir = cfg.static_dir ? resolve(cfg.static_dir) : null;
if (staticDir && !fs.existsSync(path.join(staticDir, 'index.html'))) add('warn', 'config', `static_dir 下没有 index.html：${staticDir}（前端页面将无法打开）`);
if (cfg.data_dir && !fs.existsSync(resolve(cfg.data_dir))) add('info', 'config', `data_dir 尚未创建，首次启动会自动创建：${resolve(cfg.data_dir)}（请备份其中的 dwell.db 与 master.key）`);
if (cfg.bind && cfg.bind.startsWith('0.0.0.0')) add('warn', 'config', 'bind=0.0.0.0 会暴露到局域网，而中枢目前无认证、无 TLS；仅在可信局域网临时使用');
for (const key of Object.keys(cfg)) {
  if (!['home', 'bind', 'static_dir', 'data_dir', 'xiaomi', 'midea', 'gree'].includes(key)) add('warn', 'config', `未知顶层字段 ${key}（dwelld 会拒绝含未知字段的配置）`);
}

// ---------- 网络探测 ----------
const noNetwork = flag('--no-network');
function tcpProbe(host, port, timeout = 1500) {
  return new Promise((res) => {
    if (noNetwork) return res({ ok: null, reason: 'skipped' });
    const s = net.connect({ host, port });
    let done = false;
    const end = (r) => { if (!done) { done = true; s.destroy(); res(r); } };
    s.setTimeout(timeout);
    s.once('connect', () => end({ ok: true }));
    s.once('timeout', () => end({ ok: false, reason: `TCP ${timeout} ms 超时` }));
    s.once('error', (e) => end({ ok: false, reason: e.code || e.message }));
  });
}

function tlsProbe(host, port, certPem, keyPem, caPem, timeout = 4000) {
  return new Promise((res) => {
    if (noNetwork) return res({ ok: null, reason: 'skipped' });
    let done = false;
    const end = (r) => { if (!done) { done = true; try { s.destroy(); } catch {} res(r); } };
    // 与适配器一致：校验证书链，但不要求证书 SAN 等于局域网 IP
    const s = tls.connect({ host, port, cert: certPem, key: keyPem, ca: caPem, rejectUnauthorized: true, checkServerIdentity: () => undefined, timeout });
    s.once('secureConnect', () => end({ ok: s.authorized, reason: s.authorized ? 'mTLS 握手成功' : (s.authorizationError || 'TLS 未授权') }));
    s.once('timeout', () => end({ ok: false, reason: `TLS ${timeout} ms 超时` }));
    s.once('error', (e) => end({ ok: false, reason: e.code || e.message }));
  });
}

async function checkXiaomi(x) {
  for (const k of ['uid', 'virtual_did', 'group_id']) {
    if (isPlaceholder(x[k])) add('error', 'xiaomi', `${k} 未填写（从 ha_xiaomi_home 缓存/日志中获取）`);
    else if (x[k] === '1234567890' || x[k] === '1234567890123456789') add('error', 'xiaomi', `${k} 看起来是示例占位值，请换成你账号的真实值`);
  }
  const pems = {};
  for (const [field, label] of [['client_cert_pem_file', '客户端证书'], ['client_key_pem_file', '客户端私钥'], ['ca_pem_file', 'Mijia CA']]) {
    const p = x[field] ? resolve(x[field]) : null;
    if (!p) { add('error', 'xiaomi', `${field} 未配置`); continue; }
    try {
      pems[field] = fs.readFileSync(p, 'utf8');
    } catch (e) {
      add('error', 'xiaomi', `${label} 读取失败：${p}（${e.code || e.message}）`);
    }
  }
  let cert = null;
  if (pems.client_cert_pem_file) {
    try {
      cert = new crypto.X509Certificate(pems.client_cert_pem_file);
      const from = new Date(cert.validFrom);
      const to = new Date(cert.validTo);
      const days = Math.floor((to - Date.now()) / 86400000);
      if (Date.now() < from.getTime()) add('error', 'xiaomi', `客户端证书尚未生效（生效时间 ${from.toISOString()}）`);
      else if (Date.now() > to.getTime()) add('error', 'xiaomi', `客户端证书已过期（${to.toISOString()}）；小米中枢证书有效期通常只有数天，需要重新签发`);
      else if (days < 2) add('warn', 'xiaomi', `客户端证书 ${days} 天后过期（${to.toISOString()}），请尽快重新签发`);
      else add('ok', 'xiaomi', `客户端证书有效，到期 ${to.toISOString()}（约 ${days} 天）`);
      if (cert.subject) add('info', 'xiaomi', `证书 Subject: ${String(cert.subject).replace(/\n/g, ', ')}`);
    } catch (e) {
      add('error', 'xiaomi', `客户端证书不是有效的 PEM X.509：${e.message}`);
    }
  }
  if (pems.client_key_pem_file) {
    try {
      const key = crypto.createPrivateKey(pems.client_key_pem_file);
      if (cert) {
        if (cert.checkPrivateKey(key)) add('ok', 'xiaomi', '客户端证书与私钥匹配');
        else add('error', 'xiaomi', '客户端证书与私钥不匹配（client_cert_pem_file / client_key_pem_file 不是一对）');
      }
    } catch (e) {
      add('error', 'xiaomi', `客户端私钥无法解析：${e.message}`);
    }
  }
  if (pems.ca_pem_file) {
    try {
      new crypto.X509Certificate(pems.ca_pem_file);
      add('ok', 'xiaomi', 'CA 证书可解析');
    } catch (e) {
      add('error', 'xiaomi', `CA 证书不是有效的 PEM X.509：${e.message}`);
    }
  }
  if (x.hub_ip) {
    if (!isIpv4(x.hub_ip)) add('error', 'xiaomi', `hub_ip 不是合法 IPv4：${x.hub_ip}`);
    else {
      const port = x.hub_port || 8883;
      const r = await tlsProbe(x.hub_ip, port, pems.client_cert_pem_file, pems.client_key_pem_file, pems.ca_pem_file);
      if (r.ok === true) add('ok', 'xiaomi', `中枢 ${x.hub_ip}:${port} ${r.reason}`);
      else if (r.ok === false) add('error', 'xiaomi', `中枢 ${x.hub_ip}:${port} 连接失败：${r.reason}（检查 IP、端口 8883、WSL 到局域网的连通性、证书是否被中枢接受）`);
    }
  } else add('warn', 'xiaomi', '未填 hub_ip，将依赖 mDNS 自动发现；WSL2 的 NAT 网络通常收不到局域网 mDNS，建议直接填中枢 IP');
}

async function checkMidea(m) {
  const devices = Array.isArray(m.devices) ? m.devices : [];
  if (devices.length === 0) add('warn', 'midea', 'midea.devices 为空');
  for (let i = 0; i < devices.length; i++) {
    const d = devices[i];
    const tag = `devices[${i}] ${d.name || d.id || ''}`.trim();
    const rawId = String(d.id || '').replace(/^midea:/, '');
    if (!/^(0x[0-9a-fA-F]+|\d+)$/.test(rawId)) add('error', 'midea', `${tag}: id 应为美居 applianceId（十进制或 0x 十六进制），当前为空或非法`);
    const tb = hexBytes(d.token_hex);
    const kb = hexBytes(d.key_hex);
    if (tb === null) add('error', 'midea', `${tag}: token_hex 未填写或不是合法十六进制`);
    else if (tb !== 64) add('error', 'midea', `${tag}: token 应为 64 字节（128 位十六进制），当前 ${tb} 字节`);
    if (kb === null) add('error', 'midea', `${tag}: key_hex 未填写或不是合法十六进制`);
    else if (kb !== 32) add('error', 'midea', `${tag}: key 应为 32 字节（64 位十六进制），当前 ${kb} 字节`);
    const kind = String(d.kind || '').toLowerCase();
    if (!['ac', 'air_conditioner', 'e2', 'electric_water_heater', 'electric', 'e3', 'gas_water_heater', 'gas'].includes(kind)) add('error', 'midea', `${tag}: kind=${d.kind} 不支持（可选 ac / e2 / e3）`);
    if (!isIpv4(d.ip)) { add('error', 'midea', `${tag}: ip 未填写或不是合法 IPv4`); continue; }
    const port = d.port || 6444;
    const r = await tcpProbe(d.ip, port);
    if (r.ok === true) add('ok', 'midea', `${tag}: ${d.ip}:${port} TCP 可达（认证与协议握手由 dwelld 启动后验证）`);
    else if (r.ok === false) add('error', 'midea', `${tag}: ${d.ip}:${port} 不可达：${r.reason}（设备需与中枢同一局域网；WSL2 需能路由到该网段）`);
  }
}

async function checkGree(g) {
  const devices = Array.isArray(g.devices) ? g.devices : [];
  if (devices.length === 0) add('warn', 'gree', 'gree.devices 为空');
  for (let i = 0; i < devices.length; i++) {
    const d = devices[i];
    const tag = `devices[${i}] ${d.name || d.mac || ''}`.trim();
    const mac = String(d.mac || '').replace(/[:\-.]/g, '');
    if (!/^[0-9a-fA-F]{12}$/.test(mac)) add('error', 'gree', `${tag}: mac 应为 12 位十六进制（如 00005e005301）`);
    if (d.key_hex !== null && d.key_hex !== undefined) {
      const kb = hexBytes(d.key_hex);
      if (kb === null) add('error', 'gree', `${tag}: key_hex 不是合法十六进制（不需要可留 null 由运行时 bind 获取）`);
      else if (kb !== 16) add('error', 'gree', `${tag}: key 应为 16 字节（32 位十六进制），当前 ${kb} 字节`);
    }
    if (!isIpv4(d.ip)) { add('error', 'gree', `${tag}: ip 未填写或不是合法 IPv4`); continue; }
    if (!['auto', 'v1', 'v2'].includes(d.encryption || 'auto')) add('error', 'gree', `${tag}: encryption=${d.encryption} 不支持（auto / v1 / v2）`);
    add('info', 'gree', `${tag}: ${d.ip}:${d.port || 7000} UDP 7000 无法离线确认，启动 dwelld 后看 /api/v1/adapters 与日志`);
  }
}

// ---------- 端口占用 ----------
async function checkBind(bind) {
  if (!bind || noNetwork) return;
  const m = /^(?:\[?([^\]]*)\]?:)?(\d+)$/.exec(bind);
  if (!m) return;
  const host = m[1] || '0.0.0.0';
  const port = +m[2];
  await new Promise((res) => {
    const srv = net.createServer();
    srv.once('error', (e) => {
      add('warn', 'config', `bind ${bind} 当前不可用（${e.code}）——若模拟中枢 dwelld --sim 正在运行，请先停掉它再启动真机模式`);
      res();
    });
    srv.once('listening', () => srv.close(() => res()));
    srv.listen(port, host === '0.0.0.0' ? '0.0.0.0' : host);
  });
}

// ---------- 执行 ----------
if (!cfg.xiaomi && !cfg.midea && !cfg.gree) {
  add('error', 'config', 'xiaomi / midea / gree 全部未配置：真机模式至少要配置一个生态');
}
if (cfg.xiaomi) await checkXiaomi(cfg.xiaomi);
else add('info', 'xiaomi', '未配置，跳过（只配置哪个生态就只启动哪个适配器）');
if (cfg.midea) await checkMidea(cfg.midea);
if (cfg.gree) await checkGree(cfg.gree);
await checkBind(cfg.bind || '0.0.0.0:8787');

function finish() {
  if (flag('--json')) {
    console.log(JSON.stringify({ ok: errors().length === 0, findings }, null, 2));
    process.exit(errors().length === 0 ? 0 : 1);
  }
  const icon = { ok: '✓', info: '·', warn: '!', error: '✗' };
  const order = ['config', 'xiaomi', 'midea', 'gree'];
  console.log(`\n栖居中枢 · 真机接入体检  ${configPath}`);
  console.log(noNetwork ? '（已跳过网络探测）' : '');
  for (const eco of order) {
    const list = findings.filter((f) => f.eco === eco);
    if (list.length === 0) continue;
    console.log(`\n[${eco}]`);
    for (const f of list) console.log(`  ${icon[f.level]} ${f.msg}`);
  }
  console.log(`\n结果：${errors().length} 个阻塞项，${warnings().length} 个提醒。`);
  if (errors().length === 0) {
    console.log('配置体检通过。启动真机模式：');
    console.log(`  hub/target/release/dwelld --config ${configPath}`);
    const port = String(cfg.bind || '0.0.0.0:8787').split(':').pop();
    const local = `http://127.0.0.1:${port}`;
    console.log('启动后另开终端验证（connected:true 只代表适配器已启动，设备是否上线看 snapshot 的 online）：');
    console.log(`  curl -s ${local}/api/v1/adapters`);
    console.log(`  curl -s ${local}/api/v1/snapshot`);
  } else {
    console.log('请先解决上面的 ✗ 阻塞项；真实设备型号若与内置 profile 不符，还需要提供设备 MIoT spec 补充 profiles_file。');
  }
  process.exit(errors().length === 0 ? 0 : 1);
}
finish();

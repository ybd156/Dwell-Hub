#!/usr/bin/env node
/*
 * 同名房间合并自测（不需要浏览器 / 中枢）：
 *   node tools/verify-room-merge.mjs
 *
 * 做法：在 node:vm 里按 index.html 的顺序加载 assets/js/data.js + assets/js/bridge.js，
 * 只 stub 掉浏览器全局（window / location / fetch / 定时器）；fetch 永不 resolve，
 * 因此 bridge 停在 connecting 状态，不会触发任何网络请求，只测纯函数
 * QJ.live.syncLiveRooms(devices) 与 QJ.live.mapBackend(device)。
 *
 * 另外：如果本机 http://127.0.0.1:8787 中枢可用，会顺手拉一次真实快照做同样的检查（失败则跳过）。
 */
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (p) => fs.readFileSync(path.join(ROOT, p), 'utf8');

/* ---------------- 装载 bridge.js ---------------- */
const ctx = {
  console,
  location: { protocol: 'http:', pathname: '/', host: '127.0.0.1:8787' },
  fetch: () => new Promise(() => {}), // 永不返回：只测纯函数
  setTimeout: () => 0,
  clearTimeout: () => {},
  setInterval: () => 0,
  clearInterval: () => {},
  AbortController: globalThis.AbortController,
  crypto: globalThis.crypto,
  WebSocket: undefined,
};
ctx.window = ctx;
vm.createContext(ctx);
vm.runInContext(read('assets/js/data.js'), ctx, { filename: 'data.js' });
vm.runInContext(read('assets/js/bridge.js'), ctx, { filename: 'bridge.js' });

const QJ = ctx.window.QJ;
const live = QJ.live;
if (!live || typeof live.syncLiveRooms !== 'function' || typeof live.mapBackend !== 'function') {
  console.error('bridge.js 未暴露 QJ.live.syncLiveRooms / mapBackend');
  process.exit(1);
}

/* ---------------- 迷你断言 ---------------- */
let pass = 0;
const failures = [];
function check(name, cond, detail) {
  if (cond) { pass++; console.log('  ok   ' + name); }
  else { failures.push(name + (detail ? ' → ' + detail : '')); console.log('  FAIL ' + name + (detail ? ' → ' + detail : '')); }
}
function eq(name, actual, expected) {
  check(name, JSON.stringify(actual) === JSON.stringify(expected), '实际 ' + JSON.stringify(actual) + '，期望 ' + JSON.stringify(expected));
}

const PRESET_IDS = ['living', 'master', 'second', 'kitchen', 'study', 'balcony'];

/* 构造一条后端设备快照（字段与 /api/v1/devices 对齐，只保留 mapBackend 用到的） */
function dev(id, type, room_id, room_name, extra) {
  return Object.assign({
    id, name: id, type, eco: 'mijia', proto: 'mijia', model: 'test', online: true,
    capabilities: type === 'light' ? ['power', 'brightness'] : ['power'],
    properties: type === 'light' ? { on: true, brightness: 80 } : { on: true },
    room_id, room_name,
  }, extra || {});
}

/* ============================================================
 * 场景 1：两个生态返回同名「客厅」（room_id 不同）→ 合并成一个房间
 * ============================================================ */
console.log('\n[1] 两个生态同名房间（预设名「客厅」）合并');
live.syncLiveRooms([
  dev('midea-ac', 'ac', 'living', '客厅', { eco: 'midea', properties: { on: true, target_temp: 26, mode: 'cool' } }),
  dev('mi-lamp', 'light', '76001384624', '客厅'),
  dev('mi-plug', 'plug', '76001384624', '客厅'),
]);
{
  const living = QJ.ROOMS.filter((r) => r.name === '客厅');
  eq('QJ.ROOMS 中「客厅」只出现 1 次', living.length, 1);
  eq('客厅复用预设 id/图标/配色', [living[0].id, living[0].icon, living[0].color], ['living', 'sofa', '#1F5A43']);
  eq('不同 room_id 的设备都映射到同一个客厅 key', [live.roomOf['midea-ac'], live.roomOf['mi-lamp'], live.roomOf['mi-plug']], ['living', 'living', 'living']);
  const mapped = [
    { id: 'midea-ac', type: 'ac', eco: 'midea', properties: { on: true, target_temp: 26, mode: 'cool' } },
    { id: 'mi-lamp', type: 'light', eco: 'mijia', properties: { on: true, brightness: 80 } },
    { id: 'mi-plug', type: 'plug', eco: 'mijia', properties: { on: true } },
  ].map((b) => live.mapBackend(b));
  eq('mapBackend 映射后的 device.room 都是 living', mapped.map((d) => d.room), ['living', 'living', 'living']);
  QJ.store.devices = mapped;
  eq('devicesInRoom(living) 命中 3 台', QJ.devicesInRoom('living').length, 3);
}

/* ============================================================
 * 场景 2：全半角 / 首尾与中间空白 → 规范化后同名合并
 * ============================================================ */
console.log('\n[2] 房间名规范化（全半角、空白）');
live.syncLiveRooms([
  dev('a1', 'light', 'r-a', ' 客厅 '),
  dev('a2', 'light', 'r-b', '客 厅'),
  dev('a3', 'light', 'r-c', '客厅\u3000'),   // 全角空格
  dev('a4', 'light', 'r-d', '\u200b客厅'),   // 零宽字符
  dev('b1', 'light', 'r-e', '浴室'),
  dev('b2', 'light', 'r-f', '浴室 '),
  dev('b3', 'light', 'r-g', '浴　室'),        // 全角空格
  dev('b4', 'light', 'r-h', '浴室'),          // 精确同名不同 room_id
]);
{
  eq('4 种写法的「客厅」归到同一个 key', [live.roomOf.a1, live.roomOf.a2, live.roomOf.a3, live.roomOf.a4], ['living', 'living', 'living', 'living']);
  eq('4 台「浴室」归到同一个基于名称的稳定 key', [live.roomOf.b1, live.roomOf.b2, live.roomOf.b3, live.roomOf.b4].every((k) => k === live.roomOf.b1) && /^live-name-[0-9a-f]+$/.test(live.roomOf.b1), true, '得到 ' + live.roomOf.b1);
  eq('基于名称的 key 与 room_id 无关（换 id 仍是同一 key）', live.roomOf.b1, 'live-name-6d745ba4');
  eq('QJ.ROOMS 无重复名称', QJ.ROOMS.length, new Set(QJ.ROOMS.map((r) => r.name)).size);
  eq('QJ.ROOMS 无重复 id', QJ.ROOMS.length, new Set(QJ.ROOMS.map((r) => r.id)).size);
  eq('房间集合 = 客厅 + 浴室', QJ.ROOMS.map((r) => r.name).sort(), ['客厅', '浴室'].sort());
  const bath = QJ.ROOMS.find((r) => r.name === '浴室');
  check('非预设房间有图标与配色', !!bath.icon && !!bath.tint && !!bath.color, JSON.stringify(bath));
  const mapBath = live.mapBackend({ id: 'b1', type: 'light', eco: 'mijia', properties: { on: false } });
  eq('mapBackend 对非预设合并房间同样落到 live-name key', mapBath.room, live.roomOf.b1);
}

/* ============================================================
 * 场景 3：仅「精确同名」合并，不同名不合并
 * ============================================================ */
console.log('\n[3] 不同名不合并');
live.syncLiveRooms([
  dev('x1', 'light', 'r1', '浴室'),
  dev('x2', 'light', 'r2', '卫生间'),
  dev('x3', 'light', 'r3', '主卫'),
]);
{
  const keys = [live.roomOf.x1, live.roomOf.x2, live.roomOf.x3];
  eq('浴室 / 卫生间 / 主卫 是 3 个不同房间', new Set(keys).size, 3);
  eq('QJ.ROOMS 数量为 3', QJ.ROOMS.length, 3);
}

/* ============================================================
 * 场景 4：未分配房间仍单独，且不与其他房间混在一起
 * ============================================================ */
console.log('\n[4] 未分配房间单独成组');
live.syncLiveRooms([
  dev('u1', 'light', '', ''),
  dev('u2', 'light', null, null),
  dev('u3', 'light', '0', '未分配房间'),
  dev('u4', 'light', 'r-live', '客厅'),
]);
{
  eq('3 台未分配设备归到 unassigned', [live.roomOf.u1, live.roomOf.u2, live.roomOf.u3], ['unassigned', 'unassigned', 'unassigned']);
  eq('客厅设备不受影响', live.roomOf.u4, 'living');
  eq('QJ.ROOMS 含 未分配房间 + 客厅', QJ.ROOMS.map((r) => r.name).sort(), ['未分配房间', '客厅'].sort());
  const un = QJ.ROOMS.find((r) => r.id === 'unassigned');
  check('未分配房间有兜底图标', !!un && !!un.icon);
  eq('mapBackend 未分配设备 → unassigned', live.mapBackend({ id: 'u1', type: 'light', eco: 'mijia', properties: { on: false } }).room, 'unassigned');
}

/* ============================================================
 * 场景 5：手工覆盖房间（中枢把该设备的 room_id/room_name 改写成覆盖后的房间）
 *   两个 room_id 同名「客厅」，其中一台被用户改到「厨房」→ 它单独去厨房，其余仍在客厅
 * ============================================================ */
console.log('\n[5] 手工房间覆盖保持现有逻辑');
live.syncLiveRooms([
  dev('m1', 'light', '76001384624', '客厅'),
  dev('m2', 'light', '76001384624', '客厅'),
  dev('m3', 'light', '76001384624', '厨房'), // 用户手工把 m3 覆盖到厨房后，中枢快照返回 room_name=厨房
  dev('k1', 'light', 'kitchen-id', '厨房'),
]);
{
  eq('m1/m2 仍在合并后的客厅', [live.roomOf.m1, live.roomOf.m2], ['living', 'living']);
  eq('被覆盖的 m3 与 k1 同属厨房', [live.roomOf.m3, live.roomOf.k1], ['kitchen', 'kitchen']);
  eq('厨房复用预设', QJ.ROOMS.filter((r) => r.name === '厨房').length, 1);
  eq('mapBackend 覆盖后设备 room = kitchen', live.mapBackend({ id: 'm3', type: 'light', eco: 'mijia', properties: { on: true } }).room, 'kitchen');
}

/* ============================================================
 * 场景 6：真实快照回放（本机中枢在线时）
 * ============================================================ */
console.log('\n[6] 本机中枢真实快照（可选）');
async function realHub() {
  let list;
  try {
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), 2500);
    const res = await fetch('http://127.0.0.1:8787/api/v1/devices', { signal: ctrl.signal });
    clearTimeout(timer);
    if (!res.ok) throw new Error('HTTP ' + res.status);
    const body = await res.json();
    list = Array.isArray(body) ? body : (body.devices || body.items || []);
  } catch (e) {
    console.log('  skip 中枢不可用（' + (e && e.message || e) + '），跳过真实快照回放');
    return;
  }
  if (!list.length) { console.log('  skip 中枢暂无设备，跳过'); return; }
  live.syncLiveRooms(list);
  const names = QJ.ROOMS.map((r) => r.name);
  eq('真实快照：房间名无重复', names.length, new Set(names).size);
  eq('真实快照：房间 id 无重复', QJ.ROOMS.length, new Set(QJ.ROOMS.map((r) => r.id)).size);
  const livingN = QJ.ROOMS.filter((r) => r.name === '客厅').length;
  check('真实快照：「客厅」至多 1 个', livingN <= 1, '出现 ' + livingN + ' 次');
  const mapped = list.map((b) => live.mapBackend(b));
  const orphan = mapped.filter((d) => !QJ.room(d.room));
  eq('真实快照：每台设备 mapBackend 后都落到 QJ.ROOMS 中存在的房间', orphan.map((d) => d.id + '→' + d.room), []);
  const byRoom = {};
  mapped.forEach((d) => { byRoom[d.room] = (byRoom[d.room] || 0) + 1; });
  console.log('  真实房间分布：' + QJ.ROOMS.map((r) => r.name + '×' + (byRoom[r.id] || 0)).join('、'));
  console.log('  设备总数 ' + list.length + '，映射成功 ' + (list.length - orphan.length));
}

await realHub();

console.log('\n========================================');
if (failures.length) {
  console.log('FAILED ' + failures.length + ' 项 / 通过 ' + pass + ' 项');
  failures.forEach((f) => console.log('  - ' + f));
  process.exit(1);
} else {
  console.log('ALL PASSED（' + pass + ' 项断言）');
}

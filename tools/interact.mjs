// 交互回归：真实触摸/点击驱动关键流程，断言状态并留截图
import { launch, sleep } from './cdp.mjs';
import { mkdirSync } from 'node:fs';
mkdirSync('shots/t', { recursive: true });
const ROOT = process.env.DWELL_URL || 'http://127.0.0.1:8787/index.html';
const b = await launch({ dpr: 1 });
const results = [];
const ok = (name, cond, extra = '') => { results.push((cond ? 'PASS ' : 'FAIL ') + name + (extra ? '  [' + extra + ']' : '')); };
const ev = (x) => b.eval(x);
const shot = (n) => b.shot('shots/t/' + n + '.png');
const hash = () => ev('location.hash');
const go = async (h, w = 420) => { await ev(`location.hash=${JSON.stringify(h)}`); await sleep(w); };

await b.goto(ROOT + '#/home', 600);

/* 1. 首页快捷开关 */
const before = await ev(`QJ.getDevice('l-light-main').on`);
await b.tap('[data-toggle="l-light-main"]');
ok('首页开关 客厅主灯 on→off', (await ev(`QJ.getDevice('l-light-main').on`)) === !before);
ok('开关后 UI 同步为关闭', (await ev(`document.querySelector('[data-toggle="l-light-main"]').getAttribute('aria-pressed')`)) === 'false');
await sleep(300); await shot('01-home-toast');
await b.tap('[data-toggle="l-light-main"]');
ok('再次切换恢复', (await ev(`QJ.getDevice('l-light-main').on`)) === before);

/* 2. 场景执行 */
await ev(`document.getElementById('view').scrollTop = 0`); await sleep(150);
await b.tap('[data-act="run-scene"][data-id="movie"]');
const st = JSON.parse(await ev(`JSON.stringify({ m: QJ.getDevice('l-light-main').on, s: QJ.getDevice('l-light-strip'), c: QJ.getDevice('cur-living').pos, toast: (document.querySelector('#toast-root .toast span')||{}).textContent })`));
ok('场景「观影」联动', st.m === false && st.s.on === true && st.s.bri === 25 && st.c === 0, st.toast);
await sleep(250); await shot('02-home-scene-toast');

/* 3. 灯光页：拖环 / 关灯 / 彩色 */
await go('#/device/l-light-main', 550);
await b.drag('#dial', 60, 60, 10);
const bri1 = await ev(`QJ.getDevice('l-light-main').bri`);
ok('拖动圆环改变亮度', typeof bri1 === 'number' && bri1 !== 78 && bri1 >= 1 && bri1 <= 100, 'bri=' + bri1 + ' ui=' + await ev(`document.getElementById('bri-num').textContent`));
await shot('03-dial-dragged');
await b.tap('#light-power');
ok('电源键关灯', (await ev(`QJ.getDevice('l-light-main').on`)) === false);
ok('关灯后 hero 加 off 类', await ev(`document.getElementById('light-hero').classList.contains('off')`));
await sleep(200); await shot('04-light-off');
ok('客厅主灯仅白光无彩色色板', (await ev(`document.querySelectorAll('[data-act="light-color"]').length`)) === 0);
await b.tap('#light-power');
ok('再按电源键开灯', (await ev(`QJ.getDevice('l-light-main').on`)) === true);
await go('#/device/l-light-strip', 500);
await b.tap('[data-act="light-color"][data-hex="#FF6B6B"]');
const strip = JSON.parse(await ev(`JSON.stringify(QJ.getDevice('l-light-strip'))`));
ok('灯带切彩色', strip.colorMode === 'color' && strip.color === '#FF6B6B' && strip.on === true, strip.color);
ok('彩色模式色温提示', (await ev(`document.getElementById('ct-val').textContent`)).includes('切回白光'));
await sleep(200); await shot('05-strip-color');
// 拖色温滑块 → 切回白光（用 input 事件模拟）
await ev(`(() => { const r = document.getElementById('ct-range'); r.value = 5000; r.dispatchEvent(new Event('input', { bubbles: true })); r.dispatchEvent(new Event('change', { bubbles: true })); })()`);
await sleep(200);
ok('拖动色温切回白光', (await ev(`QJ.getDevice('l-light-strip').colorMode`)) === 'white' && (await ev(`QJ.getDevice('l-light-strip').ct`)) === 5000);
await shot('06-strip-white');

/* 4. 空调 */
await go('#/device/ac-living', 500);
const t0 = await ev(`QJ.getDevice('ac-living').target`);
await b.tap('[data-act="ac-step"][data-d="1"]');
ok('空调升温 +1', (await ev(`QJ.getDevice('ac-living').target`)) === t0 + 1, t0 + '→' + await ev(`QJ.getDevice('ac-living').target`));
ok('温度上限 30 拦截', await (async () => { await ev(`QJ.getDevice('ac-living').target = 30`); await b.tap('[data-act="ac-step"][data-d="1"]'); return (await ev(`QJ.getDevice('ac-living').target`)) === 30 && (await ev(`(document.querySelector('#toast-root .toast span')||{}).textContent||''`)).includes('最高温度'); })());
await b.tap('[data-act="ac-mode"][data-mode="cool"]');
ok('空调切制冷', (await ev(`QJ.getDevice('ac-living').mode`)) === 'cool');
await b.tap('[data-act="ac-fan"][data-fan="high"]');
ok('空调切高风', (await ev(`QJ.getDevice('ac-living').fan`)) === 'high');
await b.tap('[data-act="ac-swing"]');
ok('空调扫风切换', (await ev(`QJ.getDevice('ac-living').swing`)) === false);
await shot('07-ac-cool');
// 关机的次卧空调：按 + 自动开机
await go('#/device/ac-second', 450);
await b.tap('[data-act="ac-step"][data-d="1"]');
ok('关机空调调温自动开机', (await ev(`QJ.getDevice('ac-second').on`)) === true && (await ev(`QJ.getDevice('ac-second').powerW`)) > 0 && (await ev(`document.getElementById('toast-root').textContent`)).includes('已开机'));

/* 5. 窗帘 */
await go('#/device/cur-living', 500);
await b.tap('[data-act="curtain-preset"][data-pos="0"]');
ok('窗帘预设关闭', (await ev(`QJ.getDevice('cur-living').pos`)) === 0);
ok('窗帘文案更新', (await ev(`document.getElementById('curtain-state').textContent`)).includes('已关闭'));
await shot('08-curtain-closed');

/* 6. 离线设备拦截 */
await go('#/device/l-light-balcony', 500);
await b.tap('#light-power');
ok('离线灯不可控制并提示', (await ev(`QJ.getDevice('l-light-balcony').on`)) === false && (await ev(`!!document.querySelector('#toast-root .toast.warn')`)), await ev(`(document.querySelector('#toast-root .toast span')||{}).textContent||''`));

/* 7. 摄像头动作 */
await go('#/device/cam-living', 500);
await b.tap('[data-act="cam-talk"]');
ok('摄像头对讲开启', (await ev(`QJS.cam.talk`)) === true);
await b.tap('[data-act="cam-quality"][data-q="高清"]');
ok('摄像头画质切换', (await ev(`QJS.cam.quality`)) === '高清');
await shot('09-cam-talk');

/* 8. 智能：自动化 */
await go('#/smart', 500);
await b.tap('[data-act="smart-tab"][data-tab="autos"]');
ok('切到自动化 tab', (await ev(`QJS.smartTab`)) === 'autos' && (await ev(`document.querySelectorAll('.auto-card, .rule-card').length`)) > 0, 'cards=' + await ev(`document.querySelectorAll('.auto-card, .rule-card').length`));
await shot('10-smart-autos');
const a1 = await ev(`QJ.store.automations.find(a => a.id === 'a-temp').enabled`);
await b.tap('[data-act="auto-toggle"][data-id="a-temp"]');
ok('自动化开关切换', (await ev(`QJ.store.automations.find(a => a.id === 'a-temp').enabled`)) === !a1);
const nAuto = await ev(`QJ.store.automations.length`);
await b.tap('[data-act="open-auto-sheet"]'); await sleep(450);
ok('新建自动化弹层打开', await ev(`document.getElementById('sheet-root').classList.contains('open')`));
await shot('11-sheet-auto');
await b.tap('[data-act="auto-pick"]'); await sleep(500);
ok('模板创建自动化', (await ev(`QJ.store.automations.length`)) === nAuto + 1, 'now=' + await ev(`QJ.store.automations.map(a=>a.name).join('/')`));
await shot('12-smart-new-auto');

/* 9. 安防与消息 */
await go('#/security', 500);
await b.tap('[data-act="sec-mode"][data-mode="away"]');
ok('安防切外出布防', (await ev(`QJ.store.security`)) === 'away' && (await ev(`document.querySelector('.sec-mode').textContent`)).includes('外出'), await ev(`(document.querySelector('#toast-root .toast span')||{}).textContent||''`));
await shot('13-security-away');
await b.tap('[data-act="sec-mode"][data-mode="home"]');
ok('安防切回家', (await ev(`QJ.store.security`)) === 'home' && (await ev(`document.querySelector('.sec-mode').textContent`)).includes('在家'));
await go('#/messages', 500);
const unread = await ev(`QJ.unreadCount()`);
await b.tap('[data-act="msg-read"]');
ok('单条消息已读', (await ev(`QJ.unreadCount()`)) === unread - 1, 'unread ' + unread + '→' + await ev(`QJ.unreadCount()`));
await b.tap('[data-act="mark-all"]');
ok('全部已读', (await ev(`QJ.unreadCount()`)) === 0 && (await ev(`document.querySelector('.msg-summary b').textContent`)) === '全部已读');
await shot('14-messages-read');
// 无未读时进入首页徽标消失
await go('#/home', 450);
ok('首页未读徽标消失', (await ev(`!document.querySelector('.dot-badge')`)) && (await ev(`!document.getElementById('tabbar').innerHTML.includes('dot-badge')`)));

/* 10. 我的 / 设置 / 弹层 */
await go('#/me', 500);
await b.tap('[data-act="open-settings"]'); await sleep(450);
await shot('15-sheet-settings');
const dnd = await ev(`QJS.settings.dnd`);
await b.tap('.sheet [data-act="toggle-setting"][data-key="dnd"]'); await sleep(300);
ok('通用设置免打扰切换', (await ev(`QJS.settings.dnd`)) === !dnd);
await b.tap('[data-act="close-sheet"]', 1); await sleep(450);
ok('弹层「完成」按钮关闭', !(await ev(`document.getElementById('sheet-root').classList.contains('open')`)) && (await ev(`document.getElementById('sheet-root').innerHTML`)) === '');
await go('#/family', 450);
await b.tap('[data-act="invite"]'); await sleep(450);
ok('邀请弹层含邀请码', (await ev(`document.querySelector('.sheet').textContent`)).includes('QJ-7K2M-9F3A'));
await shot('16-sheet-invite');
await b.tapAt(195, 110); await sleep(450);
ok('点击遮罩关闭邀请弹层', !(await ev(`document.getElementById('sheet-root').classList.contains('open')`)));

/* 11. 生态同步 */
await go('#/ecosystems', 500);
await b.tap('[data-act="sync-eco"][data-eco="mijia"]');
ok('生态同步提示', (await ev(`(document.querySelector('#toast-root .toast span')||{}).textContent||''`)).includes('已同步'));
await shot('17-ecosystems');
await b.tap('[data-act="open-eco-sheet"]'); await sleep(450);
await shot('18-sheet-eco');
await b.tapAt(195, 110); await sleep(450);
ok('点击遮罩关闭生态弹层', !(await ev(`document.getElementById('sheet-root').classList.contains('open')`)));

/* 12. 添加设备全流程 */
await go('#/add', 500);
await b.tap('[data-act="add-eco"][data-eco="mijia"]'); await sleep(700);
ok('进入发现步骤', (await ev(`QJS.addFlow && QJS.addFlow.step`)) === 'found');
await shot('19-add-found');
await sleep(1700);
ok('扫描完成出现候选', (await ev(`document.querySelectorAll('[data-act="pick-cand"]').length`)) > 0, 'cands=' + await ev(`document.querySelectorAll('[data-act="pick-cand"]').length`));
await shot('20-add-found-done');
const nDev = await ev(`QJ.store.devices.length`);
await b.tap('[data-act="pick-cand"][data-idx="0"]'); await sleep(300);
ok('进入配对步骤', (await ev(`QJS.addFlow.step`)) === 'pair');
await shot('21-add-pairing');
await sleep(2900);
ok('配对完成', (await ev(`QJS.addFlow.step`)) === 'done');
await shot('22-add-done');
await b.tap('[data-act="pick-room"][data-room="study"]'); await sleep(250);
await ev(`(() => { const i = document.getElementById('add-name'); i.value = '书房新插座'; i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
await b.tap('[data-act="finish-add"]'); await sleep(600);
const added = JSON.parse(await ev(`JSON.stringify(QJ.store.devices[QJ.store.devices.length - 1])`));
ok('新设备入库', (await ev(`QJ.store.devices.length`)) === nDev + 1 && added.name === '书房新插座' && added.room === 'study', added.id + ' ' + added.type);
ok('跳到新设备详情页', (await hash()) === '#/device/' + added.id);
await shot('23-added-device');
await b.tap('[data-back]'); await sleep(450);
ok('返回上一页', (await hash()) === '#/add', await hash());

/* 13. 设备列表搜索 */
await go('#/devices', 500);
await ev(`(() => { const i = document.getElementById('dev-search'); i.value = '空调'; i.dispatchEvent(new Event('input', { bubbles: true })); })()`); await sleep(250);
const rows = await ev(`document.querySelectorAll('#dev-list .drow').length`);
ok('搜索“空调”命中', rows === 3, 'rows=' + rows);
await shot('24-search');
await ev(`(() => { const i = document.getElementById('dev-search'); i.value = 'zzz'; i.dispatchEvent(new Event('input', { bubbles: true })); })()`); await sleep(250);
ok('无结果空态', await ev(`!!document.querySelector('#dev-list .empty')`));
await shot('25-search-empty');
await b.tap('#search-clear'); await sleep(200);
ok('清除搜索', (await ev(`document.querySelectorAll('#dev-list .drow').length`)) > 10);

/* 14. 底部导航与返回栈 */
await go('#/home', 500);
await b.tap('[data-tab="smart"]'); await sleep(400);
ok('底栏切到智能', (await hash()) === '#/smart' && (await ev(`document.querySelector('.tab.active').dataset.tab`)) === 'smart');
await b.tap('[data-tab="me"]'); await sleep(400);
await b.tap('[data-go="#/family"]'); await sleep(450);
ok('进入家庭管理', (await hash()) === '#/family');
await b.tap('[data-back]'); await sleep(450);
ok('返回栈回到我的', (await hash()) === '#/me' && (await ev(`document.getElementById('tabbar').style.display`)) === 'flex');
await b.tap('[data-tab="energy"]'); await sleep(450);
await shot('26-energy-final');
await b.tap('[data-tab="security"]'); await sleep(450);
await shot('27-security-final');

/* 15. 持久化 */
const saved = await ev(`JSON.parse(localStorage.getItem(QJ.KEY) || '{}')`);
ok('localStorage 已持久化', saved && saved.devices && saved.devices.length === nDev + 1, 'devices=' + (saved.devices || []).length);
ok('运行期无 JS 异常', b.logs.filter(l => l.type === 'exception' || l.type === 'log').length === 0, b.logs.map(l => l.text).join(' | ').slice(0, 300));

console.log(results.join('\n'));
console.log('\n' + results.filter(r => r.startsWith('PASS')).length + ' passed, ' + results.filter(r => r.startsWith('FAIL')).length + ' failed');
await b.close(); process.exit(0);

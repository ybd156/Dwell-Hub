import { launch } from './cdp.mjs';
const ROOT = process.env.DWELL_URL || 'http://127.0.0.1:8787/index.html';
const b = await launch({ dpr: 1 });
await b.goto(ROOT + '#/home', 400);
const out = await b.eval(`JSON.stringify({ rooms: QJ.ROOMS.map(r=>r.id), devs: QJ.store.devices.map(d=>d.id+':'+d.type+(d.offline?':offline':'')+(d.sensor?':'+d.sensor:'')), qj: Object.keys(QJ), store: Object.keys(QJ.store), qjs: Object.keys(QJS), viewKeys: Object.keys(QJV), auto: (QJ.store.automations||[]).map(a=>a.id), sc: (QJ.store.scenes||[]).map(s=>s.id) })`);
console.log(JSON.parse(out).devs.join('\n')); console.log(JSON.stringify(Object.assign({}, JSON.parse(out), {devs: undefined}), null, 0));
await b.close();

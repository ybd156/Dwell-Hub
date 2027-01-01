/* 栖居 Dwell-Hub — 多生态智能家居中枢 · 状态层
 * 不含演示数据：设备、场景、自动化、消息、安防状态全部来自家庭中枢的实时接口（见 bridge.js）。
 */
(function () {
  'use strict';

  var KEY = 'dwell-home-v1';

  var ECOS = {
    mijia:   { name: '米家',       short: '米', color: '#FF6A1A', bg: '#FFF0E5', mode: '云端授权',     detail: '小米 IoT 开放平台 · 增量同步', icon: 'cloud' },
    midea:   { name: '美的美居',   short: '美', color: '#2E7BF6', bg: '#E8F1FF', mode: '云端 + 局域网', detail: '美的开放平台 · OAuth 授权',   icon: 'cloud' },
    mercury: { name: '水星安防',   short: '水', color: '#0E9F8E', bg: '#E1F5F1', mode: '局域网直连',   detail: 'ONVIF / RTSP · NVR 4 路',     icon: 'router' },
    tuya:    { name: '涂鸦智能',   short: '涂', color: '#E5484D', bg: '#FDEAEB', mode: '云端授权',     detail: 'Tuya Cloud OpenAPI · DP 映射', icon: 'cloud' },
    esp32:   { name: 'ESP32 自研', short: 'E',  color: '#2F9E63', bg: '#E3F3E8', mode: 'MQTT 本地直连', detail: 'EMQX · 局域网 MQTT', icon: 'cpu' }
  };

  var ECO_ORDER = ['mijia', 'midea', 'mercury', 'tuya', 'esp32'];

  var TYPES = {
    light:   { label: '灯光',   color: '#D9860B', bg: '#FFF1D6', icon: 'bulb' },
    ac:      { label: '空调',   color: '#2F7BEA', bg: '#E4EFFF', icon: 'air-conditioning' },
    curtain: { label: '窗帘',   color: '#B0653F', bg: '#F8EADF', icon: 'blind' },
    plug:    { label: '插座',   color: '#7357E8', bg: '#ECE8FF', icon: 'plug' },
    switch:  { label: '开关',   color: '#7357E8', bg: '#ECE8FF', icon: 'switch' },
    sensor:  { label: '传感器', color: '#2F9E63', bg: '#E1F3E7', icon: 'temperature' },
    camera:  { label: '摄像头', color: '#0E9F8E', bg: '#DFF4F0', icon: 'device-cctv' },
    nvr:     { label: '录像机', color: '#0E9F8E', bg: '#DFF4F0', icon: 'server-2' },
    water_heater: { label: '热水器', color: '#C2521F', bg: '#FBE6DA', icon: 'flame' }
  };

  var ROOMS = [
    { id: 'living',  name: '客厅', icon: 'sofa',     tint: '#E6EFE9', color: '#1F5A43' },
    { id: 'master',  name: '主卧', icon: 'bed',      tint: '#F9EDE1', color: '#A9612B' },
    { id: 'second',  name: '次卧', icon: 'bed',      tint: '#ECEEF9', color: '#5661A8' },
    { id: 'kitchen', name: '厨房', icon: 'chef-hat', tint: '#F9F0D2', color: '#8F6E12' },
    { id: 'study',   name: '书房', icon: 'book',     tint: '#E6EFF5', color: '#396A8A' },
    { id: 'balcony', name: '阳台', icon: 'plant',    tint: '#EAF3DE', color: '#557F34' }
  ];

  var AC_MODES = { cool: '制冷', heat: '制热', dry: '除湿', fan: '送风', auto: '自动' };
  var AC_FANS = { auto: '自动', low: '低', mid: '中', high: '高' };

  /* 场景由中枢 /api/v1/app 下发，这里保持同一数组引用供各视图读取 */
  var SCENES = [];

  var SECURITY = {
    home: { label: '在家布防', desc: '门磁、烟感、燃气、水浸与摄像头守护中', icon: 'shield-check' },
    away: { label: '外出布防', desc: '全部传感器与摄像头已布防，室内摄像头开启移动侦测', icon: 'shield-lock' },
    disarm: { label: '已撤防', desc: '安防传感器仅记录事件，不推送告警', icon: 'shield' }
  };

  /* ------------------------------------------------------------------ */

  function clone(o) { return JSON.parse(JSON.stringify(o)); }

  function load() {
    var ecos = {};
    ECO_ORDER.forEach(function (k) { ecos[k] = { connected: false, lastSync: '—' }; });
    return { devices: [], automations: [], messages: [], security: 'home', ecos: ecos, added: [] };
  }

  var store = load();

  function save() {
    /* 状态以中枢为准：本地改动只触发与中枢状态的差异比对并下发指令 */
    if (window.QJ && window.QJ.live && window.QJ.live.onLocalSave) window.QJ.live.onLocalSave();
  }

  function getDevice(id) { return store.devices.find(function (d) { return d.id === id; }); }
  function room(id) { return ROOMS.find(function (r) { return r.id === id; }); }
  function eco(id) { return ECOS[id] || { name: id, short: '?', color: '#777', bg: '#eee' }; }
  function typeMeta(d) { return TYPES[d.type] || TYPES.switch; }

  function devicesInRoom(rid) { return store.devices.filter(function (d) { return d.room === rid; }); }

  function roomTemp(rid) {
    var s = store.devices.find(function (d) { return d.room === rid && d.type === 'sensor' && d.sensor === 'th'; });
    if (s && s.temp != null) return { temp: s.temp, hum: s.hum, live: true };
    /* 接入后端时没有温湿度计的房间，退而使用同房间空调上报的室内温度；都没有则如实返回空值 */
    var ac = store.devices.find(function (d) { return d.room === rid && d.type === 'ac' && d.indoor != null && !d.offline; });
    if (ac) return { temp: ac.indoor, hum: null, live: true, src: 'ac' };
    return { temp: null, hum: null, live: false };
  }

  function isOn(d) {
    if (d.offline) return false;
    if (d.type === 'plug' || d.type === 'switch') return !!(d.on || d.on2 || d.on3);
    if (d.type === 'light' || d.type === 'ac' || d.type === 'water_heater') return !!d.on;
    if (d.type === 'curtain') return d.pos > 0;
    if (d.type === 'camera' || d.type === 'nvr') return d.online !== false;
    return false;
  }

  function activeCount() {
    return store.devices.filter(function (d) { return isOn(d) && d.type !== 'curtain' && d.type !== 'camera' && d.type !== 'nvr'; }).length;
  }

  function onlineCount() {
    return store.devices.filter(function (d) { return !d.offline && d.online !== false; }).length;
  }

  function summaryOf(d) {
    if (d.offline) return d.offlineNote || '设备离线';
    if (d.stateUnknown) return '状态未知 · 暂不支持中枢直读';
    switch (d.type) {
      case 'light':
        if (!d.on) return '已关闭';
        return (d.rgb && d.colorMode === 'color') ? ('彩色 · 亮度 ' + d.bri + '%') : ('亮度 ' + d.bri + '% · ' + d.ct + 'K');
      case 'ac':
        if (!d.on) return d.indoor != null ? ('已关闭 · 室温 ' + d.indoor + '°C') : '已关闭';
        return (AC_MODES[d.mode] || d.mode) + ' ' + d.target + '°C · ' + (AC_FANS[d.fan] || d.fan) + '风';
      case 'water_heater':
        if (!d.on) return d.water_temp != null ? ('已关闭 · 水温 ' + d.water_temp + '°C') : '已关闭';
        return (d.heating ? '加热中' : '保温中') + ' · ' + d.water_temp + '°C → ' + d.target + '°C';
      case 'curtain':
        if (d.pos >= 95) return '已打开 · 100%';
        if (d.pos <= 5) return '已关闭 · 0%';
        return '开合 ' + d.pos + '%';
      case 'plug':
      case 'switch':
        if (d.caps && (d.caps.indexOf('power2') >= 0 || d.caps.indexOf('power3') >= 0)) {
          // 多路开关：按实际具备的通道统计，避免只看第一路
          var gang = [['power', 'on'], ['power2', 'on2'], ['power3', 'on3']].filter(function (g) { return d.caps.indexOf(g[0]) >= 0; });
          var lit = gang.filter(function (g) { return !!d[g[1]]; }).length;
          return lit ? (lit + ' / ' + gang.length + ' 路开启' + (d.power != null ? ' · ' + d.power + 'W' : '')) : '全部关闭';
        }
        return d.on ? ('运行中' + (d.power != null ? ' · ' + d.power + 'W' : '')) : '已关闭';
      case 'sensor':
        if (d.sensor === 'th') return d.temp + '°C · 湿度 ' + d.hum + '%';
        if (d.sensor === 'contact') return d.state === 'open' ? '已打开' : '已关闭';
        return d.state === 'alarm' ? '报警中！' : '状态正常';
      case 'camera':
        return d.online === false ? '离线' : (d.resolution + ' · 直播中');
      case 'nvr':
        return d.used + ' / ' + d.channels + ' 路录像中 · ' + d.storageUsed + '/' + d.storageTotal + ' TB';
    }
    return '';
  }

  function ecoCounts() {
    var c = {};
    ECO_ORDER.forEach(function (k) { c[k] = 0; });
    store.devices.forEach(function (d) { c[d.eco] = (c[d.eco] || 0) + 1; });
    return c;
  }

  function ecoDeviceCount(ecoId) {
    if (ecoId === 'scan') return 0;
    return store.devices.filter(function (d) { return d.eco === ecoId; }).length;
  }

  /* ---------------- 变更操作 ---------------- */

  // channel: 不传=主路(on)；'2'/'3'=多路开关的第 2/3 路；'all'=多路总开/总关
  function toggleDevice(id, channel) {
    var d = getDevice(id);
    if (!d || d.offline) return null;
    if ((d.type === 'plug' || d.type === 'switch') && channel) {
      if (channel === 'all') {
        var fields = [['power', 'on'], ['power2', 'on2'], ['power3', 'on3']].filter(function (g) { return !d.caps || d.caps.indexOf(g[0]) >= 0; }).map(function (g) { return g[1]; });
        if (fields.indexOf('on') < 0 && d.caps) fields = ['on'].concat(fields);
        var any = fields.some(function (f) { return !!d[f]; });
        fields.forEach(function (f) { d[f] = !any; });
      } else {
        var field = channel === '2' ? 'on2' : channel === '3' ? 'on3' : 'on';
        d[field] = !d[field];
      }
    } else if (d.type === 'light' || d.type === 'ac' || d.type === 'plug' || d.type === 'switch' || d.type === 'water_heater') {
      d.on = !d.on;
    } else if (d.type === 'curtain') {
      d.pos = d.pos > 50 ? 0 : 100;
    }
    save();
    return d;
  }

  function runScene(id) {
    var sc = SCENES.find(function (s) { return s.id === id; });
    if (!sc) return null;
    var hit = {}, skipped = 0;
    sc.actions.forEach(function (a) {
      /* 接入后端后，场景里尚未接入的演示设备按 QJ.live.alias 映射到真实设备；找不到就跳过并计数 */
      var d = getDevice(a.id) || (window.QJ && window.QJ.live && window.QJ.live.alias ? getDevice(window.QJ.live.alias[a.id] || '') : null);
      if (!d || d.offline) { skipped++; return; }
      Object.keys(a).forEach(function (k) { if (k !== 'id') d[k] = a[k]; });
      hit[d.id] = true;
    });
    if (sc.security) store.security = sc.security;
    store.lastScene = { id: id, at: Date.now() };
    save();
    return { scene: sc, count: Object.keys(hit).length, skipped: skipped };
  }

  function setSecurity(mode) { store.security = mode; save(); }

  function toggleAutomation(id) {
    var a = store.automations.find(function (x) { return x.id === id; });
    if (!a) return null;
    a.enabled = !a.enabled; save(); return a;
  }

  function markRead(id) { var m = store.messages.find(function (x) { return x.id === id; }); if (m) { m.read = true; save(); } }
  function markAllRead() { store.messages.forEach(function (m) { m.read = true; }); save(); }
  function unreadCount() { return store.messages.filter(function (m) { return !m.read; }).length; }

  function syncEco(id) {
    if (store.ecos[id]) { store.ecos[id].lastSync = '刚刚'; save(); }
    return ecoDeviceCount(id);
  }

  /* ---------------- 时间与问候 ---------------- */
  function nowParts() {
    var now = new Date();
    var hour = +new Intl.DateTimeFormat('en-GB', { timeZone: 'Asia/Hong_Kong', hour: '2-digit', hour12: false }).format(now);
    var wd = new Intl.DateTimeFormat('zh-CN', { timeZone: 'Asia/Hong_Kong', weekday: 'short' }).format(now).replace('周', '周');
    var md = new Intl.DateTimeFormat('zh-CN', { timeZone: 'Asia/Hong_Kong', month: 'numeric', day: 'numeric' }).format(now);
    var hhmm = new Intl.DateTimeFormat('en-GB', { timeZone: 'Asia/Hong_Kong', hour: '2-digit', minute: '2-digit', hour12: false }).format(now);
    var greet = hour < 5 ? '夜深了' : hour < 11 ? '早上好' : hour < 13 ? '中午好' : hour < 18 ? '下午好' : '晚上好';
    return { hour: hour, weekday: wd, date: md, time: hhmm, greet: greet };
  }

  /* ---------------- 图标辅助 ---------------- */
  function ic(name, cls) {
    return '<svg class="ic ' + (cls || '') + '" aria-hidden="true"><use href="#i-' + name + '"></use></svg>';
  }

  /* 统一品牌标记：松绿底、米白小屋、琥珀窗（与飞牛应用图标同款） */
  function brandMark(cls) {
    return '<span class="brand-mark ' + (cls || '') + '" aria-hidden="true">'
      + '<svg viewBox="0 0 48 48" focusable="false">'
      + '<path fill="#FFF9EC" d="M24 6.5 43 23.5h-6.2V41H28V30h-8v11H11.2V23.5H5Z"/>'
      + '<rect x="13.6" y="27" width="4.2" height="4.2" rx=".6" fill="#F2A03D"/>'
      + '</svg></span>';
  }

  function ecoBadge(ecoId, cls) {
    var e = eco(ecoId);
    return '<span class="eco-badge ' + (cls || '') + '" style="--eco:' + e.color + ';--eco-bg:' + e.bg + '">' + e.short + '</span>';
  }

  window.QJ = {
    KEY: KEY, ECOS: ECOS, ECO_ORDER: ECO_ORDER, TYPES: TYPES, ROOMS: ROOMS, SCENES: SCENES,
    SECURITY: SECURITY, AC_MODES: AC_MODES, AC_FANS: AC_FANS,
    store: store, save: save, getDevice: getDevice, room: room, eco: eco, typeMeta: typeMeta,
    devicesInRoom: devicesInRoom, roomTemp: roomTemp, isOn: isOn, activeCount: activeCount, onlineCount: onlineCount,
    summaryOf: summaryOf, ecoCounts: ecoCounts, ecoDeviceCount: ecoDeviceCount,
    toggleDevice: toggleDevice, runScene: runScene, setSecurity: setSecurity, toggleAutomation: toggleAutomation,
    markRead: markRead, markAllRead: markAllRead, unreadCount: unreadCount, syncEco: syncEco,
    nowParts: nowParts, ic: ic, ecoBadge: ecoBadge, brandMark: brandMark
  };
})();

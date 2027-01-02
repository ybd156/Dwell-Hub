/* 栖居 Dwell-Hub — 视图层（二）：摄像头 / 录像机 / 智能 / 安防 / 能源 / 消息 / 我的 / 家庭 / 生态 / 添加设备 */
(function () {
  'use strict';
  var QJ = window.QJ, QJV = window.QJV, QJS = window.QJS, _ = QJV._;
  var ic = _.ic, esc = _.esc, ecoTag = _.ecoTag, tile = _.tile, devNav = _.devNav, offlineBanner = _.offlineBanner, infoCard = _.infoCard, brandRow = _.brandRow, pad2 = _.pad2;

  /* ================================================================ 摄像头场景（监控画面风格 SVG） */
  function sceneLiving() {
    return '<svg class="scene" viewBox="0 0 400 260" preserveAspectRatio="xMidYMid slice" aria-hidden="true">'
      + '<defs><linearGradient id="csLWall" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#4B3F52"/><stop offset="1" stop-color="#2A2533"/></linearGradient>'
      + '<linearGradient id="csLWin" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#FFC97A"/><stop offset=".55" stop-color="#E88A6B"/><stop offset="1" stop-color="#5B4B86"/></linearGradient>'
      + '<radialGradient id="csLLamp" cx=".5" cy=".5" r=".5"><stop offset="0" stop-color="#FFD58A" stop-opacity=".95"/><stop offset="1" stop-color="#FFD58A" stop-opacity="0"/></radialGradient></defs>'
      + '<rect width="400" height="260" fill="url(#csLWall)"/>'
      + '<rect x="252" y="26" width="110" height="150" rx="4" fill="url(#csLWin)"/>'
      + '<rect x="252" y="26" width="110" height="150" rx="4" fill="none" stroke="#1E1B26" stroke-width="6"/>'
      + '<line x1="307" y1="26" x2="307" y2="176" stroke="#1E1B26" stroke-width="4"/>'
      + '<rect x="0" y="196" width="400" height="64" fill="#221E29"/><rect x="0" y="193" width="400" height="5" fill="#2E2937"/>'
      + '<rect x="52" y="148" width="206" height="38" rx="16" fill="#3A3447"/><rect x="62" y="160" width="190" height="52" rx="14" fill="#2F2A3A"/>'
      + '<rect x="84" y="146" width="42" height="30" rx="8" fill="#B9795C"/><rect x="152" y="148" width="42" height="28" rx="8" fill="#6E8C7A"/>'
      + '<rect x="16" y="84" width="88" height="58" rx="6" fill="#2C2734"/><rect x="24" y="92" width="72" height="42" rx="3" fill="#6B5A7C"/>'
      + '<circle cx="352" cy="142" r="72" fill="url(#csLLamp)"/><rect x="348" y="122" width="8" height="84" fill="#1A1720"/><ellipse cx="352" cy="118" rx="24" ry="16" fill="#FFD58A"/>'
      + '<rect x="368" y="186" width="24" height="24" rx="4" fill="#3A3447"/><path d="M380 186 q-22 -32 -10 -52 q16 20 10 52 z" fill="#4F7A5A"/>'
      + '<rect x="232" y="176" width="56" height="26" rx="4" fill="#17141D"/></svg>';
  }
  function sceneKitchen() {
    return '<svg class="scene" viewBox="0 0 400 260" preserveAspectRatio="xMidYMid slice" aria-hidden="true">'
      + '<defs><linearGradient id="csKWall" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#2F3A40"/><stop offset="1" stop-color="#171D21"/></linearGradient>'
      + '<radialGradient id="csKLamp" cx=".5" cy=".5" r=".5"><stop offset="0" stop-color="#FFD58A" stop-opacity=".9"/><stop offset="1" stop-color="#FFD58A" stop-opacity="0"/></radialGradient></defs>'
      + '<rect width="400" height="260" fill="url(#csKWall)"/>'
      + '<rect x="26" y="22" width="98" height="74" rx="4" fill="#3E4C52"/><rect x="132" y="22" width="98" height="74" rx="4" fill="#37454B"/><rect x="238" y="22" width="98" height="74" rx="4" fill="#3E4C52"/>'
      + '<rect x="60" y="88" width="26" height="4" rx="2" fill="#8FA2A8"/><rect x="166" y="88" width="26" height="4" rx="2" fill="#8FA2A8"/><rect x="272" y="88" width="26" height="4" rx="2" fill="#8FA2A8"/>'
      + '<rect x="26" y="104" width="310" height="62" rx="4" fill="#232C31"/>'
      + '<line x1="26" y1="124" x2="336" y2="124" stroke="#2C373D" stroke-width="1.5"/><line x1="26" y1="145" x2="336" y2="145" stroke="#2C373D" stroke-width="1.5"/>'
      + '<line x1="120" y1="104" x2="120" y2="166" stroke="#2C373D" stroke-width="1.5"/><line x1="220" y1="104" x2="220" y2="166" stroke="#2C373D" stroke-width="1.5"/>'
      + '<circle cx="120" cy="92" r="66" fill="url(#csKLamp)"/><line x1="120" y1="0" x2="120" y2="62" stroke="#11161A" stroke-width="2"/><path d="M104 72 Q120 54 136 72 Z" fill="#1B2226"/><ellipse cx="120" cy="73" rx="16" ry="4" fill="#FFD58A"/>'
      + '<circle cx="290" cy="92" r="66" fill="url(#csKLamp)"/><line x1="290" y1="0" x2="290" y2="62" stroke="#11161A" stroke-width="2"/><path d="M274 72 Q290 54 306 72 Z" fill="#1B2226"/><ellipse cx="290" cy="73" rx="16" ry="4" fill="#FFD58A"/>'
      + '<rect x="0" y="166" width="400" height="16" fill="#4B3A30"/><rect x="0" y="182" width="400" height="78" fill="#242E32"/>'
      + '<rect x="40" y="186" width="120" height="74" rx="3" fill="#2A3539"/><rect x="172" y="186" width="120" height="74" rx="3" fill="#2A3539"/>'
      + '<rect x="88" y="198" width="24" height="4" rx="2" fill="#8FA2A8"/><rect x="220" y="198" width="24" height="4" rx="2" fill="#8FA2A8"/>'
      + '<rect x="316" y="130" width="50" height="36" rx="5" fill="#1A2125"/><circle cx="341" cy="148" r="11" fill="#2C373D"/><circle cx="341" cy="148" r="4" fill="#FFB067"/>'
      + '<rect x="58" y="152" width="38" height="14" rx="5" fill="#C98B5B"/><circle cx="70" cy="150" r="7" fill="#E2574C"/><circle cx="84" cy="150" r="7" fill="#F2A03D"/></svg>';
  }
  function sceneBalcony() {
    var wins = '', b = [[0, 122, 42], [40, 96, 30], [68, 132, 46], [116, 86, 34], [152, 118, 50], [206, 100, 36], [244, 138, 44], [292, 108, 32], [326, 90, 42], [368, 126, 32]];
    b.forEach(function (o, bi) {
      wins += '<rect x="' + o[0] + '" y="' + o[1] + '" width="' + o[2] + '" height="' + (212 - o[1]) + '" fill="#0B1526"/>';
      for (var r = 0; r < 4; r++) for (var c = 0; c < 3; c++) {
        if ((r * 3 + c + bi) % 3 === 0) continue;
        var wx = o[0] + 5 + c * (o[2] - 10) / 3, wy = o[1] + 8 + r * 20;
        if (wx + 5 < o[0] + o[2] - 2) wins += '<rect x="' + wx.toFixed(1) + '" y="' + wy + '" width="5" height="7" fill="#F2C572" opacity="' + (0.35 + ((r + c + bi) % 3) * 0.2) + '"/>';
      }
    });
    var stars = [[40, 26, 1.2], [92, 44, .9], [140, 20, 1.1], [196, 52, .8], [236, 28, 1.2], [270, 70, .8], [360, 30, 1], [120, 66, .7], [24, 62, .8], [376, 84, .7]].map(function (s) { return '<circle cx="' + s[0] + '" cy="' + s[1] + '" r="' + s[2] + '" fill="#E9EEF8" opacity=".65"/>'; }).join('');
    return '<svg class="scene" viewBox="0 0 400 260" preserveAspectRatio="xMidYMid slice" aria-hidden="true">'
      + '<defs><linearGradient id="csBSky" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#0E1C38"/><stop offset=".6" stop-color="#1B2F55"/><stop offset="1" stop-color="#2B3F63"/></linearGradient>'
      + '<radialGradient id="csBMoon" cx=".5" cy=".5" r=".5"><stop offset="0" stop-color="#F6E7B8" stop-opacity=".55"/><stop offset="1" stop-color="#F6E7B8" stop-opacity="0"/></radialGradient></defs>'
      + '<rect width="400" height="260" fill="url(#csBSky)"/>' + stars
      + '<circle cx="318" cy="56" r="56" fill="url(#csBMoon)"/><circle cx="318" cy="56" r="17" fill="#F3E3B3"/>' + wins
      + '<rect x="0" y="206" width="400" height="54" fill="#0C1420"/>'
      + '<rect x="0" y="143" width="400" height="6" fill="#0A1220"/><rect x="0" y="168" width="400" height="3" fill="#0A1220"/><rect x="0" y="192" width="400" height="3" fill="#0A1220"/>'
      + [10, 48, 86, 124, 162, 200, 238, 276, 314, 352, 388].map(function (x) { return '<rect x="' + x + '" y="143" width="4" height="64" fill="#0A1220"/>'; }).join('')
      + '<rect x="26" y="216" width="34" height="32" rx="4" fill="#3A2E2A"/><ellipse cx="36" cy="200" rx="10" ry="24" fill="#1D4A3B" transform="rotate(-22 36 200)"/><ellipse cx="52" cy="196" rx="10" ry="28" fill="#276351" transform="rotate(14 52 196)"/><ellipse cx="44" cy="190" rx="8" ry="22" fill="#2E7360"/>'
      + '<rect x="344" y="222" width="30" height="28" rx="4" fill="#3A2E2A"/><ellipse cx="352" cy="206" rx="9" ry="22" fill="#1D4A3B" transform="rotate(-16 352 206)"/><ellipse cx="366" cy="204" rx="9" ry="24" fill="#276351" transform="rotate(18 366 204)"/></svg>';
  }
  function camScene(kind) { return kind === 'kitchen' ? sceneKitchen() : kind === 'balcony' ? sceneBalcony() : sceneLiving(); }
  QJV.camScene = camScene;

  /* ================================================================ 摄像头详情 */
  QJV.camera = function (d) {
    var tm = QJ.typeMeta(d), c = QJS.cam;
    if (c.id !== d.id) {
      c = QJS.cam = { id: d.id, talk: false, record: !!d.recording, playback: false, quality: d.resolution || '2K', detect: d.detect !== false };
    }
    var p = QJ.nowParts();
    var online = d.online !== false;
    var html = '<div class="cam-page"><div class="cam-stage">' + camScene(d.scene)
      + '<div class="cam-top"><button class="cam-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="cam-live"><i></i>LIVE<em>' + esc(c.quality) + '</em></span></div>'
      + '<div class="cam-bottom"><div><div class="cam-title">' + esc(d.name) + '</div><div class="cam-sub">' + ic('clock') + p.date + ' ' + p.time + ':08</div></div><span class="cam-net">' + ic('wifi') + '局域网直连</span></div></div>'
      + '<div class="cam-body">'
      + (online ? '' : offlineBanner(d))
      + '<div class="cam-head">' + tile(tm, d.icon) + '<div class="cam-head-main"><div class="cam-name">' + esc(d.name) + '</div><div class="cam-meta">' + ecoTag(d.eco) + ' · ' + esc(d.model) + ' · ' + esc(d.ip) + '</div></div><span class="live-pill"><i></i>在线</span></div>'
      + '<div class="cam-actions">'
      + '<button class="cam-act ' + (c.talk ? 'on' : '') + '" data-act="cam-talk">' + ic('microphone') + (c.talk ? '对讲中' : '对讲') + '</button>'
      + '<button class="cam-act" data-act="cam-shot">' + ic('screenshot') + '截图</button>'
      + '<button class="cam-act ' + (c.record ? 'on' : '') + '" data-act="cam-record">' + ic('player-record') + (c.record ? '录像中' : '录像') + '</button>'
      + '<button class="cam-act ' + (c.playback ? 'on' : '') + '" data-act="cam-playback">' + ic('history') + '回放</button></div>';

    if (c.playback) {
      var segs = [[0, 14], [15, 10], [28, 22], [52, 6, 'evt'], [60, 26], [88, 12]];
      html += '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('history') + '录像回放 · 今天</div><div class="ctrl-val">云存储 7 天</div></div>'
        + '<div class="timeline">' + segs.map(function (s) { return '<i class="' + (s[2] || '') + '" style="left:' + s[0] + '%;width:' + s[1] + '%"></i>'; }).join('') + '</div>'
        + '<div class="tl-ticks"><span>00:00</span><span>06:00</span><span>12:00</span><span>18:00</span><span>24:00</span></div>'
        + '<div class="ev-list">'
        + '<div class="ev"><span class="ev-ic">' + ic('radar') + '</span><div class="ev-main"><b>有人移动</b><span>客厅沙发区域 · 持续 12 秒</span></div><span class="ev-time">18:02</span></div>'
        + '<div class="ev"><span class="ev-ic">' + ic('radar') + '</span><div class="ev-main"><b>有人移动</b><span>窗边区域 · 持续 8 秒</span></div><span class="ev-time">15:36</span></div>'
        + '<div class="ev"><span class="ev-ic">' + ic('eye') + '</span><div class="ev-main"><b>画面变化</b><span>光照变化 · 持续 20 秒</span></div><span class="ev-time">12:10</span></div></div></div>';
    }
    if (d.ptz) {
      html += '<div class="ctrl-card ptz-card"><div class="ptz-pad">'
        + '<span></span><button class="ptz-btn" data-act="cam-ptz" data-dir="up" aria-label="上">' + ic('arrow-up') + '</button><span></span>'
        + '<button class="ptz-btn" data-act="cam-ptz" data-dir="left" aria-label="左">' + ic('arrow-left') + '</button><button class="ptz-btn home" data-act="cam-ptz" data-dir="home" aria-label="复位">' + ic('home') + '</button><button class="ptz-btn" data-act="cam-ptz" data-dir="right" aria-label="右">' + ic('arrow-right') + '</button>'
        + '<span></span><button class="ptz-btn" data-act="cam-ptz" data-dir="down" aria-label="下">' + ic('arrow-down') + '</button><span></span></div>'
        + '<div class="ptz-info"><b>云台控制</b><span>双电机云台 · 水平 355° / 垂直 90°<br>点击方向键转动镜头，回到中心点按小房子复位</span></div></div>';
    }
    html += '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('video') + '画面与侦测</div><div class="ctrl-val">' + (online ? '实时传输中' : '离线') + '</div></div>'
      + '<div class="seg">' + ['2K', '高清', '流畅'].map(function (q) { return '<button class="' + (c.quality === q ? 'active' : '') + '" data-act="cam-quality" data-q="' + q + '">' + q + '</button>'; }).join('') + '</div>'
      + '<div class="trow" style="margin-top:14px"><div><div class="trow-title">移动侦测</div><div class="trow-sub">检测到画面变化时推送消息并自动录像</div></div><button class="sw ' + (c.detect ? 'on' : '') + '" data-act="cam-detect" aria-label="移动侦测" aria-pressed="' + c.detect + '"></button></div></div>'
      + infoCard([['所属房间', QJ.room(d.room).name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], ['网络地址', esc(d.ip)]].concat(d.nvr ? [['录像存储', '<span style="color:var(--pine)">水星 NVR · 4 路 ' + ic('chevron-right') + '</span>']] : []));
    html += '</div></div>';
    return html;
  };

  /* ================================================================ NVR 录像机 */
  QJV.nvr = function (d) {
    var tm = QJ.typeMeta(d), cams = QJ.store.devices.filter(function (x) { return x.type === 'camera' && x.nvr; });
    var used = cams.filter(function (x) { return x.online !== false; }).length;
    var pct = Math.round(d.storageUsed / d.storageTotal * 100);
    var chs = '';
    cams.forEach(function (c, i) {
      chs += '<div class="ch-card" data-go="#/device/' + c.id + '" role="button" tabindex="0">' + camScene(c.scene)
        + '<div class="ch-top"><span class="ch-tag">CH' + pad2(i + 1) + '</span><span class="ch-live"><i></i>' + (c.online === false ? '离线' : 'LIVE') + '</span></div>'
        + '<div class="ch-bottom"><div class="ch-name">' + esc(c.name) + '</div><div class="ch-sub">' + esc(c.resolution) + ' · ' + esc(c.ip) + '</div></div></div>';
    });
    for (var i = cams.length; i < d.channels; i++) {
      chs += '<div class="ch-card empty"><div class="ch-empty-in">' + ic('plus') + '<span>CH' + pad2(i + 1) + ' · 空通道</span><em>接入 ONVIF 摄像头后自动出现</em></div></div>';
    }
    return devNav(d)
      + '<div class="nvr-hero ' + (d.online ? '' : 'off') + '"><div class="nvr-top"><div class="lh-tile">' + ic('server-2') + '</div><div><div class="nvr-name">' + esc(d.name) + '</div><div class="nvr-sub">' + esc(d.model) + ' · ' + esc(d.ip) + '</div></div></div>'
      + '<div class="nvr-big"><span class="num">' + d.storageUsed + '</span><span class="unit">TB / ' + d.storageTotal + ' TB</span><em>已用 ' + pct + '%</em></div>'
      + '<div class="nvr-bar"><i style="width:' + pct + '%"></i></div>'
      + '<div class="nvr-legend"><span>' + ic('circle-check') + '本地存储 · 硬盘健康</span><span>可回看约 21 天</span></div></div>'
      + '<div class="sec-head"><h2 class="sec-title">实时通道</h2><span class="sec-note">' + used + '/' + d.channels + ' 路在线 · 点击放大</span></div>'
      + '<div class="ch-grid">' + chs + '</div>'
      + '<div class="btn-wrap"><button class="btn soft" data-act="nvr-play">' + ic('history') + '查看录像回放</button></div>'
      + infoCard([['所属房间', QJ.room(d.room).name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], ['通道数', d.channels + ' 路 · ONVIF / RTSP'], ['存储硬盘', '2 × 2TB 监控级硬盘 · RAID1']]);
  };

  /* ================================================================ 智能（场景 / 自动化） */
  QJV.AUTO_TPL = [
    { key: 'geofence', name: '回家自动亮灯', desc: '到家开门时，客厅灯光自动亮起', icon: 'home-bolt', color: '#C2781A', bg: '#FBEBD3', whenIcon: 'door', when: '入户门打开', cond: '时间在 18:00–23:00 之间', thenIcon: 'bulb', then: '客厅主灯亮起 · 亮度 60%', last: '今天 19:24' },
    { key: 'ac-off', name: '空调定时关机', desc: '睡着后自动关闭主卧空调', icon: 'moon', color: '#4B5B8F', bg: '#E4E9F7', whenIcon: 'clock', when: '每天 23:30', cond: '', thenIcon: 'air-conditioning', then: '关闭主卧空调', last: '昨天 23:30' },
    { key: 'curtain', name: '窗帘日出模式', desc: '工作日早晨自动拉开窗帘', icon: 'sun', color: '#C2781A', bg: '#FBEBD3', whenIcon: 'clock', when: '工作日 07:00', cond: '', thenIcon: 'blind', then: '打开客厅窗帘与主卧窗帘', last: '昨天 07:00' },
    { key: 'leave', name: '离家节能', desc: '全家外出后，自动关闭灯光与空调', icon: 'bolt', color: '#1F7A4D', bg: '#E3F4E9', whenIcon: 'shield-lock', when: '安防切换为「外出布防」', cond: '所有手机均已离开', thenIcon: 'bulb-off', then: '关闭全部灯光与 2 台空调', last: '12-30 08:12' }
  ];
  function sceneCard(sc) {
    var done = QJS.lastRun && QJS.lastRun.id === sc.id;
    return '<div class="scene-card ' + (done ? 'done' : '') + '" data-act="run-scene" data-id="' + sc.id + '" role="button" tabindex="0">'
      + '<div class="sc-ic" style="--sb:' + sc.bg + ';--sc:' + sc.color + '">' + ic(sc.icon) + '</div>'
      + '<div class="sc-main"><div class="sc-name">' + sc.name + '</div><div class="sc-desc">' + esc(sc.desc) + '</div>'
      + '<div class="sc-meta">' + ic('devices') + sc.actions.length + ' 台设备 · 跨生态' + (sc.security ? ' · 同步安防' : '') + '</div></div>'
      + '<span class="sc-play ' + (done ? 'done' : '') + '">' + ic(done ? 'check' : 'player-play') + '</span></div>';
  }
  function autoCard(a) {
    return '<div class="auto-card ' + (a.enabled ? '' : 'off') + '"><div class="auto-top">' + tile({ bg: a.bg, color: a.color }, a.icon)
      + '<div class="auto-title"><div class="auto-name">' + esc(a.name) + '</div><div class="auto-sub">' + (a.enabled ? '已启用' : '已暂停') + ' · 已执行 ' + a.runs + ' 次</div></div>'
      + '<button class="sw ' + (a.enabled ? 'on' : '') + '" data-act="auto-toggle" data-id="' + a.id + '" aria-label="开关自动化 ' + esc(a.name) + '" aria-pressed="' + (!!a.enabled) + '"></button></div>'
      + '<div class="auto-flow"><div class="flow-row"><span class="flow-key">当</span>' + ic(a.whenIcon) + '<span>' + esc(a.when) + '</span></div>'
      + (a.cond ? '<div class="flow-row cond"><span class="flow-key">且</span>' + ic('adjustments') + '<span>' + esc(a.cond) + '</span></div>' : '')
      + '<div class="flow-row then"><span class="flow-key">就</span>' + ic(a.thenIcon) + '<span>' + esc(a.then) + '</span></div></div>'
      + '<div class="auto-foot"><span>上次执行 · ' + esc(a.last) + '</span><span class="local">' + ic('cpu') + '家庭中枢本地执行</span></div></div>';
  }
  QJV.smart = function () {
    var tab = QJS.smartTab, enabled = QJ.store.automations.filter(function (a) { return a.enabled; }).length;
    var html = '<div class="smart-head"><div><div class="eyebrow">跨生态联动 · 本地优先</div><h1 class="page-title">智能</h1></div><button class="round-btn" data-act="open-auto-sheet" aria-label="新建自动化">' + ic('plus') + '</button></div>'
      + '<div class="seg lg smart-seg"><button class="' + (tab === 'scenes' ? 'active' : '') + '" data-act="smart-tab" data-tab="scenes">场景</button><button class="' + (tab === 'autos' ? 'active' : '') + '" data-act="smart-tab" data-tab="autos">自动化</button></div>';
    if (tab === 'scenes') {
      html += (QJ.SCENES.length ? '<div class="scene-list">' + QJ.SCENES.map(sceneCard).join('') + '</div>' : '<div class="empty">' + ic('sparkles') + '<b>还没有场景</b><span>场景由家庭中枢保存，目前一条也没有</span></div>')
        + '<div class="tip-card">' + ic('sparkles') + '<span>场景是「一键多设备」。点一下，客厅的灯、空调、窗帘和安防会按预设同时动作，跨品牌也能一起执行。</span></div>';
    } else {
      html += (QJ.store.automations.length ? '<div class="auto-list">' + QJ.store.automations.map(autoCard).join('') + '</div>' : '<div class="empty">' + ic('cpu') + '<b>还没有自动化</b><span>点右上角 + 从模板创建，创建后由家庭中枢本地执行</span></div>')
        + '<div class="tip-card">' + ic('cpu') + '<span>自动化在家庭中枢本地运行：断网、云端故障时依然生效，响应通常在 300 毫秒内。已启用 ' + enabled + ' 条。</span></div>';
    }
    return html;
  };

  /* ================================================================ 消息行（安防页复用） */
  function messageRow(m) {
    return '<div class="msg-item ' + (m.read ? '' : 'unread') + '" data-act="msg-read" data-id="' + m.id + '" role="button" tabindex="0">'
      + tile({ bg: m.bg, color: m.color }, m.icon)
      + '<div class="msg-main"><div class="msg-title">' + (m.read ? '' : '<i class="msg-dot"></i>') + esc(m.title) + '</div><div class="msg-body">' + esc(m.body) + '</div></div>'
      + '<span class="msg-time">' + esc(m.time) + '</span></div>';
  }

  /* ================================================================ 安防 */
  QJV.security = function () {
    var st = QJ.store.security, meta = QJ.SECURITY[st] || QJ.SECURITY.home;
    var isLive = !!(QJ.live && QJ.live.mode === 'live');
    var cams = isLive ? ((QJ.camLive && QJ.camLive.cams()) || []) : QJ.store.devices.filter(function (d) { return d.type === 'camera'; });
    var nvr = QJ.getDevice('nvr-home');
    var sensors = QJ.store.devices.filter(function (d) { return d.type === 'sensor'; });
    var onlineCams = cams.filter(function (c) { return c.online !== false; }).length;
    var events = QJ.store.messages.slice(0, 3);
    var modes = [['disarm', '撤防'], ['home', '在家'], ['away', '外出']];
    var sensorsOnline = sensors.filter(function (s) { return !s.offline; }).length;
    var liveDesc = { home: '在家布防：布防期间门窗传感器触发会生成告警消息', away: '外出布防：布防期间门窗传感器触发会生成告警消息', disarm: '已撤防：传感器仅记录事件，不生成告警' };
    var html = '<div class="page-head"><div><div class="eyebrow">' + (isLive ? '全屋安防 · 中枢本地布防' : '全屋安防 · 24 小时守护') + '</div><h1 class="page-title">安防</h1></div><button class="round-btn" data-go="#/messages" aria-label="消息">' + ic('bell') + (QJ.unreadCount() ? '<span class="dot-badge">' + QJ.unreadCount() + '</span>' : '') + '</button></div>'
      + '<div class="sec-hero ' + st + '"><div class="sec-top"><div class="sec-orb">' + ic(meta.icon) + '</div><div><div class="sec-mode-label">当前安防状态</div><div class="sec-mode">' + meta.label + '</div></div></div>'
      + '<div class="sec-desc">' + (isLive ? liveDesc[st] : meta.desc) + '</div>'
      + '<div class="seg dark sec-seg">' + modes.map(function (m) { return '<button class="' + (st === m[0] ? 'active' : '') + '" data-act="sec-mode" data-mode="' + m[0] + '">' + m[1] + '</button>'; }).join('') + '</div>'
      + '<div class="sec-stats"><div><b>' + sensorsOnline + '</b><span>传感器在线</span></div><div><b>' + onlineCams + '</b><span>摄像头在线</span></div><div><b>' + (nvr ? nvr.used : (isLive ? '—' : 0)) + '</b><span>NVR 录像中</span></div></div></div>'
      + '<div class="sec-head sh-cams"><h2 class="sec-title">摄像头</h2><span class="sec-note">' + (isLive ? (cams.length ? onlineCams + '/' + cams.length + ' 在线 · 点击看实时画面' : '支持 ONVIF · RTSP · GB/T 28181') : onlineCams + '/' + cams.length + ' 在线 · 点击看实时画面') + '</span></div>'
      + '<div class="cam-grid">' + (isLive
        ? (cams.length
          ? cams.map(QJ.camLive.cardHtml).join('') + '<button class="cam-card lcam-add-card" data-act="lcam-add"><span class="lcam-thumb">' + ic('plus') + '</span><span class="cam-card-name">添加摄像头</span><span class="cam-card-sub">ONVIF / RTSP / 国标</span></button>'
          : QJ.camLive.emptyHtml())
        : cams.map(function (c) {
          return '<button class="cam-card" data-go="#/device/' + c.id + '">' + camScene(c.scene) + '<span class="cam-card-live"><i></i>' + (c.online === false ? '离线' : 'LIVE') + '</span><span class="cam-card-name">' + esc(c.name) + '</span><span class="cam-card-sub">' + esc(c.resolution) + '</span></button>';
        }).join('') + (cams.length ? '' : '<div class="empty">' + ic('device-cctv') + '<b>尚未接入摄像头</b><span>接入摄像头后，实时画面会显示在这里</span></div>')) + '</div>';
    if (nvr) {
      var pct = Math.round(nvr.storageUsed / nvr.storageTotal * 100);
      html += '<button class="nvr-card" data-go="#/device/' + nvr.id + '"><div class="icon-tile" style="--tb:#E0F2EF;--tc:#0E7C72">' + ic('server-2') + '</div><div class="nvr-card-main"><div class="nvr-card-title">' + esc(nvr.name) + ' · 录像存储</div><div class="nvr-card-sub">' + nvr.used + '/' + nvr.channels + ' 路录像中 · 已用 ' + nvr.storageUsed + 'TB / ' + nvr.storageTotal + 'TB</div><div class="nvr-bar" style="margin-top:8px"><i style="width:' + pct + '%"></i></div></div>' + ic('chevron-right', 'chev') + '</button>';
    }
    html += '<div class="sec-head sh-sens"><h2 class="sec-title">传感器</h2><span class="sec-note">' + sensorsOnline + ' 台在线</span></div>'
      + '<div class="card list sens-list">' + sensors.map(_.deviceRow).join('') + '</div>'
      + '<div class="sec-head sh-events"><h2 class="sec-title">最近事件</h2><button class="sec-more" data-go="#/messages">全部 ' + ic('chevron-right') + '</button></div>'
      + '<div class="msg-list">' + (events.length ? events.map(messageRow).join('') : '<div class="empty">' + ic('bell') + '<b>暂时没有事件</b><span>传感器告警与安防事件会显示在这里</span></div>') + '</div>'
      + (isLive ? '<div class="tip-card">' + ic('info-circle') + '<span>安防模式由家庭中枢保存并在本地执行：布防期间门磁打开会生成告警消息，切换模式也会留下记录。摄像头已支持 ONVIF / RTSP / GB/T 28181 实时预览，NVR 录像回放尚未接入。</span></div>' : '');
    return html;
  };

  /* ================================================================ 能源 */
  QJV.energy = function () {
    if (QJ.platformLive) return QJ.platformLive.energyHtml();
    return '<div class="page-head"><div><div class="eyebrow">能源 · 手工导入 / 本地计量</div><h1 class="page-title">能源</h1></div></div>'
      + '<div class="empty">' + ic('bolt') + '<b>能源模块未加载</b><span>请确认 assets/js/platform-live.js 已随页面加载；这里不显示任何示例数据。</span></div>';
  };

  /* ================================================================ 消息中心 */
  QJV.messages = function () {
    var msgs = QJ.store.messages, unread = QJ.unreadCount();
    var html = '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">消息中心</span><span class="nav-right"><button class="nav-text" data-act="mark-all"' + (unread ? '' : ' disabled') + '>全部已读</button></span></div>'
      + '<div class="msg-summary"><b>' + (unread ? unread + ' 条未读' : '全部已读') + '</b><span>·</span><span>共 ' + msgs.length + ' 条消息</span></div>'
      + (QJ.live && QJ.live.mode === 'live' ? '<div class="tip-card">' + ic('info-circle') + '<span>消息由家庭中枢实时生成并持久化：布防告警、设备离线与自动化执行记录都会出现在这里。</span></div>' : '');
    if (!msgs.length) return html + '<div class="empty">' + ic('bell') + '<b>暂时没有消息</b><span>设备告警、门锁事件与自动化执行结果都会出现在这里</span></div>';
    var days = [];
    msgs.forEach(function (m) { if (days.indexOf(m.day) < 0) days.push(m.day); });
    days.forEach(function (day) {
      html += '<div class="msg-day">' + day + '</div><div class="msg-list">' + msgs.filter(function (m) { return m.day === day; }).map(messageRow).join('') + '</div>';
    });
    return html;
  };

  /* ================================================================ 我的 */
  QJV.me = function () {
    var isLive = !!(QJ.live && QJ.live.mode === 'live');
    var homeTitle = (QJ.live && QJ.live.homeName) || '我的家';
    var avatarChar = homeTitle.slice(0, 1) || '家';
    var ecoN = QJ.ECO_ORDER.filter(function (k) { return QJ.store.ecos[k] && QJ.store.ecos[k].connected; }).length;
    var st = QJS.settings;
    var au = (QJ.live && QJ.live.auth) || null;
    var meName = au ? au.username : '本机管理员';
    var meRole = au
      ? (au.is_admin ? (au.source === 'fnos' ? '飞牛管理员 · 全部设备与设置权限' : '独立模式 · 全部权限')
        : '飞牛成员 · ' + (({ denied: '禁止访问', readonly: '只读', control: '可控制设备' })[au.member_policy] || '只读'))
      : '本机管理员 · 全部设备与设置权限';
    var meChar = meName.slice(0, 1) || '管';
    var menu = function (icon, bg, color, label, right, attrs) {
      return '<button class="menu-row" ' + attrs + '>' + tile({ bg: bg, color: color }, icon) + '<span class="menu-label">' + label + '</span><span class="menu-val">' + right + '</span>' + ic('chevron-right', 'chev') + '</button>';
    };
    return '<div class="page-head"><div><div class="eyebrow">账号与设置</div><h1 class="page-title">我的</h1></div></div>'
      + '<div class="profile-card"><div class="profile-top"><div class="profile-avatar">' + esc(meChar) + '</div><div><div class="profile-name">' + esc(meName) + '</div><div class="profile-role">' + esc(meRole) + '</div></div></div>'
      + '<div class="profile-stats"><div><b>' + QJ.store.devices.length + '</b><span>设备</span></div><div><b>' + QJ.SCENES.length + '</b><span>场景</span></div><div><b>' + QJ.store.automations.length + '</b><span>自动化</span></div><div><b>' + ecoN + '</b><span>生态</span></div></div></div>'
      + '<div class="menu menu-a">'
      + menu('home-2', '#E3F4E9', '#1F7A4D', '家庭管理', '仅本机', 'data-go="#/family"')
      + menu('link', '#E4EEFC', '#2E6FD9', '生态接入', ecoN + ' 个已连接', 'data-go="#/ecosystems"')
      + menu('key', '#E4EEFC', '#2E6FD9', '账号绑定', ((QJ.live && QJ.live.accounts && QJ.live.accounts.length) || 0) + ' 个已绑定', 'data-go="#/accounts"')
      + menu('bolt', '#FBEBD3', '#C2781A', '能源与用电', (QJ.platformLive && QJ.platformLive.energyHasData()) ? (QJ.platformLive.energyReadings() + ' 条读数') : '手工导入', 'data-go="#/energy"')
      + '</div><div class="menu menu-b">'
      + menu('plus', '#DDEBE2', '#1F5A43', '添加设备', '', 'data-go="#/add"')
      + menu('bell', '#FBEBD3', '#C2781A', '消息通知', st.notify ? '已开启' : '已关闭', 'data-act="toggle-setting" data-key="notify"')
      + menu('moon', '#E4E9F7', '#4B5B8F', '免打扰', st.dnd ? '22:00–07:00' : '未开启', 'data-act="toggle-setting" data-key="dnd"')
      + '</div><div class="menu menu-c">'
      + menu('settings', '#ECEAE3', '#5E6A62', '通用设置', '', 'data-act="open-settings"')
      + menu('info-circle', '#ECEAE3', '#5E6A62', '系统更新与关于', 'v' + ((QJ.live && QJ.live.version) || '—'), 'data-go="#/update"')
      + '</div>';
  };

  /* ================================================================ 账号绑定（真实生态接入） */
  QJV.accounts = function () {
    var live = QJ.live || {}, isLive = live.mode === 'live', sim = !!live.simulated;
    var b = QJS.bind;
    if (!b) { b = QJS.bind = { eco: 'xiaomi', account: '', password: '', region: 'cn', addresses: {}, pending: [], result: null, busy: false, error: '', oauthUrl: '', oauthState: '', oauthFlow: '', oauthCode: '', autoRenew: false }; }
    if (b.autoRenew === undefined) b.autoRenew = false;
    var accounts = live.accounts || [];
    var ecoName = { xiaomi: '小米米家', gree: '格力+', midea: '美的美居' };
    var ecoChar = { xiaomi: '米', gree: '格', midea: '美' };
    var ecoColor = { xiaomi: '#FFE9D6|#D8611A', gree: '#E3F2FB|#1E88C7', midea: '#FDEFE3|#C2683A' };
    function fmtTs(ts) {
      if (!ts) return '—';
      try { return new Date(ts).toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false }); } catch (e) { return '—'; }
    }
    var html = '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">账号绑定</span><span class="nav-right"></span></div>'
      + '<div class="add-hero"><div class="radar-ic">' + ic('shield-lock') + '</div><div><b>绑定真实生态账号</b><span>米家走官方 OAuth 授权，格力+ / 美的美居用账号密码登录；中枢只把设备列表与本地控制密钥保存到本机加密 vault。</span></div></div>';
    if (!isLive) {
      html += '<div class="info-card"><div class="info-row"><span>当前状态</span><b>未连接家庭中枢</b></div><div class="info-row"><span>说明</span><b>连接中枢后才可使用账号绑定</b></div></div>';
    } else if (sim) {
      html += '<div class="info-card"><div class="info-row"><span>当前状态</span><b>模拟中枢（--sim）</b></div><div class="info-row"><span>说明</span><b>模拟模式不提供真实账号绑定，请用 dwelld --config 配置启动服务</b></div></div>';
    }
    html += '<div class="sec-head" style="margin-top:18px"><h2 class="sec-title" style="font-size:15px">已绑定账号</h2><span class="sec-note">' + accounts.length + ' 个</span></div>';
    if (!accounts.length) {
      html += '<div class="info-card"><div class="info-row"><span>还没有绑定</span><b>' + (isLive && !sim ? '在下方绑定小米米家、格力+ 或美的美居账号' : '—') + '</b></div></div>';
    } else {
      html += '<div class="card list">' + accounts.map(function (a) {
        var cols = (ecoColor[a.ecosystem] || '#EFE9DD|#5B5348').split('|');
        var stLabel = a.status === 'active' ? '已生效' : (a.status === 'needs_reauth' ? '需重新授权' : (a.status === 'needs_setup' ? '待补全' : (a.status || '未知')));
        var stCls = a.status === 'active' ? 'ok' : (a.status === 'needs_reauth' ? 'warn' : '');
        var renewLine = '';
        if (a.auto_renew) {
          renewLine = '自动续期已开启' + (a.last_renewed_at ? ' · 上次 ' + fmtTs(a.last_renewed_at) : '') + (a.expires_at ? ' · 令牌到期 ' + fmtTs(a.expires_at) : '');
        } else if (a.renewable) {
          renewLine = '未开启自动续期';
        }
        var cds = a.cloud_devices || [];
        var canAttachEco = a.ecosystem === 'gree' || a.ecosystem === 'midea';
        var cloudList = cds.length ? '<div class="cloud-dev-wrap"><div class="cloud-dev-head"><span>云端设备清单</span><small>' + cds.length + ' 台 · 本地已接入 ' + cds.filter(function (d) { return d.connected; }).length + ' 台</small></div>'
          + cds.map(function (d) {
            var canAttach = !d.connected && d.has_key && canAttachEco;
            var at = QJS.attach;
            var editing = at && at.eco === a.ecosystem && at.deviceId === d.device_id;
            var row = '<div class="cloud-dev-row"><div class="cloud-dev-main"><b>' + esc(d.name || d.device_id) + '</b><small>' + esc(d.model || d.kind || '') + (d.room_name ? ' · ' + esc(d.room_name) : '') + '</small></div><div class="cloud-dev-side"><span class="cloud-dev-tag ' + (d.connected ? 'ok' : '') + '">' + (d.connected ? '本地已接入' : (d.has_key ? '有密钥 · 待接入' : '仅云端')) + '</span>'
              + (canAttach ? '<button class="cloud-dev-attach" data-act="attach-open" data-eco="' + esc(a.ecosystem) + '" data-device="' + esc(d.device_id) + '" data-name="' + esc(d.name || d.device_id) + '">' + (editing ? '重新填写' : '填写 IP 接入') + '</button>' : '')
              + '</div></div>';
            var form = '';
            if (editing) {
              form = '<div class="cloud-dev-form"><input type="text" inputmode="decimal" data-attach-ip value="' + esc(at.ip || '') + '" placeholder="设备局域网 IP，例如 192.168.1.50" aria-label="' + esc((d.name || d.device_id) + ' 的局域网 IP') + '">'
                + '<button class="btn" data-act="attach-submit" data-eco="' + esc(a.ecosystem) + '" data-device="' + esc(d.device_id) + '"' + (at.busy ? ' disabled' : '') + '>' + (at.busy ? '正在接入…' : '接入') + '</button>'
                + '<button class="btn soft" data-act="attach-cancel"' + (at.busy ? ' disabled' : '') + '>取消</button>'
                + (at.error ? '<div class="bind-error" style="flex-basis:100%;margin:0">' + ic('alert-triangle') + '<span>' + esc(at.error) + '</span></div>' : '')
                + '</div>';
            }
            return '<div class="cloud-dev-item">' + row + form + '</div>';
          }).join('') + '</div>' : '';
        return '<div class="account-row"><div class="m-avatar" style="--ab:' + cols[0] + ';--ac:' + cols[1] + '">' + (ecoChar[a.ecosystem] || '?') + '</div><div class="m-main"><div class="m-name">' + esc(a.account || '') + '<span class="me-tag ' + stCls + '">' + stLabel + '</span></div><div class="m-sub">' + esc(ecoName[a.ecosystem] || a.ecosystem) + ' · ' + (a.connected_devices || 0) + '/' + (a.devices || 0) + ' 台已连接 · ' + esc(a.region || '') + '</div>'
          + (a.note ? '<div class="m-sub">' + esc(a.note) + '</div>' : '')
          + (renewLine ? '<div class="m-sub">' + esc(renewLine) + '</div>' : '')
          + (a.renew_error ? '<div class="m-sub bind-renew-err">' + ic('alert-triangle') + esc(a.renew_error) + '</div>' : '')
          + (a.renewable ? '<button class="bind-renew-btn" data-act="renew-account" data-eco="' + esc(a.ecosystem) + '"' + (QJS.renewing ? ' disabled' : '') + '>' + ic('refresh', QJS.renewing === a.ecosystem ? 'spin' : '') + (QJS.renewing === a.ecosystem ? '正在续期…' : '立即续期') + '</button>' : '')
          + '<button class="bind-renew-btn" data-act="refresh-account" data-eco="' + esc(a.ecosystem) + '"' + (QJS.refreshing ? ' disabled' : '') + '>' + ic('refresh', QJS.refreshing === a.ecosystem ? 'spin' : '') + (QJS.refreshing === a.ecosystem ? '正在刷新云端清单…' : '刷新云端设备') + '</button>'
          + '</div></div>' + cloudList;
      }).join('') + '</div>';
    }
    if (isLive && !sim) {
      var isXm = b.eco === 'xiaomi';
      html += '<div class="sec-head" style="margin-top:18px"><h2 class="sec-title" style="font-size:15px">绑定新账号</h2></div>'
        + '<div class="card bind-card">'
        + '<div class="room-picks"><button class="room-pick ' + (b.eco === 'xiaomi' ? 'active' : '') + '" data-act="bind-eco" data-eco="xiaomi">小米米家</button><button class="room-pick ' + (b.eco === 'gree' ? 'active' : '') + '" data-act="bind-eco" data-eco="gree">格力+</button><button class="room-pick ' + (b.eco === 'midea' ? 'active' : '') + '" data-act="bind-eco" data-eco="midea">美的美居</button></div>';
      if (isXm) {
        if (!b.pending.length && !b.oauthUrl) {
          html += '<div class="add-note" style="margin:0">' + ic('info-circle') + '<span>小米米家使用内置的官方 OAuth 客户端，无需申请开放平台凭证：点击下方按钮生成授权链接，在浏览器登录小米账号并同意授权；跳转后页面可能打不开（地址是 homeassistant.local），属正常现象，把浏览器地址栏的完整地址或其中的 code 粘贴回来即可。</span></div>';
        }
        if (b.oauthUrl && !b.pending.length) {
          html += '<div class="field"><label>第一步 · 打开授权页面</label><a class="bind-oauth-link" href="' + esc(b.oauthUrl) + '" target="_blank" rel="noopener noreferrer">' + ic('link') + '<span>在浏览器打开小米授权页</span></a><div class="m-sub" style="margin-top:6px;overflow-wrap:anywhere">若浏览器没有自动打开，请复制此链接：<br>' + esc(b.oauthUrl) + '</div></div>'
            + (b.oauthAuto
              ? '<div class="add-note" style="margin:0 0 12px">' + ic('circle-check') + '<span><b>自动回调已就绪</b>：保持本页打开。在浏览器完成小米登录并同意授权后，中枢会自动接收回调、绑定账号并刷新设备，无需复制粘贴。</span></div>'
                + '<div class="m-sub" style="margin:0 0 10px">如果浏览器提示无法访问回调地址，或等待超过 1 分钟仍未完成，可把地址栏里的完整回调地址粘贴到下方手动完成：</div>'
              : '<div class="add-note" style="margin:0 0 12px">' + ic('info-circle') + '<span>看到「无法访问此网站 / 找不到 homeassistant.local 的 DNS 地址」是正常的：那是授权完成后的回调页。不要关掉那个标签页，按 <b>Ctrl+L</b> 后 <b>Ctrl+C</b> 复制地址栏里的完整地址（必须包含 <b>?code=…&amp;state=…</b>），回到本页粘贴到下面。</span></div>')
            + '<div class="field"><label for="bind-oauth-code">' + (b.oauthAuto ? '手动兜底 · 粘贴回调地址或授权码' : '第二步 · 粘贴回调地址或授权码') + '</label><input id="bind-oauth-code" type="text" maxlength="2048" value="' + esc(b.oauthCode || '') + '" data-bind-field="oauthCode" autocomplete="off" placeholder="http://homeassistant.local:8123/?code=…&state=…"><button class="btn soft bind-paste" type="button" data-act="bind-paste">' + ic('copy') + '<span>从剪贴板读取并回填</span></button></div>'
            + '<div class="add-note" style="margin:0">' + ic('shield-lock') + '<span>授权链接 15 分钟内有效；state 由中枢校验，授权码只能使用一次。</span></div>';
        }
      } else {
        html += '<div class="field"><label for="bind-account">账号（手机号 / 邮箱）</label><input id="bind-account" type="text" maxlength="64" value="' + esc(b.account) + '" autocomplete="username" data-bind-field="account" placeholder="与官方 App 登录账号一致"></div>'
          + '<div class="field"><label for="bind-password">密码</label><input id="bind-password" type="password" maxlength="128" value="' + esc(b.password) + '" autocomplete="current-password" data-bind-field="password" placeholder="' + (b.pending.length ? (b.eco === 'midea' ? '已保存密钥，可留空直接补 IP' : '再次提交仍需校验密码，不会保存') : '只在绑定请求中使用，默认不保存') + '"></div>'
          + (b.eco === 'gree'
            ? '<div class="field"><label for="bind-region">格力云区域</label><select id="bind-region" data-bind-field="region">' + [['cn','中国（cn）'],['as','亚洲（as）'],['eu','欧洲（eu）'],['us','北美（us）'],['au','澳洲（au）']].map(function (r) { return '<option value="' + r[0] + '"' + (b.region === r[0] ? ' selected' : '') + '>' + r[1] + '</option>'; }).join('') + '</select></div>'
            : '<div class="add-note" style="margin:0">' + ic('info-circle') + '<span>美的仅支持中国大陆（cn）账号。首次提交返回设备列表后，需要为每台设备填写同一局域网内的 IP。</span></div>')
          + '<label class="bind-renew"><input type="checkbox" data-bind-field="autoRenew"' + (b.autoRenew ? ' checked' : '') + '><span>加密保存凭据以自动续期（默认关闭）</span></label>'
          + '<div class="add-note" style="margin:0">' + ic('shield-lock') + '<span>' + (b.autoRenew ? '勾选后密码会加密保存在本机 vault（与设备密钥同级），仅用于到期自动重新登录并轮换本地控制密钥。' : '不勾选时密码只在本次登录请求中使用，不落盘；到期后需手动重新绑定。') + '</span></div>';
      }
      if (b.pending.length) {
        html += '<div class="sec-head" style="margin-top:4px"><h2 class="sec-title" style="font-size:14px">' + (isXm ? '补全中枢网关 IP' : '补全设备 IP') + '</h2></div>' + b.pending.map(function (pd) {
          return '<div class="field bind-pending"><label for="bind-ip-' + esc(pd.device_id) + '">' + esc(pd.name || pd.device_id) + ' <small>' + esc(pd.kind || '') + ' · ' + esc(pd.reason || '') + '</small></label><input id="bind-ip-' + esc(pd.device_id) + '" type="text" inputmode="decimal" value="' + esc(b.addresses[pd.device_id] || '') + '" data-bind-ip="' + esc(pd.device_id) + '" placeholder="例如 192.0.2.50"></div>';
        }).join('');
      }
      if (b.error) html += '<div class="bind-error">' + ic('alert-triangle') + '<span>' + esc(b.error) + '</span></div>';
      if (b.result) {
        if (!b.pending.length) html += '<div class="bind-success">' + ic('circle-check') + '<span>已新增 ' + (b.result.added_devices || 0) + ' 台设备</span></div>';
        (b.result.warnings || []).forEach(function (w) { html += '<div class="m-sub">' + esc(w) + '</div>'; });
      }
      var btnLabel = isXm ? (b.pending.length ? '保存中枢 IP 并接入' : (b.oauthUrl ? '完成授权并读取米家设备' : '生成米家授权链接')) : (b.pending.length ? '保存 IP 并继续接入' : '绑定账号');
      html += '<button class="btn" data-act="bind-submit"' + (b.busy ? ' disabled' : '') + '>' + ic(b.busy ? 'refresh' : 'key', b.busy ? 'spin' : '') + (b.busy ? (isXm && b.oauthUrl ? '正在完成授权并连接中枢…' : '正在连接生态云…') : btnLabel) + '</button>'
        + '</div>';
    }
    html += '<div class="add-note">' + ic('shield-lock') + '<span>设备本地密钥加密保存在中枢数据目录的 vault 中。米家授权令牌与客户端证书同样只存于 vault；勾选自动续期后格力/美的密码才会加密落盘。</span></div>';
    return html;
  };

  /* ================================================================ 家庭管理 */
  QJV.family = function () {
    var isLive = true;
    var homeTitle = (QJ.live && QJ.live.homeName) || '我的家';
    var au = (QJ.live && QJ.live.auth) || null;
    var pol = au ? au.member_policy : 'readonly';
    var polLabel = ({ denied: '禁止访问', readonly: '只读', control: '可控制设备' })[pol] || '只读';
    var isFnos = !!(au && au.source === 'fnos');
    var meName = au ? au.username : '本机管理员';
    var meRole = au && !au.is_admin ? '飞牛成员' : '管理员';
    var meSub = au && !au.is_admin
      ? '飞牛账号 · ' + (pol === 'denied' ? '禁止访问' : '普通成员（' + polLabel + '）')
      : (isFnos ? '飞牛管理员 · 全部设备与设置权限' : '独立 TCP 模式 · 全部设备与设置权限');
    var members = [
      { name: meName, role: meRole, cls: au && !au.is_admin ? 'member' : 'admin', sub: meSub, init: meName.slice(0, 1) || '家', ab: '#DDEBE2', ac: '#1F5A43', me: true }
    ];
    var accessCard = '';
    if (isFnos) {
      if (au.is_admin) {
        accessCard = '<div class="sec-head sh-access"><h2 class="sec-title">飞牛成员权限</h2><span class="sec-note">普通成员（非管理员）</span></div>'
          + '<div class="card access-card" style="padding:14px 16px">'
          + '<div class="seg" role="group" aria-label="普通成员访问策略">'
          + '<button class="' + (pol === 'denied' ? 'active' : '') + '" data-act="member-policy" data-policy="denied">禁止访问</button>'
          + '<button class="' + (pol === 'readonly' ? 'active' : '') + '" data-act="member-policy" data-policy="readonly">只读</button>'
          + '<button class="' + (pol === 'control' ? 'active' : '') + '" data-act="member-policy" data-policy="control">可控制设备</button>'
          + '</div>'
          + '<div class="add-note" style="margin-top:12px">' + ic('shield-lock') + '<span>只对通过飞牛统一网关登录的<strong>普通成员</strong>生效；飞牛管理员始终拥有全部权限。只读成员可查看设备、房间、场景与实时状态；可控制成员额外允许开关设备、执行场景、切换安防与标记消息已读；账号绑定、摄像头配置、自动化编辑、系统更新仅管理员可操作。</span></div>'
          + '</div>';
      } else {
        accessCard = '<div class="sec-head sh-access"><h2 class="sec-title">飞牛成员权限</h2><span class="sec-note">当前：' + esc(polLabel) + '</span></div>'
          + '<div class="card access-card" style="padding:14px 16px"><div class="add-note" style="margin-top:0">' + ic('shield-lock') + '<span>你的账号是飞牛普通成员，当前访问策略为「' + esc(polLabel) + '」。只有飞牛管理员可以调整成员权限。</span></div></div>';
      }
    }
    return '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">家庭管理</span><span class="nav-right"></span></div>'
      + '<div class="home-card"><div class="home-card-top"><div class="icon-tile" style="--tb:#E3F4E9;--tc:#1F7A4D">' + ic('home-2') + '</div><div><div class="home-card-name">' + esc(homeTitle) + '</div><div class="home-card-addr">' + ic('building') + (isLive ? '本地中枢' : '杭州市西湖区') + ' · ' + QJ.ROOMS.length + ' 个房间</div></div></div>'
      + '<div class="home-card-stats"><div><b>' + QJ.store.devices.length + '</b><span> 台设备</span></div><i>·</i><div><b>' + members.length + '</b><span> 位成员</span></div><i>·</i><div><b>' + QJ.ROOMS.length + '</b><span> 个房间</span></div></div></div>'
      + '<div class="sec-head sh-mem"><h2 class="sec-title">家庭成员</h2><span class="sec-note">' + (isFnos ? '飞牛统一账号' : '本机账户') + '</span></div>'
      + '<div class="card list mem-list">' + members.map(function (m) {
        return '<div class="member-row"><div class="m-avatar" style="--ab:' + m.ab + ';--ac:' + m.ac + '">' + m.init + '</div><div class="m-main"><div class="m-name">' + m.name + (m.me ? '<span class="me-tag">我</span>' : '') + '</div><div class="m-sub">' + m.sub + '</div></div><span class="role-chip ' + m.cls + '">' + m.role + '</span></div>';
      }).join('') + '</div>'
      + '<div class="sec-head sh-rooms"><h2 class="sec-title">房间</h2><span class="sec-note">' + QJ.ROOMS.length + ' 个空间</span></div>'
      + '<div class="card list rooms-list">' + QJ.ROOMS.map(function (r) {
        var n = QJ.devicesInRoom(r.id).length;
        return '<button class="drow" data-go="#/room/' + r.id + '">' + tile({ bg: r.tint, color: r.color }, r.icon) + '<div class="drow-main"><div class="drow-name"><span>' + r.name + '</span></div><div class="drow-sub"><span>' + n + ' 台设备</span></div></div><div class="drow-end">' + ic('chevron-right', 'chev') + '</div></button>';
      }).join('') + '</div>'
      + accessCard
      + (isFnos
        ? '<div class="add-note access-note">' + ic('info-circle') + '<span>家人用自己的飞牛账号登录 NAS 后，从飞牛桌面应用入口打开栖居即可，无需另行注册或邀请码；访问身份由飞牛统一网关校验，中枢不保存飞牛账号密码。</span></div>'
        : '<div class="btn-wrap"><button class="btn soft" data-act="invite">' + ic('user-plus') + '家人如何加入</button></div>');
  };

  /* ================================================================ 生态接入 */
  QJV.ecosystems = function () {
    var st = QJ.store.ecos, connected = 0, total = 0;
    var isLive = !!(QJ.live && QJ.live.mode === 'live');
    var liveDefs = {
      mijia: { name: '米家', short: '米', color: '#FF6A1A', mode: '账号 OAuth', detail: '小米账号授权 · 云端同步 + 局域网控制', icon: 'cloud' },
      gree: { name: '格力+', short: '格', color: '#1E88C7', mode: '账号登录 · 局域网', detail: '格力云账号 · UDP 局域网控制', icon: 'router' },
      midea: { name: '美的美居', short: '美', color: '#2E7BF6', mode: '账号登录 · 局域网', detail: '美的美居账号 · 局域网控制', icon: 'router' }
    };
    var order = isLive ? ['mijia', 'gree', 'midea'] : QJ.ECO_ORDER;
    order.forEach(function (k) { if (st[k] && st[k].connected) connected++; total += QJ.ecoDeviceCount(k); });
    var liveAcc = (QJ.live && QJ.live.accounts && QJ.live.accounts.length) || 0;
    return '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">生态接入</span><span class="nav-right"><button class="nav-text" data-act="open-eco-sheet">+ 添加</button></span></div>'
      + '<div class="eco-intro">' + ic('link') + '<div><b>' + (isLive ? '真实生态接入' : '一个 App，管好所有品牌') + '</b><span>' + (isLive ? '实时模式只列出已实现适配器的生态：小米米家、格力+、美的美居。绑定账号并连通后，真实设备才会显示为已连接。' : '栖居把不同生态的设备映射成统一的物模型：米家的灯、美的的空调、涂鸦的传感器，可以用同一套场景和自动化联动。') + '</span></div></div>'
      + '<div class="eco-stats"><div class="eco-stat"><b>' + connected + '</b><span>' + (isLive ? '已连通生态' : '已接入生态') + '</span></div><div class="eco-stat"><b>' + total + '</b><span>纳管设备</span></div><div class="eco-stat"><b>' + (isLive ? liveAcc : 3) + '</b><span>' + (isLive ? '已绑定账号' : '本地直连') + '</span></div></div>'
      + '<div class="eco-list">' + order.map(function (k) {
        var e = isLive ? liveDefs[k] : QJ.eco(k), s = st[k] || { connected: false, lastSync: '' }, n = QJ.ecoDeviceCount(k);
        return '<div class="eco-card ' + (s.connected ? '' : 'off') + '" style="--ec:' + e.color + '"><div class="eco-top"><div class="eco-logo">' + e.short + '</div><div class="eco-main"><div class="eco-name">' + e.name + '<span class="eco-mode">' + e.mode + '</span></div><div class="eco-detail">' + e.detail + '</div></div>'
          + (s.connected ? '<button class="eco-sync" data-act="sync-eco" data-eco="' + k + '" aria-label="同步 ' + e.name + '">' + ic('refresh') + '</button>' : '<button class="eco-connect" data-act="connect-eco" data-eco="' + k + '">连接</button>') + '</div>'
          + '<div class="eco-foot"><span><b>' + n + '</b> 台设备</span>' + (s.connected ? '<span class="sync-state"><i></i>' + s.lastSync + '同步</span>' : '<span class="sync-state off"><i></i>未连接</span>') + '</div></div>';
      }).join('') + '</div>'
      + '<div class="btn-wrap"><button class="btn dashed" data-act="open-eco-sheet">' + ic('plus') + '添加生态平台</button></div>'
      + '<div class="add-note">' + ic('shield-check') + '<span>' + (isLive ? '小米米家走官方 OAuth 授权；格力+ / 美的美居用账号密码登录，密码默认不落盘，勾选自动续期后才加密保存在本机 vault。' : '授权通过各平台官方 OAuth 完成，栖居不保存你的平台密码；可随时在「家庭管理」中解除授权。') + '</span></div>';
  };

  /* ================================================================ 添加设备（仅真实账号接入） */
  /* 实时模式：不模拟扫描/配网，只展示真实账号绑定与中枢连通状态。 */
  function addLive() {
    var live = QJ.live || {}, accounts = live.accounts || [], adapters = live.adapters || [];
    var defs = [
      { key: 'xiaomi', eco: 'mijia', name: '小米米家', short: '米', color: '#FF6A1A', mode: '小米账号 OAuth 授权登录' },
      { key: 'gree', eco: 'gree', name: '格力+', short: '格', color: '#1E88C7', mode: '格力+ 账号登录 · 局域网控制' },
      { key: 'midea', eco: 'midea', name: '美的美居', short: '美', color: '#2E7BF6', mode: '美的美居账号登录 · 局域网控制' }
    ];
    var rows = defs.map(function (d) {
      var acc = null, ad = null;
      accounts.forEach(function (a) { if (a.ecosystem === d.key) acc = a; });
      adapters.forEach(function (a) { if (a.eco === d.eco) ad = a; });
      var online = !!(acc && ad && ad.connected);
      var status = !acc ? '未绑定账号' : (online ? '已连通' : (ad && ad.detail ? '未连通 · ' + esc(ad.detail) : '已绑定 · 中枢尚未连通'));
      var sub = !acc ? d.mode : esc(acc.account || d.name) + ' · ' + (acc.connected_devices || 0) + '/' + (acc.devices || 0) + ' 台设备已连接';
      return '<div class="account-row"><div class="m-avatar" style="--ab:#EFE9DD;--ac:' + d.color + '">' + d.short + '</div><div class="m-main"><div class="m-name">' + d.name + '<span class="me-tag ' + (online ? 'ok' : '') + '">' + status + '</span></div><div class="m-sub">' + sub + '</div></div><button class="eco-connect" data-act="add-eco" data-eco="' + d.key + '">' + (acc ? '管理' : '去绑定') + '</button></div>';
    }).join('');
    return '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">添加设备</span><span class="nav-right"></span></div>'
      + '<div class="add-hero"><div class="radar-ic">' + ic('link') + '</div><div><b>通过生态账号接入真机</b><span>实时模式不提供虚拟配网。请先在官方 App 里把设备连上 Wi-Fi，再绑定对应生态账号，设备会由家庭中枢同步到这里。</span></div></div>'
      + '<div class="add-sec">支持的生态平台<small>真实账号 · 当前已同步 ' + ((QJ.store.devices || []).length) + ' 台设备</small></div>'
      + '<div class="card list">' + rows + '</div>'
      + (QJ.platformLive ? QJ.platformLive.diySectionHtml() : '')
      + '<div class="add-note">' + ic('info-circle') + '<span>生态账号接入目前支持小米米家、格力+、美的美居；ESP32 / ESP8266 自研固件设备走局域网 HTTP 协议直接配对，不经过云平台。</span></div>';
  }
  QJV.add = function () { return addLive(); };
})();

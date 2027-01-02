/* 栖居 Dwell-Hub — 视图层（一）：基础组件 / 首页 / 房间 / 设备 / 灯光 / 空调 / 窗帘 / 插座 / 传感器 */
(function () {
  'use strict';
  var QJ = window.QJ;
  var QJV = window.QJV = window.QJV || {};
  var QJS = window.QJS = window.QJS || {
    devCat: 'all', devQuery: '', smartTab: 'scenes',
    addFlow: null, cam: {}, lastRun: null,
    settings: { notify: true, dnd: false }
  };

  function ic(n, c) { return QJ.ic(n, c); }
  function esc(s) { return String(s == null ? '' : s).replace(/[&<>"']/g, function (m) { return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[m]; }); }
  QJ.esc = esc;
  function f(n) { return Number(n).toFixed(1); }
  function pad2(n) { return (n < 10 ? '0' : '') + n; }

  function ecoTag(id) {
    var e = QJ.eco(id);
    return '<span class="eco-tag"><i class="eb" style="--eb:' + e.color + '">' + e.short + '</i>' + e.name + '</span>';
  }
  function tile(tm, icon, style) {
    return '<div class="icon-tile" style="--tb:' + tm.bg + ';--tc:' + tm.color + ';' + (style || '') + '">' + ic(icon) + '</div>';
  }
  function sw(d, sm, field) {
    field = field || 'on';
    var ch = field === 'on2' ? '2' : field === 'on3' ? '3' : '';
    var on = (d.type === 'curtain' && field === 'on') ? (+d.pos >= 50) : !!d[field];
    var cls = 'sw ' + (sm ? 'sm ' : '') + (on ? 'on' : '');
    return '<button class="' + cls + '" data-toggle="' + d.id + '"' + (ch ? ' data-ch="' + ch + '"' : '') + (d.offline ? ' disabled' : '') + ' aria-label="开关 ' + esc(d.name) + (ch ? ' 第' + ch + '路' : '') + '" aria-pressed="' + on + '"></button>';
  }
  function isToggleType(t) { return t === 'light' || t === 'ac' || t === 'plug' || t === 'switch' || t === 'water_heater'; }
  function liveMode() { return !!(QJ.live && QJ.live.mode === 'live'); }
  function hhmm(ts) { var t = new Date(ts); return pad2(t.getHours()) + ':' + pad2(t.getMinutes()); }

  /* 设备行：类型/品牌/房间标签 + 在线状态 + 状态摘要 + 按类型区分的次级指标与快捷控制。
     仍保持列表节奏（单行图标 + 三行紧凑信息 + 右侧开关/箭头），普通 .drow（如房间列表行）不受影响。 */
  function devOnline(d) { return !d.offline && d.online !== false; }
  function devRoomName(d) { var r = QJ.room(d.room); return r ? r.name : (d.room || '未分配房间'); }
  function devChip(icon, text, cls) {
    return '<span class="drow-chip' + (cls ? ' ' + cls : '') + '">' + (icon ? ic(icon) : '') + '<span>' + esc(text) + '</span></span>';
  }
  function batteryIcon(pct) {
    var n = +pct || 0;
    return n >= 80 ? 'battery-4' : n >= 45 ? 'battery-3' : 'battery';
  }
  function deviceRow(d) {
    var tm = QJ.typeMeta(d), icon = d.icon || tm.icon;
    var online = devOnline(d);
    var rname = devRoomName(d);
    var summary = QJ.summaryOf(d);
    var chips = '', quick = '', meter = '';

    if (d.type === 'sensor') {
      // 传感器：无开关，补充电量等次级指标
      if (d.battery != null) chips += devChip(batteryIcon(d.battery), d.battery + '%', (+d.battery <= 20) ? 'warn' : '');
    } else if (d.type === 'plug' || d.type === 'switch') {
      // 插座/开关：功率已在摘要里（summaryOf），这里只给多路开关补分路快捷开关
      var gangs = [];
      if (d.caps && d.caps.indexOf('power2') >= 0) gangs.push(['2', 'on2']);
      if (d.caps && d.caps.indexOf('power3') >= 0) gangs.push(['3', 'on3']);
      if (gangs.length && online) {
        quick = '<div class="drow-quick drow-gangs">'
          + '<button type="button" class="gang-btn' + (d.on ? ' on' : '') + '" data-toggle="' + esc(d.id) + '" data-ch="1" aria-label="开关 ' + esc(d.name) + ' 第1路" aria-pressed="' + !!d.on + '">1 路</button>'
          + gangs.map(function (g) {
            return '<button type="button" class="gang-btn' + (d[g[1]] ? ' on' : '') + '" data-toggle="' + esc(d.id) + '" data-ch="' + g[0] + '" aria-label="开关 ' + esc(d.name) + ' 第' + g[0] + '路" aria-pressed="' + !!d[g[1]] + '">' + g[0] + ' 路</button>';
          }).join('')
          + '</div>';
      }
    } else if (d.type === 'ac') {
      // 空调：开机时摘要里没有室温，单独补一个室温 chip；关机时摘要已含「室温 x°C」，不重复展示
      if (d.indoor != null && d.on && !d.stateUnknown) chips += devChip('temperature', d.indoor + '°C');
      quick = '<div class="drow-quick drow-step-wrap">'
        + '<button type="button" class="step-btn" data-quick="ac-dec" data-id="' + esc(d.id) + '" aria-label="调低 ' + esc(d.name) + ' 温度"' + (online ? '' : ' disabled') + '>' + ic('minus') + '</button>'
        + '<span class="drow-step-val" aria-live="polite">' + d.target + '°C</span>'
        + '<button type="button" class="step-btn" data-quick="ac-inc" data-id="' + esc(d.id) + '" aria-label="调高 ' + esc(d.name) + ' 温度"' + (online ? '' : ' disabled') + '>' + ic('plus') + '</button>'
        + '</div>';
    } else if (d.type === 'light') {
      // 灯：点亮时给出亮度滑块；不支持亮度调节的灯退化为静态亮度条
      var bri = Math.max(0, Math.min(100, Number(d.bri) || 0));
      var canBri = online && d.on && !d.stateUnknown && (!d.caps || !d.caps.length || d.caps.indexOf('brightness') >= 0);
      if (canBri) {
        quick = '<div class="drow-quick drow-bri-wrap">' + ic('sun', 'q-ic')
          + '<input type="range" class="drow-range" data-bri="' + esc(d.id) + '" min="1" max="100" step="1" value="' + bri + '" style="--val:' + bri + '%" aria-label="' + esc(d.name) + ' 亮度">'
          + '<span class="drow-range-val">' + bri + '%</span></div>';
      } else if (online && d.on && !d.stateUnknown) {
        meter = '<div class="drow-meter" aria-hidden="true"><i style="width:' + bri + '%"></i></div>';
      }
    } else if (d.type === 'curtain') {
      // 窗帘：开合进度条 + 右侧开关（全开/全关）
      if (online) meter = '<div class="drow-meter is-curtain" aria-hidden="true"><i style="width:' + Math.max(0, Math.min(100, Number(d.pos) || 0)) + '%"></i></div>';
    }

    var end;
    if (isToggleType(d.type) || d.type === 'curtain') end = sw(d, false) + ic('chevron-right', 'chev');
    else if (d.type === 'camera') end = (online ? '<span class="live-pill"><i></i>直播</span>' : '<span class="offline-tag">离线</span>') + ic('chevron-right', 'chev');
    else end = ic('chevron-right', 'chev');

    return '<div class="drow drow-rich" data-go="#/device/' + esc(d.id) + '" role="button" tabindex="0"' + (online ? '' : ' data-offline="1"') + '>'
      + tile(tm, icon)
      + '<div class="drow-main">'
      + '<div class="drow-name"><span class="drow-title">' + esc(d.name) + '</span>' + (d.sub ? '<span class="sub">' + esc(d.sub) + '</span>' : '')
      + '<span class="drow-status ' + (online ? 'on' : 'off') + '"><i></i>' + (online ? '在线' : '离线') + '</span></div>'
      + '<div class="drow-tags"><span class="drow-type" style="--tc:' + tm.color + ';--tb:' + tm.bg + '">' + esc(tm.label) + '</span>' + ecoTag(d.eco)
      + '<span class="drow-room">' + ic('home-2') + '<span>' + esc(rname) + '</span></span></div>'
      + '<div class="drow-sub"><span class="drow-sum">' + esc(summary) + '</span>' + chips + '</div>'
      + quick + meter
      + '</div>'
      + '<div class="drow-end">' + end + '</div></div>';
  }

  /* 设备行快捷控制（亮度滑块 / 空调温度步进）：
     事件在 #view 层截住并 stopPropagation，避免冒泡到 app.js 的 [data-go] 委托触发详情跳转；
     开关仍走原有的 [data-toggle] 委托，分路开关复用 data-toggle + data-ch。 */
  function setRangeFill(el) { if (el && el.style) el.style.setProperty('--val', el.value + '%'); }
  function stepAcTarget(id, delta, btn) {
    var d = QJ.getDevice(id);
    if (!d || d.type !== 'ac' || d.offline) return;
    var cur = Number(d.target);
    if (!isFinite(cur)) cur = 26;
    var next = Math.max(16, Math.min(30, Math.round(cur) + delta));
    if (next === cur) return;
    d.target = next;
    QJ.save();
    var val = btn && btn.parentNode && btn.parentNode.querySelector('.drow-step-val');
    if (val) val.textContent = next + '°C';
  }
  var drowView = document.getElementById('view');
  if (drowView) {
    drowView.addEventListener('click', function (e) {
      var t = e.target;
      if (!t || !t.closest) return;
      if (t.closest('.drow-range[data-bri]')) { e.stopPropagation(); return; }
      var q = t.closest('[data-quick]');
      if (!q) return;
      e.preventDefault();
      e.stopPropagation();
      var act = q.getAttribute('data-quick');
      if (act === 'ac-dec' || act === 'ac-inc') stepAcTarget(q.getAttribute('data-id'), act === 'ac-inc' ? 1 : -1, q);
    });
    drowView.addEventListener('input', function (e) {
      var t = e.target;
      if (!t || !t.classList || !t.classList.contains('drow-range')) return;
      setRangeFill(t);
      var val = t.parentNode && t.parentNode.querySelector('.drow-range-val');
      if (val) val.textContent = t.value + '%';
    });
    drowView.addEventListener('change', function (e) {
      var t = e.target;
      if (!t || !t.classList || !t.classList.contains('drow-range')) return;
      var d = QJ.getDevice(t.getAttribute('data-bri'));
      if (!d || d.type !== 'light' || d.offline) return;
      var v = Math.max(1, Math.min(100, Math.round(Number(t.value) || 1)));
      t.value = v;
      setRangeFill(t);
      var val = t.parentNode && t.parentNode.querySelector('.drow-range-val');
      if (val) val.textContent = v + '%';
      if (d.bri === v) return;
      d.bri = v;
      QJ.save();
    });
  }

  function notFound(what) {
    return '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">' + what + '</span><span class="nav-right"></span></div>'
      + '<div class="empty">' + ic('alert-triangle') + '<b>没有找到这个' + what + '</b><span>它可能已被移除</span></div>';
  }

  /* ================================================================ 首页 */
  function qcard(d) {
    var tm = QJ.typeMeta(d), on = QJ.isOn(d);
    return '<div class="qcard ' + (on ? '' : 'off') + '" data-go="#/device/' + d.id + '" role="button" tabindex="0">'
      + '<div class="qcard-top">' + tile(tm, d.icon || tm.icon) + sw(d, true) + '</div>'
      + '<div class="qcard-name">' + esc(d.name) + '</div><div class="qcard-state">' + esc(QJ.summaryOf(d)) + '</div></div>';
  }

  function roomCard(r) {
    var ds = QJ.devicesInRoom(r.id);
    var on = ds.filter(function (d) { return QJ.isOn(d) && d.type !== 'sensor' && d.type !== 'camera' && d.type !== 'nvr'; }).length;
    var rt = QJ.roomTemp(r.id);
    return '<button class="room-card" data-go="#/room/' + r.id + '" style="--rt:' + r.tint + ';--rc:' + r.color + '">'
      + (on ? '<span class="room-on">' + on + ' 台运行</span>' : '')
      + '<div class="icon-tile">' + ic(r.icon) + '</div>' + ic(r.icon, 'room-ghost')
      + '<div class="room-name">' + r.name + '</div>'
      + '<div class="room-sub"><span>' + ds.length + ' 台设备</span><i></i>' + (rt.temp != null ? '<span class="num">' + rt.temp + '°</span>' : '<span>' + '无传感器' + '</span>') + '</div></button>';
  }

  QJV.home = function () {
    var st = QJ.store, p = QJ.nowParts();
    var rt = QJ.roomTemp('living');
    var total = st.devices.length, online = QJ.onlineCount(), active = QJ.activeCount();
    var ecoN = QJ.ECO_ORDER.filter(function (k) { return QJ.ecoDeviceCount(k) > 0; }).length;
    var sec = QJ.SECURITY[st.security] || QJ.SECURITY.home;
    var unread = QJ.unreadCount();
    var live = liveMode();
    var homeTitle = (QJ.live && QJ.live.homeName) || '我的家';
    var avatarChar = homeTitle.slice(0, 1) || '家';
    var quick = st.devices.filter(function (d) { return isToggleType(d.type); }).slice(0, 6);
    var L = QJ.live && QJ.live.status ? QJ.live.status() : { mode: 'connecting', dot: '#F2C572' };
    var heroStatus = L.simulated ? (QJ.live.wsState === 'open' ? '模拟中枢 · 非真机' : '模拟中枢重连中…') : (QJ.live.wsState === 'open' ? '中枢已连接' : '中枢重连中…');
    var heroDot = L.dot || '#F2C572';
    var heroMeta = rt.temp != null
      ? '<div class="hero-cond">客厅 · ' + (rt.src === 'ac' ? '实时温度（来自空调传感器）' : '实时温湿度') + '</div><div class="hero-sub">' + (rt.hum != null ? '湿度 ' + rt.hum + '%' : '接入温湿度计后显示湿度') + '</div>'
      : '<div class="hero-cond">客厅 · 暂无环境传感器</div><div class="hero-sub">接入温湿度计后显示室内温湿度</div>';

    /* 手机：home-cols / home-main / home-side 均为 display:contents，子节点顺序即原手机顺序；宽屏由 responsive.css 还原为左右两栏 */
    return '<div class="home-head"><div><div class="eyebrow">' + p.date + ' ' + p.weekday + '' + '</div><h1 class="greet">' + p.greet + '' + '</h1></div>'
      + '<div class="head-actions"><button class="round-btn" data-go="#/messages" aria-label="消息">' + ic('bell') + (unread ? '<span class="dot-badge">' + unread + '</span>' : '') + '</button><button class="avatar" data-go="#/me" aria-label="我的">' + avatarChar + '</button></div></div>'

      + '<div class="home-cols"><div class="home-main">'
      + '<section class="hero"><div class="hero-glow g1"></div><div class="hero-glow g2"></div>'
      + '<div class="hero-top"><span class="hero-home"><i class="hero-dot" style="background:' + heroDot + ';box-shadow:0 0 0 3px ' + heroDot + '33"></i>' + esc(homeTitle) + ' · ' + heroStatus + '</span><button class="hero-sec" data-go="#/security">' + ic(sec.icon) + sec.label + '</button></div>'
      + '<div class="hero-main"><div class="hero-temp">' + (rt.temp != null ? '<span class="num">' + rt.temp + '</span><span class="unit">°C</span>' : '<span class="num">--</span>') + '</div><div class="hero-meta">' + heroMeta + '</div></div>'
      + '<div class="hero-stats"><div class="hstat"><b>' + online + '<span>/' + total + '</span></b><em>设备在线</em></div><div class="hstat"><b>' + active + '</b><em>正在运行</em></div><div class="hstat"><b>' + ecoN + '</b><em>生态已接入</em></div></div>'
      + '</section>'

      + '<div class="sec-head"><h2 class="sec-title">快捷场景</h2><button class="sec-more" data-go="#/smart">全部 ' + ic('chevron-right') + '</button></div>'
      + '<div class="scenes-scroll' + (QJ.SCENES.length ? '' : ' is-empty') + '">' + (QJ.SCENES.length ? QJ.SCENES.map(function (sc) {
        var done = QJS.lastRun && QJS.lastRun.id === sc.id;
        return '<button class="scene-pill ' + (done ? 'done' : '') + '" data-act="run-scene" data-id="' + sc.id + '"><span class="sp-ic" style="--sb:' + sc.bg + ';--sc:' + sc.color + '">' + ic(done ? 'check' : sc.icon) + '</span><span>' + sc.name + '</span></button>';
      }).join('') : '<button class="tip-card" data-go="#/smart">' + ic('sparkles') + '<span>还没有场景。去「智能」创建，或从模板添加自动化。</span></button>') + '</div>'

      + '<div class="sec-head sh-rooms"><h2 class="sec-title">房间</h2><button class="sec-more" data-go="#/devices">全部设备 ' + ic('chevron-right') + '</button></div>'
      + '<div class="room-grid' + (QJ.ROOMS.length ? '' : ' is-empty') + '">' + (QJ.ROOMS.length ? QJ.ROOMS.map(roomCard).join('')
        : '<button class="tip-card" data-go="#/add">' + ic('home-2') + '<span>还没有房间。绑定生态并接入设备后，房间会按设备的归属自动生成。</span></button>') + '</div>'
      + '</div><div class="home-side">'

      + '<div class="sec-head"><h2 class="sec-title">常用设备</h2><span class="sec-note">' + active + ' 台运行中</span></div>'
      + '<div class="quick-scroll' + (quick.length ? '' : ' is-empty') + '">' + (quick.length ? quick.map(qcard).join('')
        : '<button class="tip-card" data-go="#/add">' + ic('plus') + '<span>还没有可快捷控制的设备。先到「添加设备」绑定生态，设备会出现在这里。</span></button>') + '</div>'

      + (live ? '' : '<button class="energy-strip" data-go="#/energy"><div class="icon-tile">' + ic('bolt') + '</div><div class="es-main"><div class="es-title">今日用电 · 较昨日 -17%</div><div class="es-val"><span class="num">6.8</span> 度 · ¥4.35</div></div>'
      + ic('chevron-right', 'chev') + '</button>')
      + '</div></div>';
  };

  /* ================================================================ 房间详情 */
  QJV.room = function (rid) {
    var r = QJ.room(rid);
    if (!r) return notFound('房间');
    var ds = QJ.devicesInRoom(rid);
    var rt = QJ.roomTemp(rid);
    var online = ds.filter(function (d) { return !d.offline && d.online !== false; }).length;
    var related = QJ.SCENES.filter(function (sc) { return sc.actions.some(function (a) { var d = QJ.getDevice(a.id); return d && d.room === rid; }); }).slice(0, 4);
    var order = [['light', '灯光'], ['ac', '空调'], ['water_heater', '热水器'], ['curtain', '窗帘'], ['plug', '插座'], ['switch', '开关'], ['sensor', '传感器'], ['camera', '摄像头'], ['nvr', '录像机']];
    var groups = '';
    order.forEach(function (pair) {
      var list = ds.filter(function (d) { return d.type === pair[0]; });
      if (!list.length) return;
      groups += '<div class="group"><div class="group-head">' + pair[1] + '<span>' + list.length + '</span></div><div class="card list">' + list.map(deviceRow).join('') + '</div></div>';
    });
    return '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">' + r.name + '</span><span class="nav-right"></span></div>'
      + '<section class="room-hero" style="--rt:' + r.tint + ';--rc:' + r.color + '"><div><div class="rh-eyebrow">' + ds.length + ' 台设备 · ' + online + ' 在线</div><div class="rh-name">' + r.name + '</div>'
      + '<div class="rh-env">' + (rt.temp != null ? '<span class="num">' + rt.temp + '</span>°C<i></i>' + (rt.hum != null ? '湿度 ' + rt.hum + '%' : (rt.src === 'ac' ? '来自空调传感器' : '实时温度')) : '暂无环境传感器') + '</div></div><div class="rh-icon">' + ic(r.icon) + '</div></section>'
      + (related.length ? '<div class="sec-head"><h2 class="sec-title">快捷场景</h2><span class="sec-note">一键联动本房间</span></div><div class="chips-scroll">' + related.map(function (sc) {
        return '<button class="chip-btn" data-act="run-scene" data-id="' + sc.id + '" style="--sc:' + sc.color + '">' + ic(sc.icon) + sc.name + '</button>';
      }).join('') + '</div>' : '')
      + groups;
  };

  /* ================================================================ 设备列表 */
  var CATS = [['all', '全部'], ['light', '灯光'], ['ac', '空调'], ['water', '热水器'], ['curtain', '窗帘'], ['plug', '插座'], ['sensor', '传感器'], ['security', '安防']];
  function devMatch(d) {
    var cat = QJS.devCat;
    if (cat === 'plug' && !(d.type === 'plug' || d.type === 'switch')) return false;
    if (cat === 'sensor' && d.type !== 'sensor') return false;
    if (cat === 'security' && !(d.type === 'camera' || d.type === 'nvr')) return false;
    if (cat === 'water' && d.type !== 'water_heater') return false;
    if ((cat === 'light' || cat === 'ac' || cat === 'curtain') && d.type !== cat) return false;
    var q = (QJS.devQuery || '').trim().toLowerCase();
    if (q) {
      var hay = (d.name + ' ' + (d.model || '') + ' ' + QJ.room(d.room).name + ' ' + QJ.eco(d.eco).name).toLowerCase();
      if (hay.indexOf(q) < 0) return false;
    }
    return true;
  }
  QJV.deviceList = function () {
    var groups = '';
    QJ.ROOMS.forEach(function (r) {
      var list = QJ.store.devices.filter(function (d) { return d.room === r.id && devMatch(d); });
      if (!list.length) return;
      groups += '<div class="group"><div class="group-head">' + r.name + '<span>' + list.length + '</span></div><div class="card list">' + list.map(deviceRow).join('') + '</div></div>';
    });
    if (!groups) return '<div class="empty">' + ic('search') + '<b>没有找到相关设备</b><span>换个关键词，或切换到「全部」分类看看</span></div>';
    return groups;
  };
  QJV.devices = function () {
    var total = QJ.store.devices.length, online = QJ.onlineCount();
    var ecoN = QJ.ECO_ORDER.filter(function (k) { return QJ.ecoDeviceCount(k) > 0; }).length;
    return '<div class="page-head"><div><div class="eyebrow">全屋设备</div><h1 class="page-title">设备</h1></div><button class="round-btn" data-go="#/add" aria-label="添加设备">' + ic('plus') + '</button></div>'
      + '<div class="search">' + ic('search') + '<input id="dev-search" type="search" placeholder="搜索设备、品牌或房间" autocomplete="off" value="' + esc(QJS.devQuery) + '"><button class="search-clear ' + (QJS.devQuery ? 'show' : '') + '" id="search-clear" aria-label="清空">' + ic('x') + '</button></div>'
      + '<div class="cats">' + CATS.map(function (c) { return '<button class="cat ' + (QJS.devCat === c[0] ? 'active' : '') + '" data-act="dev-cat" data-cat="' + c[0] + '">' + c[1] + '</button>'; }).join('') + '</div>'
      + '<div class="dev-meta-line">共 <b>' + total + '</b> 台 · <b>' + online + '</b> 在线 · <b>' + ecoN + '</b> 个生态</div>'
      + '<div id="dev-list">' + QJV.deviceList() + '</div>';
  };

  /* ================================================================ 设备页公共 */
  function devNav(d, right) {
    return '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">' + esc(d.name) + '</span><span class="nav-right">' + (right || '') + '</span></div>';
  }
  function offlineBanner(d) {
    return d.offline ? '<div class="offline-banner">' + ic('wifi-off') + '<span>' + esc(d.offlineNote || '设备离线') + '，以下为最后一次同步的状态。请检查设备电源或网络。</span></div>' : '';
  }
  function infoCard(rows) {
    return '<div class="info-card">' + rows.map(function (r) {
      if (r[0] === '所属房间') {
        return '<div class="info-row"><span>' + r[0] + '</span><button class="room-edit" type="button" data-act="edit-room" aria-label="修改所属房间">' + r[1] + ic('chevron-right') + '</button></div>';
      }
      return '<div class="info-row"><span>' + r[0] + '</span><b>' + r[1] + '</b></div>';
    }).join('') + ((QJ.homesLive && QJ.homesLive.deviceHomeRow) ? QJ.homesLive.deviceHomeRow() : '') + '</div>';
  }
  function brandRow(d) { return ecoTag(d.eco) + '<span style="color:var(--muted);font-weight:500"> · ' + esc(d.proto || '') + '</span>'; }
  // 固件版本：真实设备没上报就如实写“未上报”，不拿演示值或破折号充数。
  function fwRow(d, demo) { return ['固件版本', d._live ? (d.firmware ? esc(d.firmware) : '未上报') : demo]; }
  // 网络位置：Wi-Fi 直连设备（美的/格力）能读到自身 IP；米家设备由中枢网关代理收发，只能给出网关地址。
  function netRows(d) {
    if (!d._live) return [];
    if (d.ip) return [['IP 地址', esc(d.ip)]];
    if (d.gatewayIp) return [['IP 地址', '网关代理 · ' + esc(d.gatewayIp)]];
    return [['IP 地址', '未上报']];
  }
  // 能力清单：直接读中枢上报的 capabilities，未知型号也能一眼看出它支持哪些控制。
  var CAP_META = {
    power: ['电源开关', 'power'], power2: ['第二路开关', 'toggle-right'], power3: ['第三路开关', 'toggle-right'],
    brightness: ['亮度调节', 'sun'], color_temp: ['色温调节', 'temperature-sun'], color: ['彩色氛围', 'photo'],
    mode: ['运行模式', 'refresh'], target_temp: ['目标温度', 'temperature'], fan_speed: ['风速调节', 'wind'], swing: ['扫风', 'wave-sine'],
    energy: ['电量统计', 'bolt'], child_lock: ['童锁', 'lock']
  };
  function capCard(d) {
    var caps = (d.caps || []).slice();
    var chips = caps.length
      ? caps.map(function (c) { var m = CAP_META[c] || [c, 'circle-check']; return '<span class="pill">' + ic(m[1]) + esc(m[0]) + '</span>'; }).join('')
      : '<span class="pill">' + ic('eye') + '只读状态上报</span>';
    return '<div class="ctrl-card cap-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('adjustments') + '支持的功能</div><div class="ctrl-val">' + (caps.length ? '共 ' + caps.length + ' 项' : '不可控制') + '</div></div><div class="cap-list">' + chips + '</div></div>';
  }

  /* ---------------- 灯光 ---------------- */
  var LIGHT_COLORS = [
    { hex: '#FFB067', name: '暖橙' }, { hex: '#FF8A4C', name: '日落橙' }, { hex: '#FF6B6B', name: '珊瑚红' },
    { hex: '#FF9EB5', name: '樱粉' }, { hex: '#B79CFF', name: '暮紫' }, { hex: '#6FC3E8', name: '湖蓝' }, { hex: '#7AD9B8', name: '松石绿' }
  ];
  function ctToHex(ct) {
    var stops = [[2700, [255, 170, 80]], [4000, [255, 208, 150]], [5200, [248, 232, 210]], [6500, [210, 228, 255]]];
    ct = Math.max(2700, Math.min(6500, +ct || 3000));
    for (var i = 0; i < stops.length - 1; i++) {
      var a = stops[i], b = stops[i + 1];
      if (ct >= a[0] && ct <= b[0]) {
        var t = (ct - a[0]) / (b[0] - a[0]);
        var rgb = [0, 1, 2].map(function (k) { return Math.round(a[1][k] + (b[1][k] - a[1][k]) * t); });
        return '#' + rgb.map(function (v) { return (v < 16 ? '0' : '') + v.toString(16); }).join('');
      }
    }
    return '#FFD9A6';
  }
  function lightAccent(d) { return (d.rgb && d.colorMode === 'color' && d.color) ? d.color : ctToHex(d.ct); }
  function ctLabel(ct) { return ct < 3200 ? '暖光' : ct < 4200 ? '自然光' : ct < 5400 ? '中性光' : '冷白光'; }
  function colorName(hex) { for (var i = 0; i < LIGHT_COLORS.length; i++) if (LIGHT_COLORS[i].hex === hex) return LIGHT_COLORS[i].name; return '自定义'; }
  QJV.lightAccent = lightAccent;
  QJV.lightCtLabel = function (d) {
    if (d.rgb && d.colorMode === 'color') return '彩色模式 · 拖动切回白光';
    return d.ct + 'K · ' + ctLabel(d.ct);
  };

  function renderLight(d) {
    var tm = QJ.typeMeta(d), accent = lightAccent(d), C = 628.32, off = C * (1 - d.bri / 100);
    var ang = (-90 + d.bri * 3.6) * Math.PI / 180, kx = 120 + 100 * Math.cos(ang), ky = 120 + 100 * Math.sin(ang);
    var isColor = d.rgb && d.colorMode === 'color';
    var swatches = d.rgb ? ('<button class="swatch white ' + (isColor ? '' : 'sel') + '" data-act="light-white" aria-label="白光"></button>' + LIGHT_COLORS.map(function (c) {
      return '<button class="swatch ' + (isColor && d.color === c.hex ? 'sel' : '') + '" style="background:' + c.hex + '" data-act="light-color" data-hex="' + c.hex + '" aria-label="' + c.name + '"></button>';
    }).join('')) : '';
    return devNav(d)
      + '<div class="light-hero ' + (d.on ? '' : 'off') + '" id="light-hero" style="--lcolor:' + accent + '">'
      + '<div class="lh-top"><div class="lh-tile">' + ic(d.icon || tm.icon) + '</div><div class="lh-info"><div class="lh-name">' + esc(d.name) + '</div><div class="lh-meta">' + ecoTag(d.eco) + '<span>·</span><span>' + esc(d.model) + '</span></div></div>'
      + '<button class="power-btn ' + (d.on ? 'on' : '') + '" id="light-power" data-act="light-power" aria-label="电源" aria-pressed="' + (!!d.on) + '">' + ic('power') + '</button></div>'
      + '<div class="dial-wrap"><div class="dial" id="dial" role="slider" aria-label="亮度" aria-valuemin="0" aria-valuemax="100" aria-valuenow="' + d.bri + '">'
      + '<svg class="dial-svg" viewBox="0 0 240 240"><circle class="ring-track" cx="120" cy="120" r="100"></circle>'
      + '<circle class="ring-val" id="ring-val" cx="120" cy="120" r="100" stroke-dasharray="' + C.toFixed(2) + '" stroke-dashoffset="' + off.toFixed(1) + '"></circle>'
      + '<circle class="ring-knob" id="ring-knob" cx="' + f(kx) + '" cy="' + f(ky) + '" r="9"></circle></svg>'
      + '<div class="dial-center"><div class="dial-num"><span class="num" id="bri-num">' + d.bri + '</span><span class="pct">%</span></div><div class="dial-label">亮度</div></div></div></div>'
      + '<div class="dial-hint">' + ic('refresh') + '拖动圆环调节亮度</div></div>'
      + offlineBanner(d)
      + '<div class="ctrl-card ct-card' + (isColor ? ' dim' : '') + '"><div class="ctrl-head"><div class="ctrl-title">' + ic('sun') + '色温</div><div class="ctrl-val" id="ct-val">' + QJV.lightCtLabel(d) + '</div></div>'
      + '<div class="range-wrap"><input type="range" class="range" id="ct-range" min="2700" max="6500" step="50" value="' + d.ct + '" aria-label="色温"><div class="range-ends"><span>暖光 2700K</span><span>冷白 6500K</span></div></div></div>'
      + (d.rgb ? '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('sparkles') + '氛围色彩</div><div class="ctrl-val" id="color-val">' + (isColor ? colorName(d.color) : '白光模式') + '</div></div><div class="swatches">' + swatches + '</div></div>' : '')
      + infoCard([['所属房间', QJ.room(d.room).name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], fwRow(d, '1.2.6')].concat(netRows(d)));
  }

  /* ---------------- 空调 ---------------- */
  var AC_MODE_META = [
    ['cool', 'snowflake', '制冷'], ['heat', 'temperature-sun', '制热'], ['dry', 'droplets', '除湿'], ['fan', 'wind', '送风'], ['auto', 'sparkles', '自动']
  ];
  function renderAC(d) {
    var tm = QJ.typeMeta(d), C = 2 * Math.PI * 104, pct = Math.max(0, Math.min(1, (d.target - 16) / 14)), off = C * (1 - pct);
    var mode = d.mode || 'auto', modeLabel = QJ.AC_MODES[mode] || mode;
    var state = d.on ? (modeLabel + '中') : '已关闭';
    return devNav(d)
      + '<div class="ac-hero ' + mode + ' ' + (d.on ? '' : 'off') + '" style="--acc:' + (mode === 'heat' ? '#FFB067' : mode === 'cool' ? '#7CC8FF' : mode === 'dry' ? '#8FE0D0' : mode === 'fan' ? '#C7E3A8' : '#D9C8FF') + '">'
      + '<div class="lh-top"><div class="lh-tile">' + ic(d.icon || tm.icon) + '</div><div class="lh-info"><div class="lh-name">' + esc(d.name) + (d.sub ? ' · ' + esc(d.sub) : '') + '</div><div class="lh-meta">' + ecoTag(d.eco) + '<span>·</span><span>' + esc(d.model) + '</span></div></div>'
      + '<button class="power-btn ' + (d.on ? 'on' : '') + '" data-toggle="' + d.id + '" aria-label="电源" aria-pressed="' + (!!d.on) + '">' + ic('power') + '</button></div>'
      + '<div class="ac-dial"><button class="ac-step minus" data-act="ac-step" data-d="-1" aria-label="降低温度">' + ic('minus') + '</button><button class="ac-step plus" data-act="ac-step" data-d="1" aria-label="升高温度">' + ic('plus') + '</button>'
      + '<div class="ac-ring"><svg viewBox="0 0 240 240"><circle class="ring-track" cx="120" cy="120" r="104" stroke-width="8"></circle>'
      + '<circle cx="120" cy="120" r="104" fill="none" stroke="var(--acc)" stroke-width="8" stroke-linecap="round" stroke-dasharray="' + C.toFixed(2) + '" stroke-dashoffset="' + off.toFixed(1) + '" transform="rotate(-90 120 120)" style="filter:drop-shadow(0 0 6px color-mix(in srgb, var(--acc) 55%, transparent));transition:stroke-dashoffset .3s"></circle></svg>'
      + '<div class="ac-center"><div class="ac-temp"><span class="num">' + d.target + '</span><i>°C</i></div><div class="ac-state"><i></i>' + state + (d.indoor != null ? ' · 室温 ' + d.indoor + '°C' : '') + '</div></div></div></div>'
      + '<div class="ac-foot">目标温度 ' + d.target + '°C · 风速 ' + QJ.AC_FANS[d.fan] + ' · 扫风' + (d.swing ? '开' : '关') + '</div></div>'
      + offlineBanner(d)
      + '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('adjustments') + '运行模式</div><div class="ctrl-val">' + (d.on ? '运行中' : '待机') + '</div></div><div class="modes">' + AC_MODE_META.map(function (m) {
        return '<button class="mode-btn ' + (mode === m[0] ? 'active' : '') + '" data-act="ac-mode" data-mode="' + m[0] + '">' + ic(m[1]) + m[2] + '</button>';
      }).join('') + '</div></div>'
      + '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('wind') + '风速与扫风</div><div class="ctrl-val">' + QJ.AC_FANS[d.fan] + '风</div></div>'
      + '<div class="seg">' + Object.keys(QJ.AC_FANS).map(function (k) { return '<button class="' + (d.fan === k ? 'active' : '') + '" data-act="ac-fan" data-fan="' + k + '">' + QJ.AC_FANS[k] + '</button>'; }).join('') + '</div>'
      + '<div class="trow" style="margin-top:14px"><div><div class="trow-title">上下扫风</div><div class="trow-sub">出风口自动摆动，均匀送风</div></div><button class="sw ' + (d.swing ? 'on' : '') + '" data-act="ac-swing" aria-label="扫风" aria-pressed="' + (!!d.swing) + '"></button></div></div>'
      + '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('wave-sine') + '运行状态</div><div class="ctrl-val">' + (d._live ? (d.offline ? '设备离线' : '中枢实时同步') : '美居云端同步') + '</div></div><div class="stats-grid">'
      + '<div class="stat"><span>室内温度</span><b>' + (d.indoor != null ? d.indoor + '<i>°C</i>' : '—') + '</b></div><div class="stat"><span>室外温度</span><b>' + (d.outdoor != null ? d.outdoor + '<i>°C</i>' : (d._live ? '—' : '9<i>°C</i>')) + '</b></div>'
      + '<div class="stat"><span>实时功率</span><b>' + (d.powerW != null ? (d.on ? d.powerW : 0) + '<i>W</i>' : '—') + '</b></div>'
      + (d._live
        ? '<div class="stat"><span>目标温度</span><b>' + d.target + '<i>°C</i></b></div></div></div>'
        : '<div class="stat"><span>今日用电</span><b>' + (d.room === 'living' ? '2.4' : '1.6') + '<i>度</i></b></div></div></div>')
      + (d._live
        ? infoCard([['所属房间', QJ.room(d.room).name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], fwRow(d, '1.2.6')].concat(netRows(d)))
        : infoCard([['所属房间', QJ.room(d.room).name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], ['云端状态', '已绑定 · 令牌有效']]));
  }

  /* ---------------- 窗帘 ---------------- */
  function renderCurtain(d) {
    var tm = QJ.typeMeta(d), w = (50 - d.pos * 0.38).toFixed(1);
    var state = d.pos >= 95 ? '已打开 · 窗帘完全收起' : d.pos <= 5 ? '已关闭 · 窗帘完全合上' : '半开 · 透光通风';
    return devNav(d)
      + '<div class="curtain-hero"><div class="lh-top"><div class="lh-tile">' + ic(d.icon || tm.icon) + '</div><div class="lh-info"><div class="lh-name">' + esc(d.name) + '</div><div class="lh-meta">' + ecoTag(d.eco) + '<span>·</span><span>' + esc(d.model) + '</span></div></div></div>'
      + '<div class="cv-stage"><div class="cv-sun"></div><span class="cv-cloud" style="width:34px;height:10px;left:34px;top:34px"></span><span class="cv-cloud" style="width:22px;height:8px;left:48px;top:26px"></span>'
      + '<div class="cv-sill"></div>' + ic('plant', 'cv-plant')
      + '<div class="cv-panel left" id="cv-left" style="width:' + w + '%"></div><div class="cv-panel right" id="cv-right" style="width:' + w + '%"></div><div class="cv-rod"></div></div>'
      + '<div class="cv-readout"><span class="num" id="curtain-num">' + d.pos + '</span><span class="pct">%</span></div><div class="cv-state" id="curtain-state">' + state + '</div></div>'
      + offlineBanner(d)
      + '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('blind') + '开合比例</div><div class="ctrl-val">拖动滑块或选择预设</div></div>'
      + '<div class="range-wrap"><input type="range" class="range curtain-range" id="curtain-range" min="0" max="100" step="1" value="' + d.pos + '" style="--p:' + d.pos + '%" aria-label="窗帘开合比例"><div class="range-ends"><span>关闭 0%</span><span>打开 100%</span></div></div>'
      + '<div class="preset-row"><button class="preset" data-act="curtain-preset" data-pos="0">' + ic('moon') + '关闭</button><button class="preset" data-act="curtain-pause">' + ic('player-pause') + '暂停</button><button class="preset primary" data-act="curtain-preset" data-pos="100">' + ic('sun') + '打开</button></div></div>'
      + (d._live
        ? infoCard([['所属房间', QJ.room(d.room).name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], fwRow(d, '1.2.6')].concat(netRows(d)))
        : infoCard([['所属房间', QJ.room(d.room).name], ['接入生态', brandRow(d)], ['电机状态', '正常 · 静音运行'], ['行程校准', '已校准']]));
  }

  /* ---------------- 插座 / 开关 ---------------- */
  function renderPlug(d) {
    var tm = QJ.typeMeta(d), isSwitch = d.type === 'switch', live = !!d._live;
    var accent = isSwitch ? '#FFB067' : '#C4B0FF';
    /* 多路开关：按后端实际具备的 power/power2/power3 能力列出每一路，单路设备保持原样 */
    var cn = d.channelNames || [];
    var gangs = [['power', 'on', '第一路', 0], ['power2', 'on2', '第二路', 1], ['power3', 'on3', '第三路', 2]]
      .filter(function (g) { return (d.caps || []).indexOf(g[0]) >= 0; })
      .map(function (g) { return { cap: g[0], field: g[1], label: (live && cn[g[3]]) ? cn[g[3]] : g[2], fallback: g[2] }; });
    var multi = gangs.length > 1;
    if (!multi) gangs = [{ cap: 'power', field: 'on', label: '电源开关' }];
    var lit = gangs.filter(function (g) { return !!d[g.field]; }).length;
    var on = multi ? lit > 0 : !!d.on;
    /* 后端设备只显示真实上报的功率；没有 power 属性时不再展示虚构的功率与用电曲线 */
    var metered = d.power != null;
    var bars = [28, 40, 34, 52, 46, 58, 42, 36, 50, 68, 62, on ? 86 : 0];
    var maxH = 40;
    var stateText = multi ? (lit ? lit + ' / ' + gangs.length + ' 路运行中' : '全部关闭') : (on ? '运行中' : '已关闭');
    var subText = metered
      ? (live ? (on ? '实时功率' : '已断电') : (on ? '实时功率 · 今日用电 0.42 度' : '已断电 · 今日用电 0.00 度'))
      : (multi ? gangs.length + ' 路独立通断 · 不支持功率计量' : '该设备仅支持通断控制，不支持功率计量');
    var controlCard;
    if (multi) {
      controlCard = '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('adjustments') + '分路控制</div><div class="ctrl-val">' + lit + ' / ' + gangs.length + ' 路开启</div></div>'
        + gangs.map(function (g) {
          return '<div class="trow gang-row"><div><div class="trow-title">' + g.label + '</div><div class="trow-sub">' + (live ? ((d[g.field] ? '开启' : '关闭') + ' · 中枢实时同步') : '通断控制 · 断电记忆') + '</div></div>' + sw(d, false, g.field) + '</div>';
        }).join('') + '</div>';
    } else {
      controlCard = '<div class="ctrl-card"><div class="trow"><div><div class="trow-title">电源开关</div><div class="trow-sub">' + (live ? '通断控制 · 中枢实时同步' : (isSwitch ? (d.eco === 'esp32' ? '继电器输出 · MQTT 本地直连' : '通断控制 · 断电记忆') : '通断控制 · 断电记忆')) + '</div></div>' + sw(d, false) + '</div></div>';
    }
    /* 多路开关的显示方式：合并成一个设备（下方分路控制）或每路拆成独立设备；选择持久化在中枢 */
    var displayCard = '';
    if (live && multi) {
      var splitPref = !!(QJ.live && QJ.live.displayPrefs && QJ.live.displayPrefs[d.id] === 'split');
      displayCard = '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('toggle-right') + '显示方式</div><div class="ctrl-val">' + (splitPref ? '已拆分' : '合并显示') + '</div></div>'
        + '<div class="seg display-seg" role="group" aria-label="多路开关显示方式">'
        + '<button type="button" class="' + (splitPref ? '' : 'active') + '" data-act="set-display" data-id="' + esc(d.id) + '" data-mode="merged" aria-pressed="' + (!splitPref) + '">合并为一个设备</button>'
        + '<button type="button" class="' + (splitPref ? 'active' : '') + '" data-act="set-display" data-id="' + esc(d.id) + '" data-mode="split" aria-pressed="' + splitPref + '">每路拆成独立设备</button>'
        + '</div><div class="ctrl-note">' + (splitPref ? '每一路已作为独立设备出现在房间和设备列表里。' : '拆分后这 ' + gangs.length + ' 路会各自成为一个独立设备，可分别放进房间、单独开关；合并时仍可在上方分路控制。') + '</div></div>';
    }
    /* 拆分后的子设备：说明它来自哪台多路开关，并可一键合并回去 */
    var childCard = '';
    if (live && d._parent) {
      var chName = { '1': '第一路', '2': '第二路', '3': '第三路' }[d._channel] || '一路';
      childCard = '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('devices') + '独立分路</div><div class="ctrl-val">' + chName + '</div></div>'
        + '<div class="ctrl-note">它是「' + esc(d._parentName || d._parent) + '」的' + chName + '，现在作为独立设备显示。</div>'
        + '<button type="button" class="btn display-merge-btn" data-act="set-display" data-id="' + esc(d._parent) + '" data-mode="merged">' + ic('toggle-left') + '合并回一个设备</button></div>';
    }
    return devNav(d)
      + '<div class="plug-hero ' + (isSwitch ? 'switch-type ' : '') + (on ? '' : 'off') + '" style="--acc:' + accent + '">'
      + '<div class="lh-top"><div class="lh-tile">' + ic(d.icon || tm.icon) + '</div><div class="lh-info"><div class="lh-name">' + esc(d.name) + '</div><div class="lh-meta">' + ecoTag(d.eco) + '<span>·</span><span>' + esc(d.model) + '</span></div></div>'
      + '<button class="power-btn ' + (on ? 'on' : '') + '" data-toggle="' + d.id + '"' + (multi ? ' data-ch="all"' : '') + ' aria-label="' + (multi ? (on ? '全部关闭' : '全部开启') : '电源') + '" aria-pressed="' + on + '">' + ic('power') + '</button></div>'
      + '<div class="plug-power">' + (metered ? '<span class="num">' + (on ? d.power : 0) + '</span><span class="unit">W</span>' : '') + '<span class="plug-state"><i></i>' + stateText + '</span></div>'
      + '<div class="plug-sub">' + subText + '</div>'
      + (!live ? '<div class="plug-bars">' + bars.map(function (v, i) { return '<i class="' + (on && i >= 9 ? 'hot' : '') + '" style="height:' + Math.max(3, Math.round(v / 100 * maxH + 3)) + 'px"></i>'; }).join('') + '</div>' : '')
      + (d.note ? '<div class="note-chip">' + ic('cpu') + '本地规则 · ' + esc(d.note) + '</div>' : '') + '</div>'
      + offlineBanner(d)
      + controlCard
      + childCard
      + displayCard
      + (live ? '' : '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('bolt') + '用电统计</div><div class="ctrl-val">近 12 小时</div></div><div class="stats-grid">'
        + '<div class="stat"><span>今日用电</span><b>' + (d.custom ? '0.00' : (on ? '0.42' : '0.00')) + '<i>度</i></b></div><div class="stat"><span>本月累计</span><b>' + (d.custom ? '0.0' : '12.6') + '<i>度</i></b></div>'
        + '<div class="stat"><span>当前功率</span><b>' + (on ? (d.power || 0) : 0) + '<i>W</i></b></div><div class="stat"><span>累计时长</span><b>' + (d.custom ? '0.0' : '3.2') + '<i>小时</i></b></div></div></div>')
      + infoCard([['所属房间', QJ.room(d.room).name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], fwRow(d, '1.0.8')].concat(netRows(d)));
  }

  /* ---------------- 传感器 ---------------- */
  function smoothPath(pts) {
    var p = 'M' + f(pts[0][0]) + ' ' + f(pts[0][1]);
    for (var i = 1; i < pts.length - 1; i++) {
      var c = pts[i], n = pts[i + 1];
      p += ' Q' + f(c[0]) + ' ' + f(c[1]) + ' ' + f((c[0] + n[0]) / 2) + ' ' + f((c[1] + n[1]) / 2);
    }
    var last = pts[pts.length - 1];
    p += ' L' + f(last[0]) + ' ' + f(last[1]);
    return p;
  }
  function lineChart(vals, opt) {
    var w = 320, h = 120, pl = 28, pr = 8, pt = 10, pb = 8, min = opt.min, max = opt.max;
    var pts = vals.map(function (v, i) { return [pl + (w - pl - pr) * i / (vals.length - 1), pt + (h - pt - pb) * (1 - (v - min) / (max - min))]; });
    var line = smoothPath(pts);
    var last = pts[pts.length - 1], first = pts[0], bottom = h - pb;
    var area = line + ' L' + f(last[0]) + ' ' + bottom + ' L' + f(first[0]) + ' ' + bottom + ' Z';
    var grid = [min, (min + max) / 2, max].map(function (v) {
      var y = pt + (h - pt - pb) * (1 - (v - min) / (max - min));
      return '<line x1="' + pl + '" y1="' + f(y) + '" x2="' + (w - pr) + '" y2="' + f(y) + '" stroke="rgba(27,38,32,.07)" stroke-width="1" stroke-dasharray="3 4"/><text x="' + (pl - 7) + '" y="' + f(y + 3.5) + '" text-anchor="end" font-size="9.5" fill="#A7ADA6" font-family="Manrope Variable, sans-serif">' + (Math.round(v * 10) / 10) + '</text>';
    }).join('');
    return '<div class="chart"><svg viewBox="0 0 ' + w + ' ' + h + '" role="img" aria-label="' + opt.label + '">'
      + '<defs><linearGradient id="' + opt.id + '" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="' + opt.color + '" stop-opacity=".26"/><stop offset="1" stop-color="' + opt.color + '" stop-opacity="0"/></linearGradient></defs>'
      + grid + '<path d="' + area + '" fill="url(#' + opt.id + ')"/>'
      + '<path d="' + line + '" fill="none" stroke="' + opt.color + '" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"/>'
      + '<circle cx="' + f(last[0]) + '" cy="' + f(last[1]) + '" r="8" fill="' + opt.color + '" opacity=".16"/><circle cx="' + f(last[0]) + '" cy="' + f(last[1]) + '" r="4" fill="' + opt.color + '" stroke="#fff" stroke-width="2"/></svg></div>'
      + '<div class="chart-x"><span>00:00</span><span>06:00</span><span>12:00</span><span>18:00</span><span>现在</span></div>';
  }
  function statsRow(arr, unit) {
    var max = Math.max.apply(null, arr), min = Math.min.apply(null, arr), avg = arr.reduce(function (a, b) { return a + b; }, 0) / arr.length;
    return '<div class="chart-stats"><div><span>今日最高</span><b>' + max.toFixed(1) + '<i>' + unit + '</i></b></div><div><span>今日最低</span><b>' + min.toFixed(1) + '<i>' + unit + '</i></b></div><div><span>平均值</span><b>' + avg.toFixed(1) + '<i>' + unit + '</i></b></div></div>';
  }
  var TEMP_24 = [23.8, 23.6, 23.5, 23.4, 23.4, 23.5, 23.7, 23.9, 24.1, 24.2, 24.3, 24.4, 24.6, 24.8, 25.0, 25.2, 25.1, 25.0, 24.9, 24.8, 24.7, 24.6, 24.6, 24.5];
  var HUM_24 = [51, 50, 49, 49, 48, 48, 49, 50, 51, 52, 53, 54, 55, 56, 55, 54, 53, 52, 52, 51, 51, 52, 52, 52];
  function renderSensor(d) {
    var tm = QJ.typeMeta(d), e = QJ.eco(d.eco), r = QJ.room(d.room), kind = d.sensor || 'th';
    if (d._live && kind !== 'contact') {
      /* 真机：中枢只上报 open 布尔量与可选电量，不伪造读数、历史曲线或自检结论 */
      var triggered = d.state === 'open';
      var title = kind === 'th' ? '温湿度传感器' : triggered ? '已触发' : '未触发';
      var desc = kind === 'th'
        ? esc(d.name) + ' · 中枢当前未提供该传感器的温湿度读数'
        : esc(d.name) + (triggered ? '当前上报为触发状态' : '当前上报为未触发状态') + (d.updated_at ? ' · 更新于 ' + hhmm(d.updated_at) : '');
      return devNav(d)
        + '<div class="state-hero" style="--glow:' + (triggered ? '#FBEBD3' : '#E4EFE8') + ';--sc:' + (triggered ? '#C2781A' : '#1F5A43') + '"><div class="state-orb">' + ic(d.icon || 'shield-check') + '</div><div class="state-title">' + title + '</div><div class="state-desc">' + desc + '</div>'
        + '<div class="sh-pills" style="justify-content:center"><span class="pill ' + (d.offline ? '' : 'ok') + '">' + ic(d.offline ? 'wifi-off' : 'circle-check') + (d.offline ? '离线' : '在线') + '</span>' + (d.battery != null ? '<span class="pill">' + ic('battery-3') + '电量 ' + d.battery + '%</span>' : '') + '<span class="pill">' + ic('home-2') + r.name + '</span></div></div>'
        + '<div class="tip-card">' + ic('info-circle') + '<span>实时模式只展示中枢实际上报的原始状态；该类型传感器的详细读数、历史曲线与自检信息尚未接入。</span></div>'
        + infoCard([['所属房间', r.name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], fwRow(d, '1.2.6')].concat(netRows(d)));
    }
    if (kind === 'th') {
      var t = d.temp, hu = d.hum;
      return devNav(d)
        + '<div class="sensor-hero" style="--tb:' + tm.bg + '"><div class="sh-top">' + tile(tm, d.icon || 'temperature') + '<div><div class="sh-title">室内温湿度 · ' + r.name + '</div><div class="sh-name">' + esc(d.name) + '</div></div></div>'
        + '<div class="sh-reading"><div class="sh-big"><span class="num">' + t + '</span><i>°C</i></div><div class="sh-side"><span>相对湿度</span><b>' + hu + '<i>%</i></b></div></div>'
        + '<div class="sh-pills"><span class="pill ok">' + ic('circle-check') + '舒适</span><span class="pill">' + ic('battery-3') + '电量 ' + d.battery + '%</span><span class="pill">' + ic('cpu') + esc(d.proto) + ' 直连</span></div></div>'
        + '<div class="chart-card"><div class="chart-head"><div class="chart-title">今日温度</div><div class="chart-legend"><span><i style="background:#E08A2B"></i>°C</span></div></div>' + lineChart(TEMP_24, { min: 22, max: 26, color: '#E08A2B', id: 'gradTemp', label: '今日温度曲线' }) + '</div>'
        + statsRow(TEMP_24, '°C')
        + '<div class="chart-card"><div class="chart-head"><div class="chart-title">今日湿度</div><div class="chart-legend"><span><i style="background:#2E86AB"></i>%RH</span></div></div>' + lineChart(HUM_24, { min: 44, max: 58, color: '#2E86AB', id: 'gradHum', label: '今日湿度曲线' }) + '</div>'
        + infoCard([['所属房间', r.name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], ['刷新频率', '每 5 秒上报一次']]);
    }
    if (kind === 'contact') {
      var open = d.state === 'open';
      var online = !d.offline;
      if (d._live) {
        /* 接入后端：只展示中枢实际上报的状态，不再伪造开合历史 */
        return devNav(d)
          + '<div class="state-hero" style="--glow:' + (open ? '#FBEBD3' : '#E4EFE8') + ';--sc:' + (open ? '#C2781A' : '#1F5A43') + '"><div class="state-orb">' + ic('door') + '</div><div class="state-title">' + (open ? '已打开' : '已关闭') + '</div><div class="state-desc">' + esc(d.name) + (open ? '处于打开状态' : '处于关闭状态') + (d.updated_at ? ' · 更新于 ' + hhmm(d.updated_at) : '') + '</div>'
          + '<div class="sh-pills" style="justify-content:center"><span class="pill ' + (online ? 'ok' : '') + '">' + ic(online ? 'circle-check' : 'wifi-off') + (online ? '在线' : '离线') + '</span>' + (d.battery != null ? '<span class="pill">' + ic('battery-3') + '电量 ' + d.battery + '%</span>' : '') + '<span class="pill">' + ic('home-2') + r.name + '</span></div></div>'
          + '<div class="tip-card">' + ic('info-circle') + '<span>门窗传感器为只读设备：中枢只上报开合状态，暂未提供历史记录。</span></div>'
          + infoCard([['所属房间', r.name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], fwRow(d, '1.2.6')].concat(netRows(d)));
      }
      var evs = open
        ? [['刚刚', '门已打开', '等待关闭…', true], ['19:23', '门已关闭', '闭合时长 1 分钟', false], ['18:47', '门已打开', '外卖送达 · 停留 40 秒', false], ['08:02', '门已关闭', '伴随「离家」场景', false]]
        : [['19:24', '门已打开', '触发「回家自动亮灯」· 执行回家场景', true], ['19:23', '门已关闭', '闭合时长 1 分钟', false], ['18:47', '门已打开', '外卖送达 · 停留 40 秒', false], ['08:02', '门已关闭', '伴随「离家」场景', false]];
      return devNav(d)
        + '<div class="state-hero" style="--glow:' + (open ? '#FBEBD3' : '#E4EFE8') + ';--sc:' + (open ? '#C2781A' : '#1F5A43') + '"><div class="state-orb">' + ic('door') + '</div><div class="state-title">' + (open ? '已打开' : '已关闭') + '</div><div class="state-desc">' + (open ? '入户门处于打开状态 · 已持续 2 分钟' : '入户门处于关闭状态 · 更新于 19:24') + '</div>'
        + '<div class="sh-pills" style="justify-content:center"><span class="pill ok">' + ic('circle-check') + 'Zigbee 在线</span><span class="pill">' + ic('battery-3') + '电量 ' + d.battery + '%</span><span class="pill">' + ic('home-2') + r.name + '</span></div></div>'
        + '<div class="sec-label">开合记录</div><div class="tl">' + evs.map(function (ev) {
          return '<div class="tl-item ' + (ev[3] ? 'now' : '') + '"><span class="tl-dot"></span><div class="tl-main"><div class="tl-title">' + ev[1] + '</div><div class="tl-sub">' + ev[2] + '</div></div><span class="tl-time">' + ev[0] + '</span></div>';
        }).join('') + '</div>'
        + infoCard([['所属房间', r.name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], ['联动自动化', '回家自动亮灯 · 离家场景']]);
    }
    var LABELS = { smoke: ['烟雾浓度', '厨房烟感'], gas: ['燃气浓度', '燃气报警器'], leak: ['漏水检测', '水浸传感器'] };
    var lab = LABELS[kind] || ['传感器', d.name];
    return devNav(d)
      + '<div class="state-hero" style="--glow:#E3F4E9;--sc:#1F7A4D"><div class="state-orb">' + ic(d.icon || 'shield-check') + '</div><div class="state-title">状态正常</div><div class="state-desc">' + lab[1] + '未检测到异常，持续守护中</div>'
      + '<div class="sh-pills" style="justify-content:center"><span class="pill ok">' + ic('shield-check') + '自检通过</span><span class="pill">' + ic('battery-3') + '电量 ' + d.battery + '%</span><span class="pill">' + ic('cpu') + esc(d.proto) + '</span></div></div>'
      + '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('wave-sine') + '监测读数</div><div class="ctrl-val">更新于 刚刚</div></div><div class="stats-grid">'
      + '<div class="stat"><span>' + lab[0] + '</span><b>' + (kind === 'smoke' ? '0.02' : kind === 'gas' ? '0' : '干燥') + '<i>' + (kind === 'smoke' ? '%obs/m' : kind === 'gas' ? '%LEL' : '') + '</i></b></div>'
      + '<div class="stat"><span>告警阈值</span><b>' + (kind === 'smoke' ? '3.0' : kind === 'gas' ? '8' : '有水') + '<i>' + (kind === 'smoke' ? '%obs/m' : kind === 'gas' ? '%LEL' : '') + '</i></b></div></div></div>'
      + infoCard([['所属房间', r.name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], ['联动自动化', '厨房安全联动'], ['最近自检', '今天 06:00']]);
  }

  /* ---------------- 电热水器 ---------------- */
  function renderHeater(d) {
    var tm = QJ.typeMeta(d), lo = 30, hi = 75, C = 2 * Math.PI * 104;
    var target = d.target != null ? d.target : 50, pct = Math.max(0, Math.min(1, (target - lo) / (hi - lo))), off = C * (1 - pct);
    var on = !!d.on, heating = on && d.heating;
    var state = !on ? '已关闭' : heating ? '加热中' : '保温中';
    var wt = d.water_temp != null ? d.water_temp : null;
    return devNav(d)
      + '<div class="ac-hero heat ' + (on ? '' : 'off') + '" style="--acc:#FF9A5C">'
      + '<div class="lh-top"><div class="lh-tile">' + ic(d.icon || tm.icon) + '</div><div class="lh-info"><div class="lh-name">' + esc(d.name) + '</div><div class="lh-meta">' + ecoTag(d.eco) + '<span>·</span><span>' + esc(d.model) + '</span></div></div>'
      + '<button class="power-btn ' + (on ? 'on' : '') + '" data-toggle="' + d.id + '" aria-label="电源" aria-pressed="' + on + '">' + ic('power') + '</button></div>'
      + '<div class="ac-dial"><button class="ac-step minus" data-act="wh-step" data-d="-1" aria-label="降低水温">' + ic('minus') + '</button><button class="ac-step plus" data-act="wh-step" data-d="1" aria-label="升高水温">' + ic('plus') + '</button>'
      + '<div class="ac-ring"><svg viewBox="0 0 240 240"><circle class="ring-track" cx="120" cy="120" r="104" stroke-width="8"></circle>'
      + '<circle cx="120" cy="120" r="104" fill="none" stroke="var(--acc)" stroke-width="8" stroke-linecap="round" stroke-dasharray="' + C.toFixed(2) + '" stroke-dashoffset="' + off.toFixed(1) + '" transform="rotate(-90 120 120)"></circle></svg>'
      + '<div class="ac-center"><div class="ac-temp"><span class="num">' + target + '</span><i>°C</i></div><div class="ac-state"><i></i>' + state + (wt != null ? ' · 当前水温 ' + wt + '°C' : '') + '</div></div></div></div>'
      + '<div class="ac-foot">目标水温 ' + target + '°C · ' + (on ? (d.remain_min != null ? '预计还需 ' + d.remain_min + ' 分钟' : (heating ? '加热中' : '已达设定水温，保温中')) : '按电源键开启加热') + '</div></div>'
      + offlineBanner(d)
      + '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('flame') + '目标水温</div><div class="ctrl-val">' + (d.offline ? '设备离线' : '中枢实时同步') + '</div></div>'
      + '<div class="range-wrap"><input type="range" class="range" id="wh-range" min="' + lo + '" max="' + hi + '" step="1" value="' + target + '" aria-label="目标水温"><div class="range-ends"><span>节能 ' + lo + '°C</span><span>最高 ' + hi + '°C</span></div></div></div>'
      + '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('wave-sine') + '运行状态</div><div class="ctrl-val">' + (d.online === false || d.offline ? '设备离线' : '中枢实时同步') + '</div></div><div class="stats-grid">'
      + '<div class="stat"><span>当前水温</span><b>' + (wt != null ? wt + '<i>°C</i>' : '—') + '</b></div><div class="stat"><span>加热状态</span><b style="font-size:15px">' + state + '</b></div>'
      + '<div class="stat"><span>剩余加热</span><b>' + (on && d.remain_min != null ? d.remain_min + '<i>分钟</i>' : '—') + '</b></div><div class="stat"><span>实时功率</span><b>' + (d.power_w != null ? (on ? d.power_w : 0) + '<i>W</i>' : '—') + '</b></div></div></div>'
      + infoCard([['所属房间', QJ.room(d.room).name], ['接入生态', brandRow(d)], ['设备型号', esc(d.model)], fwRow(d, '1.2.6')].concat(netRows(d)));
  }

  /* 导出给 app.js 的内部工具 */
  QJV._ = { ic: ic, esc: esc, ecoTag: ecoTag, tile: tile, sw: sw, deviceRow: deviceRow, devNav: devNav, offlineBanner: offlineBanner, infoCard: infoCard, brandRow: brandRow, smoothPath: smoothPath, pad2: pad2 };

  QJV.device = function (id) {
    var d = QJ.getDevice(id);
    /* 多路开关拆分显示后，父设备本身不在列表里；直接访问父设备地址时落到第一路 */
    if (!d && id && id.indexOf('~') < 0) d = QJ.getDevice(id + '~1');
    if (!d) return notFound('设备');
    if (QJ.homesLive) QJ.homesLive.currentDeviceId = d._parent || d.id;
    var html;
    switch (d.type) {
      case 'light': html = renderLight(d); break;
      case 'ac': html = renderAC(d); break;
      case 'water_heater': html = renderHeater(d); break;
      case 'curtain': html = renderCurtain(d); break;
      case 'plug': case 'switch': html = renderPlug(d); break;
      case 'sensor': html = renderSensor(d); break;
      case 'camera': html = QJV.camera(d); break;
      case 'nvr': html = QJV.nvr(d); break;
      default: return notFound('设备');
    }
    // 真实设备在“设备信息”上方附一张能力清单（演示设备保持原样）。
    if (d._live) {
      var cap = capCard(d);
      if (html.indexOf('<div class="info-card">') >= 0) html = html.replace('<div class="info-card">', function () { return cap + '<div class="info-card">'; });
      else html += cap;
    }
    return html;
  };
})();

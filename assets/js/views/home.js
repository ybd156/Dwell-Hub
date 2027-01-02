/* 栖居 Dwell-Hub · 首页模块 */
(function () {
  'use strict';
  var QJ = window.QJ, QJV = window.QJV, QJS = window.QJS, ui = QJ.ui;
  var ic = ui.ic, esc = ui.esc, tile = ui.tile, sw = ui.sw, isToggleType = ui.isToggleType, liveMode = ui.liveMode;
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
  QJ.registerModule({ id: 'home', route: 'home', title: '首页', view: function () { return QJV.home(); }, nav: { icon: 'home', label: '首页', order: 10, tab: true } });
})();

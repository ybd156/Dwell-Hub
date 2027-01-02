/* 栖居 Dwell-Hub · 摄像头模块：演示场景与详情；实时模式委托 QJ.camLive */
(function () {
  'use strict';
  var QJ = window.QJ, QJV = window.QJV, QJS = window.QJS, ui = QJ.ui;
  var ic = ui.ic, esc = ui.esc, ecoTag = ui.ecoTag, tile = ui.tile, offlineBanner = ui.offlineBanner, infoCard = ui.infoCard, brandRow = ui.brandRow, liveMode = ui.liveMode, notFound = ui.notFound;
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
  QJ.camScene = camScene; QJV.camScene = camScene;

  /* ================================================================ 演示摄像头详情 */
  function renderDemoCamera(d) {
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
  }
  QJ.registerModule({
    id: 'camera', route: 'camera', title: '摄像头',
    view: function (arg) {
      if (typeof arg === 'string') {
        if (liveMode() && QJ.camLive) return QJ.camLive.view(arg);
        var d = QJ.getDevice(arg);
        return d ? renderDemoCamera(d) : notFound('摄像头');
      }
      return renderDemoCamera(arg);
    },
    keepAlive: function (id) { return !!(liveMode() && QJ.camLive && QJ.camLive.keepView(id)); }
  });
})();

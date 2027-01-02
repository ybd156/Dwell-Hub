/* 栖居 Dwell-Hub · 安防模块 */
(function () {
  'use strict';
  var QJ = window.QJ, ui = QJ.ui;
  var ic = ui.ic, esc = ui.esc, tile = ui.tile, deviceRow = ui.deviceRow, messageRow = ui.messageRow, camScene = QJ.camScene;
  /* ================================================================ 安防 */
  function renderSecurity() {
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
    if (QJ.renderSecurityModules) html += QJ.renderSecurityModules();
    html += '<div class="sec-head sh-sens"><h2 class="sec-title">传感器</h2><span class="sec-note">' + sensorsOnline + ' 台在线</span></div>'
      + '<div class="card list sens-list">' + sensors.map(deviceRow).join('') + '</div>'
      + '<div class="sec-head sh-events"><h2 class="sec-title">最近事件</h2><button class="sec-more" data-go="#/messages">全部 ' + ic('chevron-right') + '</button></div>'
      + '<div class="msg-list">' + (events.length ? events.map(messageRow).join('') : '<div class="empty">' + ic('bell') + '<b>暂时没有事件</b><span>传感器告警与安防事件会显示在这里</span></div>') + '</div>'
      + (isLive ? '<div class="tip-card">' + ic('info-circle') + '<span>安防模式由家庭中枢保存并在本地执行：布防期间门磁打开会生成告警消息，切换模式也会留下记录。摄像头已支持 ONVIF / RTSP / GB/T 28181 实时预览，NVR 已支持实时监看、24 小时时间轴回放、事件中心与录像设置。</span></div>' : '');
    return html;
  }
  QJ.registerModule({ id: 'security', route: 'security', title: '安防', view: renderSecurity, nav: { icon: 'shield-check', label: '安防', order: 30, tab: true } });
})();

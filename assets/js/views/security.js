/* 栖居 Dwell-Hub · 安防模块：布防模式 / 传感器 / 告警事件；摄像头监看与录像统一归 NVR */
(function () {
  'use strict';
  var QJ = window.QJ, ui = QJ.ui;
  var ic = ui.ic, deviceRow = ui.deviceRow, messageRow = ui.messageRow;

  function renderSecurity() {
    var st = QJ.store.security, meta = QJ.SECURITY[st] || QJ.SECURITY.home;
    var isLive = !!(QJ.live && QJ.live.mode === 'live');
    var sensors = QJ.store.devices.filter(function (d) { return d.type === 'sensor'; });
    var events = QJ.store.messages.slice(0, 3);
    var modes = [['disarm', '撤防'], ['home', '在家'], ['away', '外出']];
    var sensorsOnline = sensors.filter(function (s) { return !s.offline; }).length;
    var sensorsOffline = sensors.length - sensorsOnline;
    var unread = QJ.unreadCount();
    var liveDesc = { home: '在家布防：布防期间门窗传感器触发会生成告警消息', away: '外出布防：布防期间门窗传感器触发会生成告警消息', disarm: '已撤防：传感器仅记录事件，不生成告警' };
    var html = '<div class="page-head"><div><div class="eyebrow">' + (isLive ? '全屋安防 · 中枢本地布防' : '全屋安防 · 24 小时守护') + '</div><h1 class="page-title">安防</h1></div><button class="round-btn" data-go="#/messages" aria-label="消息">' + ic('bell') + (unread ? '<span class="dot-badge">' + unread + '</span>' : '') + '</button></div>'
      + '<div class="sec-hero ' + st + '"><div class="sec-top"><div class="sec-orb">' + ic(meta.icon) + '</div><div><div class="sec-mode-label">当前安防状态</div><div class="sec-mode">' + meta.label + '</div></div></div>'
      + '<div class="sec-desc">' + (isLive ? liveDesc[st] : meta.desc) + '</div>'
      + '<div class="seg dark sec-seg">' + modes.map(function (m) { return '<button class="' + (st === m[0] ? 'active' : '') + '" data-act="sec-mode" data-mode="' + m[0] + '">' + m[1] + '</button>'; }).join('') + '</div>'
      + '<div class="sec-stats"><div><b>' + sensorsOnline + '</b><span>传感器在线</span></div><div><b>' + sensorsOffline + '</b><span>传感器离线</span></div><div><b>' + unread + '</b><span>未读告警</span></div></div></div>';
    if (QJ.renderSecurityModules) {
      html += '<div class="sec-head sh-nvr"><h2 class="sec-title">录像与监控</h2><span class="sec-note">实时画面、回放与存储统一在 NVR</span></div>' + QJ.renderSecurityModules();
    }
    html += '<div class="sec-head sh-sens"><h2 class="sec-title">传感器</h2><span class="sec-note">' + sensorsOnline + ' 台在线</span></div>'
      + '<div class="card list sens-list">' + (sensors.length ? sensors.map(deviceRow).join('') : '<div class="empty">' + ic('device-motion-sensor') + '<b>尚未接入传感器</b><span>门窗、人体、温湿度等传感器会显示在这里</span></div>') + '</div>'
      + '<div class="sec-head sh-events"><h2 class="sec-title">最近事件</h2><button class="sec-more" data-go="#/messages">全部 ' + ic('chevron-right') + '</button></div>'
      + '<div class="msg-list">' + (events.length ? events.map(messageRow).join('') : '<div class="empty">' + ic('bell') + '<b>暂时没有事件</b><span>传感器告警与安防事件会显示在这里</span></div>') + '</div>'
      + (isLive ? '<div class="tip-card">' + ic('info-circle') + '<span>安防模式由家庭中枢保存并在本地执行：布防期间门磁打开会生成告警消息，切换模式也会留下记录。摄像头实时监看、录像回放与存储设置已统一到「NVR 录像中心」。</span></div>' : '');
    return html;
  }

  QJ.registerModule({ id: 'security', route: 'security', title: '安防', view: renderSecurity, nav: { icon: 'shield-check', label: '安防', order: 30, tab: true } });
})();

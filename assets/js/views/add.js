/* 栖居 Dwell-Hub · 添加设备模块 */
(function () {
  'use strict';
  var QJ = window.QJ, QJV = window.QJV, ui = QJ.ui;
  var ic = ui.ic, esc = ui.esc;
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
  QJ.registerModule({ id: 'add', route: 'add', title: '添加设备', view: function () { return addLive(); } });
})();

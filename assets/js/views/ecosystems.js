/* 栖居 Dwell-Hub · 生态接入模块 */
(function () {
  'use strict';
  var QJ = window.QJ, ui = QJ.ui;
  var ic = ui.ic, esc = ui.esc;
  function renderEcosystems() {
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
  }

  QJ.registerModule({ id: 'ecosystems', route: 'ecosystems', title: '生态接入', view: renderEcosystems });
})();

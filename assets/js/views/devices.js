/* 栖居 Dwell-Hub · 设备列表模块 */
(function () {
  'use strict';
  var QJ = window.QJ, QJV = window.QJV, QJS = window.QJS, ui = QJ.ui;
  var ic = ui.ic, esc = ui.esc, deviceRow = ui.deviceRow;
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
  QJ.deviceList = QJV.deviceList;
  QJ.registerModule({ id: 'devices', route: 'devices', title: '设备', view: function () { return QJV.devices(); } });
})();

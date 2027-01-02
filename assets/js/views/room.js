/* 栖居 Dwell-Hub · 房间详情模块 */
(function () {
  'use strict';
  var QJ = window.QJ, QJV = window.QJV, ui = QJ.ui;
  var ic = ui.ic, notFound = ui.notFound, deviceRow = ui.deviceRow;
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
  QJ.registerModule({ id: 'room', route: 'room', title: '房间', view: function (rid) { return QJV.room(rid); } });
})();

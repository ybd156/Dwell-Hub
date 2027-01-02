/* 栖居 Dwell-Hub · 家庭管理模块 */
(function () {
  'use strict';
  var QJ = window.QJ, ui = QJ.ui;
  var ic = ui.ic, esc = ui.esc, tile = ui.tile;
  function renderFamily() {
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
      + ((QJ.homesLive && QJ.homesLive.section) ? QJ.homesLive.section() : '')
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
  }
  QJ.registerModule({ id: 'family', route: 'family', title: '家庭管理', view: renderFamily });
})();

/* 栖居 Dwell-Hub · 我的模块 */
(function () {
  'use strict';
  var QJ = window.QJ, QJS = window.QJS, ui = QJ.ui;
  var ic = ui.ic, esc = ui.esc, tile = ui.tile;
  /* ================================================================ 我的 */
  function renderMe() {
    var isLive = !!(QJ.live && QJ.live.mode === 'live');
    var homeTitle = (QJ.live && QJ.live.homeName) || '我的家';
    var avatarChar = homeTitle.slice(0, 1) || '家';
    var ecoN = QJ.ECO_ORDER.filter(function (k) { return QJ.store.ecos[k] && QJ.store.ecos[k].connected; }).length;
    var st = QJS.settings;
    var au = (QJ.live && QJ.live.auth) || null;
    var meName = au ? au.username : '本机管理员';
    var meRole = au
      ? (au.is_admin ? (au.source === 'fnos' ? '飞牛管理员 · 全部设备与设置权限' : '独立模式 · 全部权限')
        : '飞牛成员 · ' + (({ denied: '禁止访问', readonly: '只读', control: '可控制设备' })[au.member_policy] || '只读'))
      : '本机管理员 · 全部设备与设置权限';
    var meChar = meName.slice(0, 1) || '管';
    var menu = function (icon, bg, color, label, right, attrs) {
      return '<button class="menu-row" ' + attrs + '>' + tile({ bg: bg, color: color }, icon) + '<span class="menu-label">' + label + '</span><span class="menu-val">' + right + '</span>' + ic('chevron-right', 'chev') + '</button>';
    };
    return '<div class="page-head"><div><div class="eyebrow">账号与设置</div><h1 class="page-title">我的</h1></div></div>'
      + '<div class="profile-card"><div class="profile-top"><div class="profile-avatar">' + esc(meChar) + '</div><div><div class="profile-name">' + esc(meName) + '</div><div class="profile-role">' + esc(meRole) + '</div></div></div>'
      + '<div class="profile-stats"><div><b>' + QJ.store.devices.length + '</b><span>设备</span></div><div><b>' + QJ.SCENES.length + '</b><span>场景</span></div><div><b>' + QJ.store.automations.length + '</b><span>自动化</span></div><div><b>' + ecoN + '</b><span>生态</span></div></div></div>'
      + ((QJ.homesLive && QJ.homesLive.meSection) ? QJ.homesLive.meSection() : '')
      + '<div class="menu menu-a">'
      + menu('home-2', '#E3F4E9', '#1F7A4D', '家庭管理', (QJ.live && QJ.live.homes && QJ.live.homes.homes.length ? QJ.live.homes.homes.length + ' 个家庭' : '仅本机'), 'data-go="#/family"')
      + menu('link', '#E4EEFC', '#2E6FD9', '生态接入', ecoN + ' 个已连接', 'data-go="#/ecosystems"')
      + menu('key', '#E4EEFC', '#2E6FD9', '账号绑定', ((QJ.live && QJ.live.accounts && QJ.live.accounts.length) || 0) + ' 个已绑定', 'data-go="#/accounts"')
      + menu('bolt', '#FBEBD3', '#C2781A', '能源与用电', (QJ.platformLive && QJ.platformLive.energyHasData()) ? (QJ.platformLive.energyReadings() + ' 条读数') : '手工导入', 'data-go="#/energy"')
      + (QJ.renderMeModules ? QJ.renderMeModules() : '')
      + '</div><div class="menu menu-b">'
      + menu('plus', '#DDEBE2', '#1F5A43', '添加设备', '', 'data-go="#/add"')
      + menu('bell', '#FBEBD3', '#C2781A', '消息通知', st.notify ? '已开启' : '已关闭', 'data-act="toggle-setting" data-key="notify"')
      + menu('moon', '#E4E9F7', '#4B5B8F', '免打扰', st.dnd ? '22:00–07:00' : '未开启', 'data-act="toggle-setting" data-key="dnd"')
      + '</div><div class="menu menu-c">'
      + menu('settings', '#ECEAE3', '#5E6A62', '通用设置', '', 'data-act="open-settings"')
      + menu('info-circle', '#ECEAE3', '#5E6A62', '系统更新与关于', 'v' + ((QJ.live && QJ.live.version) || '—'), 'data-go="#/update"')
      + '</div>'
      + '<div class="menu menu-c">'
      + menu('link', '#E4EEFC', '#2E6FD9', '远程访问', '<span data-remote-badge>' + esc((QJ.remote && QJ.remote.badgeText && QJ.remote.badgeText()) || '未配置') + '</span>', 'data-go="#/remote"')
      + '</div>';
  }
  QJ.registerModule({ id: 'me', route: 'me', title: '我的', view: renderMe, nav: { icon: 'user', label: '我的', order: 50, tab: true } });
})();

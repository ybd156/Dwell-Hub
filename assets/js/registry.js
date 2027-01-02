/* 栖居 Dwell-Hub — 模块注册表
 * 功能模块自己声明路由、侧栏项、我的菜单项与安防页入口，app.js / views-more.js 只负责渲染注册结果。
 */
(function () {
  'use strict';
  var QJ = window.QJ;
  if (!QJ) return;
  var reg = QJ.modules = { routes: {}, sidebar: [], me: [], security: [] };

  function esc(s) { return QJ.esc ? QJ.esc(s) : String(s == null ? '' : s); }

  QJ.registerModule = function (def) {
    if (!def || !def.id) return;
    if (def.route) {
      reg.routes[def.route] = def;
      if (def.view) {
        window.QJV = window.QJV || {};
        window.QJV[def.route] = def.view;
      }
    }
    if (def.sidebar) reg.sidebar.push(def);
    if (def.meMenu) reg.me.push(def);
    if (def.securityCard) reg.security.push(def);
    reg.sidebar.sort(function (a, b) { return (a.sidebar.order || 50) - (b.sidebar.order || 50); });
  };

  QJ.moduleRouteNames = function () { return Object.keys(reg.routes); };

  QJ.renderSidebarModules = function () {
    return reg.sidebar.map(function (m) {
      var s = m.sidebar;
      return '<button class="sb-item" data-go="#/' + esc(m.route) + '" data-tab="' + esc(m.route) + '"><span class="sb-ic">' + QJ.ic(s.icon || 'box') + '</span><span class="sb-text">' + esc(s.label || m.title || m.id) + '</span></button>';
    }).join('');
  };

  QJ.renderMeModules = function () {
    return reg.me.map(function (m) {
      var x = m.meMenu;
      return '<button class="menu-row" data-go="#/' + esc(m.route) + '"><div class="icon-tile" style="--tb:' + esc(x.bg || '#E0F2EF') + ';--tc:' + esc(x.color || '#0E7C72') + '">' + QJ.ic(x.icon || 'box') + '</div><span class="menu-label">' + esc(x.label || m.title || m.id) + '</span><span class="menu-val">' + esc(x.right || '') + '</span>' + QJ.ic('chevron-right', 'chev') + '</button>';
    }).join('');
  };

  QJ.renderSecurityModules = function () {
    return reg.security.map(function (m) {
      var x = m.securityCard();
      if (!x) return '';
      return '<button class="nvr-card" data-go="#/' + esc(m.route) + '"><div class="icon-tile" style="--tb:' + esc(x.bg || '#E0F2EF') + ';--tc:' + esc(x.color || '#0E7C72') + '">' + QJ.ic(x.icon || 'box') + '</div><div class="nvr-card-main"><div class="nvr-card-title">' + esc(x.title) + '</div><div class="nvr-card-sub">' + esc(x.sub || '') + '</div></div>' + QJ.ic('chevron-right', 'chev') + '</button>';
    }).join('');
  };
})();

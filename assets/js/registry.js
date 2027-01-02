/* 栖居 Dwell-Hub — 模块注册表
 * 每个页面模块自己声明：路由与视图、主导航（底部 Tab / 侧栏）、附加侧栏项、「我的」菜单项、安防页入口。
 * app.js 只按注册表解析路由与渲染导航，不再认识任何具体页面；页面模块之间通过 QJ.ui / QJ.* 能力对象协作。
 */
(function () {
  'use strict';
  var QJ = window.QJ;
  if (!QJ) return;
  var reg = QJ.modules = { routes: {}, nav: [], sidebar: [], me: [], security: [] };

  function esc(s) { return QJ.esc ? QJ.esc(s) : String(s == null ? '' : s); }
  function byOrder(field) {
    return function (a, b) {
      var ao = a[field] && a[field].order != null ? a[field].order : 50;
      var bo = b[field] && b[field].order != null ? b[field].order : 50;
      return ao - bo;
    };
  }

  QJ.registerModule = function (def) {
    if (!def || !def.id) throw new Error('registerModule: 缺少模块 id');
    if (def.route) {
      if (!def.view) throw new Error('registerModule: 路由 ' + def.route + ' 缺少 view');
      if (reg.routes[def.route]) throw new Error('registerModule: 路由重复注册 ' + def.route);
      reg.routes[def.route] = def;
    }
    if (def.nav) reg.nav.push(def);
    if (def.sidebar) reg.sidebar.push(def);
    if (def.meMenu) reg.me.push(def);
    if (def.securityCard) reg.security.push(def);
    reg.nav.sort(byOrder('nav'));
    reg.sidebar.sort(byOrder('sidebar'));
    reg.me.sort(byOrder('meMenu'));
    reg.security.sort(byOrder('securityCard'));
  };

  QJ.module = function (name) { return reg.routes[name] || null; };
  QJ.moduleRouteNames = function () { return Object.keys(reg.routes); };
  QJ.view = function (name, param) {
    var m = reg.routes[name];
    return m && m.view ? m.view(param) : '';
  };
  QJ.tabRoutes = function () {
    var out = {};
    reg.nav.forEach(function (m) { if (m.nav.tab) out[m.route] = 1; });
    return out;
  };
  QJ.navItems = function () { return reg.nav.slice(); };

  QJ.renderTabbar = function () {
    return reg.nav.filter(function (m) { return m.nav.tab; }).map(function (m) {
      var n = m.nav;
      return '<button class="tab" data-go="#/' + esc(m.route) + '" data-tab="' + esc(m.route) + '"><span class="tab-ic">' + QJ.ic(n.icon || 'box') + '</span>' + esc(n.label || m.title || m.id) + '</button>';
    }).join('');
  };

  QJ.renderSidebarMain = function () {
    return reg.nav.map(function (m) {
      var n = m.nav;
      return '<button class="sb-item" data-go="#/' + esc(m.route) + '" data-tab="' + esc(m.route) + '"><span class="sb-ic">' + QJ.ic(n.icon || 'box') + '</span><span class="sb-text">' + esc(n.label || m.title || m.id) + '</span></button>';
    }).join('');
  };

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

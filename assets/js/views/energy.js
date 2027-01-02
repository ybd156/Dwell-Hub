/* 栖居 Dwell-Hub · 能源模块：委托 platform-live 的本地计量/手工导入 */
(function () {
  'use strict';
  var QJ = window.QJ, ui = QJ.ui;
  var ic = ui.ic;
  /* ================================================================ 能源 */
  function renderEnergy() {
    if (QJ.platformLive) return QJ.platformLive.energyHtml();
    return '<div class="page-head"><div><div class="eyebrow">能源 · 手工导入 / 本地计量</div><h1 class="page-title">能源</h1></div></div>'
      + '<div class="empty">' + ic('bolt') + '<b>能源模块未加载</b><span>请确认 assets/js/platform-live.js 已随页面加载；这里不显示任何示例数据。</span></div>';
  }
  QJ.registerModule({ id: 'energy', route: 'energy', title: '能源', view: renderEnergy, nav: { icon: 'bolt', label: '能源', order: 40, tab: true } });
})();

/* 栖居 Dwell-Hub · 智能模块：场景与自动化 */
(function () {
  'use strict';
  var QJ = window.QJ, QJS = window.QJS, ui = QJ.ui;
  var ic = ui.ic, esc = ui.esc, tile = ui.tile;
  /* ================================================================ 智能（场景 / 自动化） */
  var AUTO_TPL = [
    { key: 'geofence', name: '回家自动亮灯', desc: '到家开门时，客厅灯光自动亮起', icon: 'home-bolt', color: '#C2781A', bg: '#FBEBD3', whenIcon: 'door', when: '入户门打开', cond: '时间在 18:00–23:00 之间', thenIcon: 'bulb', then: '客厅主灯亮起 · 亮度 60%', last: '今天 19:24' },
    { key: 'ac-off', name: '空调定时关机', desc: '睡着后自动关闭主卧空调', icon: 'moon', color: '#4B5B8F', bg: '#E4E9F7', whenIcon: 'clock', when: '每天 23:30', cond: '', thenIcon: 'air-conditioning', then: '关闭主卧空调', last: '昨天 23:30' },
    { key: 'curtain', name: '窗帘日出模式', desc: '工作日早晨自动拉开窗帘', icon: 'sun', color: '#C2781A', bg: '#FBEBD3', whenIcon: 'clock', when: '工作日 07:00', cond: '', thenIcon: 'blind', then: '打开客厅窗帘与主卧窗帘', last: '昨天 07:00' },
    { key: 'leave', name: '离家节能', desc: '全家外出后，自动关闭灯光与空调', icon: 'bolt', color: '#1F7A4D', bg: '#E3F4E9', whenIcon: 'shield-lock', when: '安防切换为「外出布防」', cond: '所有手机均已离开', thenIcon: 'bulb-off', then: '关闭全部灯光与 2 台空调', last: '12-30 08:12' }
  ];
  function sceneCard(sc) {
    var done = QJS.lastRun && QJS.lastRun.id === sc.id;
    return '<div class="scene-card ' + (done ? 'done' : '') + '" data-act="run-scene" data-id="' + sc.id + '" role="button" tabindex="0">'
      + '<div class="sc-ic" style="--sb:' + sc.bg + ';--sc:' + sc.color + '">' + ic(sc.icon) + '</div>'
      + '<div class="sc-main"><div class="sc-name">' + sc.name + '</div><div class="sc-desc">' + esc(sc.desc) + '</div>'
      + '<div class="sc-meta">' + ic('devices') + sc.actions.length + ' 台设备 · 跨生态' + (sc.security ? ' · 同步安防' : '') + '</div></div>'
      + '<span class="sc-play ' + (done ? 'done' : '') + '">' + ic(done ? 'check' : 'player-play') + '</span></div>';
  }
  function autoCard(a) {
    return '<div class="auto-card ' + (a.enabled ? '' : 'off') + '"><div class="auto-top">' + tile({ bg: a.bg, color: a.color }, a.icon)
      + '<div class="auto-title"><div class="auto-name">' + esc(a.name) + '</div><div class="auto-sub">' + (a.enabled ? '已启用' : '已暂停') + ' · 已执行 ' + a.runs + ' 次</div></div>'
      + '<button class="sw ' + (a.enabled ? 'on' : '') + '" data-act="auto-toggle" data-id="' + a.id + '" aria-label="开关自动化 ' + esc(a.name) + '" aria-pressed="' + (!!a.enabled) + '"></button></div>'
      + '<div class="auto-flow"><div class="flow-row"><span class="flow-key">当</span>' + ic(a.whenIcon) + '<span>' + esc(a.when) + '</span></div>'
      + (a.cond ? '<div class="flow-row cond"><span class="flow-key">且</span>' + ic('adjustments') + '<span>' + esc(a.cond) + '</span></div>' : '')
      + '<div class="flow-row then"><span class="flow-key">就</span>' + ic(a.thenIcon) + '<span>' + esc(a.then) + '</span></div></div>'
      + '<div class="auto-foot"><span>上次执行 · ' + esc(a.last) + '</span><span class="local">' + ic('cpu') + '家庭中枢本地执行</span></div></div>';
  }
  function renderSmart() {
    var tab = QJS.smartTab, enabled = QJ.store.automations.filter(function (a) { return a.enabled; }).length;
    var html = '<div class="smart-head"><div><div class="eyebrow">跨生态联动 · 本地优先</div><h1 class="page-title">智能</h1></div><button class="round-btn" data-act="open-auto-sheet" aria-label="新建自动化">' + ic('plus') + '</button></div>'
      + '<div class="seg lg smart-seg"><button class="' + (tab === 'scenes' ? 'active' : '') + '" data-act="smart-tab" data-tab="scenes">场景</button><button class="' + (tab === 'autos' ? 'active' : '') + '" data-act="smart-tab" data-tab="autos">自动化</button></div>';
    if (tab === 'scenes') {
      html += (QJ.SCENES.length ? '<div class="scene-list">' + QJ.SCENES.map(sceneCard).join('') + '</div>' : '<div class="empty">' + ic('sparkles') + '<b>还没有场景</b><span>场景由家庭中枢保存，目前一条也没有</span></div>')
        + '<div class="tip-card">' + ic('sparkles') + '<span>场景是「一键多设备」。点一下，客厅的灯、空调、窗帘和安防会按预设同时动作，跨品牌也能一起执行。</span></div>';
    } else {
      html += (QJ.store.automations.length ? '<div class="auto-list">' + QJ.store.automations.map(autoCard).join('') + '</div>' : '<div class="empty">' + ic('cpu') + '<b>还没有自动化</b><span>点右上角 + 从模板创建，创建后由家庭中枢本地执行</span></div>')
        + '<div class="tip-card">' + ic('cpu') + '<span>自动化在家庭中枢本地运行：断网、云端故障时依然生效，响应通常在 300 毫秒内。已启用 ' + enabled + ' 条。</span></div>';
    }
    return html;
  }
  QJ.AUTO_TPL = AUTO_TPL; QJV.AUTO_TPL = AUTO_TPL;
  QJ.registerModule({ id: 'smart', route: 'smart', title: '智能', view: renderSmart, nav: { icon: 'sparkles', label: '智能', order: 20, tab: true } });
})();

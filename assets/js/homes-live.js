/* 多家庭隔离：家庭列表、创建 / 改名 / 切换 / 删除，设备移动到家庭。
 * 依赖 bridge.js 提供的 QJ.live.refreshHomes / homesApi / refreshAll 与 /api/v1/homes 接口。
 * 只做精准增量：视图通过 QJ.homesLive.section()/meSection()/sidebarSection() 挂载。 */
(function () {
  'use strict';
  var QJ = window.QJ || (window.QJ = {});

  function L() { return QJ.live || {}; }
  function esc(s) { return QJ.esc ? QJ.esc(String(s == null ? '' : s)) : String(s == null ? '' : s); }
  function ic(n, c) { return QJ.ic ? QJ.ic(n, c) : ''; }
  function toast(msg, warn) { if (L().toast) L().toast(msg, !!warn); }
  function list() { return (L().homes && L().homes.homes) || []; }
  function currentId() { return (L().homes && L().homes.currentId) || L().homeId || ''; }
  function findHome(id) {
    var hs = list();
    for (var i = 0; i < hs.length; i++) if (hs[i].id === id) return hs[i];
    return null;
  }
  function current() { return findHome(currentId()); }
  function nameOf(id) { var h = findHome(id); return h ? h.name : id; }
  function btnStyle() { return 'padding:6px 10px;font-size:12px;flex:0 0 auto'; }

  function homeRow(h, full) {
    var cur = h.id === currentId();
    var actions = '';
    if (!cur) actions += '<button class="btn soft" style="' + btnStyle() + '" data-act="home-select" data-home-id="' + esc(h.id) + '">切换</button>';
    if (full) {
      actions += '<button class="btn ghost" style="' + btnStyle() + '" data-act="home-rename" data-home-id="' + esc(h.id) + '">改名</button>';
      if (list().length > 1) actions += '<button class="btn ghost" style="' + btnStyle() + '" data-act="home-delete" data-home-id="' + esc(h.id) + '">删除</button>';
    }
    return '<div class="member-row" data-home-row="' + esc(h.id) + '">'
      + '<div class="m-avatar" style="--ab:#DDEBE2;--ac:#1F5A43">' + esc((h.name || '家').slice(0, 1)) + '</div>'
      + '<div class="m-main"><div class="m-name">' + esc(h.name) + (cur ? '<span class="me-tag">当前</span>' : '') + '</div>'
      + '<div class="m-sub">' + (cur ? '当前正在查看' : '点击右侧切换到该家庭') + '</div></div>'
      + '<div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap;justify-content:flex-end">' + actions + '</div></div>';
  }

  var api = {
    currentDeviceId: '',

    /* 家庭管理页：完整列表 + 新建 / 改名 / 切换 / 删除 */
    section: function () {
      var hs = list();
      var head = '<div class="sec-head" style="margin-top:18px"><h2 class="sec-title">我的家庭</h2>'
        + '<span class="sec-note">' + (hs.length || 1) + ' 个家庭</span></div>';
      if (!hs.length) {
        return head + '<div class="info-card"><div class="info-row"><span>家庭列表</span><b>未加载</b></div></div>';
      }
      return head
        + '<div class="card list">' + hs.map(function (h) { return homeRow(h, true); }).join('') + '</div>'
        + '<div class="btn-wrap"><button class="btn soft" data-act="home-create">' + ic('plus') + '新建家庭</button></div>'
        + '<div class="add-note">' + ic('info-circle') + '<span>每个家庭拥有独立的场景、自动化、安防与消息，设备按所属家庭显示；删除家庭会清理它的场景/自动化/安防/消息，设备回归默认家庭。</span></div>';
    },

    /* 我的页：紧凑家庭列表，可一键切换 */
    meSection: function () {
      var hs = list();
      if (!hs.length) return '';
      return '<div class="sec-head" style="margin-top:16px"><h2 class="sec-title" style="font-size:15px">我的家庭</h2>'
        + '<span class="sec-note">' + hs.length + ' 个</span></div>'
        + '<div class="card list">' + hs.map(function (h) { return homeRow(h, false); }).join('') + '</div>'
        + '<div class="btn-wrap"><button class="btn ghost" data-act="home-create">' + ic('plus') + '新建家庭</button>'
        + '<button class="btn soft" data-go="#/family">家庭管理</button></div>';
    },

    /* 侧栏：家庭列表 */
    sidebarSection: function () {
      var hs = list();
      if (!hs.length) return '';
      return '<div class="sb-label">我的家庭</div><div class="sb-homes">'
        + hs.map(function (h) {
          var cur = h.id === currentId();
          return '<button class="sb-item" data-act="home-select" data-home-id="' + esc(h.id) + '"'
            + (cur ? ' style="background:rgba(31,122,77,.12)"' : '') + '>'
            + '<span class="sb-ic">' + ic('home-2') + '</span><span class="sb-text">' + esc(h.name) + (cur ? ' · 当前' : '') + '</span></button>';
        }).join('') + '</div>';
    },

    /* 设备详情 info-card 里的「所属家庭」行（可点击移动到其它家庭） */
    deviceHomeRow: function () {
      var cur = current();
      var devId = api.currentDeviceId;
      if (!cur || !devId) return '';
      return '<div class="info-row"><span>所属家庭</span>'
        + '<button class="room-edit" type="button" data-act="move-home" data-device-id="' + esc(devId) + '" aria-label="移动到家庭">'
        + esc(cur.name) + ic('chevron-right') + '</button></div>';
    }
  };
  QJ.homesLive = api;

  /* ---------------- 弹层：移动到家庭 ---------------- */
  function sheetRoot() { return document.getElementById('sheet-root'); }
  function closeSheet() {
    var root = sheetRoot();
    if (!root) return;
    root.classList.remove('open');
    setTimeout(function () { if (!root.classList.contains('open')) root.innerHTML = ''; }, 380);
  }
  function openMoveSheet(deviceId) {
    var hs = list();
    var others = hs.filter(function (h) { return h.id !== currentId(); });
    var root = sheetRoot();
    if (!root) return;
    if (!others.length) { toast('只有一个家庭，请先在「家庭管理」新建家庭', true); return; }
    var opts = others.map(function (h) {
      return '<button class="sheet-opt" data-act="move-home-pick" data-device-id="' + esc(deviceId) + '" data-home-id="' + esc(h.id) + '">'
        + '<div class="icon-tile" style="--tb:#E3F4E9;--tc:#1F7A4D">' + ic('home-2') + '</div>'
        + '<div><b>' + esc(h.name) + '</b><span>移动到此家庭（当前家庭将不再显示该设备）</span></div>' + ic('chevron-right', 'chev') + '</button>';
    }).join('');
    root.innerHTML = '<div class="sheet-backdrop" data-act="home-sheet-close"></div>'
      + '<div class="sheet" role="dialog" aria-modal="true"><div class="sheet-grab"></div>'
      + '<h3>移动到家庭</h3><p class="sheet-sub">把设备从「' + esc((current() || {}).name || '当前家庭') + '」移动到其它家庭；归属会保存在家庭中枢。</p>'
      + opts + '<button class="btn soft" style="margin-top:14px" data-act="home-sheet-close">取消</button></div>';
    void root.offsetWidth;
    root.classList.add('open');
  }

  /* ---------------- 动作 ---------------- */
  function applyAndRefresh(data, opts) {
    if (data && L().applyHomesState) L().applyHomesState(data);
    var p = (opts && opts.light) ? (L().refreshHomes ? L().refreshHomes() : Promise.resolve()) : (L().refreshAll ? L().refreshAll() : Promise.resolve());
    return p;
  }

  function afterSwitch(target) {
    // 切家庭后当前设备/房间可能不属于新家庭：回到首页，避免停留在不存在的数据上
    var hash = location.hash || '';
    if (hash.indexOf('#/device') === 0 || hash.indexOf('#/room') === 0 || hash.indexOf('#/camera') === 0) {
      location.hash = '#/home';
    } else if (L().repaint) {
      L().repaint();
    }
    toast('已切换到「' + target + '」');
  }

  function handle(act, el) {
    var id = el.getAttribute('data-home-id') || '';
    var live = L();
    switch (act) {
      case 'home-create': {
        var name = window.prompt('新家庭名称（1–40 个字符）', '');
        if (name == null) return true;
        name = String(name).trim();
        if (!name) { toast('家庭名称不能为空', true); return true; }
        live.homesApi('POST', '/homes', { name: name }).then(function (res) {
          if (!res.ok) { toast('创建失败：' + res.message, true); return; }
          applyAndRefresh(res.data, { light: true }).then(function () { toast('已创建家庭「' + name + '」'); });
        });
        return true;
      }
      case 'home-rename': {
        var cur = findHome(id);
        if (!cur) return true;
        var next = window.prompt('修改家庭名称（1–40 个字符）', cur.name);
        if (next == null) return true;
        next = String(next).trim();
        if (!next) { toast('家庭名称不能为空', true); return true; }
        live.homesApi('PUT', '/homes/' + encodeURIComponent(id), { name: next }).then(function (res) {
          if (!res.ok) { toast('改名失败：' + res.message, true); return; }
          applyAndRefresh(res.data, { light: true }).then(function () { toast('已改名为「' + next + '」'); });
        });
        return true;
      }
      case 'home-select': {
        if (!id || id === currentId()) return true;
        var target = nameOf(id);
        live.homesApi('POST', '/homes/' + encodeURIComponent(id) + '/select').then(function (res) {
          if (!res.ok) { toast('切换失败：' + res.message, true); return; }
          if (res.data && live.applyHomesState) live.applyHomesState(res.data);
          // 切换后刷新 snapshot + app + accounts
          var p = live.refreshAll ? live.refreshAll() : Promise.resolve();
          p.then(function () { afterSwitch(target); });
        });
        return true;
      }
      case 'home-delete': {
        if (!id) return true;
        var h = findHome(id);
        if (!h) return true;
        if (list().length <= 1) { toast('至少保留一个家庭', true); return true; }
        if (!window.confirm('删除家庭「' + h.name + '」？\n它的场景、自动化、安防与消息会被清理，设备回归默认家庭。')) return true;
        live.homesApi('DELETE', '/homes/' + encodeURIComponent(id)).then(function (res) {
          if (!res.ok) { toast('删除失败：' + res.message, true); return; }
          var wasCurrent = id === currentId();
          if (res.data && live.applyHomesState) live.applyHomesState(res.data);
          var p = live.refreshAll ? live.refreshAll() : Promise.resolve();
          p.then(function () {
            if (wasCurrent) afterSwitch((res.data && nameOf(res.data.current_home_id)) || '默认家庭');
            else { if (live.repaint) live.repaint(); toast('已删除家庭「' + h.name + '」'); }
          });
        });
        return true;
      }
      case 'move-home': {
        var devId = el.getAttribute('data-device-id') || api.currentDeviceId;
        if (!devId) return true;
        openMoveSheet(devId);
        return true;
      }
      case 'move-home-pick': {
        var deviceId = el.getAttribute('data-device-id') || api.currentDeviceId;
        if (!deviceId || !id) return true;
        var targetName = nameOf(id);
        live.homesApi('PUT', '/devices/' + encodeURIComponent(deviceId) + '/home', { home_id: id }).then(function (res) {
          if (!res.ok) { toast('移动失败：' + res.message, true); return; }
          closeSheet();
          var p = live.refreshAll ? live.refreshAll() : Promise.resolve();
          p.then(function () {
            toast('已移动到「' + targetName + '」');
            if ((location.hash || '').indexOf('#/device') === 0) location.hash = '#/devices';
          });
        });
        return true;
      }
      case 'home-sheet-close':
        closeSheet();
        return true;
      default:
        return false;
    }
  }

  document.addEventListener('click', function (e) {
    var el = e.target && e.target.closest ? e.target.closest('[data-act]') : null;
    if (!el) return;
    var act = el.getAttribute('data-act') || '';
    if (act.indexOf('home-') !== 0 && act.indexOf('move-home') !== 0) return;
    e.preventDefault();
    if (e.stopImmediatePropagation) e.stopImmediatePropagation(); else e.stopPropagation();
    handle(act, el);
  }, true);
})();

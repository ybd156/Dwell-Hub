/* 栖居 Dwell-Hub — 首次配置引导 + 系统更新（版本说明 / 自动更新） */
(function () {
  'use strict';
  var QJ = window.QJ, QJV = window.QJV;
  if (!QJ) return;

  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (m) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[m];
    });
  }
  function ic(name, cls) { return QJ.ic(name, cls); }
  function api(method, url, body, timeout) {
    if (QJ.apiUrl) url = QJ.apiUrl(url);
    var ctrl = null, timer = null;
    var opts = { method: method, headers: { 'Content-Type': 'application/json' } };
    if (body !== undefined) opts.body = JSON.stringify(body);
    try {
      if (typeof AbortController !== 'undefined') { ctrl = new AbortController(); opts.signal = ctrl.signal; }
    } catch (e) { ctrl = null; }
    if (ctrl) timer = setTimeout(function () { try { ctrl.abort(); } catch (e) { /* noop */ } }, timeout || 30000);
    return fetch(url, opts).then(function (res) {
      return res.text().then(function (t) {
        var b = null;
        try { b = t ? JSON.parse(t) : null; } catch (e) { b = null; }
        if (timer) clearTimeout(timer);
        return { ok: res.ok, status: res.status, body: b };
      });
    }, function (err) {
      if (timer) clearTimeout(timer);
      return { ok: false, status: 0, body: { message: '无法连接家庭中枢：' + ((err && err.message) || err) } };
    });
  }
  function msgOf(r) { return (r && r.body && (r.body.message || r.body.error)) || ('请求失败（HTTP ' + (r && r.status) + '）'); }
  function liveNow() { return !!(QJ.live && QJ.live.mode === 'live'); }

  var TZ = [
    ['Asia/Shanghai', '中国标准时间 · 北京 / 上海'],
    ['Asia/Hong_Kong', '中国香港时间'],
    ['Asia/Taipei', '中国台北时间'],
    ['Asia/Tokyo', '日本标准时间 · 东京'],
    ['Asia/Singapore', '新加坡时间'],
    ['UTC', '协调世界时 UTC'],
    ['Europe/London', '英国时间 · 伦敦'],
    ['Europe/Berlin', '中欧时间 · 柏林'],
    ['America/New_York', '美国东部时间 · 纽约'],
    ['America/Los_Angeles', '美国太平洋时间 · 洛杉矶']
  ];

  var ob = QJ.onboarding = {
    setup: null,
    update: null,
    changelog: null,
    step: 0,
    form: null,
    busy: false,
    error: '',
    dismissed: false,
    loadedMode: '',
    updateBusy: '',
    updatePoll: null,
    applyFrom: '',
    applySawStage: false,
    applyOfflineSince: 0,
    toast: null,
    repaint: null,
    key: ''
  };

  /* ================================================================ 首次配置引导 */
  function loadSetup() {
    if (!liveNow()) return;
    if (QJ.live.auth && QJ.live.auth.can_admin === false) return;
    api('GET', '/api/v1/setup', undefined, 6000).then(function (r) {
      if (!r.ok || !r.body) return;
      ob.setup = r.body;
      if (ob.setup.needs_setup && !ob.form) {
        ob.form = {
          home_name: (ob.setup.home && ob.setup.home.name) || '我的家',
          timezone: (ob.setup.home && ob.setup.home.timezone) || 'Asia/Shanghai',
          auto_update: ob.setup.auto_update !== false
        };
        ob.step = 0;
      }
      renderRoot(true);
    });
  }

  function rootEl() {
    var root = document.getElementById('ob-root');
    if (!root) {
      root = document.createElement('div');
      root.id = 'ob-root';
      document.body.appendChild(root);
    }
    return root;
  }

  function renderRoot(force) {
    var root = rootEl();
    var s = ob.setup;
    if (!liveNow() || !s || ob.dismissed || (!s.needs_setup && ob.step !== 2)) {
      if (ob.key !== '') { root.innerHTML = ''; ob.key = ''; }
      return;
    }
    var key = [ob.step, ob.busy, ob.error, ob.form && ob.form.auto_update, ob.form && ob.form.home_name, ob.form && ob.form.timezone].join('|');
    if (!force && key === ob.key) return;
    ob.key = key;
    root.innerHTML = ob.step === 0 ? stepWelcome(s) : (ob.step === 1 ? stepForm(s) : stepDone(s));
  }

  function stepDots(n) {
    var out = '';
    for (var i = 0; i < 3; i++) out += '<i class="' + (i === n ? 'on' : (i < n ? 'done' : '')) + '"></i>';
    return '<div class="ob-dots" aria-hidden="true">' + out + '</div>';
  }

  function stepWelcome(s) {
    var plat = s.platform === 'fnos' ? '飞牛 OS 原生应用' : '独立运行';
    return '<div class="ob-mask" role="dialog" aria-modal="true" aria-label="首次配置引导">'
      + '<div class="ob-card">'
      + '<div class="ob-brand">' + QJ.brandMark('ob-logo') + '<div><b>栖居</b><span>v' + esc(s.version) + ' · ' + plat + '</span></div></div>'
      + '<div class="ob-hero"><span class="ob-hero-ic">' + ic('home-2') + '</span><h2>欢迎，先把这个家配置好</h2><p>只需三步：确认家庭信息、选择是否自动更新，就可以开始绑定生态账号与添加设备。</p></div>'
      + '<ul class="ob-points">'
      + '<li>' + ic('shield-check') + '<div><b>本地优先</b><span>设备控制、场景与自动化都在家庭中枢内完成</span></div></li>'
      + '<li>' + ic('link') + '<div><b>多生态接入</b><span>小米米家、格力+、美的美居与 ONVIF / RTSP / 国标摄像头</span></div></li>'
      + '<li>' + ic('info-circle') + '<div><b>版本自动更新</b><span>版本号按「年份.月份.日.第几次修改」编排，每次更新都附版本说明</span></div></li>'
      + '</ul>'
      + stepDots(0)
      + '<button class="btn" data-ob-act="start">开始配置</button>'
      + '<p class="ob-hint">之后可在「我的 → 通用设置 / 系统更新」中随时修改。</p>'
      + '</div></div>';
  }

  function stepForm(s) {
    var f = ob.form || {};
    var opts = TZ.map(function (t) {
      return '<option value="' + t[0] + '"' + (f.timezone === t[0] ? ' selected' : '') + '>' + t[1] + '（' + t[0] + '）</option>';
    }).join('');
    if (f.timezone && !TZ.some(function (t) { return t[0] === f.timezone; })) {
      opts += '<option value="' + esc(f.timezone) + '" selected>' + esc(f.timezone) + '</option>';
    }
    return '<div class="ob-mask" role="dialog" aria-modal="true" aria-label="首次配置引导">'
      + '<div class="ob-card">'
      + '<div class="ob-brand">' + QJ.brandMark('ob-logo') + '<div><b>栖居</b><span>v' + esc(s.version) + ' · 首次配置</span></div></div>'
      + '<h2 class="ob-title">家庭信息</h2><p class="ob-sub">这些信息只保存在这台家庭中枢里，用来显示家庭名称与计算自动化时间。</p>'
      + '<div class="field"><label for="ob-home-name">家庭名称</label><input id="ob-home-name" maxlength="32" autocomplete="off" placeholder="例如：我的家" value="' + esc(f.home_name || '') + '"></div>'
      + '<div class="field"><label for="ob-timezone">所在时区</label><select id="ob-timezone">' + opts + '</select></div>'
      + '<div class="ob-switch-row"><div><b>自动更新</b><span>发现新版本后自动下载、校验并安装，重启后生效</span></div><button class="sw' + (f.auto_update ? ' on' : '') + '" data-ob-act="toggle-auto" role="switch" aria-checked="' + (!!f.auto_update) + '" aria-label="自动更新"></button></div>'
      + (ob.error ? '<div class="ob-error" role="alert">' + ic('alert-triangle') + '<span>' + esc(ob.error) + '</span></div>' : '')
      + stepDots(1)
      + '<button class="btn" data-ob-act="submit"' + (ob.busy ? ' disabled' : '') + '>' + (ob.busy ? '正在保存…' : '完成配置') + '</button>'
      + '<button class="btn ghost" data-ob-act="back"' + (ob.busy ? ' disabled' : '') + '>上一步</button>'
      + '</div></div>';
  }

  function stepDone(s) {
    var f = ob.form || {};
    var tzLabel = f.timezone || (s.home && s.home.timezone) || '—';
    return '<div class="ob-mask" role="dialog" aria-modal="true" aria-label="首次配置完成">'
      + '<div class="ob-card">'
      + '<div class="ob-done-ic">' + ic('circle-check') + '</div>'
      + '<h2 class="ob-title" style="text-align:center">配置完成</h2><p class="ob-sub" style="text-align:center">家庭中枢已经准备好，接下来可以绑定账号或添加设备。</p>'
      + '<div class="ob-summary"><div><span>家庭名称</span><b>' + esc((s.home && s.home.name) || f.home_name || '我的家') + '</b></div>'
      + '<div><span>时区</span><b>' + esc(tzLabel) + '</b></div>'
      + '<div><span>自动更新</span><b>' + (s.auto_update ? '已开启' : '已关闭') + '</b></div>'
      + '<div><span>当前版本</span><b>v' + esc(s.version) + '</b></div></div>'
      + stepDots(2)
      + '<button class="btn" data-ob-act="finish">进入首页</button>'
      + '<button class="btn soft" data-ob-act="goto" data-href="#/accounts" style="margin-top:10px">绑定生态账号</button>'
      + '<button class="btn ghost" data-ob-act="goto" data-href="#/add">添加设备</button>'
      + '</div></div>';
  }

  function submitSetup() {
    if (ob.busy) return;
    var f = ob.form || {};
    var name = String(f.home_name || '').trim();
    if (!name) { ob.error = '请填写家庭名称'; renderRoot(true); return; }
    if (name.length > 32) { ob.error = '家庭名称最多 32 个字符'; renderRoot(true); return; }
    ob.busy = true; ob.error = '';
    renderRoot(true);
    api('POST', '/api/v1/setup/complete', { home_name: name, timezone: f.timezone, auto_update: !!f.auto_update }).then(function (r) {
      ob.busy = false;
      if (!r.ok || !r.body) { ob.error = msgOf(r); renderRoot(true); return; }
      ob.setup = r.body;
      ob.step = 2;
      QJ.live.homeName = (r.body.home && r.body.home.name) || name;
      if (QJ.live.refresh) QJ.live.refresh();
      renderRoot(true);
      if (ob.repaint) ob.repaint();
    });
  }

  /* ================================================================ 在线更新 */
  function loadUpdate() {
    if (!liveNow()) return;
    if (QJ.live.auth && QJ.live.auth.can_admin === false) return;
    api('GET', '/api/v1/update', undefined, 8000).then(function (r) {
      if (!r.ok || !r.body) return;
      ob.update = r.body;
      if (ob.repaint) ob.repaint();
    });
    if (!ob.changelog) {
      api('GET', '/api/v1/update/changelog', undefined, 8000).then(function (r) {
        if (!r.ok || !r.body) return;
        ob.changelog = r.body;
        if (ob.repaint) ob.repaint();
      });
    }
  }

  function doCheck() {
    if (ob.updateBusy) return;
    ob.updateBusy = 'check';
    if (ob.repaint) ob.repaint();
    api('POST', '/api/v1/update/check', {}, 30000).then(function (r) {
      ob.updateBusy = '';
      if (r.ok && r.body) {
        ob.update = r.body;
        if (ob.toast) ob.toast(r.body.last_error ? r.body.last_error : (r.body.available ? '发现新版本 v' + r.body.latest_version : '已是最新版本'), !!r.body.last_error);
      } else if (ob.toast) ob.toast(msgOf(r), true);
      if (ob.repaint) ob.repaint();
    });
  }

  function doApply() {
    if (ob.updateBusy) return;
    ob.updateBusy = 'apply';
    ob.applyFrom = (ob.update && ob.update.current_version) || (QJ.live && QJ.live.version) || '';
    ob.applySawStage = false;
    ob.applyOfflineSince = 0;
    if (ob.repaint) ob.repaint();
    if (ob.toast) ob.toast('开始下载并校验更新包…');
    startUpdatePoll();
    api('POST', '/api/v1/update/apply', {}, 620000).then(function (r) {
      if (ob.updateBusy !== 'apply') return;
      if (r.ok && r.body) {
        ob.update = r.body;
        if (r.body.stage) ob.applySawStage = true;
        // 安装/重启由轮询确认；只有明确的失败（无阶段、无重启标记、有错误）才结束。
        if (!r.body.stage && !r.body.restart_required && r.body.last_error) {
          finishApplyFail(r.body.last_error);
          return;
        }
        if (ob.repaint) ob.repaint();
        return;
      }
      // 状态码 0：重启瞬间连接被断开，继续由轮询等待新进程上线。
      if (r.status === 0) return;
      finishApplyFail(msgOf(r));
    });
  }

  function stopUpdatePoll() {
    if (ob.updatePoll) { clearInterval(ob.updatePoll); ob.updatePoll = null; }
  }

  function finishApplyFail(msg) {
    stopUpdatePoll();
    ob.updateBusy = '';
    ob.applyFrom = '';
    if (ob.toast) ob.toast('更新失败：' + msg, true);
    if (ob.repaint) ob.repaint();
  }

  function finishApplyOk(u) {
    stopUpdatePoll();
    ob.updateBusy = '';
    ob.applyFrom = '';
    ob.update = u;
    if (QJ.live) QJ.live.version = u.current_version || QJ.live.version;
    if (QJ.live && QJ.live.refresh) QJ.live.refresh();
    if (QJ.live && QJ.live.refreshApp) QJ.live.refreshApp();
    ob.changelog = null;
    loadUpdate();
    if (ob.toast) ob.toast('已更新到 v' + (u.current_version || ''));
    if (ob.repaint) ob.repaint();
  }

  // 安装期间每 700ms 拉一次进度；重启断开时保持轮询，直到新版本上线或明确失败。
  function startUpdatePoll() {
    if (ob.updatePoll) return;
    ob.updatePoll = setInterval(function () {
      api('GET', '/api/v1/update', undefined, 5000).then(function (r) {
        if (ob.updateBusy !== 'apply') {
          if (r.ok && r.body) { ob.update = r.body; if (ob.repaint) ob.repaint(); }
          return;
        }
        if (!r.ok || !r.body) {
          if (!ob.applyOfflineSince) ob.applyOfflineSince = Date.now();
          else if (Date.now() - ob.applyOfflineSince > 150000) finishApplyFail('重启后长时间无法连接家庭中枢，请刷新页面确认版本');
          return;
        }
        ob.applyOfflineSince = 0;
        var u = r.body;
        ob.update = u;
        if (u.stage) ob.applySawStage = true;
        var changed = ob.applyFrom && u.current_version && u.current_version !== ob.applyFrom;
        if (changed && !u.stage) { finishApplyOk(u); return; }
        if (!u.stage && u.last_error && ob.applySawStage) { finishApplyFail(u.last_error); return; }
        if (ob.repaint) ob.repaint();
      });
    }, 700);
  }

  function doToggleAuto() {
    if (!ob.update || ob.updateBusy) return;
    var next = !ob.update.auto_update;
    ob.updateBusy = 'auto';
    if (ob.repaint) ob.repaint();
    api('PUT', '/api/v1/update/settings', { auto_update: next }, 8000).then(function (r) {
      ob.updateBusy = '';
      if (r.ok && r.body) {
        ob.update = r.body;
        if (ob.toast) ob.toast(next ? '已开启自动更新' : '已关闭自动更新');
      } else if (ob.toast) ob.toast(msgOf(r), true);
      if (ob.repaint) ob.repaint();
    });
  }

  function doChangeSource(id) {
    if (!ob.update || ob.updateBusy) return;
    if (!id || id === ob.update.source) return;
    var prev = ob.update.source;
    var prevName = ob.update.source_name;
    var list = ob.update.sources || [];
    var picked = null;
    for (var i = 0; i < list.length; i++) if (list[i].id === id) picked = list[i];
    if (!picked) return;
    ob.updateBusy = 'source';
    ob.update.source = picked.id;
    ob.update.source_name = picked.name;
    if (ob.repaint) ob.repaint();
    api('PUT', '/api/v1/update/settings', { auto_update: !!ob.update.auto_update, source: picked.id }, 8000).then(function (r) {
      ob.updateBusy = '';
      if (r.ok && r.body) {
        ob.update = r.body;
        if (ob.toast) ob.toast('已切换到「' + (ob.update.source_name || picked.name) + '」');
      } else {
        ob.update.source = prev;
        ob.update.source_name = prevName;
        if (ob.toast) ob.toast(msgOf(r), true);
      }
      if (ob.repaint) ob.repaint();
    });
  }

  /* ---------------- 轻量 Markdown（仅用于版本说明） ---------------- */
  function inlineMd(s) {
    return esc(s)
      .replace(/`([^`]+)`/g, '<code>$1</code>')
      .replace(/\*\*([^*]+)\*\*/g, '<b>$1</b>');
  }
  function mdToHtml(src) {
    var lines = String(src || '').replace(/\r/g, '').split('\n');
    var out = '', listTag = '';
    function closeList() { if (listTag) { out += '</' + listTag + '>'; listTag = ''; } }
    for (var i = 0; i < lines.length; i++) {
      var line = lines[i];
      var m;
      if ((m = line.match(/^#\s+(.*)$/))) { closeList(); out += '<h3>' + inlineMd(m[1]) + '</h3>'; }
      else if ((m = line.match(/^###\s+(.*)$/))) { closeList(); out += '<h4>' + inlineMd(m[1]) + '</h4>'; }
      else if ((m = line.match(/^##\s+\[([^\]]+)\](?:\s*[-–—]\s*(.*))?$/))) {
        closeList();
        out += '<h3><span class="ob-ver">v' + esc(m[1]) + '</span>' + (m[2] ? '<small>' + esc(m[2]) + '</small>' : '') + '</h3>';
      }
      else if ((m = line.match(/^##\s+(.*)$/))) { closeList(); out += '<h3>' + inlineMd(m[1]) + '</h3>'; }
      else if ((m = line.match(/^\s*[-*]\s+(.*)$/))) { if (listTag !== 'ul') { closeList(); out += '<ul>'; listTag = 'ul'; } out += '<li>' + inlineMd(m[1]) + '</li>'; }
      else if ((m = line.match(/^\s*\d+[.、)]\s+(.*)$/))) { if (listTag !== 'ol') { closeList(); out += '<ol>'; listTag = 'ol'; } out += '<li>' + inlineMd(m[1]) + '</li>'; }
      else if (!line.trim()) { closeList(); }
      else { closeList(); out += '<p>' + inlineMd(line) + '</p>'; }
    }
    closeList();
    return out;
  }

  function fmtTime(ms) {
    if (!ms) return '—';
    try { return new Date(Number(ms)).toLocaleString('zh-CN', { hour12: false, month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' }); } catch (e) { return '—'; }
  }
  function fmtBytes(n) {
    n = Number(n) || 0;
    if (n >= 1048576) return (n / 1048576).toFixed(1) + ' MB';
    if (n >= 1024) return (n / 1024).toFixed(0) + ' KB';
    return n + ' B';
  }
  function stageText(u) {
    var pct = u.total_bytes ? Math.min(100, Math.round((u.downloaded_bytes / u.total_bytes) * 100)) : 0;
    switch (u.stage) {
      case 'downloading': return '正在下载更新包 ' + fmtBytes(u.downloaded_bytes) + (u.total_bytes ? ' / ' + fmtBytes(u.total_bytes) + '（' + pct + '%）' : '');
      case 'verifying': return '下载完成，正在校验更新包…';
      case 'extracting': return '校验通过，正在解包…';
      case 'installing': return u.install_mode === 'appcenter' ? '正在交给飞牛应用中心安装新版本…' : '正在替换程序与前端资源…';
      case 'restarting': return u.install_mode === 'appcenter' ? '应用中心安装完成，正在重启家庭中枢…' : '安装完成，正在重启家庭中枢…';
      default: return u.downloading ? ('正在下载更新包 ' + fmtBytes(u.downloaded_bytes)) : '正在准备更新…';
    }
  }

  QJV.update = function () {
    var u = ob.update;
    var cur = (u && u.current_version) || (QJ.live && QJ.live.version) || '—';
    var head = '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">系统更新</span><span class="nav-right"></span></div>';
    if (!u) {
      return head + '<div class="empty">' + ic('info-circle') + '<b>正在读取更新状态…</b><span>稍候片刻</span></div>';
    }
    var busy = ob.updateBusy;
    var applying = busy === 'apply' || !!u.stage;
    var stateText, stateCls = '';
    if (busy === 'check') { stateText = '正在检查更新…'; stateCls = 'busy'; }
    else if (busy === 'source') { stateText = '正在切换更新线路…'; stateCls = 'busy'; }
    else if (applying) { stateText = stageText(u); stateCls = 'busy'; }
    else if (u.restart_required) { stateText = '已安装 v' + (u.applied_version || '') + '，等待中枢重启生效'; stateCls = 'ok'; }
    else if (u.last_error) { stateText = u.last_error; stateCls = 'err'; }
    else if (u.available) { stateText = u.install_mode === 'appcenter' ? ('发现新版本 v' + (u.latest_version || '') + '，请在飞牛应用中心更新') : ('发现新版本 v' + (u.latest_version || '')); stateCls = 'new'; }
    else if (u.checked_at_ms) { stateText = '已是最新版本'; stateCls = 'ok'; }
    else { stateText = '尚未检查过更新'; }

    var sources = u.sources || [];
    var curSource = u.source || 'auto';
    var curSourceObj = null;
    for (var si = 0; si < sources.length; si++) if (sources[si].id === curSource) curSourceObj = sources[si];
    var sourceName = u.source_name || (curSourceObj && curSourceObj.name) || '智能选择（推荐）';
    var routeMeta = '线路 ' + esc(sourceName) + (u.active_source ? ' · 实际使用 ' + esc(u.active_source) : '');
    var srcOpts = sources.map(function (src) {
      return '<option value="' + esc(src.id) + '"' + (src.id === curSource ? ' selected' : '') + '>' + esc(src.name) + '</option>';
    }).join('');
    var srcNote = curSourceObj ? curSourceObj.note : '自动尝试可用线路，失败时切换下一条';
    if (curSource === 'auto' && u.active_source) srcNote = '自动模式会依次尝试内置镜像与官方线路；上次实际使用：' + u.active_source + '。';
    var html = head
      + '<div class="ob-upd-hero"><div class="ob-upd-ver"><span>当前版本</span><b>v' + esc(cur) + '</b></div>'
      + '<div class="ob-upd-state ' + stateCls + '">' + (stateCls === 'busy' ? '<i class="ob-spin"></i>' : '') + '<span>' + esc(stateText) + '</span></div>'
      + '<div class="ob-upd-meta"><span>上次检查 ' + fmtTime(u.checked_at_ms) + '</span><span>' + routeMeta + '</span></div>'
      + (applying ? (u.total_bytes && u.stage !== 'restarting' && u.stage !== 'verifying' && u.stage !== 'extracting' && u.stage !== 'installing'
          ? '<div class="ob-bar"><i style="width:' + Math.min(100, Math.round((u.downloaded_bytes / u.total_bytes) * 100)) + '%"></i></div>'
          : '<div class="ob-bar indet"><i></i></div>') : '')
      + '<div class="ob-upd-btns">'
      + '<button class="btn soft" data-ob-act="check"' + (busy || applying ? ' disabled' : '') + '>' + (busy === 'check' ? '检查中…' : '检查更新') + '</button>'
      + (u.install_mode !== 'appcenter' && (u.available || u.restart_required || applying) ? '<button class="btn" data-ob-act="apply"' + (busy || applying || u.restart_required ? ' disabled' : '') + '>' + (applying ? '更新中…' : (u.restart_required ? '等待重启' : '立即更新')) + '</button>' : '')
      + '</div></div>'
      + '<div class="ob-src">'
      + '<div class="ob-src-head"><b>更新线路</b><span>' + (busy === 'source' ? '正在切换…' : '内置线路，自动回退，无需填写地址') + '</span></div>'
      + '<select class="ob-src-select" data-ob-src aria-label="更新线路"' + (busy ? ' disabled' : '') + '>' + srcOpts + '</select>'
      + '<p class="ob-src-note">' + esc(srcNote) + '</p>'
      + '</div>'
      + (u.install_mode === 'appcenter'
          ? '<div class="info-card"><div class="info-row"><span>安装与升级</span><b>由飞牛应用中心负责</b></div>'
            + '<div class="info-row"><span>自动更新</span><b>在飞牛应用中心设置</b></div>'
            + '<div class="info-row"><span>生效方式</span><b>在应用中心更新到新版本后，应用由飞牛自动重启</b></div></div>'
            + '<div class="card" style="margin-top:12px"><div class="info-row"><span>飞牛 OS 原生应用不自行替换程序或调用安装命令；这里只检查是否有新版本并提示，升级、校验与重启全部交给飞牛应用中心。</span></div></div>'
          : '<div class="info-card"><div class="info-row"><span>自动更新</span><button class="sw' + (u.auto_update ? ' on' : '') + '" data-ob-act="auto" role="switch" aria-checked="' + (!!u.auto_update) + '" aria-label="自动更新"' + (busy ? ' disabled' : '') + '></button></div>'
            + '<div class="info-row"><span>更新内容</span><b>' + (u.auto_update ? '发现新版本后自动下载安装' : '仅提示，由你手动更新') + '</b></div>'
            + '<div class="info-row"><span>生效方式</span><b>替换程序与前端资源后自动重启</b></div></div>');

    if (u.available && u.notes) {
      html += '<div class="sec-head" style="margin-top:18px"><h2 class="sec-title" style="font-size:15px">新版本 v' + esc(u.latest_version) + ' 说明</h2>' + (u.published_at ? '<span class="sec-note">' + esc(String(u.published_at).slice(0, 10)) + '</span>' : '') + '</div>'
        + '<div class="card ob-notes">' + mdToHtml(u.notes) + '</div>';
    }
    var cl = ob.changelog && ob.changelog.changelog;
    if (cl) {
      var firstM = cl.match(/^## \[\d/m);
      if (firstM) cl = cl.slice(cl.indexOf(firstM[0]));
      // 上面已经单独展示了待更新版本的说明时，更新记录里不再重复同一段，只列更早的版本。
      if (u.available && u.notes && u.latest_version) {
        var latestHead = '## [' + u.latest_version + ']';
        if (cl.indexOf(latestHead) === 0) {
          var afterHead = cl.slice(latestHead.length);
          var nlPos = afterHead.indexOf('\n');
          afterHead = nlPos >= 0 ? afterHead.slice(nlPos + 1) : '';
          var nextHead = afterHead.search(/\n## \[/);
          cl = nextHead >= 0 ? afterHead.slice(nextHead + 1).trim() : '';
        }
      }
    }
    if (cl) {
      html += '<div class="sec-head" style="margin-top:18px"><h2 class="sec-title" style="font-size:15px">' + (u.available && u.notes ? '历史更新记录' : '更新记录') + '</h2><span class="sec-note">' + (u.available && u.notes ? '更早的版本' : '每次更新附版本说明') + '</span></div>'
        + '<div class="card ob-notes ob-changelog">' + mdToHtml(cl) + '</div>';
    } else if (!ob.changelog) {
      html += '<div class="sec-head" style="margin-top:18px"><h2 class="sec-title" style="font-size:15px">更新记录</h2></div><div class="info-card"><div class="info-row"><span>更新记录</span><b>正在读取…</b></div></div>';
    }
    html += '<p class="ob-foot-note">' + esc('更新包来自 GitHub Releases，通过内置线路获取；安装前会校验 SHA-256，校验不通过不会替换任何文件。飞牛 OS 上由应用中心守护进程负责重启，独立运行时 dwelld 会自行拉起新进程。') + '</p>';
    return html;
  };

  /* ================================================================ 事件 */
  function onClick(e) {
    var el = e.target && e.target.closest ? e.target.closest('[data-ob-act]') : null;
    if (!el) return;
    var act = el.getAttribute('data-ob-act');
    if (act === 'start') { ob.step = 1; renderRoot(true); e.preventDefault(); return; }
    if (act === 'back') { ob.step = 0; ob.error = ''; renderRoot(true); e.preventDefault(); return; }
    if (act === 'toggle-auto') { if (ob.form) { ob.form.auto_update = !ob.form.auto_update; renderRoot(true); } e.preventDefault(); return; }
    if (act === 'submit') { submitSetup(); e.preventDefault(); return; }
    if (act === 'finish' || act === 'goto') {
      ob.dismissed = true;
      renderRoot(true);
      if (act === 'goto') {
        var href = el.getAttribute('data-href');
        if (href) location.hash = href;
      }
      e.preventDefault();
      return;
    }
    if (act === 'check') { doCheck(); e.preventDefault(); return; }
    if (act === 'apply') { doApply(); e.preventDefault(); return; }
    if (act === 'auto') { doToggleAuto(); e.preventDefault(); return; }
  }
  function onInput(e) {
    if (e.target && e.target.getAttribute && e.target.getAttribute('data-ob-src') !== null) {
      doChangeSource(e.target.value);
      return;
    }
    if (!ob.form || !e.target) return;
    if (e.target.id === 'ob-home-name') ob.form.home_name = e.target.value;
    if (e.target.id === 'ob-timezone') ob.form.timezone = e.target.value;
  }
  document.addEventListener('click', onClick);
  document.addEventListener('input', onInput);
  document.addEventListener('change', onInput);

  ob.paint = function () {
    if (!liveNow()) {
      ob.setup = null; ob.update = null; ob.loadedMode = ''; ob.dismissed = false; ob.key = '';
      renderRoot(true);
      return;
    }
    var key = (QJ.live.version || '');
    if (ob.loadedMode !== key) {
      ob.loadedMode = key;
      loadSetup();
      loadUpdate();
    }
    renderRoot(false);
  };
  ob.refresh = function () { ob.loadedMode = ''; ob.paint(); };
  ob.init = function (toast, repaint) { ob.toast = toast; ob.repaint = repaint; ob.paint(); };
})();

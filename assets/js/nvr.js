/*
 * 栖居 · NVR 录像中心（nvr.js）
 * 真实数据：/api/v1/nvr、/api/v1/nvr/recordings、/api/v1/events、/api/v1/cameras/{id}/settings
 * 页面：实时监看网格 / 24 小时录像时间轴 / 事件中心 / NVR 设置
 */
(function () {
  'use strict';
  var QJ = window.QJ;
  if (!QJ) return;
  var QJV = window.QJV = window.QJV || {};

  function live() { return QJ.live || {}; }
  function isLive() { return live().mode === 'live'; }
  function ic(n, c) { return QJ.ic ? QJ.ic(n, c) : ''; }
  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (m) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[m];
    });
  }
  function pad2(n) { return (n < 10 ? '0' : '') + n; }
  function fmtDateTime(ms) {
    var d = new Date(ms || 0);
    return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate()) + ' ' + pad2(d.getHours()) + ':' + pad2(d.getMinutes()) + ':' + pad2(d.getSeconds());
  }
  function fmtTime(ms) { var d = new Date(ms || 0); return pad2(d.getHours()) + ':' + pad2(d.getMinutes()) + ':' + pad2(d.getSeconds()); }
  function fmtHM(ms) { var d = new Date(ms || 0); return pad2(d.getHours()) + ':' + pad2(d.getMinutes()); }
  function fmtDay(ms) { var d = new Date(ms || 0); return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate()); }
  function fmtDuration(ms) {
    var sec = Math.max(0, Math.round((ms || 0) / 1000));
    var m = Math.floor(sec / 60), r = sec % 60;
    if (m >= 60) return Math.floor(m / 60) + ' 小时 ' + (m % 60) + ' 分';
    return m ? m + ' 分 ' + r + ' 秒' : r + ' 秒';
  }
  function fmtSize(bytes) {
    var b = bytes || 0;
    if (b >= 1073741824) return (b / 1073741824).toFixed(2) + ' GB';
    if (b >= 1048576) return (b / 1048576).toFixed(1) + ' MB';
    if (b >= 1024) return Math.round(b / 1024) + ' KB';
    return b + ' B';
  }
  function modeLabel(m) { return ({ off: '关闭', always: '全天录像', motion: '仅移动侦测' })[m] || '关闭'; }
  function kindLabel(k) { return ({ motion: '移动侦测', alarm: '报警' })[k] || k || '事件'; }
  function apiUrl(p) { return QJ.apiUrl ? QJ.apiUrl(p) : p; }
  function todayStr() { return fmtDay(Date.now()); }
  function dayStartMs(dateStr) {
    if (!dateStr) return null;
    var p = String(dateStr).split('-');
    if (p.length !== 3) return null;
    var d = new Date(Number(p[0]), Number(p[1]) - 1, Number(p[2]), 0, 0, 0, 0);
    var t = d.getTime();
    return isNaN(t) ? null : t;
  }
  function readKey() { return 'dwell-nvr-read-v1'; }
  function loadRead() {
    try { var a = JSON.parse(localStorage.getItem(readKey()) || '[]'); return Array.isArray(a) ? a : []; } catch (e) { return []; }
  }
  function saveRead() { try { localStorage.setItem(readKey(), JSON.stringify(N.read.slice(-500))); } catch (e) {} }

  var N = {
    loaded: false, loading: false, error: null, overview: null,
    events: [], eventsError: null, timeline: [], timelineError: null,
    tab: 'live', layout: 4, focusCam: '',
    filterCam: '', filterDate: todayStr(), evFilter: 'all',
    read: loadRead(), playing: null, cleanupBusy: false, cleanupNote: '',
    saving: false, note: '', loadedAt: 0
  };

  function rootEl() { return document.getElementById('nvr-root'); }

  function loadAll() {
    if (!isLive() || N.loading) return;
    N.loading = true;
    if (!N.loaded) render();
    var from = dayStartMs(N.filterDate || todayStr());
    var params = { from: from, to: from + 86400000 - 1, limit: 1000 };
    if (N.filterCam) params.camera_id = N.filterCam;
    var p1 = live().nvrOverview ? live().nvrOverview() : Promise.resolve({ ok: false, message: 'NVR 接口不可用', data: null });
    var p2 = live().cameraEvents ? live().cameraEvents(N.filterCam, { limit: 300 }) : Promise.resolve({ ok: false, message: '事件接口不可用', list: [] });
    var p3 = live().nvrRecordings ? live().nvrRecordings(params) : Promise.resolve({ ok: false, message: '录像接口不可用', list: [] });
    Promise.all([p1, p2, p3]).then(function (res) {
      var ov = res[0], ev = res[1], tl = res[2];
      if (ov.ok && ov.data) { N.overview = ov.data; N.error = null; } else { N.error = ov.message || '读取 NVR 总览失败'; }
      if (ev.ok) { N.events = ev.list || []; N.eventsError = null; } else { N.eventsError = ev.message || '读取事件失败'; }
      if (tl.ok) { N.timeline = (tl.list || []).slice().sort(function (a, b) { return a.started_at - b.started_at; }); N.timelineError = null; } else { N.timelineError = tl.message || '读取录像时间轴失败'; }
      N.loaded = true; N.loadedAt = Date.now(); N.loading = false;
      render();
    }).catch(function (err) {
      N.error = String((err && err.message) || err); N.loading = false; N.loaded = true; render();
    });
  }

  function navHtml() {
    return '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">NVR 录像中心</span><span class="nav-right"><button class="nvr-icon-btn" data-nvr-act="refresh" aria-label="刷新">' + ic('refresh') + '</button></span></div>';
  }
  function shellOpen() { return '<div class="nvr-page" id="nvr-root">'; }
  function shellClose() { return '</div>'; }
  function gateHtml() {
    if (!isLive()) return '<div class="empty">' + ic('server-2') + '<b>模拟中枢不提供 NVR 数据</b><span>用实时模式启动家庭中枢后，这里会显示真实摄像头、录像片段与事件</span></div>';
    return '';
  }
  function loadingHtml() { return '<div class="empty">' + ic('history') + '<b>正在读取 NVR 数据…</b><span>摄像头通道、录像时间轴、事件与设置</span></div>'; }
  function errorHtml(msg) { return '<div class="empty">' + ic('alert-triangle') + '<b>NVR 数据读取失败</b><span>' + esc(msg) + '</span><button class="btn soft" data-nvr-act="refresh">' + ic('refresh') + '重试</button></div>'; }

  function topHtml(ov) {
    var st = ov.storage || {}, cams = ov.cameras || [];
    return '<div class="nx-top">'
      + '<div class="nx-brand"><div class="tile">' + ic('server-2') + '</div><div><h1>NVR 录像中心</h1><p>我的家 · ' + cams.length + ' 路摄像头 · 本地存储</p></div></div>'
      + '<div class="nx-chips">'
      + '<span class="nx-chip"><i></i>' + (ov.online_count || 0) + ' 路在线</span>'
      + '<span class="nx-chip amber"><i></i>' + (ov.recording_count || 0) + ' 路录像中</span>'
      + '<span class="nx-chip"><i></i>已用 ' + esc(fmtSize(st.used_bytes || 0)) + ' · ' + (st.segment_count || 0) + ' 段</span>'
      + '</div>'
      + '<div class="nx-actions"><button class="nx-btn" data-nx-act="refresh">' + ic('refresh') + '刷新</button>'
      + '<button class="nx-btn primary" data-nx-act="tab" data-tab="settings">' + ic('settings') + '设置</button></div>'
      + '</div>';
  }

  function sideHtml(ov) {
    var cams = ov.cameras || [], st = ov.storage || {};
    var html = '<aside class="nx-side"><h2>摄像头通道</h2>';
    cams.forEach(function (c, i) {
      var cls = 'nx-chan' + (c.online ? '' : ' off') + (c.recording ? ' rec' : '') + ((N.tab === 'live' ? N.focusCam === c.id : N.filterCam === c.id) ? ' on' : '');
      html += '<button class="' + cls + '" data-nx-act="side-cam" data-cam="' + esc(c.id) + '">'
        + '<span class="ico">' + ic('device-cctv') + '</span><span style="min-width:0"><b>' + esc(c.name) + '</b><small>CH' + pad2(i + 1) + ' · ' + esc([c.protocol, c.resolution].filter(Boolean).join(' · ')) + (c.recording ? ' · 录像中' : '') + '</small></span><span class="dot"></span></button>';
    });
    html += '<div class="nx-sep"></div><div class="nx-store"><div class="row"><span>录像存储</span><span>' + (st.segment_count || 0) + ' 段</span></div>'
      + '<div class="big">' + esc(fmtSize(st.used_bytes || 0)) + ' <small>已用</small></div>'
      + '<div class="nx-bar"><span style="width:' + (st.used_bytes ? Math.min(100, Math.max(4, Math.round(Math.log10(st.used_bytes + 1) * 12))) : 0) + '%"></span></div>'
      + '<div class="hint"><span>' + (st.oldest_ms ? '最早 ' + fmtDateTime(st.oldest_ms).slice(0, 10) : '暂无录像') + '</span><span>' + (st.configured ? '本地目录' : '未配置目录') + '</span></div></div>'
      + '<button class="nx-btn" data-nx-act="cleanup"' + (N.cleanupBusy || !st.segment_count ? ' disabled' : '') + '>' + ic('trash-2') + (N.cleanupBusy ? '清理中…' : '清理过期录像') + '</button></aside>';
    return html;
  }

  function tabsHtml(ov) {
    var tabs = [['live', '实时监看', 0], ['timeline', '回放', (ov.storage && ov.storage.segment_count) || 0], ['events', '事件', ov.event_count || 0], ['settings', '设置', 0]];
    return '<div class="nx-tabs">' + tabs.map(function (t) {
      return '<button class="nx-tab' + (N.tab === t[0] ? ' on' : '') + '" data-nx-act="tab" data-tab="' + t[0] + '">' + t[1] + (t[2] ? '<em>' + t[2] + '</em>' : '') + '</button>';
    }).join('') + '</div>';
  }

  function tileHtml(c, i, single) {
    var url = apiUrl('/api/v1/cameras/' + encodeURIComponent(c.id) + '/live');
    var playable = c.online && c.live;
    var ph = '';
    if (!playable) {
      ph = '<div class="ph"><span class="ic">' + ic('device-cctv') + '</span><span>' + (c.online ? '浏览器实时预览不可用' + (c.codec ? '（' + esc(c.codec) + ' 需转码）' : '') : '离线' + (c.last_error ? ' · ' + esc(c.last_error) : '')) + '</span></div>';
    }
    var bits = [];
    if (c.codec) bits.push(c.codec);
    if (c.resolution) bits.push(c.resolution);
    if (c.transcoding) bits.push('转码预览');
    return '<div class="nx-tile' + (single ? ' focus' : '') + '" data-nx-act="focus" data-cam="' + esc(c.id) + '">'
      + (playable ? '<video src="' + esc(url) + '" muted autoplay playsinline preload="auto"></video>' : '') + ph
      + '<div class="shade"></div>'
      + '<div class="tl"><b>' + esc(c.name) + '</b><span>CH' + pad2(i + 1) + '</span></div>'
      + '<div class="tr">' + (c.recording ? '<span class="nx-pill rec"><i></i>REC</span>' : '') + '<span class="nx-pill' + (c.online ? ' live' : '') + '">' + (c.online ? '<i></i>在线' : '离线') + '</span>' + (bits.length ? '<span class="nx-pill">' + esc(bits.join(' · ')) + '</span>' : '') + '</div>'
      + '<div class="bl"><span class="time">' + esc(fmtDateTime(Date.now())) + '</span>' + (c.protocol ? '<span class="tag blue">' + esc(String(c.protocol).toUpperCase()) + '</span>' : '') + '</div>'
      + '</div>';
  }

  function liveHtml(ov) {
    var cams = ov.cameras || [];
    if (!cams.length) return '<div class="nx-toolbar">' + tabsHtml(ov) + '<div class="spacer"></div></div><div class="nx-card nx-empty"><b>尚未接入摄像头</b>在「安防」页添加 ONVIF / RTSP / GB28181 摄像头后，这里会出现实时画面与录像。<br><button class="nx-btn primary" data-go="#/security" style="margin-top:10px">去添加摄像头</button></div>';
    var focus = cams.filter(function (c) { return c.id === N.focusCam; })[0];
    var list = focus ? [focus] : cams;
    var cols = focus ? ' one' : (N.layout === 9 && cams.length > 4 ? ' nine' : (N.layout === 1 ? ' one' : ''));
    var html = '<div class="nx-toolbar">' + tabsHtml(ov) + '<div class="spacer"></div>'
      + (focus ? '<button class="nx-btn small" data-nx-act="focus" data-cam="">← 返回多画面</button>' : '<div class="nx-seg"><button class="' + (N.layout === 4 ? 'on' : '') + '" data-nx-act="layout" data-layout="4">4 画面</button><button class="' + (N.layout === 9 ? 'on' : '') + '" data-nx-act="layout" data-layout="9">9 画面</button><button class="' + (N.layout === 1 ? 'on' : '') + '" data-nx-act="layout" data-layout="1">单画面</button></div>')
      + '</div><div class="nx-grid-card"><div class="nx-grid' + cols + '">';
    list.forEach(function (c) { html += tileHtml(c, cams.indexOf(c), !!focus); });
    html += '</div></div>';
    if (!focus) html += '<div class="nx-note">点击任意画面可放大单路；离线或 H.265 且未安装 ffmpeg 的摄像头会显示占位说明。</div>';
    return html;
  }

  function findSeg(camId, segId) {
    for (var i = 0; i < N.timeline.length; i++) if (N.timeline[i].id === segId && N.timeline[i].camera_id === camId) return N.timeline[i];
    return null;
  }

  function playerHtml() {
    if (!N.playing) return '';
    var p = N.playing;
    var url = live().cameraRecordingUrl ? live().cameraRecordingUrl(p.camera_id, p.id) : '';
    return '<div class="nx-player-box"><div class="nx-player-head"><b>' + esc(p.camera_name || p.camera_id) + '</b><span>' + esc(fmtDateTime(p.started_at)) + ' · ' + esc(fmtDuration(p.duration_ms)) + '</span>'
      + '<a class="nx-btn small" href="' + esc(url) + '" download="' + esc((p.camera_id || 'cam') + '-' + p.id + '.mp4') + '">' + ic('download') + '下载片段</a>'
      + '<button class="nx-btn small" data-nx-act="close-player">' + ic('x') + '关闭回放</button></div>'
      + (url ? '<video class="nx-player" controls playsinline autoplay src="' + esc(url) + '"></video>' : '<div class="nx-note warn">无法生成回放地址</div>') + '</div>';
  }

  function timelineHtml(ov) {
    var cams = ov.cameras || [];
    var start = dayStartMs(N.filterDate || todayStr());
    var end = start + 86400000;
    var html = '<div class="nx-toolbar">' + tabsHtml(ov) + '<div class="spacer"></div>'
      + '<select class="nx-select" data-nx-change="cam" aria-label="按摄像头筛选"><option value="">全部摄像头</option>' + cams.map(function (c) { return '<option value="' + esc(c.id) + '"' + (N.filterCam === c.id ? ' selected' : '') + '>' + esc(c.name) + '</option>'; }).join('') + '</select>'
      + '<input class="nx-input" type="date" data-nx-change="date" value="' + esc(N.filterDate || todayStr()) + '" aria-label="按日期筛选">'
      + '<button class="nx-btn small" data-nx-act="clear-filter">' + ic('x') + '今天</button></div>';
    html += '<div class="nx-card">' + playerHtml();
    if (N.timelineError) return html + '<div class="nx-empty"><b>录像时间轴读取失败</b>' + esc(N.timelineError) + '</div></div>';
    if (!N.timeline.length) {
      html += '<div class="nx-empty"><b>' + (N.filterCam ? '该摄像头在这一天没有录像' : '这一天还没有录像片段') + '</b>把摄像头录像计划设为「全天录像」或「仅移动侦测」，或在摄像头页面手动开始录像；片段按 60 秒分段写入本地存储。</div></div>';
      return html;
    }
    var events = N.events.filter(function (e) { return e.started_at >= start && e.started_at < end && (!N.filterCam || e.camera_id === N.filterCam); });
    var lanes = cams.filter(function (c) { return !N.filterCam || c.id === N.filterCam; });
    if (!lanes.length) lanes = [{ id: '', name: '全部' }];
    var ruler = '<div class="nx-ruler"><span>00:00</span><span>04:00</span><span>08:00</span><span>12:00</span><span>16:00</span><span>20:00</span><span>24:00</span></div>';
    var rows = '<div style="position:relative">';
    lanes.forEach(function (c) {
      var segs = N.timeline.filter(function (s) { return !c.id || s.camera_id === c.id; });
      var marks = events.filter(function (e) { return !c.id || e.camera_id === c.id; }).map(function (e) { return '<span class="nx-mark' + (e.kind === 'motion' ? ' amber' : '') + '" style="left:' + Math.max(0, Math.min(100, (e.started_at - start) / 86400000 * 100)).toFixed(3) + '%"></span>'; }).join('');
      rows += '<div class="nx-lane"><span class="name">' + esc(c.name) + '</span><div class="nx-track">' + marks;
      segs.forEach(function (s) {
        var l = Math.max(0, (s.started_at - start) / 86400000 * 100);
        var r = Math.min(100, (s.ended_at - start) / 86400000 * 100);
        var w = Math.max(0.12, r - l);
        var on = N.playing && N.playing.id === s.id && N.playing.camera_id === s.camera_id;
        rows += '<button class="nx-segbar' + (on ? ' on' : '') + '" style="left:' + l.toFixed(3) + '%;width:' + w.toFixed(3) + '%" data-nx-act="play-seg" data-cam="' + esc(s.camera_id) + '" data-seg="' + esc(s.id) + '" title="' + esc(fmtTime(s.started_at) + ' – ' + fmtTime(s.ended_at) + ' · ' + (s.codec || '') + ' · ' + fmtSize(s.size_bytes)) + '"></button>';
      });
      rows += '</div></div>';
    });
    var nowPct = null;
    var now = Date.now();
    if (now >= start && now <= end) nowPct = (now - start) / 86400000 * 100;
    if (nowPct != null) rows += '<div class="nx-now" style="left:calc(64px + (100% - 64px) * ' + (nowPct / 100).toFixed(5) + ')"></div>';
    rows += '</div>';
    html += '<div class="nx-tl-head"><h3>录像时间轴</h3><span class="nx-chip">' + esc(N.filterDate || todayStr()) + (nowPct != null ? ' · 今天' : '') + '</span><div class="spacer"></div><span class="nx-note" style="margin:0">共 ' + N.timeline.length + ' 个片段 · 点击色块回放</span></div>'
      + ruler + rows
      + '<div class="nx-tl-foot"><span class="nx-legend"><i style="background:#3E9D73"></i>录像片段</span><span class="nx-legend"><i style="background:#F2A03D"></i>移动事件</span><span class="nx-legend"><i style="background:#D24A3E"></i>报警事件</span><span style="margin-left:auto">回放结束会自动衔接下一段</span></div></div>';
    return html;
  }

  function eventDateText(ms) {
    var d = new Date(ms || 0), t = new Date();
    var same = d.getFullYear() === t.getFullYear() && d.getMonth() === t.getMonth() && d.getDate() === t.getDate();
    return (same ? '今天 ' : fmtDay(ms) + ' ') + fmtHM(ms);
  }

  function eventsHtml(ov) {
    var cams = ov.cameras || [];
    var list = N.events.filter(function (e) {
      if (N.filterCam && e.camera_id !== N.filterCam) return false;
      if (N.evFilter === 'unread' && N.read.indexOf(e.id) >= 0) return false;
      if (N.evFilter !== 'all' && N.evFilter !== 'unread' && e.kind !== N.evFilter) return false;
      return true;
    });
    var html = '<div class="nx-toolbar">' + tabsHtml(ov) + '<div class="spacer"></div>'
      + '<select class="nx-select" data-nx-change="cam" aria-label="按摄像头筛选"><option value="">全部摄像头</option>' + cams.map(function (c) { return '<option value="' + esc(c.id) + '"' + (N.filterCam === c.id ? ' selected' : '') + '>' + esc(c.name) + '</option>'; }).join('') + '</select>'
      + '<button class="nx-btn small" data-nx-act="mark-all-read">' + ic('check') + '全部已读</button></div>';
    html += '<div class="nx-card"><div class="nx-filters">'
      + [['all', '全部'], ['motion', '移动侦测'], ['unread', '未读']].map(function (f) { return '<button class="nx-fchip' + (N.evFilter === f[0] ? ' on' : '') + '" data-nx-act="ev-filter" data-filter="' + f[0] + '">' + f[1] + '</button>'; }).join('')
      + '</div>';
    if (N.eventsError) return html + '<div class="nx-empty"><b>事件读取失败</b>' + esc(N.eventsError) + '</div></div>';
    if (!list.length) return html + '<div class="nx-empty"><b>' + (N.evFilter === 'unread' ? '没有未读事件' : '还没有事件') + '</b>摄像头上报移动侦测 / 报警事件时会自动保存快照，并在这里关联对应的录像片段。</div></div>';
    html += '<div class="nx-events">' + list.map(function (e) {
      var thumb = live().cameraEventThumbnailUrl ? live().cameraEventThumbnailUrl(e.id) : '';
      var unread = N.read.indexOf(e.id) < 0;
      var end = e.ended_at || e.last_at || e.started_at;
      return '<button class="nx-ev" data-nx-act="event" data-id="' + esc(e.id) + '"><div class="thumb">' + (thumb ? '<img src="' + esc(thumb) + '" alt="事件快照" loading="lazy">' : ic('camera')) + '</div>'
        + '<div class="meta"><div class="row1"><span class="nx-tag' + (e.kind === 'motion' ? '' : ' alert') + '">' + esc(kindLabel(e.kind)) + '</span><b>' + esc(e.camera_name || e.camera_id) + '</b>' + (unread ? '<span class="new"></span>' : '') + '</div>'
        + '<p>' + esc(eventDateText(e.started_at)) + ' · ' + (e.active ? '进行中' : fmtDuration(Math.max(0, end - e.started_at))) + (e.channel ? ' · 通道 ' + esc(e.channel) : '') + '</p>'
        + ((e.clips && e.clips.length) ? '<div class="nx-chipsline">' + e.clips.map(function (cl) { return '<span class="nx-chipbtn">' + ic('player-play') + esc(fmtTime(cl.started_at)) + '</span>'; }).join('') + '</div>' : '')
        + '</div></button>';
    }).join('') + '</div></div>';
    return html;
  }

  function profileOptions(c) {
    var opts = '<option value="">自动选择（优先子码流 H.264）</option><option value="main"' + (c.profile_token === 'main' ? ' selected' : '') + '>主码流（main）</option><option value="sub"' + (c.profile_token === 'sub' ? ' selected' : '') + '>子码流（sub）</option>';
    (c.profiles || []).forEach(function (p) {
      var label = (p.name || p.token) + ' · ' + [p.encoding, p.resolution].filter(Boolean).join(' ');
      opts += '<option value="' + esc(p.token) + '"' + (c.profile_token === p.token ? ' selected' : '') + '>' + esc(label) + '</option>';
    });
    return opts;
  }

  function settingsHtml(ov) {
    var cams = ov.cameras || [];
    var html = '<div class="nx-toolbar">' + tabsHtml(ov) + '<div class="spacer"></div><button class="nx-btn small" data-nx-act="refresh">' + ic('refresh') + '刷新状态</button></div>';
    html += '<div class="nx-card"><div class="nx-tl-head"><h3>协议、编码与存储能力</h3></div><div class="nx-matrix">'
      + '<div class="cell"><b>接入协议</b><p>ONVIF（含多路 NVR 视频源）、RTSP、GB/T 28181。每台摄像头可在添加/编辑页选择协议与连接参数。</p></div>'
      + '<div class="cell"><b>视频编码</b><p>H.264 浏览器直接播放；H.265 需主机安装 ffmpeg 后实时转码为 H.264（页面显示「转码预览」）；MJPEG 等按设备实际码流能力。</p></div>'
      + '<div class="cell"><b>存储策略</b><p>每台摄像头可单独设置录像计划（关闭/全天/仅移动侦测）、保留天数与最大占用 MB，超限自动清理最旧片段。</p></div>'
      + '<div class="cell"><b>音频与对讲</b><p>RTSP 回传通道支持 PCMU 对讲（需摄像头支持 backchannel）；事件快照来自 ONVIF / 国标报警。</p></div>'
      + '</div></div>';
    if (!cams.length) return html + '<div class="nx-card nx-empty"><b>尚未接入摄像头</b>添加摄像头后即可在这里调整录像计划、码流与存储策略。</div>';
    html += '<div class="nx-tl-head" style="margin-top:14px"><h3>摄像头设置</h3><span class="nx-note" style="margin:0">修改后立即生效并重新探测，无需重新填写密码</span></div><div class="nx-set-grid">';
    cams.forEach(function (c, i) {
      var st = c.storage || {};
      html += '<div class="nx-set-card" data-cam="' + esc(c.id) + '">'
        + '<h3><span class="nx-tag">CH' + pad2(i + 1) + '</span>' + esc(c.name) + '<span class="nx-chip" style="margin-left:auto"><i style="background:' + (c.online ? '#2E9E6B' : '#B7BDB8') + '"></i>' + (c.online ? '在线' : '离线') + '</span></h3>'
        + '<div class="sub">' + esc([String(c.protocol || '').toUpperCase(), c.host, c.room_name].filter(Boolean).join(' · ')) + '</div>'
        + '<div class="nx-kv"><span>编码 ' + esc(c.codec || '未知') + '</span><span>' + esc(c.resolution || '—') + '</span>' + (c.fps ? '<span>' + esc(c.fps) + ' fps</span>' : '') + (c.bitrate_kbps ? '<span>' + esc(c.bitrate_kbps) + ' kbps</span>' : '') + (c.transcoding ? '<span>转码预览</span>' : '') + '<span>录像 ' + esc(fmtSize(st.used_bytes || 0)) + ' · ' + (st.segment_count || 0) + ' 段</span></div>'
        + '<div class="nx-set-row"><label for="nx-mode-' + i + '">录像计划</label><select id="nx-mode-' + i + '" class="nx-select" data-nx-field="record_mode"><option value="off"' + (c.record_mode === 'off' ? ' selected' : '') + '>关闭（仅手动）</option><option value="always"' + (c.record_mode === 'always' ? ' selected' : '') + '>全天连续录像</option><option value="motion"' + (c.record_mode === 'motion' ? ' selected' : '') + '>仅移动侦测</option></select></div>'
        + '<div class="nx-set-row"><label for="nx-days-' + i + '">保留天数</label><input id="nx-days-' + i + '" class="nx-input" type="number" min="0" max="3650" step="1" placeholder="0 = 不按时间清理" value="' + (c.retention_days || '') + '" data-nx-field="retention_days"></div>'
        + '<div class="nx-set-row"><label for="nx-mb-' + i + '">容量上限 MB</label><input id="nx-mb-' + i + '" class="nx-input" type="number" min="0" max="1048576" step="1" placeholder="0 = 不限制" value="' + (c.max_storage_mb || '') + '" data-nx-field="max_storage_mb"></div>'
        + '<div class="nx-set-row"><label for="nx-prof-' + i + '">视频码流</label><select id="nx-prof-' + i + '" class="nx-select" data-nx-field="profile_token">' + profileOptions(c) + '</select></div>'
        + '<div class="nx-set-foot"><button class="nx-btn primary small" data-nx-act="save-cam" data-cam="' + esc(c.id) + '"' + (N.saving ? ' disabled' : '') + '>' + (N.saving ? '保存中…' : '保存设置') + '</button><span class="nx-note">' + esc(c.last_error || (c.transcoding ? 'H.265 正在经 ffmpeg 转码预览' : '设置立即生效')) + '</span></div>'
        + '</div>';
    });
    html += '</div>';
    if (N.note) html += '<div class="nx-note">' + esc(N.note) + '</div>';
    return html;
  }

  function bodyHtml() {
    if (!isLive()) return gateHtml();
    if (N.error && !N.overview) return errorHtml(N.error);
    if (!N.loaded) return loadingHtml();
    var ov = N.overview || { cameras: [], storage: {}, event_count: 0 };
    var html = topHtml(ov);
    if (N.error) html += '<div class="nx-note warn">' + esc(N.error) + '</div>';
    var main = '';
    if (N.tab === 'timeline') main = timelineHtml(ov);
    else if (N.tab === 'events') main = eventsHtml(ov);
    else if (N.tab === 'settings') main = settingsHtml(ov);
    else main = liveHtml(ov);
    html += '<div class="nx-layout">' + sideHtml(ov) + '<main class="nx-main">' + main + '</main></div>';
    return html;
  }

  function render() {
    var root = rootEl();
    if (!root) return;
    root.innerHTML = bodyHtml();
    var v = root.querySelector('.nx-player');
    if (v) v.addEventListener('ended', function () { playNext(); });
  }

  function reload() { N.loading = false; N.loadedAt = 0; loadAll(); }

  function playSeg(camId, segId) {
    var seg = findSeg(camId, segId);
    if (!seg) return;
    N.playing = seg; N.tab = 'timeline'; render();
  }

  function playNext() {
    if (!N.playing) return;
    var cur = N.playing;
    var next = N.timeline.filter(function (s) { return s.camera_id === cur.camera_id && s.id !== cur.id && s.started_at >= cur.ended_at - 2000 && s.started_at <= cur.ended_at + 15000; }).sort(function (a, b) { return a.started_at - b.started_at; })[0];
    if (next) { N.playing = next; render(); }
    else { N.note = '已播放到该摄像头最后一段录像'; render(); }
  }

  function markRead(id) {
    if (N.read.indexOf(id) < 0) { N.read.push(id); saveRead(); }
  }

  function saveCamera(card, camId) {
    if (N.saving || !card || !live().cameraSettings) return;
    function val(name) { var el = card.querySelector('[data-nx-field="' + name + '"]'); return el ? el.value : ''; }
    var days = Number(val('retention_days') || 0), mb = Number(val('max_storage_mb') || 0);
    if (!isFinite(days) || days < 0 || days > 3650) { N.note = '保留天数需在 0–3650 之间（0 表示不按时间清理）'; render(); return; }
    if (!isFinite(mb) || mb < 0 || mb > 1048576) { N.note = '容量上限需在 0–1048576 MB 之间（0 表示不限制）'; render(); return; }
    var patch = { record_mode: val('record_mode') || 'off', retention_days: Math.round(days), max_storage_mb: Math.round(mb), profile_token: val('profile_token') || '' };
    N.saving = true; N.note = ''; render();
    live().cameraSettings(camId, patch).then(function (r) {
      N.saving = false;
      if (r.ok) {
        N.note = '设置已保存：' + ((r.camera && r.camera.name) || camId);
        if (live().toast) live().toast('摄像头设置已保存');
        N.loaded = false; N.loading = false; loadAll();
      } else {
        N.note = '保存失败：' + (r.message || '未知错误'); render();
        if (live().toast) live().toast(N.note, true);
      }
    });
  }

  function onAct(act, el) {
    if (act === 'refresh') { reload(); return; }
    if (act === 'tab') { N.tab = el.getAttribute('data-tab') || 'live'; N.focusCam = ''; N.note = ''; render(); return; }
    if (act === 'layout') { N.layout = Number(el.getAttribute('data-layout')) || 4; render(); return; }
    if (act === 'focus') { var fc = el.getAttribute('data-cam') || ''; N.focusCam = (N.focusCam === fc) ? '' : fc; render(); return; }
    if (act === 'side-cam') {
      var id = el.getAttribute('data-cam') || '';
      if (N.tab === 'live') { N.focusCam = (N.focusCam === id) ? '' : id; render(); }
      else { N.filterCam = (N.filterCam === id) ? '' : id; N.loadedAt = 0; reload(); }
      return;
    }
    if (act === 'clear-filter') { N.filterCam = ''; N.filterDate = todayStr(); N.loadedAt = 0; reload(); return; }
    if (act === 'play-seg') { playSeg(el.getAttribute('data-cam'), el.getAttribute('data-seg')); return; }
    if (act === 'close-player') { N.playing = null; render(); return; }
    if (act === 'cleanup') {
      if (N.cleanupBusy || !live().nvrCleanup) return;
      N.cleanupBusy = true; N.cleanupNote = ''; render();
      live().nvrCleanup().then(function (r) {
        N.cleanupBusy = false;
        N.cleanupNote = r.ok ? ('已清理 ' + (r.removed ? r.removed.length : 0) + ' 个过期片段，释放 ' + fmtSize(r.freed_bytes || 0)) : ('清理失败：' + (r.message || '未知错误'));
        if (live().toast) live().toast(N.cleanupNote, !r.ok);
        N.loaded = false; N.loading = false; loadAll();
      });
      return;
    }
    if (act === 'ev-filter') { N.evFilter = el.getAttribute('data-filter') || 'all'; render(); return; }
    if (act === 'mark-all-read') { N.events.forEach(function (e) { markRead(e.id); }); render(); return; }
    if (act === 'event') {
      var eid = el.getAttribute('data-id'); markRead(eid);
      var ev = N.events.filter(function (e) { return e.id === eid; })[0];
      if (ev && ev.clips && ev.clips.length) {
        var cl = ev.clips[0];
        N.filterCam = ev.camera_id; N.playing = findSeg(cl.camera_id, cl.segment_id) || { id: cl.segment_id, camera_id: cl.camera_id, camera_name: ev.camera_name, started_at: cl.started_at, ended_at: cl.ended_at, duration_ms: Math.max(0, cl.ended_at - cl.started_at) };
        N.tab = 'timeline'; render();
      } else { render(); }
      return;
    }
    if (act === 'save-cam') {
      var card = el.closest ? el.closest('.nx-set-card') : null;
      saveCamera(card, el.getAttribute('data-cam'));
      return;
    }
  }

  document.addEventListener('click', function (e) {
    if (!rootEl()) return;
    var el = e.target.closest ? e.target.closest('[data-nx-act]') : null;
    if (!el) return;
    var act = el.getAttribute('data-nx-act');
    if (!act) return;
    e.preventDefault();
    onAct(act, el);
  });
  document.addEventListener('change', function (e) {
    if (!rootEl()) return;
    var el = e.target, kind = el && el.getAttribute && el.getAttribute('data-nx-change');
    if (!kind) return;
    if (kind === 'cam') N.filterCam = el.value || '';
    if (kind === 'date') N.filterDate = el.value || todayStr();
    N.loadedAt = 0; reload();
  });

  var timer = null;
  function ensureTimer() {
    if (timer) return;
    timer = setInterval(function () {
      if (!rootEl() || !isLive() || N.loading) return;
      if (document.hidden) return;
      if (N.tab === 'live' || N.tab === 'settings' || N.playing) return;
      if (Date.now() - N.loadedAt < 12000) return;
      loadAll();
    }, 5000);
  }

  QJ.nvr = {
    view: function () {
      ensureTimer();
      if (isLive() && (!N.loaded || Date.now() - N.loadedAt > 15000) && !N.loading) setTimeout(loadAll, 0);
      return navHtml() + shellOpen() + bodyHtml() + shellClose();
    },
    reload: reload,
    state: N
  };
  QJV.nvr = function () { return QJ.nvr.view(); };
  if (QJ.registerModule) {
    QJ.registerModule({
      id: 'nvr', route: 'nvr', title: 'NVR 录像中心', view: QJ.nvr.view,
      sidebar: { icon: 'server-2', label: 'NVR 监控', order: 60 },
      meMenu: { icon: 'server-2', bg: '#E0F2EF', color: '#0E7C72', label: 'NVR 录像中心', right: '实时监看 · 回放' },
      securityCard: function () {
        var n = (live().cameras || []).length;
        return { icon: 'server-2', title: 'NVR 录像中心', sub: (n ? n + ' 路摄像头' : '尚未接入摄像头') + ' · 实时监看、24 小时回放、事件与录像设置' };
      }
    });
  }
})();

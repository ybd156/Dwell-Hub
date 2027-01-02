/*
 * 栖居 · NVR 录像中心（nvr.js）
 * ------------------------------------------------------------
 * 真实 NVR 页面（#/device/nvr-home，由 views-more.js 的 QJV.nvr 委托到 QJ.nvr.view）：
 *   - 通道总览：每台摄像头的在线/录像状态、录像计划（关闭/全天/仅移动侦测）、保留策略、存储用量、通道列表
 *   - 录像时间轴：跨摄像头统一时间轴（/api/v1/nvr/recordings），按摄像头 / 日期筛选，点击片段内联回放
 *   - 事件中心：移动侦测事件（/api/v1/events），事件快照、关联录像片段、筛选
 *   - 存储：汇总用量、立即清理（POST /api/v1/nvr/cleanup）
 * 只展示中枢返回的真实数据；没有数据时给出真实空态，不渲染任何演示假数据。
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
  function fmtTime(ms) {
    var d = new Date(ms || 0);
    return pad2(d.getHours()) + ':' + pad2(d.getMinutes()) + ':' + pad2(d.getSeconds());
  }
  function fmtDay(ms) {
    var d = new Date(ms || 0);
    return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate());
  }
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
  function planText(c) {
    var bits = [modeLabel(c.record_mode)];
    if (c.retention_days) bits.push('保留 ' + c.retention_days + ' 天');
    if (c.max_storage_mb) bits.push('上限 ' + fmtSize(c.max_storage_mb * 1048576));
    if (!c.retention_days && !c.max_storage_mb) bits.push('不自动清理');
    return bits.join(' · ');
  }
  function dayStartMs(dateStr) {
    if (!dateStr) return null;
    var p = String(dateStr).split('-');
    if (p.length !== 3) return null;
    var d = new Date(Number(p[0]), Number(p[1]) - 1, Number(p[2]), 0, 0, 0, 0);
    var t = d.getTime();
    return isNaN(t) ? null : t;
  }

  var N = {
    loaded: false,
    loading: false,
    error: null,
    overview: null,
    events: [],
    eventsError: null,
    timeline: [],
    timelineError: null,
    timelineLoading: false,
    tab: 'channels',
    filterCam: '',
    filterDate: '',
    playing: null,
    eventView: null,
    cleanupBusy: false,
    cleanupNote: '',
    loadedAt: 0
  };

  function rootEl() { return document.getElementById('nvr-root'); }

  function loadAll() {
    if (!isLive() || N.loading) return;
    N.loading = true;
    if (!N.loaded) render();
    var params = {};
    if (N.filterCam) params.camera_id = N.filterCam;
    if (N.filterDate) {
      var from = dayStartMs(N.filterDate);
      if (from != null) { params.from = from; params.to = from + 86400000 - 1; }
    }
    var p1 = live().nvrOverview ? live().nvrOverview() : Promise.resolve({ ok: false, message: 'NVR 接口不可用', data: null });
    var p2 = live().cameraEvents ? live().cameraEvents(N.filterCam, { limit: 200 }) : Promise.resolve({ ok: false, message: '事件接口不可用', list: [] });
    var p3 = live().nvrRecordings ? live().nvrRecordings(params) : Promise.resolve({ ok: false, message: '录像接口不可用', list: [] });
    Promise.all([p1, p2, p3]).then(function (res) {
      var ov = res[0], ev = res[1], tl = res[2];
      if (ov.ok && ov.data) { N.overview = ov.data; N.error = null; } else { N.error = ov.message || '读取 NVR 总览失败'; }
      if (ev.ok) { N.events = ev.list || []; N.eventsError = null; } else { N.eventsError = ev.message || '读取事件失败'; }
      if (tl.ok) { N.timeline = tl.list || []; N.timelineError = null; } else { N.timelineError = tl.message || '读取录像时间轴失败'; }
      N.loaded = true;
      N.loadedAt = Date.now();
      N.loading = false;
      render();
    }).catch(function (err) {
      N.error = String((err && err.message) || err);
      N.loading = false;
      N.loaded = true;
      render();
    });
  }

  function navHtml() {
    return '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">NVR 录像中心</span><span class="nav-right"><button class="nvr-icon-btn" data-nvr-act="refresh" aria-label="刷新">' + ic('refresh') + '</button></span></div>';
  }

  function shellOpen() { return '<div class="nvr-page" id="nvr-root">'; }
  function shellClose() { return '</div>'; }

  function gateHtml() {
    if (!isLive()) {
      return '<div class="empty">' + ic('server-2') + '<b>模拟中枢不提供 NVR 数据</b><span>用实时模式启动家庭中枢后，这里会显示真实摄像头、录像片段与事件</span></div>';
    }
    return '';
  }

  function loadingHtml() {
    return '<div class="empty">' + ic('history') + '<b>正在读取 NVR 数据…</b><span>摄像头通道、录像时间轴与事件</span></div>';
  }

  function errorHtml(msg) {
    return '<div class="empty">' + ic('alert-triangle') + '<b>NVR 数据读取失败</b><span>' + esc(msg) + '</span><button class="btn soft" data-nvr-act="refresh">' + ic('refresh') + '重试</button></div>';
  }

  function summaryHtml(ov) {
    var st = ov.storage || {};
    var cams = ov.cameras || [];
    var html = '<div class="nvr-hero' + (st.configured ? '' : ' off') + '">'
      + '<div class="nvr-top"><div class="lh-tile">' + ic('server-2') + '</div><div><div class="nvr-name">本地 NVR</div>'
      + '<div class="nvr-sub">' + cams.length + ' 路摄像头 · ' + (ov.online_count || 0) + ' 路在线 · ' + (ov.recording_count || 0) + ' 路正在录像</div></div></div>'
      + '<div class="nvr-big"><span class="num">' + esc(fmtSize(st.used_bytes || 0)) + '</span><em>录像存储已用 · ' + (st.segment_count || 0) + ' 个片段</em></div>'
      + (st.oldest_ms && st.newest_ms
        ? '<div class="nvr-legend"><span>' + ic('clock') + ' 最早 ' + esc(fmtDateTime(st.oldest_ms)) + '</span><span>最新 ' + esc(fmtDateTime(st.newest_ms)) + '</span></div>'
        : '<div class="nvr-legend"><span>' + ic('clock') + (st.configured ? '还没有录像片段' : '未配置录像目录') + '</span></div>')
      + '<div class="nvr-actions">'
      + '<button class="btn soft" data-nvr-act="refresh">' + ic('refresh') + '刷新</button>'
      + '<button class="btn soft" data-nvr-act="cleanup"' + (N.cleanupBusy || !st.segment_count ? ' disabled' : '') + '>' + ic('trash-2') + (N.cleanupBusy ? '清理中…' : '立即清理过期录像') + '</button>'
      + '</div>'
      + (N.cleanupNote ? '<div class="nvr-note">' + esc(N.cleanupNote) + '</div>' : '')
      + '</div>';
    return html;
  }

  function tabsHtml(ov) {
    var tabs = [['channels', '通道', (ov.cameras || []).length], ['timeline', '录像时间轴', (ov.storage && ov.storage.segment_count) || 0], ['events', '事件', ov.event_count || 0]];
    return '<div class="nvr-tabs">' + tabs.map(function (t) {
      return '<button class="nvr-tab' + (N.tab === t[0] ? ' on' : '') + '" data-nvr-act="tab" data-tab="' + t[0] + '">' + t[1] + '<em>' + t[2] + '</em></button>';
    }).join('') + '</div>';
  }

  function camSelectHtml(cams, includeAll) {
    return '<select class="nvr-select" data-nvr-change="cam" aria-label="按摄像头筛选">'
      + (includeAll ? '<option value="">全部摄像头</option>' : '')
      + cams.map(function (c) {
        return '<option value="' + esc(c.id) + '"' + (N.filterCam === c.id ? ' selected' : '') + '>' + esc(c.name) + '</option>';
      }).join('') + '</select>';
  }

  function channelsHtml(ov) {
    var cams = ov.cameras || [];
    if (!cams.length) {
      return '<div class="empty">' + ic('device-cctv') + '<b>尚未接入摄像头</b><span>在「安防」页添加 ONVIF / RTSP / GB28181 摄像头后，这里会出现通道、录像计划与存储用量</span><button class="btn soft" data-go="#/security">' + ic('plus') + '去添加摄像头</button></div>';
    }
    var html = '<div class="sec-head"><h2 class="sec-title">摄像头通道</h2><span class="sec-note">' + cams.length + ' 路</span></div><div class="nvr-cams">';
    cams.forEach(function (c, i) {
      var st = c.storage || {};
      var chs = c.channels || [];
      var on = !!c.online;
      html += '<div class="nvr-cam">'
        + '<div class="nvr-cam-h"><span class="ch-tag">CH' + pad2(i + 1) + '</span>'
        + '<span class="nvr-badge ' + (on ? 'ok' : 'off') + '"><i></i>' + (on ? '在线' : '离线') + '</span>'
        + (c.recording ? '<span class="nvr-badge rec"><i></i>录像中</span>' : '')
        + '<span class="nvr-badge">' + esc(modeLabel(c.record_mode)) + '</span>'
        + '</div>'
        + '<button class="nvr-cam-name" data-go="#/camera/' + encodeURIComponent(c.id) + '">' + esc(c.name) + ic('chevron-right') + '</button>'
        + '<div class="nvr-cam-meta">' + esc([c.room_name, c.resolution, c.protocol].filter(Boolean).join(' · ')) + (c.last_error && !on ? ' · ' + esc(c.last_error) : '') + '</div>'
        + '<div class="nvr-cam-rows">'
        + '<span>录像计划</span><b>' + esc(planText(c)) + '</b>'
        + '<span>存储用量</span><b>' + esc(fmtSize(st.used_bytes || 0)) + ' · ' + (st.segment_count || 0) + ' 段</b>'
        + '<span>通道</span><b>' + (chs.length ? chs.map(function (ch) { return esc(ch.name || ch.id); }).join(' / ') : '默认通道') + '</b>'
        + '</div>'
        + '</div>';
    });
    return html + '</div>';
  }

  function timelineHtml(ov) {
    var cams = ov.cameras || [];
    var html = '<div class="nvr-filter">' + camSelectHtml(cams, true)
      + '<input class="nvr-date" type="date" data-nvr-change="date" value="' + esc(N.filterDate) + '" aria-label="按日期筛选">'
      + '<button class="btn soft" data-nvr-act="clear-filter">' + ic('x') + '清除筛选</button></div>';
    if (N.playing) {
      var url = live().cameraRecordingUrl ? live().cameraRecordingUrl(N.playing.camera_id, N.playing.id) : '';
      html += '<div class="nvr-player-box"><div class="nvr-player-h"><b>' + esc(N.playing.camera_name || N.playing.camera_id) + '</b><span>' + esc(fmtDateTime(N.playing.started_at)) + ' · ' + esc(fmtDuration(N.playing.duration_ms)) + '</span><button class="nvr-icon-btn" data-nvr-act="close-player" aria-label="关闭回放">' + ic('x') + '</button></div>'
        + (url ? '<video class="lcam-player" controls playsinline autoplay src="' + esc(url) + '"></video>' : '<div class="nvr-note">无法生成回放地址</div>')
        + '<a class="btn soft" href="' + esc(url) + '" download="' + esc((N.playing.camera_id || 'cam') + '-' + N.playing.id + '.mp4') + '">' + ic('download') + '下载片段</a></div>';
    }
    if (N.timelineError) return html + '<div class="empty">' + ic('alert-triangle') + '<b>录像时间轴读取失败</b><span>' + esc(N.timelineError) + '</span></div>';
    if (!N.timeline.length) {
      return html + '<div class="empty">' + ic('history') + '<b>' + (N.filterCam || N.filterDate ? '筛选条件下没有录像片段' : '还没有录像片段') + '</b><span>' + (N.filterCam || N.filterDate ? '换一个摄像头或日期试试' : '把摄像头录像计划设为「全天录像」或「仅移动侦测」，或在该摄像头页面手动开始录像；片段按 60 秒分段写入本地存储') + '</span></div>';
    }
    var day = '';
    var rows = '';
    N.timeline.forEach(function (s) {
      var d = fmtDay(s.started_at);
      if (d !== day) { day = d; rows += '<div class="nvr-day">' + esc(d) + '</div>'; }
      var on = s.started_at === N.playing?.started_at && s.id === N.playing?.id;
      rows += '<button class="nvr-row' + (on ? ' on' : '') + '" data-nvr-act="play" data-cam="' + esc(s.camera_id) + '" data-seg="' + esc(s.id) + '">'
        + '<span class="nvr-row-time">' + esc(fmtTime(s.started_at)) + ' – ' + esc(fmtTime(s.ended_at)) + '</span>'
        + '<span class="nvr-row-main"><b>' + esc(s.camera_name || s.camera_id) + '</b><em>' + esc([s.channel ? '通道 ' + s.channel : '', s.codec, s.width ? s.width + '×' + s.height : '', fmtSize(s.size_bytes)].filter(Boolean).join(' · ')) + '</em></span>'
        + '<span class="nvr-row-dur">' + esc(fmtDuration(s.duration_ms)) + '</span>'
        + '</button>';
    });
    return html + '<div class="nvr-timeline">' + rows + '</div>';
  }

  function eventsHtml(ov) {
    var cams = ov.cameras || [];
    var html = '<div class="nvr-filter">' + camSelectHtml(cams, true) + '<button class="btn soft" data-nvr-act="refresh">' + ic('refresh') + '刷新事件</button></div>';
    if (N.eventsError) return html + '<div class="empty">' + ic('alert-triangle') + '<b>事件读取失败</b><span>' + esc(N.eventsError) + '</span></div>';
    if (!N.events.length) {
      return html + '<div class="empty">' + ic('bell') + '<b>' + (N.filterCam ? '该摄像头还没有事件' : '还没有事件') + '</b><span>摄像头上报移动侦测 / 报警事件时会自动保存快照，并在这里关联对应的录像片段</span></div>';
    }
    var rows = '';
    N.events.forEach(function (e) {
      var thumb = live().cameraEventThumbnailUrl ? live().cameraEventThumbnailUrl(e.id) : '';
      var end = e.ended_at || e.last_at || e.started_at;
      rows += '<div class="nvr-event">'
        + '<div class="nvr-event-shot">' + (thumb ? '<img src="' + esc(thumb) + '" alt="事件快照" loading="lazy" data-nvr-act="view-event" data-id="' + esc(e.id) + '">' : ic('camera')) + '</div>'
        + '<div class="nvr-event-body"><div class="nvr-event-h"><b>' + esc(e.camera_name || e.camera_id) + '</b>'
        + (e.active ? '<span class="nvr-badge rec"><i></i>进行中</span>' : '<span class="nvr-badge">' + esc(fmtDuration(Math.max(0, end - e.started_at))) + '</span>') + '</div>'
        + '<div class="nvr-cam-meta">' + esc(fmtDateTime(e.started_at)) + (e.channel ? ' · 通道 ' + esc(e.channel) : '') + ' · ' + esc(({ motion: '移动侦测' })[e.kind] || e.kind) + '</div>'
        + ((e.clips && e.clips.length)
          ? '<div class="nvr-event-clips">' + e.clips.map(function (cl) {
              return '<button class="nvr-chip" data-nvr-act="play-clip" data-cam="' + esc(cl.camera_id) + '" data-seg="' + esc(cl.segment_id) + '">' + ic('player-play') + esc(fmtTime(cl.started_at)) + '</button>';
            }).join('') + '</div>'
          : '<div class="nvr-note">该事件没有关联的录像片段（录像计划为「仅移动侦测」时会自动录制事件片段）</div>')
        + '</div></div>';
    });
    return html + '<div class="nvr-events">' + rows + '</div>';
  }

  function bodyHtml() {
    if (!isLive()) return gateHtml();
    if (N.error && !N.overview) return errorHtml(N.error);
    if (!N.loaded) return loadingHtml();
    var ov = N.overview || { cameras: [], storage: {}, event_count: 0 };
    var html = '';
    if (N.error) html += '<div class="nvr-note warn">' + esc(N.error) + '</div>';
    html += summaryHtml(ov) + tabsHtml(ov);
    if (N.tab === 'timeline') html += timelineHtml(ov);
    else if (N.tab === 'events') html += eventsHtml(ov);
    else html += channelsHtml(ov);
    return html;
  }

  function render() {
    var root = rootEl();
    if (!root) return;
    root.innerHTML = bodyHtml();
  }

  function reload() {
    if (N.loading) return;
    N.loading = false;
    N.loadedAt = 0;
    loadAll();
  }

  function findSeg(camId, segId) {
    for (var i = 0; i < N.timeline.length; i++) {
      if (N.timeline[i].id === segId && N.timeline[i].camera_id === camId) return N.timeline[i];
    }
    return null;
  }

  function onAct(act, el) {
    if (act === 'refresh') { reload(); return; }
    if (act === 'tab') { N.tab = el.getAttribute('data-tab') || 'channels'; render(); return; }
    if (act === 'clear-filter') { N.filterCam = ''; N.filterDate = ''; reload(); return; }
    if (act === 'cleanup') {
      if (N.cleanupBusy || !live().nvrCleanup) return;
      N.cleanupBusy = true;
      N.cleanupNote = '';
      render();
      live().nvrCleanup().then(function (r) {
        N.cleanupBusy = false;
        N.cleanupNote = r.ok ? ('已清理 ' + (r.removed ? r.removed.length : 0) + ' 个过期片段，释放 ' + fmtSize(r.freed_bytes || 0)) : ('清理失败：' + (r.message || '未知错误'));
        reload();
      });
      return;
    }
    if (act === 'play') {
      var seg = findSeg(el.getAttribute('data-cam'), el.getAttribute('data-seg'));
      if (!seg) return;
      N.playing = seg;
      N.tab = 'timeline';
      render();
      return;
    }
    if (act === 'play-clip') {
      var cam = el.getAttribute('data-cam'), sid = el.getAttribute('data-seg');
      var s = findSeg(cam, sid);
      if (!s) {
        // 时间轴筛选可能排除了该片段：清空筛选后重新加载再定位
        N.filterCam = ''; N.filterDate = '';
        N.playing = { id: sid, camera_id: cam, camera_name: cam, started_at: 0, ended_at: 0, duration_ms: 0 };
        N.tab = 'timeline';
        reload();
        return;
      }
      N.playing = s;
      N.tab = 'timeline';
      render();
      return;
    }
    if (act === 'close-player') { N.playing = null; render(); return; }
  }

  document.addEventListener('click', function (e) {
    if (!rootEl()) return;
    var el = e.target.closest ? e.target.closest('[data-nvr-act]') : null;
    if (!el || el.tagName === 'IMG') return;
    var act = el.getAttribute('data-nvr-act');
    if (!act) return;
    e.preventDefault();
    onAct(act, el);
  });
  document.addEventListener('change', function (e) {
    if (!rootEl()) return;
    var el = e.target;
    var kind = el && el.getAttribute && el.getAttribute('data-nvr-change');
    if (!kind) return;
    if (kind === 'cam') N.filterCam = el.value || '';
    if (kind === 'date') N.filterDate = el.value || '';
    reload();
  });

  var timer = null;
  function ensureTimer() {
    if (timer) return;
    timer = setInterval(function () {
      if (!rootEl() || !isLive() || N.loading) return;
      if (document.hidden) return;
      if (Date.now() - N.loadedAt < 8000) return;
      loadAll();
    }, 5000);
  }

  QJ.nvr = {
    view: function () {
      ensureTimer();
      if (isLive() && (!N.loaded || Date.now() - N.loadedAt > 15000)) {
        setTimeout(loadAll, 0);
      }
      return navHtml() + shellOpen() + bodyHtml() + shellClose();
    },
    reload: reload,
    state: N
  };
  QJV.nvr = function () { return QJ.nvr.view(); };
})();

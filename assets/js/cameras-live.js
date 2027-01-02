/*
 * 栖居 · 实时摄像头（cameras-live.js）
 * ------------------------------------------------------------
 * 只在中枢 live 模式下工作：把 /api/v1/cameras 的真实摄像头渲染成
 *   - 安防页的摄像头卡片（views-more.js 调用 QJ.camLive.cardHtml / emptyHtml）
 *   - #/camera/:id 实时预览页（MSE 播放中枢转发的 fMP4，H.264）
 *   - 添加摄像头表单（ONVIF / RTSP / GB/T 28181）
 * 演示模式的假摄像头画面仍由 views-more.js 的 QJV.camera 负责，这里不碰。
 */
(function () {
  'use strict';

  var QJ = window.QJ;
  if (!QJ) return;
  var QJV = window.QJV = window.QJV || {};

  function ic(n, c) { return QJ.ic(n, c); }
  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (m) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[m];
    });
  }
  function live() { return QJ.live || {}; }
  function isLive() { return live().mode === 'live'; }
  function cams() { return live().cameras || []; }
  function camById(id) {
    var list = cams();
    for (var i = 0; i < list.length; i++) if (list[i].id === id) return list[i];
    return null;
  }
  function protoLabel(p) { return ({ onvif: 'ONVIF', rtsp: 'RTSP', gb28181: 'GB/T 28181' })[p] || String(p || ''); }

  var S = { proto: 'onvif', found: null, discovering: false, gb: undefined, saving: false, editing: null, stream: 'auto' };
  // channel：当前选中的视频通道（多路 NVR / 国标多通道），null 表示用摄像头默认通道
  var player = { stop: null, camId: null, channel: null, talk: null };

  function pad2(n) { return (n < 10 ? '0' : '') + n; }
  function fmtDateTime(ms) {
    var d = new Date(ms || 0);
    return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate()) + ' ' + pad2(d.getHours()) + ':' + pad2(d.getMinutes()) + ':' + pad2(d.getSeconds());
  }
  function fmtDuration(ms) {
    var sec = Math.max(0, Math.round((ms || 0) / 1000));
    var m = Math.floor(sec / 60), r = sec % 60;
    if (m >= 60) return Math.floor(m / 60) + ' 小时 ' + (m % 60) + ' 分';
    return m ? m + ' 分 ' + r + ' 秒' : r + ' 秒';
  }
  function fmtSize(bytes) {
    var b = bytes || 0;
    if (b >= 1048576) return (b / 1048576).toFixed(1) + ' MB';
    if (b >= 1024) return Math.round(b / 1024) + ' KB';
    return b + ' B';
  }
  function apiPath(p) { return QJ.apiUrl ? QJ.apiUrl(p) : p; }
  function talkUrl(id) {
    var proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    return proto + '//' + location.host + apiPath('/api/v1/cameras/' + encodeURIComponent(id) + '/talk');
  }

  /* ================================================================ 安防页卡片 */

  function cardHtml(c) {
    var on = !!c.online;
    var sub = c.resolution || protoLabel(c.protocol);
    return '<button class="cam-card lcam-card ' + (on ? '' : 'offline') + '" data-go="#/camera/' + encodeURIComponent(c.id) + '">'
      + '<span class="lcam-thumb">' + ic('device-cctv') + '</span>'
      + '<span class="cam-card-live"><i></i>' + (on ? 'LIVE' : '离线') + '</span>'
      + '<span class="cam-card-name">' + esc(c.name) + '</span>'
      + '<span class="cam-card-sub">' + esc(sub) + '</span></button>';
  }

  function emptyHtml() {
    if (live().simulated) {
      return '<div class="empty">' + ic('device-cctv') + '<b>模拟中枢不接入摄像头</b><span>用实时模式启动中枢后，可在这里添加 ONVIF / RTSP / GB28181 摄像头</span></div>';
    }
    return '<div class="empty lcam-empty">' + ic('device-cctv') + '<b>尚未接入摄像头</b><span>支持 ONVIF、RTSP 直连与 GB/T 28181 国标设备</span>'
      + '<button class="btn soft lcam-empty-btn" data-act="lcam-add">' + ic('plus') + '添加摄像头</button></div>';
  }

  /* ================================================================ 实时预览页 */

  // 与 QJV._.infoCard 同样的卡片样式，但每行都是只读文本（摄像头的房间在添加时设定，这里不挂“修改房间”动作）
  function infoCardHtml(rows) {
    return '<div class="info-card">' + rows.map(function (r) {
      return '<div class="info-row"><span>' + r[0] + '</span><b>' + r[1] + '</b></div>';
    }).join('') + '</div>';
  }

  function infoRows(c) {
    var rows = [['接入协议', esc(protoLabel(c.protocol))]];
    if (c.host) rows.push(['设备地址', esc(c.host) + (c.port ? ':' + esc(c.port) : '')]);
    if (c.gb_device_id) rows.push(['设备编码', '<span class="num">' + esc(c.gb_device_id) + '</span>']);
    rows.push(['所属房间', esc(c.room_name || '未分配房间')]);
    if (c.manufacturer || c.model) rows.push(['厂商 / 型号', esc([c.manufacturer, c.model].filter(Boolean).join(' '))]);
    if (c.firmware) rows.push(['固件版本', esc(c.firmware)]);
    if (c.codec) rows.push(['视频编码', esc(c.codec)]);
    if (c.resolution) rows.push(['分辨率', esc(c.resolution)]);
    if (c.fps) rows.push(['帧率', esc(c.fps) + ' fps']);
    if (c.bitrate_kbps) rows.push(['码率', esc(c.bitrate_kbps) + ' kbps']);
    if (c.transcoding) rows.push(['实时转码', 'ffmpeg · H.265 → H.264']);
    var plan = ({ off: '关闭', always: '全天录像', motion: '仅移动侦测' })[c.record_mode || (c.record ? 'always' : 'off')] || '关闭';
    var planBits = [plan];
    if (c.retention_days) planBits.push('保留 ' + esc(c.retention_days) + ' 天');
    if (c.max_storage_mb) planBits.push('上限 ' + esc(c.max_storage_mb) + ' MB');
    rows.push(['录像计划', esc(planBits.join(' · '))]);
    if (c.storage) rows.push(['存储用量', esc(fmtSize(c.storage.used_bytes || 0)) + ' · ' + esc(c.storage.segment_count || 0) + ' 段']);
    if (c.profiles && c.profiles.length) {
      var curP = null;
      for (var pi = 0; pi < c.profiles.length; pi++) if (c.profiles[pi].current) curP = c.profiles[pi];
      if (!curP && c.profile_token) for (var pj = 0; pj < c.profiles.length; pj++) if (c.profiles[pj].token === c.profile_token) curP = c.profiles[pj];
      if (curP) {
        var pmeta = [curP.encoding, curP.resolution || ((curP.width && curP.height) ? curP.width + '×' + curP.height : ''), curP.fps ? curP.fps + ' fps' : '', curP.bitrate_kbps ? curP.bitrate_kbps + ' kbps' : ''].filter(Boolean).join(' · ');
        rows.push(['当前码流', esc((curP.main ? '主码流' : '子码流') + (curP.name ? ' · ' + curP.name : '')) + (pmeta ? ' <small>' + esc(pmeta) + '</small>' : '')]);
      }
    }
    if (c.record) rows.push(['自动录像', '已开启 · 分段保存到中枢本地磁盘']);
    if (c.channels && c.channels.length) {
      rows.push(['视频通道', c.channels.map(function (ch) {
        return esc(ch.name || ch.id) + ' <small>' + (ch.online === false ? '离线' : '在线') + '</small>';
      }).join('<br>')]);
    }
    return rows;
  }

  function view(id) {
    var c = camById(id);
    var nav = '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">摄像头</span><span class="nav-right"></span></div>';
    if (!c) {
      return nav + '<div class="empty">' + ic('device-cctv') + '<b>没有找到这个摄像头</b><span>它可能已被移除</span></div>';
    }
    var on = !!c.online;
    var proto = protoLabel(c.protocol);
    var chs = c.channels || [];
    var curCh = player.camId === id ? (player.channel || null) : null;
    if (!curCh && chs.length) curCh = chs[0].id;
    var html = '<div class="cam-page"><div class="cam-stage lcam-stage' + (on ? '' : ' offline') + '" id="lcam-stage">'
      + '<video id="lcam-video" class="lcam-video" muted playsinline autoplay></video>'
      + '<img id="lcam-poster" class="lcam-video" alt="摄像头抓图" hidden>'
      + '<div class="lcam-msg" id="lcam-msg">' + ic(on ? 'player-play' : 'video-off') + '<span>' + esc(on ? '正在打开实时画面…' : (c.last_error || '设备离线')) + '</span></div>'
      + '<div class="cam-top"><button class="cam-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="cam-live"><i></i>LIVE<em>' + esc(proto) + '</em></span></div>'
      + '<div class="cam-bottom"><div><div class="cam-title">' + esc(c.name) + '</div><div class="cam-sub">' + ic('clock') + ' ' + esc(c.resolution || proto) + '</div></div><span class="cam-net">' + ic(on ? 'wifi' : 'wifi-off') + (on ? '局域网直连' : '离线') + '</span></div></div>'
      + '<div class="cam-body">';
    if (!on) {
      html += '<div class="lcam-offline">' + ic('alert-triangle') + '<div><b>摄像头当前离线</b><span>' + esc(c.last_error || '无法连接设备') + '</span></div></div>';
    }
    html += '<div class="cam-head"><div class="icon-tile lcam-tile">' + ic('device-cctv') + '</div><div class="cam-head-main"><div class="cam-name">' + esc(c.name) + '</div><div class="cam-meta">' + esc([proto, c.manufacturer, c.model].filter(Boolean).join(' · ')) + '</div></div>'
      + (on ? '<span class="live-pill"><i></i>在线</span>' : '<span class="offline-tag">离线</span>') + '</div>'
      + '<div class="cam-actions lcam-acts">'
      + '<button class="cam-act" data-act="lcam-shot" data-id="' + esc(c.id) + '">' + ic('screenshot') + '抓图</button>'
      + '<button class="cam-act" data-act="lcam-edit" data-id="' + esc(c.id) + '">' + ic('edit') + '编辑</button>'
      + (on ? '<button class="cam-act lcam-rec' + (c.recording ? ' on' : '') + '" data-act="lcam-rec" data-id="' + esc(c.id) + '">' + ic(c.recording ? 'player-stop' : 'player-record') + (c.recording ? '停止录像' : '开始录像') + '</button>' : '')
      + '<button class="cam-act" data-act="lcam-retry" data-id="' + esc(c.id) + '">' + ic('refresh') + '重连</button>'
      + '<button class="cam-act" data-act="lcam-refresh" data-id="' + esc(c.id) + '">' + ic('radar') + '重新探测</button>'
      + '<button class="cam-act" data-act="lcam-del" data-id="' + esc(c.id) + '">' + ic('unlink') + '移除</button>'
      + '</div>';
    if (chs.length > 1) {
      html += '<div class="ctrl-card lcam-chans"><div class="ctrl-head"><div class="ctrl-title">' + ic('devices') + '视频通道</div><div class="ctrl-val">' + chs.length + ' 路</div></div>'
        + '<div class="lcam-chan-list">' + chs.map(function (ch) {
          return '<button class="lcam-chan' + (ch.id === curCh ? ' active' : '') + (ch.online === false ? ' off' : '') + '" data-act="lcam-ch" data-id="' + esc(c.id) + '" data-ch="' + esc(ch.id) + '">'
            + '<i></i>' + esc(ch.name || ch.id) + '</button>';
        }).join('') + '</div><div class="lcam-hint">' + ic('info-circle') + '<span>多路设备按通道分别拉流：切换通道会重新打开实时画面，录像也按通道保存。</span></div></div>';
    }
    if (c.ptz) {
      html += '<div class="ctrl-card ptz-card"><div class="ptz-pad">'
        + '<span></span><button class="ptz-btn" data-act="lcam-ptz" data-id="' + esc(c.id) + '" data-dir="up" aria-label="上">' + ic('arrow-up') + '</button><span></span>'
        + '<button class="ptz-btn" data-act="lcam-ptz" data-id="' + esc(c.id) + '" data-dir="left" aria-label="左">' + ic('arrow-left') + '</button>'
        + '<button class="ptz-btn home" data-act="lcam-ptz" data-id="' + esc(c.id) + '" data-dir="home" aria-label="复位">' + ic('home') + '</button>'
        + '<button class="ptz-btn" data-act="lcam-ptz" data-id="' + esc(c.id) + '" data-dir="right" aria-label="右">' + ic('arrow-right') + '</button>'
        + '<button class="ptz-btn" data-act="lcam-ptz" data-id="' + esc(c.id) + '" data-dir="zoom_in" aria-label="放大">' + ic('plus') + '</button>'
        + '<button class="ptz-btn" data-act="lcam-ptz" data-id="' + esc(c.id) + '" data-dir="down" aria-label="下">' + ic('arrow-down') + '</button>'
        + '<button class="ptz-btn" data-act="lcam-ptz" data-id="' + esc(c.id) + '" data-dir="zoom_out" aria-label="缩小">' + ic('minus') + '</button></div>'
        + '<div class="ptz-info"><b>云台控制</b><span>ONVIF 云台：方向键转动镜头，松开后自动停止；+ / − 调整变倍，小房子复位。</span></div></div>';
    }
    if (c.ptz && c.presets) {
      html += '<div class="ctrl-card lcam-presets"><div class="ctrl-head"><div class="ctrl-title">' + ic('photo') + '预置位</div><div class="ctrl-val" id="lcam-preset-count">…</div></div>'
        + '<div class="lcam-preset-list" id="lcam-preset-list"><div class="lcam-empty-line">正在读取预置位…</div></div>'
        + '<div class="lcam-preset-add"><input id="lcam-preset-name" type="text" maxlength="24" autocomplete="off" placeholder="预置位名称（可选）" aria-label="预置位名称">'
        + '<button class="btn soft lcam-preset-save" data-act="lcam-preset-save" data-id="' + esc(c.id) + '">' + ic('plus') + '存为预置位</button></div>'
        + '<div class="lcam-hint">' + ic('info-circle') + '<span>先把镜头转到想看的位置，再「存为预置位」；之后点「转到」即可让摄像头回到这个视角（ONVIF Preset）。</span></div></div>';
    }
    if (c.talk) {
      html += '<div class="ctrl-card lcam-talk"><div class="ctrl-head"><div class="ctrl-title">' + ic('microphone') + '语音对讲</div><div class="ctrl-val" id="lcam-talk-state">未开始</div></div>'
        + '<div class="lcam-talk-row"><button class="lcam-ptt" id="lcam-ptt" data-act="lcam-talk" data-id="' + esc(c.id) + '">' + ic('microphone') + '<span>按住说话</span></button>'
        + '<span class="lcam-talk-hint">按住按钮，把麦克风声音编码为 G.711 μ-law（8 kHz）经 RTSP 回传通道送到摄像头扬声器；松开即停。</span></div></div>';
    }
    html += '<div class="ctrl-card lcam-recs"><div class="ctrl-head"><div class="ctrl-title">' + ic('movie') + '录像回放</div><div class="ctrl-val" id="lcam-rec-count">…</div></div>'
      + '<div class="lcam-rec-list" id="lcam-rec-list"><div class="lcam-empty-line">正在读取录像…</div></div>'
      + '<div class="lcam-hint">' + ic('info-circle') + '<span>录像只存在这台中枢的本地磁盘（每段约 60 秒，fMP4 封装，可直接在浏览器回放或下载）；没有开启录像时不会上传任何画面到云端。</span></div></div>';
    html += '<div class="ctrl-card"><div class="ctrl-head"><div class="ctrl-title">' + ic('video') + '实时预览</div><div class="ctrl-val">' + (on ? 'H.264 · fMP4 转发' : '离线') + '</div></div>'
      + '<div class="lcam-hint">' + ic('info-circle') + '<span>' + (c.protocol === 'gb28181'
        ? '国标设备通过 SIP 注册后，由中枢向设备点播并把 H.264 流转封装为 fMP4 交给浏览器播放。'
        : '中枢从摄像头拉取 H.264 码流，转封装为 fMP4 后经局域网直接送到当前页面，不经云端。') + '</span></div></div>';
    html += infoCardHtml(infoRows(c));
    html += '</div></div>';
    return html;
  }

  /* ---------------- MSE 播放 ---------------- */

  function msg(text, icon) {
    var m = document.getElementById('lcam-msg');
    if (!m) return;
    if (!text) { m.style.display = 'none'; return; }
    m.style.display = 'flex';
    m.innerHTML = ic(icon || 'info-circle') + '<span>' + esc(text) + '</span>';
  }

  function sniffCodec(u8) {
    // 在 fMP4 的初始化段里找 avcC box：version(1) profile(1) compat(1) level(1)
    if (!u8 || u8.length < 12) return null;
    for (var i = 4; i < u8.length - 8; i++) {
      if (u8[i] === 0x61 && u8[i + 1] === 0x76 && u8[i + 2] === 0x63 && u8[i + 3] === 0x43) {
        var hex = function (n) { return (n < 16 ? '0' : '') + n.toString(16); };
        return 'avc1.' + hex(u8[i + 5]) + hex(u8[i + 6]) + hex(u8[i + 7]);
      }
    }
    return null;
  }

  function showPoster(c) {
    var img = document.getElementById('lcam-poster');
    if (!img || !c || !c.snapshot) return;
    img.onload = function () { img.hidden = false; };
    img.onerror = function () { img.hidden = true; };
    img.src = apiPath('/api/v1/cameras/' + encodeURIComponent(c.id) + '/snapshot?t=' + Date.now());
  }

  function stop() {
    stopTalk();
    if (player.stop) { try { player.stop(); } catch (e) { /* noop */ } }
    player.stop = null;
    player.camId = null;
    player.channel = null;
  }

  // keepChannel=true 时沿用当前选中的视频通道（切换通道 / 重连）；否则回到摄像头默认通道
  function open(id, keepChannel) {
    var ch = keepChannel ? player.channel : null;
    stop();
    var c = camById(id);
    if (!c) return;
    player.camId = id;
    player.channel = ch;
    loadPresets(id);
    loadRecordings(id);
    if (!c.online) { msg(c.last_error || '设备离线', 'video-off'); return; }
    var video = document.getElementById('lcam-video');
    if (!video) return;
    if (!window.MediaSource || !window.fetch) {
      msg('当前浏览器不支持 MSE 实时播放，可点「抓图」查看画面', 'alert-triangle');
      showPoster(c);
      return;
    }
    var stopped = false, reader = null, queue = [], sb = null, ms = null, objUrl = null, ctrl = null;
    try { ctrl = new AbortController(); } catch (e) { ctrl = null; }

    function cleanup() {
      stopped = true;
      try { if (ctrl) ctrl.abort(); } catch (e) { /* noop */ }
      try { if (reader) reader.cancel(); } catch (e) { /* noop */ }
      try { if (objUrl) URL.revokeObjectURL(objUrl); } catch (e) { /* noop */ }
      try { video.removeAttribute('src'); video.load(); } catch (e) { /* noop */ }
    }
    player.stop = cleanup;

    function fail(text) {
      if (stopped) return;
      msg(text, 'alert-triangle');
      showPoster(c);
    }

    function pump() {
      if (stopped || !sb || sb.updating || !queue.length || !ms || ms.readyState !== 'open') return;
      try { sb.appendBuffer(queue.shift()); } catch (e) { fail('解码缓冲失败：' + (e && e.message ? e.message : e)); }
    }

    function onUpdate() {
      pump();
      if (!sb || sb.updating || queue.length) return;
      try {
        var b = video.buffered;
        if (!b.length) return;
        var start = b.start(0), end = b.end(b.length - 1);
        // 追到直播边缘，避免延迟越积越大
        if (video.currentTime < start || end - video.currentTime > 1.2) video.currentTime = Math.max(start, end - 0.25);
        if (end - start > 25) sb.remove(start, end - 15);
      } catch (e) { /* noop */ }
    }

    function readLoop() {
      reader.read().then(function (r) {
        if (stopped) return;
        if (r.done) { msg('实时流已结束', 'video-off'); return; }
        queue.push(r.value);
        pump();
        readLoop();
      }, function (err) {
        if (stopped) return;
        if (err && err.name === 'AbortError') return;
        fail('实时流中断：' + ((err && err.message) || err));
      });
    }

    fetch(liveUrl(id, ch), { signal: ctrl ? ctrl.signal : undefined, cache: 'no-store' }).then(function (res) {
      if (!res.ok) {
        return res.json().catch(function () { return {}; }).then(function (b) { throw new Error((b && b.message) || ('HTTP ' + res.status)); });
      }
      if (!res.body || !res.body.getReader) throw new Error('浏览器不支持流式读取');
      reader = res.body.getReader();
      return reader.read();
    }).then(function (first) {
      if (stopped) return;
      if (!first || first.done) throw new Error('实时流已结束');
      var codec = sniffCodec(first.value);
      var mime = codec ? 'video/mp4; codecs="' + codec + '"' : '';
      if (!mime || !window.MediaSource.isTypeSupported(mime)) mime = 'video/mp4; codecs="avc1.42E01E"';
      if (!window.MediaSource.isTypeSupported(mime)) throw new Error('当前浏览器不支持 H.264 fMP4 播放');
      ms = new MediaSource();
      objUrl = URL.createObjectURL(ms);
      ms.addEventListener('sourceopen', function () {
        if (stopped) return;
        try { sb = ms.addSourceBuffer(mime); } catch (e) { fail('无法创建解码器：' + (e && e.message ? e.message : e)); return; }
        sb.addEventListener('updateend', onUpdate);
        queue.push(first.value);
        pump();
        readLoop();
      });
      video.addEventListener('playing', function () { msg(''); }, { once: true });
      video.addEventListener('error', function () { fail('浏览器解码失败，可尝试「重连」或改用抓图'); }, { once: true });
      video.src = objUrl;
      var p = video.play();
      if (p && p.catch) p.catch(function () { /* 自动播放被拦截时保留首帧，用户点重连即可 */ });
    }).catch(function (err) {
      if (stopped) return;
      if (err && err.name === 'AbortError') return;
      fail((err && err.message) || String(err));
    });
  }

  // notify 驱动的重绘：同一台摄像头正在播放时不要重建 DOM，否则流会被打断
  function keepView(id) {
    return !!(player.camId && player.camId === id && document.getElementById('lcam-video'));
  }

  function shot(id) {
    var c = camById(id);
    var name = ((c && c.name) || 'camera') + '-' + new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14) + '.jpg';
    return fetch(apiPath('/api/v1/cameras/' + encodeURIComponent(id) + '/snapshot?t=' + Date.now()), { cache: 'no-store' }).then(function (res) {
      if (!res.ok) return res.json().catch(function () { return {}; }).then(function (b) { throw new Error((b && b.message) || ('HTTP ' + res.status)); });
      return res.blob();
    }).then(function (blob) {
      var url = URL.createObjectURL(blob);
      var a = document.createElement('a');
      a.href = url; a.download = name;
      document.body.appendChild(a); a.click(); document.body.removeChild(a);
      setTimeout(function () { URL.revokeObjectURL(url); }, 4000);
      return { ok: true };
    }).catch(function (err) { return { ok: false, message: String((err && err.message) || err) }; });
  }

  /* ---------------- 通道 / 预置位 / 录像 / 对讲 ---------------- */

  function liveUrl(id, ch) {
    return apiPath('/api/v1/cameras/' + encodeURIComponent(id) + '/live' + (ch ? '?channel=' + encodeURIComponent(ch) : ''));
  }

  function currentChannel() { return player.channel || null; }

  // 切换视频通道：保留选中态，重新打开实时流（stop 会清空 channel，所以先记下来）
  function switchChannel(id, ch) {
    if (!camById(id)) return;
    var same = player.camId === id;
    var next = ch || null;
    player.channel = next;
    Array.prototype.slice.call(document.querySelectorAll('.lcam-chan')).forEach(function (b) {
      b.classList.toggle('active', b.getAttribute('data-ch') === next);
    });
    if (same) open(id, true);
  }

  /* ---- 预置位 ---- */

  function renderPresets(id, res) {
    var box = document.getElementById('lcam-preset-list');
    if (!box) return;
    var cnt = document.getElementById('lcam-preset-count');
    if (!res || !res.ok) {
      box.innerHTML = '<div class="lcam-empty-line">读取预置位失败：' + esc((res && res.message) || '未知错误') + '</div>';
      if (cnt) cnt.textContent = '—';
      return;
    }
    var list = res.list || [];
    if (cnt) cnt.textContent = list.length ? list.length + ' 个' : '暂无';
    if (!list.length) {
      box.innerHTML = '<div class="lcam-empty-line">还没有预置位：把镜头转到想要的角度，再点下方「存为预置位」。</div>';
      return;
    }
    box.innerHTML = list.map(function (p) {
      return '<div class="lcam-preset"><span class="lcam-preset-name">' + ic('photo') + '<b>' + esc(p.name || p.token) + '</b><small class="num">' + esc(p.token) + '</small></span>'
        + '<button class="lcam-preset-btn go" data-act="lcam-preset-goto" data-id="' + esc(id) + '" data-token="' + esc(p.token) + '">' + ic('player-play') + '转到</button>'
        + '<button class="lcam-preset-btn del" data-act="lcam-preset-del" data-id="' + esc(id) + '" data-token="' + esc(p.token) + '" aria-label="删除预置位 ' + esc(p.name || p.token) + '">' + ic('circle-x') + '</button></div>';
    }).join('');
  }

  function loadPresets(id) {
    var c = camById(id);
    if (!c || !c.presets || !live().cameraPresets) return;
    live().cameraPresets(id).then(function (res) {
      if (player.camId !== id) return;
      renderPresets(id, res);
    });
  }

  /* ---- 录像 ---- */

  function renderRecordings(id, res) {
    var box = document.getElementById('lcam-rec-list');
    if (!box) return;
    var cnt = document.getElementById('lcam-rec-count');
    if (!res || !res.ok) {
      box.innerHTML = '<div class="lcam-empty-line">读取录像失败：' + esc((res && res.message) || '未知错误') + '</div>';
      if (cnt) cnt.textContent = '—';
      return;
    }
    var list = (res.list || []).slice().sort(function (a, b) { return (b.started_at || 0) - (a.started_at || 0); });
    if (cnt) cnt.textContent = list.length ? list.length + ' 段' : '暂无';
    if (!list.length) {
      box.innerHTML = '<div class="lcam-empty-line">还没有录像。点上方「开始录像」，中枢会把 H.264 码流直接封装成 fMP4，每 60 秒切成一段存到本机。</div>';
      return;
    }
    var c = camById(id);
    var chName = {};
    ((c && c.channels) || []).forEach(function (ch) { chName[ch.id] = ch.name || ch.id; });
    box.innerHTML = list.map(function (seg) {
      var ongoing = !seg.ended_at || seg.ended_at < seg.started_at;
      var chLabel = seg.channel ? ' · ' + esc(chName[seg.channel] || ('通道 ' + seg.channel)) : '';
      return '<button class="lcam-seg" data-act="lcam-seg" data-id="' + esc(id) + '" data-seg="' + esc(seg.id) + '">'
        + '<span class="lcam-seg-ic">' + ic('movie') + '</span>'
        + '<span class="lcam-seg-main"><b>' + esc(fmtDateTime(seg.started_at)) + chLabel + '</b>'
        + '<span>' + (ongoing ? '录制中…' : fmtDuration(seg.duration_ms)) + ' · ' + fmtSize(seg.size_bytes) + (seg.width && seg.height ? ' · ' + seg.width + '×' + seg.height : '') + '</span></span>'
        + '<span class="lcam-seg-play">' + ic('player-play') + '</span></button>';
    }).join('');
  }

  function loadRecordings(id) {
    var box = document.getElementById('lcam-rec-list');
    if (!box || !live().cameraRecordings) return;
    box.innerHTML = '<div class="lcam-empty-line">正在读取录像…</div>';
    live().cameraRecordings(id).then(function (res) {
      if (player.camId !== id) return;
      renderRecordings(id, res);
    });
  }

  // 录像开关成功后更新按钮本身（播放中的页面不会因 notify 重绘，所以要直接改 DOM）
  function markRecording(id, on) {
    var c = camById(id);
    if (c) c.recording = !!on;
    Array.prototype.slice.call(document.querySelectorAll('.cam-act.lcam-rec')).forEach(function (b) {
      if (b.getAttribute('data-id') !== id) return;
      b.classList.toggle('on', !!on);
      b.innerHTML = ic(on ? 'player-stop' : 'player-record') + (on ? '停止录像' : '开始录像');
    });
  }

  /* ---- 语音对讲：麦克风 → 8 kHz PCM → G.711 μ-law → WS → 中枢 → RTSP 回传通道 ---- */

  function linearToUlaw(sample) {
    var sign = sample < 0 ? 0x80 : 0;
    var mag = sample < 0 ? -sample : sample;
    if (mag > 32635) mag = 32635;
    mag += 0x84;
    var exp = 7;
    for (var mask = 0x4000; (mag & mask) === 0 && exp > 0; mask >>= 1) exp--;
    var mant = (mag >> (exp + 3)) & 0x0F;
    return (~(sign | (exp << 4) | mant)) & 0xFF;
  }

  // 流式线性插值重采样：把任意采样率的输入降到 8 kHz，跨缓冲区保持相位连续
  function resamplePush(t, input) {
    var out = [];
    var ratio = t.ctx.sampleRate / 8000;
    var n = input.length;
    if (!n) return out;
    while (t.pos < n) {
      var idx = Math.floor(t.pos), f = t.pos - idx;
      var a = idx > 0 ? input[idx - 1] : (t.last != null ? t.last : input[0]);
      var b = input[Math.min(idx, n - 1)];
      out.push(a + (b - a) * f);
      t.pos += ratio;
    }
    t.pos -= n;
    t.last = input[n - 1];
    return out;
  }

  function setTalkState(text, cls) {
    var el = document.getElementById('lcam-talk-state');
    if (el) { el.textContent = text; el.className = 'ctrl-val' + (cls ? ' ' + cls : ''); }
    var b = document.getElementById('lcam-ptt');
    if (b) b.classList.toggle('on', cls === 'on');
  }

  function stopTalk() {
    var t = player.talk;
    if (!t) return;
    player.talk = null;
    try { if (t.node) { t.node.onaudioprocess = null; t.node.disconnect(); } } catch (e) { /* noop */ }
    try { if (t.src) t.src.disconnect(); } catch (e) { /* noop */ }
    try { if (t.gain) t.gain.disconnect(); } catch (e) { /* noop */ }
    try { if (t.stream) t.stream.getTracks().forEach(function (k) { k.stop(); }); } catch (e) { /* noop */ }
    try { if (t.ctx && t.ctx.state !== 'closed' && t.ctx.close) t.ctx.close(); } catch (e) { /* noop */ }
    try { if (t.ws && t.ws.readyState <= 1) t.ws.close(); } catch (e) { /* noop */ }
  }

  function startTalk(id) {
    if (player.talk) return;
    var c = camById(id);
    if (!c || !c.talk) return;
    var AC = window.AudioContext || window.webkitAudioContext;
    if (!AC || !window.WebSocket) { setTalkState('浏览器不支持对讲', 'err'); return; }
    if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) { setTalkState('需要 HTTPS 或 localhost 才能使用麦克风', 'err'); return; }
    var t = { ws: null, ctx: null, stream: null, src: null, node: null, gain: null, pending: [], pos: 0, last: null, frames: 0 };
    player.talk = t;
    setTalkState('正在打开麦克风…', '');
    navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true }, video: false }).then(function (stream) {
      if (player.talk !== t) { stream.getTracks().forEach(function (k) { k.stop(); }); return; }
      t.stream = stream;
      var ws;
      try { ws = new WebSocket(talkUrl(id)); } catch (e) { stopTalk(); setTalkState('无法连接对讲通道', 'err'); return; }
      ws.binaryType = 'arraybuffer';
      t.ws = ws;
      ws.onopen = function () {
        if (player.talk !== t) return;
        try {
          var ctx = new AC();
          t.ctx = ctx;
          t.src = ctx.createMediaStreamSource(stream);
          var node = ctx.createScriptProcessor(4096, 1, 1);
          t.node = node;
          var gain = ctx.createGain();
          gain.gain.value = 0; // 只为驱动 ScriptProcessor，不把麦克风回放到本机扬声器
          t.gain = gain;
          node.onaudioprocess = function (ev) {
            if (player.talk !== t || !t.ws || t.ws.readyState !== 1) return;
            var input = ev.inputBuffer.getChannelData(0);
            var res = resamplePush(t, input);
            for (var i = 0; i < res.length; i++) {
              var smp = Math.max(-1, Math.min(1, res[i]));
              t.pending.push(linearToUlaw(smp < 0 ? smp * 32768 : smp * 32767));
            }
            // 每帧 160 字节 = 20 ms @ 8 kHz
            while (t.pending.length >= 160) {
              var chunk = new Uint8Array(t.pending.splice(0, 160));
              try { t.ws.send(chunk); t.frames++; } catch (e) { break; }
            }
          };
          t.src.connect(node); node.connect(gain); gain.connect(ctx.destination);
          if (ctx.state === 'suspended' && ctx.resume) ctx.resume();
          setTalkState('对讲中 · 松开结束', 'on');
        } catch (e) {
          stopTalk();
          setTalkState('无法启动音频采集：' + ((e && e.message) || e), 'err');
        }
      };
      ws.onmessage = function (ev) {
        if (typeof ev.data !== 'string') return;
        var m;
        try { m = JSON.parse(ev.data); } catch (e) { return; }
        if (!m || m.type !== 'talk') return;
        if (m.state === 'active') setTalkState('对讲中 · 已发送 ' + (m.frames || 0) + ' 帧', 'on');
        else if (m.state === 'closed') { var f = m.frames || t.frames; stopTalk(); setTalkState('对讲结束 · 共发送 ' + f + ' 帧', ''); }
        else if (m.state === 'error') { var em = m.error || '对讲中断'; stopTalk(); setTalkState('对讲中断：' + em, 'err'); }
      };
      ws.onerror = function () { if (player.talk !== t) return; stopTalk(); setTalkState('对讲连接失败', 'err'); };
      ws.onclose = function () { if (player.talk !== t) return; stopTalk(); setTalkState('对讲连接已断开', 'err'); };
    }, function (err) {
      if (player.talk === t) player.talk = null;
      setTalkState('麦克风不可用：' + ((err && err.message) || err), 'err');
    });
  }

  // 松开按钮：先停采集与连接，再把状态复位（stopTalk 会清掉 player.talk，之后的 onclose 不再改文案）
  function releaseTalk() {
    var t = player.talk;
    if (!t) return;
    var f = t.frames || 0;
    stopTalk();
    if (f > 0) setTalkState('对讲结束 · 共发送 ' + f + ' 帧', '');
    else setTalkState('已松开 · 未发送语音', '');
  }

  // 按住说话：pointerdown 开始，松开 / 取消 / 失焦都停止（事件挂在 document 上，页面重绘后依然有效）
  document.addEventListener('pointerdown', function (e) {
    var b = e.target && e.target.closest ? e.target.closest('[data-act="lcam-talk"]') : null;
    if (!b) return;
    e.preventDefault();
    startTalk(b.getAttribute('data-id'));
  });
  ['pointerup', 'pointercancel'].forEach(function (evt) {
    document.addEventListener(evt, function () { if (player.talk) releaseTalk(); });
  });
  window.addEventListener('blur', function () { if (player.talk) releaseTalk(); });
  document.addEventListener('contextmenu', function (e) {
    if (e.target && e.target.closest && e.target.closest('[data-act="lcam-talk"]')) e.preventDefault();
  });

  /* ================================================================ 摄像头表单（添加 / 编辑） */

  var CAMERA_NAMES = ['门口摄像头', '客厅摄像头', '玄关摄像头', '阳台摄像头', '厨房摄像头', '餐厅摄像头', '卧室摄像头', '书房摄像头', '车库摄像头', '后院摄像头'];
  var PROTOS = [
    { id: 'onvif', name: 'ONVIF', desc: '局域网发现 · 云台 · 多码流', icon: 'radar' },
    { id: 'rtsp', name: 'RTSP 直连', desc: '已知取流地址 · 通用兼容', icon: 'link' },
    { id: 'gb28181', name: '国标 GB/T 28181', desc: 'SIP 注册 · 跨网段 / NVR', icon: 'server-2' }
  ];

  function field(id, label, opts) {
    opts = opts || {};
    return '<div class="field lcam-field" data-field="' + id + '"><label for="' + id + '">' + label + (opts.opt ? '<em class="lcam-opt">可选</em>' : '') + '</label>'
      + '<input id="' + id + '" type="' + (opts.type || 'text') + '" autocomplete="off"'
      + (opts.maxlength ? ' maxlength="' + opts.maxlength + '"' : '')
      + (opts.inputmode ? ' inputmode="' + opts.inputmode + '"' : '')
      + (opts.value ? ' value="' + esc(opts.value) + '"' : '')
      + (opts.placeholder ? ' placeholder="' + esc(opts.placeholder) + '"' : '')
      + (opts.aria ? ' aria-label="' + esc(opts.aria) + '"' : '') + '>'
      + (opts.hint ? '<div class="lcam-fhint">' + opts.hint + '</div>' : '') + '</div>';
  }

  function secHead(no, title, sub) {
    return '<div class="lcam-sec-h"><span class="lcam-sec-n">' + no + '</span><div><b>' + title + '</b>' + (sub ? '<small>' + sub + '</small>' : '') + '</div></div>';
  }

  function switchRow(id, label, desc, checked) {
    return '<label class="lcam-switch-row" for="' + id + '"><span class="lcam-switch-tx"><b>' + label + '</b><small>' + desc + '</small></span>'
      + '<span class="lcam-switch"><input id="' + id + '" type="checkbox"' + (checked ? ' checked' : '') + '><i></i></span></label>';
  }

  function gbHintHtml() {
    if (S.gb === undefined) return '正在读取中枢的国标平台参数…';
    if (S.gb === null) {
      return '首次添加国标设备：保存后中枢会在本机启动 SIP 服务（UDP 5060）。平台编码 = 域编码 + 2000000001，域编码默认取设备编码前 10 位。'
        + '<br>把摄像头的 SIP 服务器指向中枢的局域网 IP、端口 5060，再照上面的平台编码 / 域编码填写设备端国标配置。';
    }
    var g = S.gb;
    return '中枢 SIP 平台（UDP）：<b>' + esc(g.local_ip) + ' : ' + esc(g.port) + '</b><br>平台编码 <b>' + esc(g.platform_id) + '</b> · 域编码 <b>' + esc(g.domain) + '</b><br>'
      + '已注册设备：' + (g.registered && g.registered.length ? g.registered.map(esc).join('、') : '暂无')
      + '<br>请把摄像头的 SIP 服务器指向以上地址，设备编码填下方 20 位编码。';
  }

  function nameField() {
    return '<div class="field lcam-field" data-field="lcam-name"><label for="lcam-name">名称</label><select id="lcam-name">'
      + '<option value="">请选择摄像头名称…</option>'
      + CAMERA_NAMES.map(function (n) { return '<option value="' + esc(n) + '">' + esc(n) + '</option>'; }).join('')
      + '<option value="__custom">自定义名称…</option></select>'
      + '<input id="lcam-name-custom" class="lcam-custom" type="text" maxlength="32" placeholder="输入摄像头名称" hidden></div>';
  }

  function roomField() {
    var list = typeof QJ.roomChoices === 'function' ? QJ.roomChoices() : (QJ.ROOMS || []);
    return '<div class="field lcam-field" data-field="lcam-room"><label for="lcam-room">所属房间<em class="lcam-opt">可选</em></label><select id="lcam-room">'
      + '<option value="">不指定（未分配房间）</option>'
      + list.filter(function (r) { return r && r.name && r.name !== '未分配房间'; }).map(function (r) { return '<option value="' + esc(r.name) + '">' + esc(r.name) + '</option>'; }).join('')
      + '<option value="__custom">自定义房间…</option></select>'
      + '<input id="lcam-room-custom" class="lcam-custom" type="text" maxlength="32" placeholder="输入房间名称" hidden></div>';
  }

  function selectedValue(id) {
    var v = val(id);
    if (v === '__custom') return val(id + '-custom');
    return v;
  }

  function protoCards() {
    var p = S.proto;
    return '<div class="lcam-protos" role="radiogroup" aria-label="接入协议">' + PROTOS.map(function (x) {
      var on = p === x.id;
      return '<button type="button" class="lcam-proto-card' + (on ? ' active' : '') + '" role="radio" aria-checked="' + (on ? 'true' : 'false') + '" data-act="lcam-proto" data-proto="' + x.id + '">'
        + '<span class="lcam-proto-ic">' + ic(x.icon) + '</span>'
        + '<span class="lcam-proto-tx"><b>' + x.name + '</b><small>' + x.desc + '</small></span>'
        + '<span class="lcam-proto-ck">' + ic(on ? 'circle-check' : 'chevron-right') + '</span></button>';
    }).join('') + '</div>';
  }

  // 码流选择：自动（最低分辨率 H.264）/ 主码流 / 子码流；编辑已有摄像头时列出设备返回的 ONVIF profiles
  function streamOptions() {
    var c = S.editing;
    var profiles = (c && c.profiles) || [];
    var opts = [{ v: 'auto', t: '自动（最低分辨率 H.264）', d: '推荐：由中枢挑选分辨率最低的 H.264 码流，延迟低、省带宽' }];
    if (profiles.length) {
      profiles.forEach(function (pr) {
        var meta = [pr.encoding, pr.resolution || ((pr.width && pr.height) ? pr.width + '×' + pr.height : ''), pr.fps ? pr.fps + ' fps' : '', pr.bitrate_kbps ? pr.bitrate_kbps + ' kbps' : ''].filter(Boolean).join(' · ');
        opts.push({ v: pr.token, t: (pr.main ? '主码流' : '子码流') + (pr.name ? ' · ' + pr.name : ''), d: meta || pr.token, badge: pr.current ? '当前使用' : '' });
      });
      var tok = c && c.profile_token;
      if (tok && !opts.some(function (o) { return o.v === tok; })) opts.push({ v: tok, t: '保持当前码流', d: tok, badge: '当前配置' });
    } else {
      opts.push({ v: 'main', t: '主码流', d: '分辨率最高的 H.264 码流，画面最清晰、占用带宽更大' });
      opts.push({ v: 'sub', t: '子码流', d: '分辨率较低的 H.264 码流，更流畅、省带宽' });
    }
    var cur = S.stream || 'auto';
    if (!opts.some(function (o) { return o.v === cur; })) cur = 'auto';
    return opts.map(function (o) {
      var on = o.v === cur;
      return '<label class="lcam-stream-opt' + (on ? ' active' : '') + '"><input type="radio" name="lcam-stream" value="' + esc(o.v) + '"' + (on ? ' checked' : '') + '>'
        + '<span class="lcam-stream-radio"></span><span class="lcam-stream-tx"><b>' + esc(o.t) + (o.badge ? '<em class="lcam-badge">' + o.badge + '</em>' : '') + '</b><small>' + esc(o.d) + '</small></span></label>';
    }).join('');
  }

  function foundHtml() {
    if (S.discovering) {
      return '<div class="lcam-found is-loading"><div class="lcam-found-h"><span class="lcam-spin dark"></span><b>正在搜索局域网 ONVIF 设备…</b></div><div class="lcam-found-skel"></div><div class="lcam-found-skel"></div></div>';
    }
    if (!S.found) return '';
    if (!S.found.length) {
      return '<div class="lcam-found is-empty"><div class="lcam-found-h">' + ic('radar') + '<b>没有发现设备</b></div>'
        + '<p>请确认摄像头与中枢在同一网段、已开启 ONVIF，或手动填写主机地址与端口后保存。</p></div>';
    }
    return '<div class="lcam-found"><div class="lcam-found-h">' + ic('circle-check') + '<b>发现 ' + S.found.length + ' 台设备</b><small>点击整行填入</small></div>'
      + S.found.map(function (d) {
        var meta = [d.xaddr, d.types].filter(Boolean).join(' · ');
        return '<button type="button" class="lcam-found-item" data-act="lcam-pick" data-ip="' + esc(d.ip) + '" data-xaddr="' + esc(d.xaddr || '') + '">'
          + '<span class="lcam-found-ic">' + ic('device-cctv') + '</span>'
          + '<span class="lcam-found-tx"><b class="num">' + esc(d.ip) + '</b><small>' + esc(meta || 'ONVIF 设备') + '</small></span>'
          + '<span class="lcam-found-go">填入' + ic('chevron-right') + '</span></button>';
      }).join('') + '</div>';
  }

  function advHtml(inner, title, sub) {
    return '<details class="lcam-adv"><summary><span class="lcam-adv-ic">' + ic('adjustments') + '</span><span class="lcam-adv-tx"><b>' + title + '</b><small>' + sub + '</small></span>' + ic('chevron-down', 'lcam-adv-chev') + '</summary>'
      + '<div class="lcam-adv-body">' + inner + '</div></details>';
  }

  function recordRow() {
    var c = S.editing || {};
    var mode = c.record_mode || (c.record ? 'always' : 'off');
    return switchRow('lcam-record', '开启录像', '实时流分段保存到中枢本地磁盘（约 60 秒一段，MP4）；移动侦测事件会自动抓图并标记事件片段', !!(S.editing && S.editing.record))
      + '<div class="field lcam-field" data-field="lcam-record-mode"><label for="lcam-record-mode">录像模式</label><select id="lcam-record-mode">'
      + '<option value="always"' + (mode === 'always' ? ' selected' : '') + '>全天录像</option>'
      + '<option value="motion"' + (mode === 'motion' ? ' selected' : '') + '>仅移动侦测（事件触发录像）</option>'
      + '<option value="off"' + (mode === 'off' ? ' selected' : '') + '>关闭</option></select></div>'
      + '<div class="lcam-row">'
      + field('lcam-retention', '保留天数', { type: 'number', inputmode: 'numeric', placeholder: '如 7，留空不限', opt: true })
      + field('lcam-maxmb', '容量上限 MB', { type: 'number', inputmode: 'numeric', placeholder: '如 2048，留空不限', opt: true })
      + '</div>'
      + '<p class="lcam-hint">自动清理最旧的录像片段：按保留天数或容量上限先到者执行；都留空则不自动清理。</p>';
  }

  function addSheet() {
    var p = S.proto, c = S.editing, editing = !!c;
    var html = '<h3>' + (editing ? '编辑摄像头' : '添加摄像头') + '</h3><p class="sheet-sub">' + (editing
      ? '修改「' + esc(c.name) + '」的接入参数或码流；密码类字段留空表示沿用已保存的凭据。'
      : '选择接入方式并填写连接参数，配置只保存在家庭中枢本地。') + '</p>';

    html += '<div class="lcam-sec">' + secHead(1, '接入协议', '不确定时优先选 ONVIF') + protoCards() + '</div>';
    html += '<div class="lcam-sec">' + secHead(2, '基本信息', '显示名称与所属房间') + nameField() + roomField() + '</div>';

    if (p === 'onvif') {
      html += '<div class="lcam-sec">' + secHead(3, '连接参数', 'ONVIF 设备地址与账号')
        + '<div class="lcam-row">' + field('lcam-host', '主机地址', { placeholder: '192.168.1.64', inputmode: 'url' }) + field('lcam-port', '端口', { type: 'number', inputmode: 'numeric', placeholder: '80', opt: true }) + '</div>'
        + '<div class="lcam-row">' + field('lcam-user', '用户名', { placeholder: 'admin', opt: true }) + field('lcam-pass', '密码', { type: 'password', placeholder: editing ? '留空沿用已保存密码' : '设备登录密码', opt: true }) + '</div>'
        + '<button type="button" class="btn soft lcam-discover-btn" data-act="lcam-discover">' + ic('radar') + (S.discovering ? '搜索中…' : '搜索局域网 ONVIF 设备') + '</button>'
        + foundHtml() + '</div>'
        + '<div class="lcam-sec">' + secHead(4, '码流与录像', '选择实时预览使用的码流')
        + '<div class="lcam-streams" role="radiogroup" aria-label="码流选择">' + streamOptions() + '</div>'
        + (editing && !(c.profiles || []).length ? '<div class="lcam-fhint">暂未读取到设备的码流列表（设备可能离线）；保存后重新探测会刷新可用码流。</div>' : '')
        + recordRow() + '</div>'
        + advHtml(
          field('lcam-onvif-path', 'ONVIF 设备服务路径', { placeholder: '/onvif/device_service', opt: true, hint: '一般保持默认；只有设备改过 ONVIF 服务路径时才需要填写。' })
          + field('lcam-onvif-rtsp', 'RTSP 取流地址', { placeholder: 'rtsp://user:pass@192.168.1.64:554/stream1', opt: true, hint: '留空由中枢向设备自动获取；填写后优先使用该地址，可在地址中直接写账号密码。' })
          + field('lcam-onvif-snap', '抓图地址', { placeholder: 'http://192.168.1.64/snapshot.jpg', opt: true, hint: '留空由设备返回；离线时可显示最近一张抓图。' }),
          '高级设置', 'ONVIF 路径 · 自定义 RTSP / 抓图地址');
    } else if (p === 'rtsp') {
      html += '<div class="lcam-sec">' + secHead(3, '连接参数', 'RTSP 取流地址')
        + field('lcam-rtsp', 'RTSP 地址', { placeholder: 'rtsp://user:pass@192.168.1.64:554/stream1', hint: '实时预览需要 H.264 码流；H.265 设备请先在摄像头后台切到 H.264 子码流。' })
        + field('lcam-snap', '抓图地址', { placeholder: 'http://192.168.1.64/snapshot.jpg', opt: true, hint: '用于离线时显示最近画面；留空则只从 RTSP 流抓帧。' })
        + '</div>'
        + '<div class="lcam-sec">' + secHead(4, '录像', '本地分段保存') + recordRow() + '</div>';
    } else {
      html += '<div class="lcam-sec">' + secHead(3, '国标参数', '设备编码与注册密码')
        + field('lcam-gb-id', '设备编码（20 位）', { maxlength: 20, inputmode: 'numeric', placeholder: '34020000001320000001', hint: 'IPC / NVR 的国标设备编码，也是 SIP 注册用户名。' })
        + field('lcam-gb-pass', '设备注册密码', { type: 'password', placeholder: editing ? '留空沿用已保存密码' : '与摄像头本地 SIP 密码一致' })
        + field('lcam-gb-channel', '视频通道编码', { maxlength: 20, inputmode: 'numeric', placeholder: 'IPC 留空即等于设备编码', opt: true, hint: 'NVR 多通道时填写对应通道的 20 位国标编码。' })
        + '<div class="lcam-hint lcam-gb-hint" id="lcam-gb-hint">' + ic('info-circle') + '<span>' + gbHintHtml() + '</span></div>'
        + '</div>'
        + '<div class="lcam-sec">' + secHead(4, '录像', '本地分段保存') + recordRow() + '</div>'
        + advHtml(
          field('lcam-gb-domain', '域编码', { maxlength: 10, inputmode: 'numeric', placeholder: '默认取设备编码前 10 位', opt: true, hint: '10 位数字；留空自动取设备编码前 10 位。' })
          + '<div class="lcam-row">' + field('lcam-gb-ip', '本机 IP', { placeholder: '自动探测', opt: true, hint: '中枢对本设备可达的局域网 IP。' }) + field('lcam-gb-sip', 'SIP 端口', { type: 'number', inputmode: 'numeric', placeholder: '5060', opt: true, hint: '中枢内置 SIP 服务监听端口，默认 5060。' }) + '</div>'
          + field('lcam-gb-rtp', 'RTP 收流端口', { type: 'number', inputmode: 'numeric', placeholder: '自动分配（偶数）', opt: true, hint: '接收设备视频流的本地端口，必须是偶数；留空自动分配。' }),
          '高级设置', '域编码 · 本机 IP / 端口 · RTP 收流端口');
    }

    html += '<div class="lcam-foot"><button type="button" class="btn lcam-save" data-act="lcam-save">' + ic(editing ? 'check' : 'link') + (editing ? '保存修改' : '保存并连接') + '</button>'
      + '<button type="button" class="btn ghost lcam-cancel" data-act="close-sheet">取消</button></div>';
    return html;
  }

  function loadGb(force) {
    if (!force && S.gb !== undefined) return Promise.resolve(S.gb);
    if (!live().gbInfo) return Promise.resolve(null);
    return live().gbInfo().then(function (r) {
      S.gb = r && r.ok ? (r.info || null) : null;
      var el = document.getElementById('lcam-gb-hint');
      if (el) el.innerHTML = ic('info-circle') + '<span>' + gbHintHtml() + '</span>';
      return S.gb;
    });
  }

  function val(id) { var el = document.getElementById(id); return el ? String(el.value || '').trim() : ''; }
  function checked(id) { var el = document.getElementById(id); return !!(el && el.checked); }
  function setVal(id, v) { var el = document.getElementById(id); if (el) el.value = v == null ? '' : String(v); }

  // 进入编辑：带入已有摄像头，码流默认选中当前使用的 token
  function edit(c) {
    S.editing = c || null;
    S.proto = (c && c.protocol) || 'onvif';
    S.stream = (c && c.profile_token) || 'auto';
    S.found = null;
    S.discovering = false;
  }

  // 编辑模式预填表单（密码不回显）
  function prefill() {
    var c = S.editing;
    if (!c) return;
    var nameSel = document.getElementById('lcam-name'), nameCustom = document.getElementById('lcam-name-custom');
    if (nameSel) {
      var hasName = false;
      Array.prototype.forEach.call(nameSel.options, function (o) { if (o.value === c.name) hasName = true; });
      if (hasName) { nameSel.value = c.name; if (nameCustom) nameCustom.hidden = true; }
      else { nameSel.value = '__custom'; if (nameCustom) { nameCustom.value = c.name || ''; nameCustom.hidden = false; } }
    }
    var roomSel = document.getElementById('lcam-room'), roomCustom = document.getElementById('lcam-room-custom');
    if (roomSel) {
      if (!c.room_name) { roomSel.value = ''; if (roomCustom) roomCustom.hidden = true; }
      else {
        var hasRoom = false;
        Array.prototype.forEach.call(roomSel.options, function (o) { if (o.value === c.room_name) hasRoom = true; });
        if (hasRoom) { roomSel.value = c.room_name; if (roomCustom) roomCustom.hidden = true; }
        else { roomSel.value = '__custom'; if (roomCustom) { roomCustom.value = c.room_name; roomCustom.hidden = false; } }
      }
    }
    if (c.protocol === 'onvif') {
      setVal('lcam-host', c.host);
      setVal('lcam-port', c.port || '');
      setVal('lcam-user', c.username || '');
      setVal('lcam-onvif-path', c.onvif_path || '');
      setVal('lcam-onvif-rtsp', c.rtsp_url || '');
      setVal('lcam-onvif-snap', c.snapshot_url || '');
    } else if (c.protocol === 'rtsp') {
      setVal('lcam-rtsp', c.rtsp_url || '');
      setVal('lcam-snap', c.snapshot_url || '');
    } else if (c.protocol === 'gb28181') {
      var g = c.gb || {};
      setVal('lcam-gb-id', g.device_id || c.gb_device_id || '');
      setVal('lcam-gb-channel', g.channel_id || '');
      setVal('lcam-gb-domain', g.domain || '');
      setVal('lcam-gb-ip', g.local_ip || '');
      setVal('lcam-gb-sip', g.local_sip_port || '');
      setVal('lcam-gb-rtp', g.local_rtp_port || '');
      // 注册密码不回显，留空沿用
    }
    var rec = document.getElementById('lcam-record');
    if (rec) rec.checked = !!c.record;
    var modeEl = document.getElementById('lcam-record-mode');
    if (modeEl) modeEl.value = c.record_mode || (c.record ? 'always' : 'off');
    setVal('lcam-retention', c.retention_days ? String(c.retention_days) : '');
    setVal('lcam-maxmb', c.max_storage_mb ? String(c.max_storage_mb) : '');
  }

  // 读取表单 → { cfg } 或 { field, error }
  function collect() {
    var p = S.proto, c = S.editing;
    function bad(fieldId, error) { return { field: fieldId, error: error }; }
    function checkHttp(fieldId, label) {
      var v = val(fieldId);
      if (v && !/^https?:\/\//i.test(v)) return bad(fieldId, label + '需以 http:// 或 https:// 开头');
      return null;
    }
    var name = selectedValue('lcam-name');
    if (!name) {
      var customName = val('lcam-name') === '__custom';
      return customName ? bad('lcam-name-custom', '请填写自定义摄像头名称') : bad('lcam-name', '请选择或填写摄像头名称');
    }
    var room = selectedValue('lcam-room');
    if (val('lcam-room') === '__custom' && !room) return bad('lcam-room-custom', '请填写自定义房间名称');
    var recOn = checked('lcam-record');
    var modeVal = val('lcam-record-mode');
    var recMode = recOn ? (modeVal === 'motion' ? 'motion' : 'always') : 'off';
    var cfg = { name: name, room_name: room || null, protocol: p, record: recMode !== 'off', record_mode: recMode };
    if (c && c.id) cfg.id = c.id;
    var retRaw = val('lcam-retention'), maxRaw = val('lcam-maxmb');
    if (retRaw) {
      var retN = Number(retRaw);
      if (!isFinite(retN) || Math.floor(retN) !== retN || retN < 1 || retN > 3650) return bad('lcam-retention', '保留天数需为 1–3650 的整数');
      cfg.retention_days = retN;
    }
    if (maxRaw) {
      var maxN = Number(maxRaw);
      if (!isFinite(maxN) || Math.floor(maxN) !== maxN || maxN < 1 || maxN > 1048576) return bad('lcam-maxmb', '容量上限需为 1–1048576 的整数（MB）');
      cfg.max_storage_mb = maxN;
    }

    if (p === 'onvif') {
      var host = val('lcam-host');
      if (!host) return bad('lcam-host', '请填写 ONVIF 主机地址，或点「搜索局域网 ONVIF 设备」自动填入');
      cfg.host = host;
      var portRaw = val('lcam-port');
      if (portRaw) {
        if (!/^\d+$/.test(portRaw)) return bad('lcam-port', '端口应为 1–65535 的数字');
        var port = parseInt(portRaw, 10);
        if (port < 1 || port > 65535) return bad('lcam-port', '端口应在 1–65535 之间');
        cfg.port = port;
      }
      if (val('lcam-user')) cfg.username = val('lcam-user');
      if (val('lcam-pass')) cfg.password = val('lcam-pass');
      var opath = val('lcam-onvif-path');
      if (opath) { if (opath.charAt(0) !== '/') opath = '/' + opath; cfg.onvif_path = opath; }
      var orts = val('lcam-onvif-rtsp');
      if (orts) { if (!/^rtsp:\/\//i.test(orts)) return bad('lcam-onvif-rtsp', 'RTSP 地址需以 rtsp:// 开头'); cfg.rtsp_url = orts; }
      var oe = checkHttp('lcam-onvif-snap', '抓图地址');
      if (oe) return oe;
      if (val('lcam-onvif-snap')) cfg.snapshot_url = val('lcam-onvif-snap');
      var streamEl = document.querySelector('input[name="lcam-stream"]:checked');
      var stream = streamEl ? streamEl.value : 'auto';
      if (stream && (stream !== 'auto' || c)) cfg.profile_token = stream;
    } else if (p === 'rtsp') {
      var url = val('lcam-rtsp');
      if (!url) return bad('lcam-rtsp', '请填写 RTSP 取流地址');
      if (!/^rtsp:\/\//i.test(url)) return bad('lcam-rtsp', 'RTSP 地址需以 rtsp:// 开头，例如 rtsp://user:pass@192.168.1.64:554/stream1');
      cfg.rtsp_url = url;
      var re = checkHttp('lcam-snap', '抓图地址');
      if (re) return re;
      if (val('lcam-snap')) cfg.snapshot_url = val('lcam-snap');
    } else {
      var id = val('lcam-gb-id');
      if (!id) return bad('lcam-gb-id', '请填写 20 位国标设备编码');
      if (!/^\d{20}$/.test(id)) return bad('lcam-gb-id', '国标设备编码必须是 20 位数字（当前 ' + id.length + ' 位）');
      var pass = val('lcam-gb-pass');
      var sameId = !!(c && ((c.gb && c.gb.device_id === id) || c.gb_device_id === id));
      if (!pass && !sameId) return bad('lcam-gb-pass', '请填写设备注册密码（与摄像头本地配置的 SIP 密码一致）');
      var gb = { device_id: id, password: pass };
      var ch = val('lcam-gb-channel');
      if (ch) { if (!/^\d{20}$/.test(ch)) return bad('lcam-gb-channel', '通道编码也必须是 20 位数字（当前 ' + ch.length + ' 位）'); gb.channel_id = ch; }
      var dom = val('lcam-gb-domain');
      if (dom) { if (!/^\d{10}$/.test(dom)) return bad('lcam-gb-domain', '域编码应为 10 位数字'); gb.domain = dom; }
      if (val('lcam-gb-ip')) gb.local_ip = val('lcam-gb-ip');
      var sipRaw = val('lcam-gb-sip');
      if (sipRaw) {
        if (!/^\d+$/.test(sipRaw)) return bad('lcam-gb-sip', 'SIP 端口应为 1–65535 的数字');
        var sip = parseInt(sipRaw, 10);
        if (sip < 1 || sip > 65535) return bad('lcam-gb-sip', 'SIP 端口应在 1–65535 之间');
        gb.local_sip_port = sip;
      }
      var rtpRaw = val('lcam-gb-rtp');
      if (rtpRaw) {
        if (!/^\d+$/.test(rtpRaw)) return bad('lcam-gb-rtp', 'RTP 收流端口应为数字');
        var rtp = parseInt(rtpRaw, 10);
        if (rtp < 2 || rtp > 65535) return bad('lcam-gb-rtp', 'RTP 收流端口应在 2–65535 之间');
        if (rtp % 2 !== 0) return bad('lcam-gb-rtp', 'RTP 收流端口必须是偶数（RTP/RTCP 成对使用）');
        gb.local_rtp_port = rtp;
      }
      cfg.gb = gb;
    }
    return { cfg: cfg };
  }

  function clearErrors() {
    Array.prototype.forEach.call(document.querySelectorAll('.lcam-invalid'), function (el) {
      el.classList.remove('lcam-invalid'); el.removeAttribute('aria-invalid');
    });
    Array.prototype.forEach.call(document.querySelectorAll('.lcam-err'), function (el) {
      if (el.parentNode) el.parentNode.removeChild(el);
    });
  }

  // 校验错误就地显示：标红字段 + 字段下方说明 + 滚动到可见
  function showErrors(fieldId, message) {
    clearErrors();
    var el = fieldId ? document.getElementById(fieldId) : null;
    if (!el) { if (message) toast(message, true); return; }
    el.classList.add('lcam-invalid');
    el.setAttribute('aria-invalid', 'true');
    var wrap = (el.closest && el.closest('.lcam-field')) || el.parentNode;
    var box = document.createElement('div');
    box.className = 'lcam-err';
    box.setAttribute('role', 'alert');
    box.innerHTML = ic('alert-triangle') + '<span>' + esc(message) + '</span>';
    wrap.appendChild(box);
    try { el.focus({ preventScroll: true }); } catch (e) { try { el.focus(); } catch (e2) { /* noop */ } }
    try { el.scrollIntoView({ block: 'center', behavior: 'smooth' }); } catch (e3) { /* noop */ }
  }

  function setSavingUi(on) {
    var btn = document.querySelector('[data-act="lcam-save"]');
    if (!btn) return;
    btn.disabled = !!on;
    btn.classList.toggle('is-busy', !!on);
    if (on) {
      btn.innerHTML = '<span class="lcam-spin"></span><span>保存中…</span>';
    } else {
      btn.innerHTML = ic(S.editing ? 'check' : 'link') + (S.editing ? '保存修改' : '保存并连接');
    }
  }

  function save() {
    if (S.saving) return Promise.resolve(null);
    clearErrors();
    var col = collect();
    if (col.error) {
      showErrors(col.field, col.error);
      return Promise.resolve({ ok: false, message: col.error, invalid: true, field: col.field });
    }
    S.saving = true;
    setSavingUi(true);
    var edited = !!S.editing;
    return live().addCamera(col.cfg).then(function (r) {
      S.saving = false;
      setSavingUi(false);
      if (r && r.ok) {
        if (r.camera && r.camera.protocol === 'gb28181') loadGb(true);
        r.edited = edited;
      }
      return r;
    }, function (err) {
      S.saving = false;
      setSavingUi(false);
      return { ok: false, message: (err && err.message) || String(err) };
    });
  }

  QJ.camLive = {
    cardHtml: cardHtml,
    emptyHtml: emptyHtml,
    view: view,
    open: open,
    stop: stop,
    keepView: keepView,
    shot: shot,
    switchChannel: switchChannel,
    currentChannel: currentChannel,
    loadPresets: loadPresets,
    loadRecordings: loadRecordings,
    markRecording: markRecording,
    addSheet: addSheet,
    loadGb: loadGb,
    collect: collect,
    save: save,
    edit: edit,
    prefill: prefill,
    showErrors: showErrors,
    isLive: isLive,
    cams: cams,
    camById: camById,
    proto: function (p) { S.proto = p; },
    setFound: function (list) { S.found = list; S.discovering = false; },
    setDiscovering: function (b) { S.discovering = !!b; if (b) S.found = null; },
    resetForm: function () { S.found = null; S.discovering = false; S.saving = false; S.editing = null; S.stream = 'auto'; clearErrors(); }
  };
})();

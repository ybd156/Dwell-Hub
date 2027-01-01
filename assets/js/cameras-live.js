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

  var S = { proto: 'onvif', found: null, discovering: false, gb: undefined, saving: false };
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
      return '<div class="empty">' + ic('device-cctv') + '<b>模拟中枢不接入摄像头</b><span>用真机模式启动中枢后，可在这里添加 ONVIF / RTSP / GB28181 摄像头</span></div>';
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

  /* ================================================================ 添加摄像头表单 */

  function field(id, label, opts) {
    opts = opts || {};
    return '<div class="field"><label for="' + id + '">' + label + '</label><input id="' + id + '" type="' + (opts.type || 'text') + '" autocomplete="off"'
      + (opts.maxlength ? ' maxlength="' + opts.maxlength + '"' : '')
      + (opts.inputmode ? ' inputmode="' + opts.inputmode + '"' : '')
      + (opts.value ? ' value="' + esc(opts.value) + '"' : '')
      + (opts.placeholder ? ' placeholder="' + esc(opts.placeholder) + '"' : '') + '></div>';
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

  var CAMERA_NAMES = ['门口摄像头', '客厅摄像头', '玄关摄像头', '阳台摄像头', '厨房摄像头', '餐厅摄像头', '卧室摄像头', '书房摄像头', '车库摄像头', '后院摄像头'];

  function nameField() {
    return '<div class="field"><label for="lcam-name">名称</label><select id="lcam-name">'
      + '<option value="">请选择摄像头名称…</option>'
      + CAMERA_NAMES.map(function (n) { return '<option value="' + esc(n) + '">' + esc(n) + '</option>'; }).join('')
      + '<option value="__custom">自定义名称…</option></select>'
      + '<input id="lcam-name-custom" class="lcam-custom" type="text" maxlength="32" placeholder="输入摄像头名称" hidden></div>';
  }

  function roomField() {
    var list = typeof QJ.roomChoices === 'function' ? QJ.roomChoices() : (QJ.ROOMS || []);
    return '<div class="field"><label for="lcam-room">所属房间（可选）</label><select id="lcam-room">'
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

  function foundHtml() {
    if (S.discovering) return '<div class="lcam-found"><div class="lcam-found-t">正在搜索局域网 ONVIF 设备…</div></div>';
    if (!S.found) return '';
    if (!S.found.length) return '<div class="lcam-found"><div class="lcam-found-t">没有发现设备：请确认摄像头与中枢在同一网段，且已开启 ONVIF。</div></div>';
    return '<div class="lcam-found"><div class="lcam-found-t">发现 ' + S.found.length + ' 台设备</div>'
      + S.found.map(function (d) {
        return '<div class="lcam-found-row"><div><b class="num">' + esc(d.ip) + '</b><span>' + esc(d.xaddr || '') + '</span></div>'
          + '<button class="btn soft lcam-pick" data-act="lcam-pick" data-ip="' + esc(d.ip) + '">填入</button></div>';
      }).join('') + '</div>';
  }

  function addSheet() {
    var p = S.proto;
    var html = '<h3>添加摄像头</h3><p class="sheet-sub">支持 ONVIF（局域网发现 / 云台）、RTSP 直连、GB/T 28181 国标。配置保存在家庭中枢本地。</p>'
      + '<div class="seg lcam-proto">'
      + [['onvif', 'ONVIF'], ['rtsp', 'RTSP'], ['gb28181', '国标 GB/T 28181']].map(function (x) {
        return '<button class="' + (p === x[0] ? 'active' : '') + '" data-act="lcam-proto" data-proto="' + x[0] + '">' + x[1] + '</button>';
      }).join('') + '</div>'
      + nameField()
      + roomField();

    if (p === 'onvif') {
      html += '<div class="lcam-row">' + field('lcam-host', '主机地址', { placeholder: '192.0.2.64' }) + field('lcam-port', '端口', { type: 'number', inputmode: 'numeric', placeholder: '80' }) + '</div>'
        + '<div class="lcam-row">' + field('lcam-user', '用户名', { placeholder: 'admin' }) + field('lcam-pass', '密码', { type: 'password' }) + '</div>'
        + field('lcam-onvif-path', 'ONVIF 路径（可选）', { placeholder: '/onvif/device_service' })
        + '<div class="lcam-hint">' + ic('info-circle') + '<span>保存后中枢会读取设备的媒体能力、取流地址与云台服务；支持云台的设备会自动出现方向键。</span></div>'
        + '<button class="btn soft lcam-discover-btn" data-act="lcam-discover">' + ic('radar') + (S.discovering ? '搜索中…' : '搜索局域网 ONVIF 设备') + '</button>'
        + foundHtml();
    } else if (p === 'rtsp') {
      html += field('lcam-rtsp', 'RTSP 地址', { placeholder: 'rtsp://user:pass@192.0.2.64:554/stream1' })
        + field('lcam-snap', '抓图地址（可选）', { placeholder: 'http://192.0.2.64/snapshot.jpg' })
        + '<div class="lcam-hint">' + ic('info-circle') + '<span>实时预览需要摄像头输出 H.264 码流；H.265 设备请先在摄像头后台切到 H.264 子码流。抓图地址用于离线时显示最近画面。</span></div>';
    } else {
      html += field('lcam-gb-id', '设备编码（20 位）', { maxlength: 20, inputmode: 'numeric', placeholder: '34020000001320000001' })
        + field('lcam-gb-pass', '设备注册密码', { type: 'password' })
        + field('lcam-gb-channel', '视频通道编码（可选）', { maxlength: 20, inputmode: 'numeric', placeholder: 'IPC 留空即等于设备编码' })
        + '<div class="lcam-row">' + field('lcam-gb-ip', '本机 IP（可选）', { placeholder: '自动探测' }) + field('lcam-gb-sip', 'SIP 端口（可选）', { type: 'number', inputmode: 'numeric', placeholder: '5060' }) + '</div>'
        + '<div class="lcam-hint lcam-gb-hint" id="lcam-gb-hint">' + ic('info-circle') + '<span>' + gbHintHtml() + '</span></div>';
    }
    html += '<button class="btn lcam-save" data-act="lcam-save">' + ic('link') + '保存并连接</button>'
      + '<button class="btn ghost" data-act="close-sheet">取消</button>';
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

  // 读取表单 → { cfg } 或 { error }
  function collect() {
    var p = S.proto;
    var name = selectedValue('lcam-name');
    if (!name) return { error: val('lcam-name') === '__custom' ? '请填写自定义摄像头名称' : '请选择摄像头名称' };
    var room = selectedValue('lcam-room');
    if (val('lcam-room') === '__custom' && !room) return { error: '请填写自定义房间名称' };
    var cfg = { name: name, room_name: room || null, protocol: p };
    if (p === 'onvif') {
      var host = val('lcam-host');
      if (!host) return { error: '请填写 ONVIF 主机地址（可点「搜索局域网 ONVIF 设备」）' };
      cfg.host = host;
      var port = parseInt(val('lcam-port'), 10);
      if (port) { if (port < 1 || port > 65535) return { error: '端口应在 1–65535 之间' }; cfg.port = port; }
      if (val('lcam-user')) cfg.username = val('lcam-user');
      if (val('lcam-pass')) cfg.password = val('lcam-pass');
      if (val('lcam-onvif-path')) cfg.onvif_path = val('lcam-onvif-path');
    } else if (p === 'rtsp') {
      var url = val('lcam-rtsp');
      if (!/^rtsp:\/\//i.test(url)) return { error: 'RTSP 地址需以 rtsp:// 开头' };
      cfg.rtsp_url = url;
      if (val('lcam-snap')) cfg.snapshot_url = val('lcam-snap');
    } else {
      var id = val('lcam-gb-id');
      if (!/^\d{20}$/.test(id)) return { error: '国标设备编码必须是 20 位数字' };
      var pass = val('lcam-gb-pass');
      if (!pass) return { error: '请填写设备注册密码（与摄像头本地配置的 SIP 密码一致）' };
      var gb = { device_id: id, password: pass };
      var ch = val('lcam-gb-channel');
      if (ch) { if (!/^\d{20}$/.test(ch)) return { error: '通道编码也必须是 20 位数字' }; gb.channel_id = ch; }
      if (val('lcam-gb-ip')) gb.local_ip = val('lcam-gb-ip');
      var sip = parseInt(val('lcam-gb-sip'), 10);
      if (sip) { if (sip < 1 || sip > 65535) return { error: 'SIP 端口应在 1–65535 之间' }; gb.local_sip_port = sip; }
      cfg.gb = gb;
    }
    return { cfg: cfg };
  }

  function save() {
    if (S.saving) return Promise.resolve(null);
    var col = collect();
    if (col.error) return Promise.resolve({ ok: false, message: col.error, invalid: true });
    S.saving = true;
    return live().addCamera(col.cfg).then(function (r) {
      S.saving = false;
      if (r && r.ok && r.camera && r.camera.protocol === 'gb28181') loadGb(true);
      return r;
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
    isLive: isLive,
    cams: cams,
    camById: camById,
    proto: function (p) { S.proto = p; },
    setFound: function (list) { S.found = list; S.discovering = false; },
    setDiscovering: function (b) { S.discovering = !!b; if (b) S.found = null; },
    resetForm: function () { S.found = null; S.discovering = false; }
  };
})();

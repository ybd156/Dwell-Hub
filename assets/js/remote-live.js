/*
 * 栖居 · 远程访问（自托管反向中继）设置页
 * ------------------------------------------------------------
 * 对接 /api/v1/remote-access：
 *   GET  → { enabled, configured, relay_url, hub_id, connected, last_heartbeat, last_error,
 *            remote_base_url, token_set, version, latency_ms, requests_forwarded, websocket_forwarding }
 *   PUT  → { enabled?, relay_url?, hub_id?, token?, clear_token? }（token 留空 = 保留已保存的值）
 * 页面只展示真实状态：未配置/未启用/未连接都如实显示，不写死任何示例地址或假数据。
 * 远程模式（经 relay 访问）下 WebSocket 不转发，由 bridge.js 自动降级为 REST 轮询。
 */
(function () {
  'use strict';
  var QJ = window.QJ, QJV = window.QJV;
  if (!QJ || !QJV) return;

  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) {
      return ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c];
    });
  }
  function ic(name, cls) { return QJ.ic ? QJ.ic(name, cls || '') : ''; }
  function toast(msg, warn) {
    if (QJ.live && QJ.live.toast) QJ.live.toast(msg, !!warn);
    else if (QJ.toast) QJ.toast(msg, !!warn);
  }
  function fmtTime(ms) {
    if (!ms) return '—';
    var d = new Date(Number(ms));
    if (isNaN(d.getTime())) return '—';
    function p(n) { return (n < 10 ? '0' : '') + n; }
    return (d.getMonth() + 1) + '-' + p(d.getDate()) + ' ' + p(d.getHours()) + ':' + p(d.getMinutes()) + ':' + p(d.getSeconds());
  }

  var S = {
    view: null,          // 后端最近一次返回的状态视图
    loaded: false,
    loading: false,
    loadError: '',
    saving: false,
    saveError: '',
    dirty: false,        // 用户已编辑表单：轮询不再回填输入框
    form: { enabled: false, relay_url: '', hub_id: '', token: '' }
  };

  function fillForm(force) {
    if (!S.view) return;
    if (!force && S.dirty) return;
    S.form.enabled = !!S.view.enabled;
    S.form.relay_url = S.view.relay_url || '';
    S.form.hub_id = S.view.hub_id || '';
    if (force) S.form.token = '';
    var en = document.getElementById('remote-enabled');
    var u = document.getElementById('remote-relay-url');
    var h = document.getElementById('remote-hub-id');
    var t = document.getElementById('remote-token');
    if (en) en.checked = !!S.form.enabled;
    if (u && (force || !S.dirty)) u.value = S.form.relay_url;
    if (h && (force || !S.dirty)) h.value = S.form.hub_id;
    if (t && force) t.value = '';
  }

  function badge(text, tone) {
    return '<span class="remote-badge remote-' + tone + '" style="display:inline-flex;align-items:center;gap:6px;padding:3px 10px;border-radius:999px;font-size:12px;font-weight:600;'
      + (tone === 'ok' ? 'background:#E3F4E9;color:#1F7A4D' : tone === 'warn' ? 'background:#FBEBD3;color:#9A5B12' : tone === 'err' ? 'background:#FBE4E2;color:#B3261E' : 'background:#ECEAE3;color:#5E6A62')
      + '">' + esc(text) + '</span>';
  }

  function statusHtml() {
    if (S.loading && !S.view) {
      return '<div class="card" style="padding:16px"><div style="font-weight:600">正在读取远程访问状态…</div></div>';
    }
    if (S.loadError && !S.view) {
      return '<div class="card" style="padding:16px"><div style="font-weight:600;color:#B3261E">读取远程访问状态失败</div><div style="opacity:.75;margin-top:4px">' + esc(S.loadError) + '</div>'
        + '<button class="btn soft" style="margin-top:10px" data-remote-act="refresh">重试</button></div>';
    }
    var v = S.view;
    if (!v) return '';
    var head, lines = [];
    if (!v.configured && !v.enabled) {
      head = badge('未配置', 'muted');
      lines.push('尚未配置远程访问：在下方填写你自托管的 relay 地址、hub_id 与 token，保存后中枢会主动出站连接 relay。');
    } else if (!v.enabled) {
      head = badge('已停用', 'muted');
      lines.push('配置已保存，但远程访问当前未启用。开启后中枢会出站连接 relay。');
    } else if (v.connected) {
      head = badge('已连接 relay', 'ok');
    } else {
      head = badge('未连接 relay', 'err');
      lines.push('中枢尚未连上 relay，正在自动重试。请确认 dwell-relay 已启动、地址与 token 正确、端口可从本机访问。');
    }
    if (v.last_error) lines.push('最近错误：' + v.last_error);
    var rows = [];
    rows.push(['状态', head]);
    if (v.relay_url) rows.push(['Relay 地址', '<code>' + esc(v.relay_url) + '</code>']);
    if (v.hub_id) rows.push(['Hub ID', '<code>' + esc(v.hub_id) + '</code>']);
    rows.push(['Token', v.token_set ? '已保存（出于安全不回显）' : '未设置']);
    if (v.enabled && v.configured) {
      rows.push(['最近心跳', v.last_heartbeat ? esc(fmtTime(v.last_heartbeat)) : '—']);
      if (v.latency_ms != null) rows.push(['到 relay 延迟', esc(v.latency_ms) + ' ms']);
      rows.push(['已转发请求', esc(v.requests_forwarded || 0) + ' 次']);
      if (v.version) rows.push(['中枢版本', 'v' + esc(v.version)]);
    }
    if (v.enabled && v.configured && v.remote_base_url) {
      rows.push(['远程访问地址', '<code style="word-break:break-all">' + esc(v.remote_base_url) + '</code>'
        + ' <button class="btn soft" style="padding:2px 8px;margin-left:6px" data-remote-act="copy" data-url="' + esc(v.remote_base_url) + '">复制</button>']);
    }
    var table = '<div style="margin-top:10px">' + rows.map(function (r) {
      return '<div style="display:flex;gap:12px;padding:7px 0;border-top:1px solid rgba(0,0,0,.06)"><span style="flex:0 0 112px;opacity:.62">' + esc(r[0]) + '</span><span style="flex:1;min-width:0">' + r[1] + '</span></div>';
    }).join('') + '</div>';
    var notes = lines.map(function (l) { return '<div style="margin-top:8px;font-size:13px;opacity:.8">' + esc(l) + '</div>'; }).join('');
    var wsNote = (v.enabled && v.configured)
      ? '<div style="margin-top:8px;font-size:13px;opacity:.8">实时推送：' + (v.websocket_forwarding ? '已转发 WebSocket' : 'relay 暂不转发 WebSocket；经远程地址访问时实时推送自动降级为每 3 秒 REST 轮询，设备控制与刷新可用，状态变化会有数秒延迟') + '。</div>'
      : '';
    var actions = '<div style="margin-top:12px;display:flex;gap:8px;flex-wrap:wrap">'
      + '<button class="btn soft" data-remote-act="refresh"' + (S.loading ? ' disabled' : '') + '>' + (S.loading ? '刷新中…' : '刷新状态') + '</button>'
      + (v.enabled ? '<button class="btn soft" data-remote-act="disable"' + (S.saving ? ' disabled' : '') + '>停用远程访问</button>' : '')
      + (v.token_set ? '<button class="btn soft" data-remote-act="clear-token"' + (S.saving ? ' disabled' : '') + '>清除已保存的 token</button>' : '')
      + '</div>';
    return '<div class="card" style="padding:16px">' + notes + table + wsNote + actions + '</div>';
  }

  function renderStatus() {
    var el = document.getElementById('remote-status');
    if (el) el.innerHTML = statusHtml();
    var err = document.getElementById('remote-save-error');
    if (err) err.innerHTML = S.saveError ? '<div style="color:#B3261E;font-size:13px;margin-top:8px">' + esc(S.saveError) + '</div>' : '';
  }

  function applyView(v) {
    var prev = S.view;
    S.view = v;
    S.loaded = true;
    S.loadError = '';
    if (!S.dirty) fillForm(false);
    renderStatus();
    if (prev && prev.connected !== v.connected && location.hash.indexOf('#/remote') === 0) {
      // 状态跃迁时同步侧栏/我的页徽标
      var me = document.querySelector('[data-remote-badge]');
      if (me) me.textContent = badgeText();
    }
  }

  function refresh(silent) {
    if (!QJ.live || typeof QJ.live.remoteAccessGet !== 'function') {
      S.loadError = '当前页面未连接到家庭中枢';
      renderStatus();
      return;
    }
    if (S.loading) return;
    S.loading = true;
    if (!silent) renderStatus();
    QJ.live.remoteAccessGet().then(function (res) {
      S.loading = false;
      if (res.ok && res.view) applyView(res.view);
      else {
        S.loadError = res.message || '读取失败';
        renderStatus();
      }
    });
  }

  function put(patch, okMsg) {
    if (S.saving) return;
    S.saving = true;
    S.saveError = '';
    renderStatus();
    QJ.live.remoteAccessPut(patch).then(function (res) {
      S.saving = false;
      if (!res.ok) {
        S.saveError = res.message || '保存失败';
        renderStatus();
        return;
      }
      S.dirty = false;
      S.saveError = '';
      fillForm(true);
      applyView(res.view);
      if (okMsg) toast(okMsg);
    });
  }

  function save() {
    var f = S.form;
    var payload = {
      enabled: !!f.enabled,
      relay_url: String(f.relay_url || '').trim(),
      hub_id: String(f.hub_id || '').trim()
    };
    var tok = String(f.token || '').trim();
    if (tok) payload.token = tok;
    put(payload, payload.enabled ? '已保存，正在连接 relay…' : '已保存，远程访问已停用');
  }

  function deploymentHelp() {
    return '<div class="card" style="padding:16px;margin-top:14px">'
      + '<div style="font-weight:700;margin-bottom:6px">如何部署自托管 relay</div>'
      + '<ol style="margin:0;padding-left:18px;font-size:13px;line-height:1.85;opacity:.86">'
      + '<li>在一台有公网 IP 的服务器上运行 relay（只需开放一个端口）：<br><code style="display:inline-block;margin-top:4px;padding:2px 6px;background:rgba(0,0,0,.05);border-radius:6px;word-break:break-all">dwell-relay --bind 0.0.0.0:8790 --token &lt;足够长的随机串&gt;</code><br>也可用环境变量 <code>RELAY_BIND</code> / <code>RELAY_TOKEN</code> / <code>RELAY_HUB_ID</code>；加 <code>--hub-id &lt;id&gt;</code> 可只接受指定 hub_id。</li>'
      + '<li>在服务器防火墙/安全组放行 8790；<b>强烈建议</b>用反向代理（Caddy / Nginx 等）套上 HTTPS 证书，只对外暴露 443，并在代理里透传 <code>Host</code> 与 <code>X-Forwarded-Proto</code>。</li>'
      + '<li>在下方填写对外可达的 relay 地址（HTTPS 反代后的地址，不带末尾斜杠）、自定义 hub_id 与同一个 token，勾选启用并保存。</li>'
      + '<li>保存后中枢会主动出站连接 relay（无需公网 IP、无需端口映射）。连接成功后用「远程访问地址」在手机流量或异地网络打开本页面。</li>'
      + '</ol>'
      + '<div style="margin-top:10px;padding:10px 12px;border-radius:10px;background:#FBEBD3;color:#7A4A0E;font-size:13px;line-height:1.7">'
      + '<b>安全提示：</b>relay token 等同于家庭中枢的控制权，请使用高强度随机值并妥善保管；务必通过 HTTPS 访问，不要把 token 写进公开链接。relay 只做请求/响应转发，不存储业务数据；当前版本只转发 REST，WebSocket 实时推送在远程模式下自动降级为轮询。'
      + '</div></div>';
  }

  function pageHtml() {
    var v = S.view;
    var tokenPh = v && v.token_set ? '已保存，留空表示不修改' : 'relay 的 --token 值';
    var form = '<div class="card" style="padding:16px;margin-top:14px">'
      + '<div style="font-weight:700;margin-bottom:10px">连接配置</div>'
      + '<label style="display:block;font-size:13px;opacity:.7;margin-bottom:4px" for="remote-relay-url">Relay 地址（relay_url）</label>'
      + '<input id="remote-relay-url" data-remote-field="relay_url" type="url" inputmode="url" autocomplete="off" spellcheck="false" placeholder="https://你的 relay 域名" value="' + esc(S.form.relay_url) + '" style="width:100%;box-sizing:border-box;padding:10px 12px;border-radius:10px;border:1px solid rgba(0,0,0,.14);background:transparent;margin-bottom:10px">'
      + '<label style="display:block;font-size:13px;opacity:.7;margin-bottom:4px" for="remote-hub-id">Hub ID（hub_id）</label>'
      + '<input id="remote-hub-id" data-remote-field="hub_id" type="text" autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="字母、数字、-、_，1-64 位" value="' + esc(S.form.hub_id) + '" style="width:100%;box-sizing:border-box;padding:10px 12px;border-radius:10px;border:1px solid rgba(0,0,0,.14);background:transparent;margin-bottom:10px">'
      + '<label style="display:block;font-size:13px;opacity:.7;margin-bottom:4px" for="remote-token">Token（token）</label>'
      + '<input id="remote-token" data-remote-field="token" type="password" autocomplete="new-password" spellcheck="false" placeholder="' + esc(tokenPh) + '" value="' + esc(S.form.token) + '" style="width:100%;box-sizing:border-box;padding:10px 12px;border-radius:10px;border:1px solid rgba(0,0,0,.14);background:transparent;margin-bottom:10px">'
      + '<label style="display:flex;align-items:center;gap:8px;font-size:14px;margin:4px 0 12px"><input id="remote-enabled" data-remote-field="enabled" type="checkbox"' + (S.form.enabled ? ' checked' : '') + '> 启用远程访问（保存后中枢立即出站连接 relay）</label>'
      + '<div style="display:flex;gap:8px;flex-wrap:wrap">'
      + '<button class="btn" data-remote-act="save"' + (S.saving ? ' disabled' : '') + '>' + (S.saving ? '正在保存…' : '保存并应用') + '</button>'
      + '<button class="btn soft" data-remote-act="refresh">重新读取</button>'
      + '</div><div id="remote-save-error">' + (S.saveError ? '<div style="color:#B3261E;font-size:13px;margin-top:8px">' + esc(S.saveError) + '</div>' : '') + '</div></div>';
    return '<div class="page-head"><div><div class="eyebrow">账号与设置</div><h1 class="page-title">远程访问</h1></div></div>'
      + '<div style="opacity:.72;font-size:13px;line-height:1.7;margin-bottom:12px">不在家也能控制：家庭中枢位于内网、没有公网 IP，由中枢主动出站连接你自托管在公网服务器上的轻量 relay，外部浏览器经 relay 访问本页面与 API。relay 只转发请求，不保存任何业务数据。</div>'
      + '<div id="remote-status">' + statusHtml() + '</div>'
      + form + deploymentHelp();
  }

  function badgeText() {
    var v = S.view;
    if (!v || (!v.configured && !v.enabled)) return '未配置';
    if (!v.enabled) return '已停用';
    return v.connected ? '已连接' : '连接中…';
  }

  /* ---------------- 对外接口 ---------------- */
  QJ.remote = {
    state: S,
    refresh: refresh,
    badgeText: badgeText,
    statusHtml: statusHtml
  };

  function renderRemote() {
    if (!S.loaded && !S.loading) setTimeout(function () { refresh(true); }, 0);
    return pageHtml();
  }
  QJ.registerModule({ id: 'remote', route: 'remote', title: '远程访问', view: renderRemote });

  /* 表单输入：只更新内存草稿，不触发整页重绘 */
  document.addEventListener('input', function (e) {
    var t = e.target;
    if (!t || !t.getAttribute) return;
    var f = t.getAttribute('data-remote-field');
    if (!f) return;
    if (f === 'enabled') S.form.enabled = !!t.checked;
    else S.form[f] = t.value;
    S.dirty = true;
  });
  document.addEventListener('change', function (e) {
    var t = e.target;
    if (!t || !t.getAttribute || t.getAttribute('data-remote-field') !== 'enabled') return;
    S.form.enabled = !!t.checked;
    S.dirty = true;
  });

  document.addEventListener('click', function (e) {
    var el = e.target && e.target.closest ? e.target.closest('[data-remote-act]') : null;
    if (!el) return;
    var act = el.getAttribute('data-remote-act');
    if (act === 'refresh') { refresh(false); return; }
    if (act === 'save') { save(); return; }
    if (act === 'disable') {
      S.form.enabled = false;
      put({ enabled: false }, '已停用远程访问');
      return;
    }
    if (act === 'clear-token') {
      S.form.enabled = false;
      put({ clear_token: true, enabled: false }, '已清除保存的 token 并停用远程访问');
      return;
    }
    if (act === 'copy') {
      var url = el.getAttribute('data-url') || '';
      if (!url) return;
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(url).then(function () { toast('已复制远程访问地址'); }, function () { toast('复制失败，请手动选择地址复制', true); });
        } else {
          toast('当前浏览器不支持一键复制，请手动选择地址复制', true);
        }
      } catch (err) { toast('复制失败，请手动选择地址复制', true); }
    }
  });

  /* 状态轮询：仅停留在远程访问页时刷新状态（不重绘表单） */
  setInterval(function () {
    if ((location.hash || '').indexOf('#/remote') !== 0) return;
    if (!QJ.live || QJ.live.mode !== 'live') return;
    if (S.saving) return;
    refresh(true);
  }, 3000);
})();

/*
 * 栖居 · 自研设备与能源（platform-live.js）
 * ------------------------------------------------------------
 * 只在中枢 live 模式下工作，全部数据来自真实后端接口，不使用任何演示数据：
 *   - ESP32 / ESP8266 自研设备：配对表单（名称 / IP / 端口 / token / 类型 / 房间）、已配对列表、测试与删除
 *     （/api/v1/diy/devices*）
 *   - 能源模块：真实汇总与手工导入（JSON 数组或 CSV 文本 / 上传文件），日 / 月纯 SVG 柱状图，真实空态
 *     （/api/v1/energy*）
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
  function repaint() { if (QJ.live && QJ.live.repaint) QJ.live.repaint(); }

  var KINDS = [
    ['switch', '开关 / 继电器（switch）'], ['plug', '智能插座（plug）'], ['light', '灯（light）'],
    ['sensor', '传感器（sensor）'], ['curtain', '窗帘（curtain）'], ['ac', '空调（ac）'],
    ['water_heater', '热水器（water_heater）']
  ];
  function kindLabel(k) {
    for (var i = 0; i < KINDS.length; i++) if (KINDS[i][0] === k) return KINDS[i][1];
    return String(k || '—');
  }

  /* ================================================================ 状态 */

  var D = {
    list: null, loaded: false, loading: false, err: '', busy: false, msg: '', warn: false,
    testing: {}, removing: {},
    form: { name: '', host: '', port: '80', token: '', kind: 'switch', room_name: '' }
  };
  var E = {
    summary: null, loaded: false, loading: false, err: '', text: '', busy: false, msg: '', warn: false, range: 'day'
  };

  function ensureDiy() {
    if (!isLive() || D.loaded || D.loading) return;
    if (!live().diyList) { D.err = '当前前端脚本不支持自研设备接口'; D.loaded = true; return; }
    D.loading = true; D.err = '';
    live().diyList().then(function (r) {
      D.loading = false; D.loaded = true;
      if (r.ok) { D.list = r.list || []; D.err = ''; }
      else { D.list = []; D.err = r.message || '读取已配对设备失败'; }
      repaint();
    });
  }

  function reloadDiy() {
    D.loading = true;
    return live().diyList().then(function (r) {
      D.loading = false; D.loaded = true;
      if (r.ok) { D.list = r.list || []; D.err = ''; }
      else { D.err = r.message || '读取已配对设备失败'; }
      repaint();
      return r;
    });
  }

  function ensureEnergy() {
    if (!isLive() || E.loaded || E.loading) return;
    if (!live().energySummary) { E.err = '当前前端脚本不支持能源接口'; E.loaded = true; return; }
    E.loading = true; E.err = '';
    live().energySummary().then(function (r) {
      E.loading = false; E.loaded = true;
      if (r.ok) { E.summary = r.summary; E.err = ''; }
      else { E.err = r.message || '读取能源汇总失败'; }
      repaint();
    });
  }

  /* ================================================================ 自研设备（ESP32 / ESP8266） */

  function diyRow(v) {
    var online = !!v.online;
    var caps = (v.capabilities || []).join(' / ') || '—';
    var sub = esc(v.host) + ':' + esc(v.port) + ' · ' + esc(v.kind || '—') + (v.room_name ? ' · ' + esc(v.room_name) : '');
    var err = v.last_error ? '<div class="pl-row-err">' + ic('alert-triangle') + '<span>最近错误：' + esc(v.last_error) + '</span></div>' : '';
    var testing = !!D.testing[v.id], removing = !!D.removing[v.id];
    return '<div class="pl-row">'
      + '<div class="pl-row-top"><div class="m-avatar" style="--ab:#E4EEFC;--ac:#2E6FD9">' + ic(v.chip === 'esp8266' ? 'wifi' : 'cpu') + '</div>'
      + '<div class="m-main"><div class="m-name">' + esc(v.name || v.device_id) + '<span class="me-tag ' + (online ? 'ok' : '') + '">' + (online ? '在线' : '离线') + '</span></div>'
      + '<div class="m-sub">' + sub + '</div></div></div>'
      + '<div class="pl-row-meta"><span>' + ic('cpu') + esc(v.device_id) + '</span><span>' + ic('plug-connected') + '能力：' + esc(caps) + '</span>'
      + (v.firmware ? '<span>固件 ' + esc(v.firmware) + '</span>' : '') + (v.model ? '<span>型号 ' + esc(v.model) + '</span>' : '') + '</div>'
      + err
      + '<div class="pl-row-acts"><button class="btn soft pl-mini" data-pl-act="diy-test" data-id="' + esc(v.id) + '"' + (testing ? ' disabled' : '') + '>' + ic('refresh', testing ? 'spin' : '') + (testing ? '测试中…' : '测试连接') + '</button>'
      + '<button class="btn ghost pl-mini" data-pl-act="diy-remove" data-id="' + esc(v.id) + '"' + (removing ? ' disabled' : '') + '>' + ic('x') + (removing ? '删除中…' : '删除') + '</button></div>'
      + '</div>';
  }

  function diySectionHtml() {
    ensureDiy();
    var f = D.form;
    var list = D.list || [];
    var kindOpts = KINDS.map(function (k) { return '<option value="' + k[0] + '"' + (f.kind === k[0] ? ' selected' : '') + '>' + k[1] + '</option>'; }).join('');
    var listHtml;
    if (!isLive()) listHtml = '';
    else if (D.loading && !D.loaded) listHtml = '<div class="pl-state">' + ic('refresh', 'spin') + '<span>正在读取已配对的自研设备…</span></div>';
    else if (D.err) listHtml = '<div class="pl-state warn">' + ic('alert-triangle') + '<span>' + esc(D.err) + '</span></div>';
    else if (!list.length) listHtml = '<div class="pl-state">' + ic('cpu') + '<span>还没有配对的自研设备。设备烧录固件并连上 Wi-Fi 后，在上方填写它的 IP、端口与配对 token。</span></div>';
    else listHtml = list.map(diyRow).join('');

    return '<div class="sec-head sh-diy"><h2 class="sec-title">ESP32 / ESP8266 自研设备</h2><span class="sec-note">' + (list.length ? list.length + ' 台已配对' : '局域网 HTTP 协议') + '</span></div>'
      + '<div class="card pl-card">'
      + '<div class="pl-intro">' + ic('cpu') + '<span>把烧录了栖居自研固件的 ESP32 / ESP8266 接入中枢：设备在局域网内暴露 <code>GET /api/v1/info</code>、<code>GET /api/v1/state</code>、<code>POST /api/v1/command</code>，中枢每 5 秒轮询状态并下发开关命令。</span></div>'
      + '<div class="pl-form">'
      + '<div class="field pl-field"><label for="pl-diy-name">设备名称<em class="lcam-opt">可选，留空用设备自报名称</em></label><input id="pl-diy-name" type="text" maxlength="48" autocomplete="off" placeholder="例如：书房继电器" value="' + esc(f.name) + '" data-pl-field="name"></div>'
      + '<div class="pl-grid2">'
      + '<div class="field pl-field"><label for="pl-diy-host">设备 IP / 主机名</label><input id="pl-diy-host" type="text" maxlength="120" autocomplete="off" placeholder="192.168.1.50" value="' + esc(f.host) + '" data-pl-field="host"></div>'
      + '<div class="field pl-field"><label for="pl-diy-port">HTTP 端口</label><input id="pl-diy-port" type="number" inputmode="numeric" min="1" max="65535" placeholder="80" value="' + esc(f.port) + '" data-pl-field="port"></div>'
      + '</div>'
      + '<div class="pl-grid2">'
      + '<div class="field pl-field"><label for="pl-diy-token">配对 token</label><input id="pl-diy-token" type="password" maxlength="128" autocomplete="off" placeholder="固件里配置的 Bearer token" value="' + esc(f.token) + '" data-pl-field="token"></div>'
      + '<div class="field pl-field"><label for="pl-diy-kind">设备类型</label><select id="pl-diy-kind" data-pl-field="kind">' + kindOpts + '</select></div>'
      + '</div>'
      + '<div class="field pl-field"><label for="pl-diy-room">所属房间<em class="lcam-opt">可选</em></label><input id="pl-diy-room" type="text" maxlength="32" autocomplete="off" placeholder="例如：客厅" value="' + esc(f.room_name) + '" data-pl-field="room_name"></div>'
      + (D.msg ? '<div class="pl-msg' + (D.warn ? ' warn' : '') + '">' + ic(D.warn ? 'alert-triangle' : 'circle-check') + '<span>' + esc(D.msg) + '</span></div>' : '')
      + '<div class="pl-acts"><button class="btn pl-btn" data-pl-act="diy-pair"' + (D.busy ? ' disabled' : '') + '>' + ic(D.busy ? 'refresh' : 'link', D.busy ? 'spin' : '') + (D.busy ? '正在探测并配对…' : '探测并配对') + '</button></div>'
      + '<div class="pl-hint">' + ic('shield-lock') + '<span>配对时中枢会先请求 <code>GET /api/v1/info</code> 校验 token 与协议版本，失败不会保存任何配置；token 加密保存在本机 vault，不会回显到页面。</span></div>'
      + '</div></div>'
      + (isLive() ? '<div class="pl-list">' + listHtml + '</div>' : '');
  }

  /* ================================================================ 能源模块 */

  function fmtNum(v, digits) {
    var n = Number(v || 0);
    if (!isFinite(n)) return '0';
    return n.toFixed(digits == null ? 2 : digits).replace(/\.?0+$/, function (m) { return m.indexOf('.') === 0 ? '' : m; });
  }
  function fmtMoney(v) {
    var n = Number(v || 0);
    return '¥' + n.toFixed(2);
  }
  function fmtTime(ms) {
    if (!ms) return '—';
    var d = new Date(ms);
    function p(n) { return n < 10 ? '0' + n : '' + n; }
    return d.getFullYear() + '-' + p(d.getMonth() + 1) + '-' + p(d.getDate()) + ' ' + p(d.getHours()) + ':' + p(d.getMinutes());
  }

  function energyChart(summary) {
    var buckets = E.range === 'month' ? (summary.monthly || []) : (summary.daily || []);
    if (!buckets.length) return '<div class="pl-state">' + ic('bolt') + '<span>当前口径下没有可绘制的分桶数据</span></div>';
    var maxE = 0, maxC = 0, hasCost = false;
    buckets.forEach(function (b) {
      if (b.electricity_kwh > maxE) maxE = b.electricity_kwh;
      if (b.cost > maxC) maxC = b.cost;
      if (b.has_cost) hasCost = true;
    });
    if (maxE <= 0 && maxC <= 0) return '<div class="pl-state">' + ic('bolt') + '<span>该时间范围内没有用电读数（水 / 气用量见上方卡片）</span></div>';
    var W = 340, H = 150, padL = 6, padR = 6, padB = 26, padT = 12;
    var n = buckets.length, plotW = W - padL - padR, plotH = H - padT - padB;
    var slot = plotW / n, barW = Math.max(3, Math.min(22, slot * 0.62));
    var svg = '<svg class="pl-svg" viewBox="0 0 ' + W + ' ' + H + '" role="img" aria-label="用电量柱状图">';
    svg += '<line x1="' + padL + '" y1="' + (H - padB) + '" x2="' + (W - padR) + '" y2="' + (H - padB) + '" class="pl-axis"/>';
    var step = Math.max(1, Math.ceil(n / 7));
    var pts = [];
    buckets.forEach(function (b, i) {
      var x = padL + slot * i + (slot - barW) / 2;
      var hE = maxE > 0 ? (b.electricity_kwh / maxE) * plotH : 0;
      if (hE > 0) {
        svg += '<rect class="pl-bar" x="' + x.toFixed(1) + '" y="' + (H - padB - hE).toFixed(1) + '" width="' + barW.toFixed(1) + '" height="' + hE.toFixed(1) + '" rx="2"><title>' + esc(b.key) + ' 用电 ' + fmtNum(b.electricity_kwh, 2) + ' kWh' + (b.has_cost ? ' · ' + fmtMoney(b.cost) : '') + '</title></rect>';
      }
      if (i % step === 0 || i === n - 1) {
        svg += '<text class="pl-tick" x="' + (padL + slot * i + slot / 2).toFixed(1) + '" y="' + (H - 8) + '" text-anchor="middle">' + esc(String(b.key).slice(E.range === 'month' ? 2 : 5)) + '</text>';
      }
      if (hasCost && maxC > 0 && b.has_cost) {
        pts.push([padL + slot * i + slot / 2, padT + plotH - (b.cost / maxC) * plotH, b]);
      }
    });
    if (pts.length > 1) {
      svg += '<polyline class="pl-line" points="' + pts.map(function (p) { return p[0].toFixed(1) + ',' + p[1].toFixed(1); }).join(' ') + '"/>';
    }
    pts.forEach(function (p) {
      svg += '<circle class="pl-dot" cx="' + p[0].toFixed(1) + '" cy="' + p[1].toFixed(1) + '" r="2.2"><title>' + esc(p[2].key) + ' 费用 ' + fmtMoney(p[2].cost) + '</title></circle>';
    });
    svg += '</svg>';
    var legend = '<div class="pl-legend"><span><i class="pl-lg-bar"></i>用电量（kWh）</span>' + (hasCost ? '<span><i class="pl-lg-line"></i>费用（元，右轴按最大值缩放）</span>' : '') + '</div>';
    var table = buckets.filter(function (b) { return b.readings > 0; }).slice().reverse().slice(0, 8).map(function (b) {
      return '<div class="pl-brow"><b>' + esc(b.key) + '</b><span>电 ' + fmtNum(b.electricity_kwh, 2) + ' kWh</span>' + (b.water_m3 > 0 ? '<span>水 ' + fmtNum(b.water_m3, 2) + ' m³</span>' : '') + (b.gas_m3 > 0 ? '<span>气 ' + fmtNum(b.gas_m3, 2) + ' m³</span>' : '') + (b.has_cost ? '<span>' + fmtMoney(b.cost) + '</span>' : '') + '</div>';
    }).join('');
    return '<div class="pl-chart">' + svg + legend + '</div>' + (table ? '<div class="pl-buckets">' + table + '</div>' : '');
  }

  function statCard(icon, bg, color, label, value, sub) {
    return '<div class="pl-stat"><div class="icon-tile" style="--tb:' + bg + ';--tc:' + color + '">' + ic(icon) + '</div><div class="pl-stat-main"><span>' + label + '</span><b>' + value + '</b><small>' + sub + '</small></div></div>';
  }

  function energySummaryHtml(s) {
    var el = s.electricity || {}, wa = s.water || {}, ga = s.gas || {};
    var html = '<div class="pl-stats">'
      + statCard('bolt', '#FBEBD3', '#C2781A', '总用电', fmtNum(el.total, 2) + ' <em>' + esc(el.unit || 'kWh') + '</em>', el.readings ? el.readings + ' 条读数 · ' + el.days + ' 天' : '暂无用电读数')
      + statCard('world', '#E4EEFC', '#2E6FD9', '电费', el.has_cost ? fmtMoney(el.cost) : '—', el.has_cost ? ('平均 ' + (el.cost_per_unit != null ? '¥' + el.cost_per_unit.toFixed(2) + '/kWh' : '—')) : '读数未提供费用，不做估算')
      + statCard('droplet', '#E0F2EF', '#0E7C72', '用水', fmtNum(wa.total, 2) + ' <em>' + esc(wa.unit || 'm³') + '</em>', wa.readings ? wa.readings + ' 条读数' + (wa.has_cost ? ' · ' + fmtMoney(wa.cost) : '') : '暂无用水读数')
      + statCard('flame', '#FBE3E3', '#B4453C', '燃气', fmtNum(ga.total, 2) + ' <em>' + esc(ga.unit || 'm³') + '</em>', ga.readings ? ga.readings + ' 条读数' + (ga.has_cost ? ' · ' + fmtMoney(ga.cost) : '') : '暂无燃气读数')
      + '</div>'
      + '<div class="pl-range">' + ic('calendar') + '<span>数据范围：' + (s.range ? esc(s.range.start_date) + ' 至 ' + esc(s.range.end_date) : '—') + ' · 共 ' + s.readings + ' 条读数 · 按北京时间（' + esc(s.timezone || 'Asia/Shanghai') + '）分日/分月</span></div>'
      + '<div class="sec-head sh-echart"><h2 class="sec-title">用电趋势</h2><div class="seg pl-seg" role="group" aria-label="统计口径">'
      + '<button class="' + (E.range === 'day' ? 'active' : '') + '" data-pl-act="energy-range" data-range="day">按日</button>'
      + '<button class="' + (E.range === 'month' ? 'active' : '') + '" data-pl-act="energy-range" data-range="month">按月</button></div></div>'
      + '<div class="card pl-chart-card">' + energyChart(s) + '</div>';
    return html;
  }

  function sourcesHtml(s) {
    var src = (s && s.sources) || [];
    if (!src.length) return '';
    return '<div class="pl-sources">' + src.map(function (n) {
      return '<div class="pl-src ' + (n.available ? 'on' : 'off') + '"><b>' + esc(n.label) + '</b><span>' + esc(n.detail) + '</span></div>';
    }).join('') + '</div>';
  }

  function energyImportHtml(s) {
    var hasData = !!(s && s.has_data);
    return '<div class="sec-head sh-eimp"><h2 class="sec-title">导入读数</h2><span class="sec-note">JSON 数组或 CSV 文本</span></div>'
      + '<div class="card pl-card">'
      + '<div class="pl-intro">' + ic('cloud-upload') + '<span>国网 / 南网 / 水电燃气没有面向个人的公开实时 API，因此这里不伪造读数。请从电网 / 燃气 / 水务官方 App 或账单导出用量后粘贴或上传：支持 JSON 数组 <code>[{ts, kind, value, unit, cost?}]</code> 与 CSV（表头 <code>ts,kind,value,unit,cost</code>，kind 为 electricity / water / gas）。</span></div>'
      + '<div class="field pl-field"><label for="pl-energy-text">读数内容</label><textarea id="pl-energy-text" rows="5" spellcheck="false" placeholder=\'示例 JSON：[{"ts":"2026-01-05","kind":"electricity","value":8.6,"unit":"kWh","cost":4.9}]&#10;示例 CSV：ts,kind,value,unit,cost&#10;2026-01-05,electricity,8.6,kWh,4.9\'>' + esc(E.text) + '</textarea></div>'
      + '<div class="pl-file"><label class="btn soft pl-mini" for="pl-energy-file">' + ic('cloud-upload') + '选择 .json / .csv 文件</label><input id="pl-energy-file" type="file" accept=".json,.csv,.txt,application/json,text/csv,text/plain" hidden><span>' + (E.fileName ? esc(E.fileName) : '也可以直接粘贴到上方文本框') + '</span></div>'
      + (E.msg ? '<div class="pl-msg' + (E.warn ? ' warn' : '') + '">' + ic(E.warn ? 'alert-triangle' : 'circle-check') + '<span>' + esc(E.msg) + '</span></div>' : '')
      + '<div class="pl-acts"><button class="btn pl-btn" data-pl-act="energy-import"' + (E.busy ? ' disabled' : '') + '>' + ic(E.busy ? 'refresh' : 'cloud-upload', E.busy ? 'spin' : '') + (E.busy ? '正在导入…' : '导入读数') + '</button>'
      + (hasData ? '<button class="btn ghost pl-mini" data-pl-act="energy-clear"' + (E.busy ? ' disabled' : '') + '>' + ic('x') + '清空全部读数</button>' : '') + '</div>'
      + '</div>';
  }

  function energyHtml() {
    ensureEnergy();
    var s = E.summary;
    var head = '<div class="page-head"><div><div class="eyebrow">能源 · 手工导入 / 本地计量</div><h1 class="page-title">能源</h1></div></div>';
    if (!isLive()) return head + '<div class="empty">' + ic('bolt') + '<b>未连接家庭中枢</b><span>能源数据由家庭中枢保存与汇总，请先启动 dwelld 并连接后再查看。</span></div>';
    var body = '';
    if (E.err) body += '<div class="pl-state warn">' + ic('alert-triangle') + '<span>' + esc(E.err) + '</span><button class="btn soft pl-mini" data-pl-act="energy-reload">' + ic('refresh') + '重试</button></div>';
    if (E.loading && !E.loaded && !s) body += '<div class="pl-state">' + ic('refresh', 'spin') + '<span>正在读取能源汇总…</span></div>';
    if (s && s.has_data) body += energySummaryHtml(s);
    if (s && !s.has_data) {
      body += '<div class="empty pl-empty">' + ic('bolt') + '<b>还没有能源读数</b><span>尚未导入任何用电 / 用水 / 燃气记录，因此这里不显示任何数字，也不会用示例数据代替。在下方导入官方账单或手工计量的读数后，才会出现真实的日 / 月统计。</span></div>';
    }
    body += energyImportHtml(s);
    body += sourcesHtml(s);
    body += '<div class="add-note">' + ic('info-circle') + '<span>所有读数保存在本机中枢 SQLite（settings <code>energy.readings</code>），只做分日 / 分月求和与费用汇总；未提供费用的读数不参与金额统计，也不按电价估算。</span></div>';
    return head + body;
  }

  /* ================================================================ 交互 */

  function pairDiy() {
    if (D.busy) return;
    var f = D.form;
    var host = String(f.host || '').trim();
    var port = parseInt(f.port, 10);
    var token = String(f.token || '').trim();
    if (!host) { D.msg = '请填写设备 IP 或主机名'; D.warn = true; repaint(); return; }
    if (!(port >= 1 && port <= 65535)) { D.msg = '端口需在 1–65535 之间'; D.warn = true; repaint(); return; }
    if (!token) { D.msg = '请填写固件里配置的配对 token'; D.warn = true; repaint(); return; }
    D.busy = true; D.msg = '正在探测设备（GET /api/v1/info）并配对…'; D.warn = false; repaint();
    live().diyPair({
      name: String(f.name || '').trim(), host: host, port: port, token: token,
      kind: f.kind || 'switch', room_name: String(f.room_name || '').trim() || null
    }).then(function (r) {
      D.busy = false;
      if (r.ok) {
        var d = r.device || {};
        D.msg = '配对成功：' + (d.name || d.device_id || '') + '（' + (d.device_id || '') + '）' + (d.online ? '，已上线' : '，已保存但首次轮询未成功：' + (d.last_error || '设备无响应'));
        D.warn = !d.online;
        D.form = { name: '', host: '', port: f.port, token: '', kind: f.kind, room_name: f.room_name };
        reloadDiy().then(function () { if (live().refresh) live().refresh(); });
      } else {
        D.msg = '配对失败：' + (r.message || '未知错误'); D.warn = true;
      }
      repaint();
    });
  }

  function testDiy(id) {
    if (!id || D.testing[id]) return;
    D.testing[id] = true; D.msg = ''; repaint();
    live().diyTest(id).then(function (r) {
      delete D.testing[id];
      if (r.ok) {
        var d = r.device || {};
        D.msg = (d.name || id) + '：' + (d.online ? '连接正常，已在线' : '设备无响应：' + (d.last_error || '未知错误'));
        D.warn = !d.online;
      } else { D.msg = '测试失败：' + (r.message || '未知错误'); D.warn = true; }
      reloadDiy().then(function () { if (live().refresh) live().refresh(); });
    });
  }

  function removeDiy(id) {
    if (!id || D.removing[id]) return;
    D.removing[id] = true; repaint();
    live().diyRemove(id).then(function (r) {
      delete D.removing[id];
      if (r.ok) { D.msg = '已删除设备 ' + id; D.warn = false; }
      else { D.msg = '删除失败：' + (r.message || '未知错误'); D.warn = true; }
      reloadDiy().then(function () { if (live().refresh) live().refresh(); });
    });
  }

  function refreshEnergy() {
    return live().energySummary().then(function (r) {
      E.loaded = true;
      if (r.ok) { E.summary = r.summary; E.err = ''; } else { E.err = r.message || '读取能源汇总失败'; }
      repaint();
      return r;
    });
  }

  function importEnergy() {
    if (E.busy) return;
    var text = String(E.text || '');
    if (!text.trim()) { E.msg = '请先粘贴 JSON / CSV 读数，或选择文件'; E.warn = true; repaint(); return; }
    E.busy = true; E.msg = '正在导入并汇总…'; E.warn = false; repaint();
    live().energyImport(text).then(function (r) {
      E.busy = false;
      if (r.ok && r.result) {
        var res = r.result;
        E.summary = res.summary || E.summary;
        E.msg = '导入完成：新增 ' + res.added + ' 条' + (res.skipped ? '，跳过重复 ' + res.skipped + ' 条' : '') + '，当前共 ' + res.total + ' 条读数';
        E.warn = false;
        if (res.added > 0) { E.text = ''; E.fileName = ''; }
      } else { E.msg = '导入失败：' + (r.message || '未知错误'); E.warn = true; }
      repaint();
    });
  }

  function clearEnergy() {
    if (E.busy) return;
    E.busy = true; E.msg = ''; repaint();
    live().energyClear().then(function (r) {
      E.busy = false;
      if (r.ok) { E.msg = '已清空全部能源读数'; E.warn = false; return refreshEnergy().then(function () { repaint(); }); }
      E.msg = '清空失败：' + (r.message || '未知错误'); E.warn = true; repaint();
    });
  }

  document.addEventListener('click', function (e) {
    var el = e.target && e.target.closest ? e.target.closest('[data-pl-act]') : null;
    if (!el) return;
    var act = el.getAttribute('data-pl-act');
    if (act === 'diy-pair') { e.preventDefault(); pairDiy(); }
    else if (act === 'diy-test') { e.preventDefault(); testDiy(el.getAttribute('data-id')); }
    else if (act === 'diy-remove') { e.preventDefault(); removeDiy(el.getAttribute('data-id')); }
    else if (act === 'energy-import') { e.preventDefault(); importEnergy(); }
    else if (act === 'energy-clear') { e.preventDefault(); clearEnergy(); }
    else if (act === 'energy-reload') { e.preventDefault(); E.loaded = false; E.loading = false; E.err = ''; ensureEnergy(); repaint(); }
    else if (act === 'energy-range') {
      e.preventDefault();
      var rg = el.getAttribute('data-range') === 'month' ? 'month' : 'day';
      if (rg !== E.range) { E.range = rg; repaint(); }
    }
  });

  document.addEventListener('input', function (e) {
    var t = e.target;
    if (!t || !t.getAttribute) return;
    if (t.id === 'pl-energy-text') { E.text = t.value; return; }
    var fld = t.getAttribute('data-pl-field');
    if (fld && D.form.hasOwnProperty(fld)) { D.form[fld] = t.value; }
  });

  document.addEventListener('change', function (e) {
    var t = e.target;
    if (!t || !t.getAttribute) return;
    var fld = t.getAttribute('data-pl-field');
    if (fld && D.form.hasOwnProperty(fld)) { D.form[fld] = t.value; }
    if (t.id === 'pl-energy-file' && t.files && t.files[0]) {
      var file = t.files[0];
      if (file.size > 2 * 1024 * 1024) { E.msg = '文件超过 2 MB 上限，请拆分后导入'; E.warn = true; repaint(); return; }
      var reader = new FileReader();
      reader.onload = function () {
        E.text = String(reader.result || '');
        E.fileName = file.name;
        E.msg = '已读取 ' + file.name + '（' + Math.max(1, Math.round(file.size / 1024)) + ' KB），点击「导入读数」提交';
        E.warn = false;
        repaint();
      };
      reader.onerror = function () { E.msg = '读取文件失败'; E.warn = true; repaint(); };
      reader.readAsText(file);
    }
  });

  /* ================================================================ 对外接口 */

  QJ.platformLive = {
    diySectionHtml: diySectionHtml,
    energyHtml: energyHtml,
    resetDiy: function () { D.loaded = false; D.loading = false; D.list = null; D.err = ''; },
    energyHasData: function () { return !!(E.summary && E.summary.has_data); },
    energyReadings: function () { return (E.summary && E.summary.readings) || 0; }
  };
})();

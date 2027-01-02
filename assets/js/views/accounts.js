/* 栖居 Dwell-Hub · 账号绑定模块 */
(function () {
  'use strict';
  var QJ = window.QJ, QJS = window.QJS, ui = QJ.ui;
  var ic = ui.ic, esc = ui.esc, tile = ui.tile;
  function renderAccounts() {
    var live = QJ.live || {}, isLive = live.mode === 'live', sim = !!live.simulated;
    var b = QJS.bind;
    if (!b) { b = QJS.bind = { eco: 'xiaomi', account: '', password: '', region: 'cn', addresses: {}, pending: [], result: null, busy: false, error: '', oauthUrl: '', oauthState: '', oauthFlow: '', oauthCode: '', autoRenew: false }; }
    if (b.autoRenew === undefined) b.autoRenew = false;
    var accounts = live.accounts || [];
    var ecoName = { xiaomi: '小米米家', gree: '格力+', midea: '美的美居' };
    var ecoChar = { xiaomi: '米', gree: '格', midea: '美' };
    var ecoColor = { xiaomi: '#FFE9D6|#D8611A', gree: '#E3F2FB|#1E88C7', midea: '#FDEFE3|#C2683A' };
    function fmtTs(ts) {
      if (!ts) return '—';
      try { return new Date(ts).toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false }); } catch (e) { return '—'; }
    }
    var html = '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">账号绑定</span><span class="nav-right"></span></div>'
      + (QJ.homesLive && live.homeName ? '<div class="sec-note" style="padding:0 16px 6px" data-home-marker="' + esc(live.homeId || '') + '">当前家庭：' + esc(live.homeName) + '</div>' : '')
      + '<div class="add-hero"><div class="radar-ic">' + ic('shield-lock') + '</div><div><b>绑定真实生态账号</b><span>米家走官方 OAuth 授权，格力+ / 美的美居用账号密码登录；中枢只把设备列表与本地控制密钥保存到本机加密 vault。</span></div></div>';
    if (!isLive) {
      html += '<div class="info-card"><div class="info-row"><span>当前状态</span><b>未连接家庭中枢</b></div><div class="info-row"><span>说明</span><b>连接中枢后才可使用账号绑定</b></div></div>';
    } else if (sim) {
      html += '<div class="info-card"><div class="info-row"><span>当前状态</span><b>模拟中枢（--sim）</b></div><div class="info-row"><span>说明</span><b>模拟模式不提供真实账号绑定，请用 dwelld --config 配置启动服务</b></div></div>';
    }
    html += '<div class="sec-head" style="margin-top:18px"><h2 class="sec-title" style="font-size:15px">已绑定账号</h2><span class="sec-note">' + accounts.length + ' 个</span></div>';
    if (!accounts.length) {
      html += '<div class="info-card"><div class="info-row"><span>还没有绑定</span><b>' + (isLive && !sim ? '在下方绑定小米米家、格力+ 或美的美居账号' : '—') + '</b></div></div>';
    } else {
      html += '<div class="card list">' + accounts.map(function (a) {
        var cols = (ecoColor[a.ecosystem] || '#EFE9DD|#5B5348').split('|');
        var stLabel = a.status === 'active' ? '已生效' : (a.status === 'needs_reauth' ? '需重新授权' : (a.status === 'needs_setup' ? '待补全' : (a.status || '未知')));
        var stCls = a.status === 'active' ? 'ok' : (a.status === 'needs_reauth' ? 'warn' : '');
        var renewLine = '';
        if (a.auto_renew) {
          renewLine = '自动续期已开启' + (a.last_renewed_at ? ' · 上次 ' + fmtTs(a.last_renewed_at) : '') + (a.expires_at ? ' · 令牌到期 ' + fmtTs(a.expires_at) : '');
        } else if (a.renewable) {
          renewLine = '未开启自动续期';
        }
        var cds = a.cloud_devices || [];
        var canAttachEco = a.ecosystem === 'gree' || a.ecosystem === 'midea';
        var cloudList = cds.length ? '<div class="cloud-dev-wrap"><div class="cloud-dev-head"><span>云端设备清单</span><small>' + cds.length + ' 台 · 本地已接入 ' + cds.filter(function (d) { return d.connected; }).length + ' 台</small></div>'
          + cds.map(function (d) {
            var canAttach = !d.connected && d.has_key && canAttachEco;
            var at = QJS.attach;
            var editing = at && at.eco === a.ecosystem && at.deviceId === d.device_id;
            var row = '<div class="cloud-dev-row"><div class="cloud-dev-main"><b>' + esc(d.name || d.device_id) + '</b><small>' + esc(d.model || d.kind || '') + (d.room_name ? ' · ' + esc(d.room_name) : '') + '</small></div><div class="cloud-dev-side"><span class="cloud-dev-tag ' + (d.connected ? 'ok' : '') + '">' + (d.connected ? '本地已接入' : (d.has_key ? '有密钥 · 待接入' : '仅云端')) + '</span>'
              + (canAttach ? '<button class="cloud-dev-attach auto" data-act="attach-auto" data-eco="' + esc(a.ecosystem) + '" data-device="' + esc(d.device_id) + '"' + (QJS.attachAuto && QJS.attachAuto.busy ? ' disabled' : '') + '>' + ic('refresh', QJS.attachAuto && QJS.attachAuto.busy ? 'spin' : '') + (QJS.attachAuto && QJS.attachAuto.busy ? '正在查找…' : '自动发现并接入') + '</button>' : '')
              + (canAttach ? '<button class="cloud-dev-attach" data-act="attach-open" data-eco="' + esc(a.ecosystem) + '" data-device="' + esc(d.device_id) + '" data-name="' + esc(d.name || d.device_id) + '">' + (editing ? '重新填写' : '填写 IP 接入') + '</button>' : '')
              + '</div></div>';
            var form = '';
            if (editing) {
              form = '<div class="cloud-dev-form"><input type="text" inputmode="decimal" data-attach-ip value="' + esc(at.ip || '') + '" placeholder="设备局域网 IP，例如 192.168.1.50" aria-label="' + esc((d.name || d.device_id) + ' 的局域网 IP') + '">'
                + '<button class="btn" data-act="attach-submit" data-eco="' + esc(a.ecosystem) + '" data-device="' + esc(d.device_id) + '"' + (at.busy ? ' disabled' : '') + '>' + (at.busy ? '正在接入…' : '接入') + '</button>'
                + '<button class="btn soft" data-act="attach-cancel"' + (at.busy ? ' disabled' : '') + '>取消</button>'
                + (at.error ? '<div class="bind-error" style="flex-basis:100%;margin:0">' + ic('alert-triangle') + '<span>' + esc(at.error) + '</span></div>' : '')
                + '</div>';
            }
            return '<div class="cloud-dev-item">' + row + form + '</div>';
          }).join('') + '</div>' : '';
        return '<div class="account-row"><div class="m-avatar" style="--ab:' + cols[0] + ';--ac:' + cols[1] + '">' + (ecoChar[a.ecosystem] || '?') + '</div><div class="m-main"><div class="m-name">' + esc(a.account || '') + '<span class="me-tag ' + stCls + '">' + stLabel + '</span></div><div class="m-sub">' + esc(ecoName[a.ecosystem] || a.ecosystem) + ' · ' + (a.connected_devices || 0) + '/' + (a.devices || 0) + ' 台已连接 · ' + esc(a.region || '') + '</div>'
          + (a.note ? '<div class="m-sub">' + esc(a.note) + '</div>' : '')
          + (renewLine ? '<div class="m-sub">' + esc(renewLine) + '</div>' : '')
          + (a.renew_error ? '<div class="m-sub bind-renew-err">' + ic('alert-triangle') + esc(a.renew_error) + '</div>' : '')
          + (a.renewable ? '<button class="bind-renew-btn" data-act="renew-account" data-eco="' + esc(a.ecosystem) + '"' + (QJS.renewing ? ' disabled' : '') + '>' + ic('refresh', QJS.renewing === a.ecosystem ? 'spin' : '') + (QJS.renewing === a.ecosystem ? '正在续期…' : '立即续期') + '</button>' : '')
          + '<button class="bind-renew-btn" data-act="refresh-account" data-eco="' + esc(a.ecosystem) + '"' + (QJS.refreshing ? ' disabled' : '') + '>' + ic('refresh', QJS.refreshing === a.ecosystem ? 'spin' : '') + (QJS.refreshing === a.ecosystem ? '正在刷新云端清单…' : '刷新云端设备') + '</button>'
          + '</div></div>' + cloudList;
      }).join('') + '</div>';
    }
    if (isLive && !sim) {
      var isXm = b.eco === 'xiaomi';
      html += '<div class="sec-head" style="margin-top:18px"><h2 class="sec-title" style="font-size:15px">绑定新账号</h2></div>'
        + '<div class="card bind-card">'
        + '<div class="room-picks"><button class="room-pick ' + (b.eco === 'xiaomi' ? 'active' : '') + '" data-act="bind-eco" data-eco="xiaomi">小米米家</button><button class="room-pick ' + (b.eco === 'gree' ? 'active' : '') + '" data-act="bind-eco" data-eco="gree">格力+</button><button class="room-pick ' + (b.eco === 'midea' ? 'active' : '') + '" data-act="bind-eco" data-eco="midea">美的美居</button></div>';
      if (isXm) {
        if (!b.pending.length && !b.oauthUrl) {
          html += '<div class="add-note" style="margin:0">' + ic('info-circle') + '<span>小米米家使用内置的官方 OAuth 客户端，无需申请开放平台凭证：点击下方按钮生成授权链接，在浏览器登录小米账号并同意授权；跳转后页面可能打不开（地址是 homeassistant.local），属正常现象，把浏览器地址栏的完整地址或其中的 code 粘贴回来即可。</span></div>';
        }
        if (b.oauthUrl && !b.pending.length) {
          html += '<div class="field"><label>第一步 · 打开授权页面</label><a class="bind-oauth-link" href="' + esc(b.oauthUrl) + '" target="_blank" rel="noopener noreferrer">' + ic('link') + '<span>在浏览器打开小米授权页</span></a><div class="m-sub" style="margin-top:6px;overflow-wrap:anywhere">若浏览器没有自动打开，请复制此链接：<br>' + esc(b.oauthUrl) + '</div></div>'
            + (b.oauthAuto
              ? '<div class="add-note" style="margin:0 0 12px">' + ic('circle-check') + '<span><b>自动回调已就绪</b>：保持本页打开。在浏览器完成小米登录并同意授权后，中枢会自动接收回调、绑定账号并刷新设备，无需复制粘贴。</span></div>'
                + '<div class="m-sub" style="margin:0 0 10px">如果浏览器提示无法访问回调地址，或等待超过 1 分钟仍未完成，可把地址栏里的完整回调地址粘贴到下方手动完成：</div>'
              : '<div class="add-note" style="margin:0 0 12px">' + ic('info-circle') + '<span>看到「无法访问此网站 / 找不到 homeassistant.local 的 DNS 地址」是正常的：那是授权完成后的回调页。不要关掉那个标签页，按 <b>Ctrl+L</b> 后 <b>Ctrl+C</b> 复制地址栏里的完整地址（必须包含 <b>?code=…&amp;state=…</b>），回到本页粘贴到下面。</span></div>')
            + '<div class="field"><label for="bind-oauth-code">' + (b.oauthAuto ? '手动兜底 · 粘贴回调地址或授权码' : '第二步 · 粘贴回调地址或授权码') + '</label><input id="bind-oauth-code" type="text" maxlength="2048" value="' + esc(b.oauthCode || '') + '" data-bind-field="oauthCode" autocomplete="off" placeholder="http://homeassistant.local:8123/?code=…&state=…"><button class="btn soft bind-paste" type="button" data-act="bind-paste">' + ic('copy') + '<span>从剪贴板读取并回填</span></button></div>'
            + '<div class="add-note" style="margin:0">' + ic('shield-lock') + '<span>授权链接 15 分钟内有效；state 由中枢校验，授权码只能使用一次。</span></div>';
        }
      } else {
        html += '<div class="field"><label for="bind-account">账号（手机号 / 邮箱）</label><input id="bind-account" type="text" maxlength="64" value="' + esc(b.account) + '" autocomplete="username" data-bind-field="account" placeholder="与官方 App 登录账号一致"></div>'
          + '<div class="field"><label for="bind-password">密码</label><input id="bind-password" type="password" maxlength="128" value="' + esc(b.password) + '" autocomplete="current-password" data-bind-field="password" placeholder="' + (b.pending.length ? (b.eco === 'midea' ? '已保存密钥，可留空直接补 IP' : '再次提交仍需校验密码，不会保存') : '只在绑定请求中使用，默认不保存') + '"></div>'
          + (b.eco === 'gree'
            ? '<div class="field"><label for="bind-region">格力云区域</label><select id="bind-region" data-bind-field="region">' + [['cn','中国（cn）'],['as','亚洲（as）'],['eu','欧洲（eu）'],['us','北美（us）'],['au','澳洲（au）']].map(function (r) { return '<option value="' + r[0] + '"' + (b.region === r[0] ? ' selected' : '') + '>' + r[1] + '</option>'; }).join('') + '</select></div>'
            : '<div class="add-note" style="margin:0">' + ic('info-circle') + '<span>美的仅支持中国大陆（cn）账号。首次提交返回设备列表后，需要为每台设备填写同一局域网内的 IP。</span></div>')
          + '<label class="bind-renew"><input type="checkbox" data-bind-field="autoRenew"' + (b.autoRenew ? ' checked' : '') + '><span>加密保存凭据以自动续期（默认关闭）</span></label>'
          + '<div class="add-note" style="margin:0">' + ic('shield-lock') + '<span>' + (b.autoRenew ? '勾选后密码会加密保存在本机 vault（与设备密钥同级），仅用于到期自动重新登录并轮换本地控制密钥。' : '不勾选时密码只在本次登录请求中使用，不落盘；到期后需手动重新绑定。') + '</span></div>';
      }
      if (b.pending.length) {
        html += '<div class="sec-head" style="margin-top:4px"><h2 class="sec-title" style="font-size:14px">' + (isXm ? '补全中枢网关 IP' : '补全设备 IP') + '</h2></div>' + b.pending.map(function (pd) {
          return '<div class="field bind-pending"><label for="bind-ip-' + esc(pd.device_id) + '">' + esc(pd.name || pd.device_id) + ' <small>' + esc(pd.kind || '') + ' · ' + esc(pd.reason || '') + '</small></label><input id="bind-ip-' + esc(pd.device_id) + '" type="text" inputmode="decimal" value="' + esc(b.addresses[pd.device_id] || '') + '" data-bind-ip="' + esc(pd.device_id) + '" placeholder="例如 192.0.2.50"></div>';
        }).join('');
      }
      if (b.error) html += '<div class="bind-error">' + ic('alert-triangle') + '<span>' + esc(b.error) + '</span></div>';
      if (b.result) {
        if (!b.pending.length) html += '<div class="bind-success">' + ic('circle-check') + '<span>已新增 ' + (b.result.added_devices || 0) + ' 台设备</span></div>';
        (b.result.warnings || []).forEach(function (w) { html += '<div class="m-sub">' + esc(w) + '</div>'; });
      }
      var btnLabel = isXm ? (b.pending.length ? '保存中枢 IP 并接入' : (b.oauthUrl ? '完成授权并读取米家设备' : '生成米家授权链接')) : (b.pending.length ? '保存 IP 并继续接入' : '绑定账号');
      html += '<button class="btn" data-act="bind-submit"' + (b.busy ? ' disabled' : '') + '>' + ic(b.busy ? 'refresh' : 'key', b.busy ? 'spin' : '') + (b.busy ? (isXm && b.oauthUrl ? '正在完成授权并连接中枢…' : '正在连接生态云…') : btnLabel) + '</button>'
        + '</div>';
    }
    html += '<div class="add-note">' + ic('shield-lock') + '<span>设备本地密钥加密保存在中枢数据目录的 vault 中。米家授权令牌与客户端证书同样只存于 vault；勾选自动续期后格力/美的密码才会加密落盘。</span></div>';
    return html;
  }
  QJ.registerModule({ id: 'accounts', route: 'accounts', title: '账号绑定', view: renderAccounts });
})();

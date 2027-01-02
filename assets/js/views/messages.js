/* 栖居 Dwell-Hub · 消息中心模块 */
(function () {
  'use strict';
  var QJ = window.QJ, ui = QJ.ui;
  var ic = ui.ic, messageRow = ui.messageRow;
  /* ================================================================ 消息中心 */
  function renderMessages() {
    var msgs = QJ.store.messages, unread = QJ.unreadCount();
    var html = '<div class="nav"><button class="nav-btn" data-back aria-label="返回">' + ic('arrow-left') + '</button><span class="nav-title">消息中心</span><span class="nav-right"><button class="nav-text" data-act="mark-all"' + (unread ? '' : ' disabled') + '>全部已读</button></span></div>'
      + '<div class="msg-summary"><b>' + (unread ? unread + ' 条未读' : '全部已读') + '</b><span>·</span><span>共 ' + msgs.length + ' 条消息</span></div>'
      + (QJ.live && QJ.live.mode === 'live' ? '<div class="tip-card">' + ic('info-circle') + '<span>消息由家庭中枢实时生成并持久化：布防告警、设备离线与自动化执行记录都会出现在这里。</span></div>' : '');
    if (!msgs.length) return html + '<div class="empty">' + ic('bell') + '<b>暂时没有消息</b><span>设备告警、门锁事件与自动化执行结果都会出现在这里</span></div>';
    var days = [];
    msgs.forEach(function (m) { if (days.indexOf(m.day) < 0) days.push(m.day); });
    days.forEach(function (day) {
      html += '<div class="msg-day">' + day + '</div><div class="msg-list">' + msgs.filter(function (m) { return m.day === day; }).map(messageRow).join('') + '</div>';
    });
    return html;
  }
  QJ.registerModule({ id: 'messages', route: 'messages', title: '消息中心', view: renderMessages });
})();

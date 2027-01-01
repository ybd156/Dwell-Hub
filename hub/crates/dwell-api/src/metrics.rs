//! 运行期连接计数。供健康检查、守护进程观测与测试验证 WebSocket 任务不泄漏。

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Debug, Default)]
struct Inner {
    ws_active: AtomicUsize,
    ws_total: AtomicU64,
}

/// 可克隆的轻量指标句柄。
#[derive(Clone, Debug, Default)]
pub struct ApiMetrics {
    inner: Arc<Inner>,
}

impl ApiMetrics {
    /// 当前存活的 WebSocket 连接任务数。
    pub fn ws_active(&self) -> usize {
        self.inner.ws_active.load(Ordering::SeqCst)
    }

    /// 进程启动以来接受过的 WebSocket 连接总数。
    pub fn ws_total(&self) -> u64 {
        self.inner.ws_total.load(Ordering::SeqCst)
    }

    pub(crate) fn ws_started(&self) {
        self.inner.ws_total.fetch_add(1, Ordering::SeqCst);
        self.inner.ws_active.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn ws_finished(&self) {
        self.inner.ws_active.fetch_sub(1, Ordering::SeqCst);
    }
}

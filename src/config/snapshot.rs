//! 快照槽：`Arc<T>` 共享快照 + 文件检查节流（**拉模式**）。
//!
//! 服务端常见形态：配置 / 白名单在每个请求上都要读，但文件不能每请求都 `stat`。
//! 本类型把这段样板收成一处（DH.CentralControl 的 `ConfigStore` 与 `SettingsStore`
//! 各写过一遍，现已下沉）：
//!
//! - 热路径 [`SharedSnapshot::get`] / [`SharedSnapshot::throttled_refresh`]：一次读锁 + 引用计数克隆，
//!   **零深拷贝**；文件检查最多每 `interval_ms` 一次（`0` = 每次都检查）；
//! - [`SharedSnapshot::refresh`]：低频路径（面板 / CLI / 作业）要求「外部一改就生效」时用；
//! - [`SharedSnapshot::publish`]：程序自己改了配置后立即换快照（不必等节流窗口）。
//!
//! **与 [`ConfigWatcher`](super::ConfigWatcher) 的分工**：
//! `ConfigWatcher` 是**后台线程 + 轮询的推模式**（默认 3 秒），适合「变化即重建运行时」；
//! 本类型是**请求驱动的拉模式** —— 没有请求就没有任何 `stat`，符合「非必要不做周期性劳作」。
//! 需要「文件变化 → 回调」时用 `ConfigWatcher`；需要「高频读、偶尔换」时用本类型。
//!
//! `loader` 只负责「怎么判断/读出变化」（`TomlConfig::is_stale`、`FileStamp` 比对、
//! XML/JSON 解析……），本类型不碰 IO、不引入任何格式依赖。
//!
//! ```no_run
//! use dhrust::config::SharedSnapshot;
//!
//! let snap = SharedSnapshot::new(vec![String::from("127.0.0.1")], 500);
//! // 热路径：节流后的快照（没到点直接给当前 Arc，不碰文件）
//! let list = snap.throttled_refresh(|| None::<Vec<String>>);
//! assert_eq!(list.len(), 1);
//! // 保存后立即生效
//! snap.publish(vec![String::from("10.0.0.1")]);
//! ```

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use crate::sync;

/// `Arc<T>` 共享快照 + 检查节流门（拉模式，不启线程）。
pub struct SharedSnapshot<T: Send + Sync + 'static> {
    value: RwLock<Arc<T>>,
    /// 上次做「到点检查」的时刻（毫秒，相对 `origin`）
    last_check_ms: AtomicU64,
    origin: Instant,
    interval_ms: u64,
}

impl<T: Send + Sync + 'static> SharedSnapshot<T> {
    /// 用初始值建快照槽（`interval_ms` 为检查节流间隔，`0` = 每次都检查）。
    pub fn new(initial: T, interval_ms: u64) -> SharedSnapshot<T> {
        SharedSnapshot {
            value: RwLock::new(Arc::new(initial)),
            last_check_ms: AtomicU64::new(0),
            origin: Instant::now(),
            interval_ms,
        }
    }

    /// 读当前快照（热路径：一次读锁 + 引用计数克隆，零深拷贝、零文件操作）。
    pub fn get(&self) -> Arc<T> {
        sync::read(&self.value).clone()
    }

    /// 到点才检查：距上次不足 `interval_ms` 直接返回当前快照；
    /// 到点则推进时间戳并执行 `loader`。
    ///
    /// `loader` 返回 `Some(v)` 表示确实换成新值，`None` 表示没变化（复用旧 `Arc`，零分配）。
    pub fn throttled_refresh<F>(&self, loader: F) -> Arc<T>
    where
        F: FnOnce() -> Option<T>,
    {
        let now = self.origin.elapsed().as_millis() as u64;
        let last = self.last_check_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= self.interval_ms {
            // 先推进时间戳再检查（并发下最多多查一次，不会漏查）
            self.last_check_ms.store(now, Ordering::Relaxed);
            return self.refresh(loader);
        }
        self.get()
    }

    /// 立即检查（低频路径，如面板 / CLI 要求「外部一改就生效」）。
    pub fn refresh<F>(&self, loader: F) -> Arc<T>
    where
        F: FnOnce() -> Option<T>,
    {
        match loader() {
            Some(value) => self.publish(value),
            None => self.get(),
        }
    }

    /// 换快照（保存 / 重载后立即生效），返回新快照。
    pub fn publish(&self, value: T) -> Arc<T> {
        let fresh = Arc::new(value);
        *sync::write(&self.value) = fresh.clone();
        fresh
    }

    /// 节流间隔（毫秒）。
    pub fn interval_ms(&self) -> u64 {
        self.interval_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn throttled_refresh_skips_checks_inside_the_window() {
        let calls = AtomicUsize::new(0);
        let snap = SharedSnapshot::new(1u32, 500);
        // 距上次（0）不足 500ms → 不检查，直接返回旧快照
        let first = snap.throttled_refresh(|| {
            calls.fetch_add(1, Ordering::Relaxed);
            Some(2)
        });
        assert_eq!(*first, 1, "窗口内不检查、不换值");
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        // 立即检查（低频路径）不看窗口
        let now = snap.refresh(|| {
            calls.fetch_add(1, Ordering::Relaxed);
            Some(3)
        });
        assert_eq!(*now, 3);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(snap.get().as_ref(), &3, "publish 后热路径立即可见");
        assert_eq!(snap.interval_ms(), 500);
    }

    #[test]
    fn loader_returning_none_keeps_the_old_snapshot_arc() {
        let snap = SharedSnapshot::new(String::from("old"), 0);
        let before = snap.get();
        let after = snap.refresh(|| None);
        assert!(
            Arc::ptr_eq(&before, &after),
            "没变化时应复用同一个 Arc（零分配、零深拷贝）"
        );
        assert_eq!(after.as_str(), "old");

        let changed = snap.refresh(|| Some(String::from("new")));
        assert_eq!(changed.as_str(), "new");
        assert_eq!(snap.get().as_str(), "new");

        // interval=0 时每次都检查（总是调用 loader）
        let calls = AtomicUsize::new(0);
        for _ in 0..3 {
            snap.throttled_refresh(|| {
                calls.fetch_add(1, Ordering::Relaxed);
                None
            });
        }
        assert_eq!(calls.load(Ordering::Relaxed), 3, "interval=0 不节流");
        assert_eq!(snap.interval_ms(), 0);
    }
}

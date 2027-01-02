//! 攒批写队列（[`BatchQueue`]）：请求侧只入队（内存、无 IO），后台线程攒批落库。
//!
//! 适用场景：高频写入（心跳 / 用量 / 审计明细）时，逐条 `INSERT` 会把磁盘 IO 放大成
//! 「写入次数 = 请求数」。改成：
//! - 请求完成 → [`BatchQueue::push`]：只做一次 `Vec::push`（锁内纳秒级），满批立刻唤醒写手；
//! - 后台写手每 `interval` 醒一次（或收到满批唤醒），把缓冲整批交给 `flush` 回调；
//! - 进程退出前（在线升级 / Ctrl+C / SIGTERM）必须调 [`BatchQueue::shutdown`]，它把缓冲
//!   **同步**写完再返回。
//!
//! **重置语义**：[`BatchQueue::discard_pending`] 清缓冲并推进 `epoch`，让「已被写手取走、
//! 尚未落库」的在途批次在落库前被丢弃（面板「重置全部统计」要用它，否则旧数据会在清库后
//! 又被写回）。
//!
//! 下沉自 Pek.DeepSeekProxy `usage_queue::UsageQueue`（2026-12-29；纯队列骨架 +
//! 计数 + 退出刷盘，业务类型由泛型 `T` 提供）。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// 一批的落库结果
#[derive(Debug, Clone, Default)]
pub struct BatchResult {
    /// 成功写入条数
    pub written: usize,
    /// 失败原因（空 = 全部成功；非空时队列按 `批大小 - written` 计失败数并打 `warn!`）
    pub errors: Vec<String>,
}

impl BatchResult {
    /// 全批成功
    ///
    /// # 参数
    /// - `written`：成功条数。
    ///
    /// # 返回值
    /// 无错误的落库结果。
    pub fn all(written: usize) -> Self {
        Self {
            written,
            errors: Vec::new(),
        }
    }
}

/// 落库回调：整批交给它写库（同步阻塞函数，在写手线程里执行）
type FlushFn<T> = Box<dyn Fn(Vec<T>) -> BatchResult + Send + Sync>;

/// 攒批写队列（详见模块文档）
pub struct BatchQueue<T> {
    name: String,
    max_batch: usize,
    interval: Duration,
    pending: Mutex<Vec<T>>,
    wake: Condvar,
    epoch: AtomicU64,
    pushed: AtomicU64,
    written: AtomicU64,
    failed: AtomicU64,
    dropped: AtomicU64,
    closed: AtomicBool,
    flush: FlushFn<T>,
}

impl<T: Send + 'static> BatchQueue<T> {
    /// 启动队列与后台写手（写手线程随进程存活，直到 [`Self::shutdown`] 或进程退出）
    ///
    /// # 参数
    /// - `name`：队列名（线程名 `<name>-writer`；日志前缀 `[<name>]`）。
    /// - `max_batch`：攒到多少条立刻唤醒写手（`<1` 按 1 处理）。
    /// - `interval`：攒批间隔（请求稀疏时也不至于迟迟不落库；`0` 按 200ms 处理）。
    /// - `flush`：整批落库回调（**同步阻塞**，返回值给出成功条数与失败原因）。
    ///
    /// # 返回值
    /// 队列句柄（可跨线程共享）。
    pub fn start<F>(name: &str, max_batch: usize, interval: Duration, flush: F) -> Arc<Self>
    where
        F: Fn(Vec<T>) -> BatchResult + Send + Sync + 'static,
    {
        let queue = Arc::new(Self {
            name: name.to_string(),
            max_batch: max_batch.max(1),
            interval: if interval.is_zero() {
                Duration::from_millis(200)
            } else {
                interval
            },
            pending: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            epoch: AtomicU64::new(0),
            pushed: AtomicU64::new(0),
            written: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            flush: Box::new(flush),
        });

        let writer = Arc::clone(&queue);
        crate::threading::spawn_named(&format!("{name}-writer"), move || writer.run());
        queue
    }

    /// 入队一条（满批立刻唤醒写手；不做 IO、不等数据库）
    ///
    /// # 参数
    /// - `item`：待落库数据。
    pub fn push(&self, item: T) {
        self.pushed.fetch_add(1, Ordering::Relaxed);

        let full = {
            let mut pending = self.lock_pending();
            pending.push(item);
            pending.len() >= self.max_batch
        };

        if full {
            self.wake.notify_one();
        }
    }

    /// 运行期计数：`(已入队, 已落库, 失败)`（累计，自启动起）
    ///
    /// # 返回值
    /// `pushed / written / failed` 三元组。
    pub fn counters(&self) -> (u64, u64, u64) {
        (
            self.pushed.load(Ordering::Relaxed),
            self.written.load(Ordering::Relaxed),
            self.failed.load(Ordering::Relaxed),
        )
    }

    /// 因 `discard_pending` 作废的在途条数（累计）
    ///
    /// # 返回值
    /// 被丢弃的条数（既不计 written 也不计 failed）。
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// 缓冲里还有多少条没落库（对账用）
    ///
    /// # 返回值
    /// 当前待写条数。
    pub fn pending_len(&self) -> usize {
        self.lock_pending().len()
    }

    /// 丢弃缓冲中的待写数据，并作废**已被写手取走、尚未落库**的在途批次。
    ///
    /// 顺序很重要：**先**清缓冲再递增 `epoch` —— 写手要么取到空批次，要么取到旧代数的批次
    /// （落库前被丢弃）。复位完成后的新数据照常入队落库。
    ///
    /// # 返回值
    /// 本次从缓冲里丢弃的条数。
    pub fn discard_pending(&self) -> usize {
        let count = {
            let mut pending = self.lock_pending();
            let count = pending.len();
            pending.clear();
            count
        };
        self.epoch.fetch_add(1, Ordering::SeqCst);
        count
    }

    /// 退出前同步刷盘（在线升级、Ctrl+C/SIGTERM）：返回本次写入条数
    ///
    /// 直接在当前线程阻塞调用 `flush`（进程即将退出，几百毫秒可接受），**不依赖异步运行时**；
    /// 同时关闭写手（再调一次返回 0，幂等）。
    ///
    /// # 返回值
    /// 本次成功写入的条数。
    pub fn shutdown(&self) -> usize {
        self.closed.store(true, Ordering::SeqCst);
        self.wake.notify_all();

        let batch = {
            let mut pending = self.lock_pending();
            std::mem::take(&mut *pending)
        };
        if batch.is_empty() {
            return 0;
        }
        self.deliver_written(batch)
    }

    /// 写手主循环（线程内）
    fn run(&self) {
        loop {
            let (batch, epoch) = {
                let guard = self.lock_pending();
                let limit = self.max_batch;
                let (mut guard, _) = self
                    .wake
                    .wait_timeout_while(guard, self.interval, |items| {
                        items.len() < limit && !self.closed.load(Ordering::SeqCst)
                    })
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let epoch = self.epoch.load(Ordering::SeqCst);
                (std::mem::take(&mut *guard), epoch)
            };

            if !batch.is_empty() {
                self.deliver(batch, epoch);
            }

            if self.closed.load(Ordering::SeqCst) {
                break;
            }
        }
    }

    /// 落库一批（先比对重置代数）
    fn deliver(&self, batch: Vec<T>, epoch: u64) {
        let count = batch.len();
        // 取走之后发生过「重置统计」：这批属于重置前的数据，落库前丢弃
        if epoch != self.epoch.load(Ordering::SeqCst) {
            self.dropped.fetch_add(count as u64, Ordering::Relaxed);
            crate::info!(
                "[{}] 重置统计：丢弃重置前已取走的在途批次 {count} 条",
                self.name
            );
            return;
        }
        self.deliver_written(batch);
    }

    /// 真正调用 `flush` 并记账（含 panic 兜底：写手线程不能因此静默死掉）
    fn deliver_written(&self, batch: Vec<T>) -> usize {
        let count = batch.len();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.flush)(batch)));
        match result {
            Ok(outcome) => self.apply(outcome, count),
            Err(_) => {
                self.failed.fetch_add(count as u64, Ordering::Relaxed);
                crate::warn!(
                    "[{}] 批量写库回调 panic，本批 {count} 条未写库（需核对账目）",
                    self.name
                );
                0
            }
        }
    }

    /// 记账：成功 + 失败 + 失败原因日志
    fn apply(&self, result: BatchResult, count: usize) -> usize {
        self.written
            .fetch_add(result.written as u64, Ordering::Relaxed);
        if !result.errors.is_empty() {
            self.failed
                .fetch_add(count.saturating_sub(result.written) as u64, Ordering::Relaxed);
            crate::warn!(
                "[{}] 批量写库部分失败 成功={}/{} 原因={}",
                self.name,
                result.written,
                count,
                result.errors.join("；")
            );
        }
        result.written
    }

    /// 取缓冲锁（中毒时取回内部值继续运行）
    fn lock_pending(&self) -> MutexGuard<'_, Vec<T>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// 等条件成立（最长 `max_ms` 毫秒；测试用轮询，避免固定 sleep 的假失败）
    fn wait_until(max_ms: u64, check: impl Fn() -> bool) -> bool {
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_millis(max_ms) {
            if check() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        check()
    }

    #[test]
    fn flushes_batch_by_interval_and_counts() {
        let seen = Arc::new(Mutex::new(Vec::<i32>::new()));
        let recorder = Arc::clone(&seen);
        let queue = BatchQueue::start("t-flush", 100, Duration::from_millis(20), move |batch| {
            let n = batch.len();
            recorder.lock().unwrap().extend(batch);
            BatchResult::all(n)
        });

        queue.push(1);
        queue.push(2);
        // 等「落库 + 记账」都完成再断言（只等回调内计数会有竞态）
        assert!(
            wait_until(2_000, || queue.counters() == (2, 2, 0)),
            "达到间隔必须自动落库并记账"
        );
        assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
        assert_eq!(queue.pending_len(), 0);
        assert_eq!(queue.shutdown(), 0);
        assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
    }

    #[test]
    fn full_batch_wakes_writer_without_waiting_interval() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let queue = BatchQueue::start("t-full", 2, Duration::from_secs(30), move |batch| {
            counter.fetch_add(batch.len(), Ordering::SeqCst);
            BatchResult::all(batch.len())
        });

        queue.push(1);
        queue.push(2);
        assert!(
            wait_until(2_000, || hits.load(Ordering::SeqCst) == 2),
            "满批应立刻唤醒写手（不必等 30 秒间隔）"
        );
        assert_eq!(queue.shutdown(), 0);
    }

    #[test]
    fn shutdown_flushes_synchronously() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        // 间隔很长：只能靠 shutdown 刷盘
        let queue = BatchQueue::start("t-shutdown", 100, Duration::from_secs(30), move |batch| {
            let n = batch.len();
            counter.fetch_add(n, Ordering::SeqCst);
            BatchResult::all(n)
        });

        queue.push(7);
        queue.push(8);
        assert_eq!(queue.shutdown(), 2, "shutdown 必须同步写出并返回条数");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(queue.shutdown(), 0, "再次调用幂等（缓冲已空）");
    }

    #[test]
    fn discard_pending_drops_buffered_items() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let queue = BatchQueue::start("t-discard", 100, Duration::from_secs(30), move |batch| {
            counter.fetch_add(batch.len(), Ordering::SeqCst);
            BatchResult::all(batch.len())
        });

        queue.push(1);
        queue.push(2);
        assert_eq!(queue.discard_pending(), 2, "缓冲里的 2 条应被清掉");
        assert_eq!(queue.pending_len(), 0);
        assert_eq!(queue.shutdown(), 0, "被丢弃的不会落库");
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        // 丢弃的既不算 written 也不算 failed
        let (pushed, written, failed) = queue.counters();
        assert_eq!((pushed, written, failed), (2, 0, 0));
    }

    /// 重置之后新到的数据照常落库（`epoch` 只作废旧批次，不阻塞后续写入）
    #[test]
    fn writes_after_discard_still_land() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let queue = BatchQueue::start("t-after-reset", 1, Duration::from_secs(30), move |batch| {
            counter.fetch_add(batch.len(), Ordering::SeqCst);
            BatchResult::all(batch.len())
        });

        queue.push(1);
        queue.discard_pending();
        queue.push(2);
        assert!(
            wait_until(2_000, || hits.load(Ordering::SeqCst) >= 1),
            "复位后的新数据必须照常落库"
        );
        let (pushed, written, failed) = queue.counters();
        assert_eq!(pushed, 2);
        assert_eq!(failed, 0);
        assert!(written >= 1, "至少新数据的一条要写进去：written={written}");
        let _ = queue.shutdown();
    }

    #[test]
    fn partial_failure_counts_failed_and_keeps_written() {
        let queue = BatchQueue::start("t-partial", 10, Duration::from_secs(30), |batch| BatchResult {
            written: batch.len() - 1,
            errors: vec!["模拟失败".to_string()],
        });

        queue.push(1);
        queue.push(2);
        assert_eq!(queue.shutdown(), 1, "返回成功条数");
        assert_eq!(queue.counters(), (2, 1, 1));
    }

    #[test]
    fn panic_in_flush_does_not_kill_counters() {
        let queue = BatchQueue::start("t-panic", 10, Duration::from_secs(30), |_batch: Vec<i32>| {
            panic!("模拟写库 panic")
        });

        queue.push(1);
        assert_eq!(queue.shutdown(), 0);
        let (pushed, written, failed) = queue.counters();
        assert_eq!((pushed, written, failed), (1, 0, 1));
    }
}

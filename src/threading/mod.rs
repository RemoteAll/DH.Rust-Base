//! 线程与定时调度，对应 DH.NCore `NewLife.Threading`。
//!
//! - [`Cron`]：轻量级 Cron 表达式，语义对齐 C# `NewLife.Threading.Cron`
//! - [`Timer`] / [`TimerScheduler`]：不可重入定时器与调度器，语义对齐 C# `TimerX` / `TimerScheduler`
//! - [`BatchQueue`]：攒批写队列（入队无 IO、后台按条数/间隔攒批落库、退出前同步刷盘）

mod batch_queue;
mod blocking_queue;
mod cron;
mod scheduler;

pub use batch_queue::{BatchQueue, BatchResult};
pub use blocking_queue::BlockingQueue;
pub use cron::Cron;
pub use scheduler::{set_global_time_source, tick_count64, Timer, TimerScheduler};

/// 启动命名线程（线程名便于排查；创建失败时 panic，与 `std::thread::spawn` 一致）。
pub fn spawn_named<F, T>(name: &str, f: F) -> std::thread::JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(f)
        .unwrap_or_else(|e| panic!("创建线程 {name} 失败：{e}"))
}

/// 启动「周期运行自检」日志：每隔 `interval_secs` 秒用 `describe()` 生成一行并 `info!` 输出。
///
/// 用途：长驻服务（Agent / 同步工具 / 面板后端）在无人值守时，凭日志就能确认
/// 「进程还活着、配置还是那套」——不必额外开接口、也不必靠猜。
///
/// **资源口径（重要）**：只写一行日志，`describe` 在定时线程里被调用，
/// 因此它必须**只取内存数据**（配置快照、计数器）；**不要**在里面读库、探测网络或刷缓存，
/// 否则周期任务本身会变成负担。间隔默认给 600 秒级即可。
///
/// 日志正文由调用方拼（各自字段不同），本函数只负责「按间隔触发 + 命名 + 关停语义」，
/// 避免每个项目各写一份定时器骨架（2026-11-29 由 HlkUasSyncApi / HlktechUAS 两份实现下沉）。
///
/// # 参数
/// - `name`：定时器名（出现在定时器名称里，便于排查；建议用 `health-log` 这类短横线名）。
/// - `interval_secs`：间隔秒数；**0 = 关闭**（不建定时器，只打一条说明）。
/// - `describe`：生成日志正文，每跳调用一次。
///
/// # 返回值
/// 定时器句柄——**调用方必须持有**（例如赋给 `let _timer = ...` 或存进应用状态），
/// 被 drop 会停止调度；`interval_secs` 为 0 时返回 `None`。
pub fn start_periodic_log<F>(name: &str, interval_secs: u64, describe: F) -> Option<Timer>
where
    F: Fn() -> String + Send + Sync + 'static,
{
    if interval_secs == 0 {
        crate::info!("周期自检日志已关闭（{name}，interval=0）");
        return None;
    }
    let period_ms = (interval_secs * 1000) as i64;
    let timer = Timer::new(period_ms, period_ms, move |_timer| {
        crate::info!("{}", describe());
    })
    .with_name(name);
    Some(timer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_named_sets_thread_name() {
        let handle = spawn_named("dhrust-test", || {
            std::thread::current().name().map(str::to_string)
        });
        assert_eq!(handle.join().unwrap().as_deref(), Some("dhrust-test"));
    }

    #[test]
    fn periodic_log_disabled_when_zero() {
        let timer = start_periodic_log("periodic-log-off", 0, || "x".to_string());
        assert!(timer.is_none());
    }

    #[test]
    fn periodic_log_fires_after_interval() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;

        let hits = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&hits);
        let timer = start_periodic_log("periodic-log-test", 1, move || {
            counter.fetch_add(1, Ordering::SeqCst);
            "自检：测试".to_string()
        });
        assert!(timer.is_some(), "非 0 间隔应创建定时器");
        // 首跳延迟 = 周期（1s）；最多等 3 秒（避免慢机器误判）
        for _ in 0..30 {
            if hits.load(Ordering::SeqCst) > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(
            hits.load(Ordering::SeqCst) > 0,
            "周期回调未按时执行（1s 间隔等 3s 仍未触发）"
        );
        drop(timer);
    }
}

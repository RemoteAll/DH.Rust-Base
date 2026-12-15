//! 配置文件存储（`TomlConfigStore<T>`，`feature = "toml"`）。
//!
//! `TomlConfig<T>` 负责“单个文件句柄”的加载/保存/热加载；本类型在它之上补上
//! **共享快照 + 文件句柄** 的常用编排，供服务/库的 Facade 直接复用：
//!
//! - 打开（或按模板生成）配置文件，并把当前值放入 `Arc<RwLock<T>>` 供多线程读取；
//! - 保存时同时更新文件与共享快照；
//! - 外部修改时热加载并刷新共享快照；[`TomlConfigStore::watch`] 提供公共后台监视，项目不再各自起线程；
//! - [`TomlConfigStore::update`] 串行化整份配置的读-改-写，避免并发任务互相覆盖字段；
//! - 纯内存模式（`in_memory`）不读写磁盘，行为与文件模式一致。
//!
//! 典型消费方：`Pek.RMail::Mailer`、`Pek.RSms::Smser`（此前各自维护一份
//! `Option<Mutex<SettingsFile>> + Arc<RwLock<Settings>>` 的样板代码）。
//!
//! # 示例
//! ```no_run
//! use dhrust::config::TomlConfigStore;
//!
//! const TEMPLATE: &str = "# 示例\nvalue = 7\n";
//! # #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
//! # struct Cfg { value: i64 }
//! let store = TomlConfigStore::<Cfg>::open("Config/Demo.toml", TEMPLATE);
//! let shared = store.shared();
//! println!("{}", store.value().value);
//! store.save(Cfg { value: 9 }, &[]).unwrap();
//! assert_eq!(shared.read().unwrap().value, 9);
//! ```

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use super::setting::ConfigError;
use super::toml_config::TomlConfig;

struct StoreInner<T> {
    path: Option<PathBuf>,
    file: Option<Mutex<TomlConfig<T>>>,
    shared: Arc<RwLock<T>>,
    update_lock: Mutex<()>,
}

/// TOML 配置存储：文件句柄 + 共享快照。
///
/// 内部用 `Arc` 共享，克隆后的句柄仍指向同一文件锁与共享快照（热加载线程使用克隆）。
///
/// - `open` / `open_in`：文件模式（缺失按模板生成、损坏备份重建、支持热加载）；
/// - `in_memory`：纯内存模式（不读写磁盘）；
/// - `watch` / `watch_with`：启动公共后台热加载监视（版本戳无变化不读盘不解析）；
/// - `update`：并发安全的读-改-写并保存。
pub struct TomlConfigStore<T> {
    inner: Arc<StoreInner<T>>,
}

impl<T> Clone for TomlConfigStore<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> TomlConfigStore<T>
where
    T: Serialize + DeserializeOwned + Default + Clone + Send + Sync,
{
    /// 打开指定路径（不存在时按模板生成）。
    pub fn open<P: AsRef<Path>>(path: P, template: &str) -> Self {
        let path = path.as_ref().to_path_buf();
        let config = TomlConfig::<T>::load(&path, template);
        let shared = Arc::new(RwLock::new(config.value().clone()));
        Self {
            inner: Arc::new(StoreInner {
                path: Some(path),
                file: Some(Mutex::new(config)),
                shared,
                update_lock: Mutex::new(()),
            }),
        }
    }

    /// 从基目录 + 相对路径打开（如 `open_in(".", "Config/Demo.toml", TEMPLATE)`）。
    pub fn open_in<P: AsRef<Path>>(base: P, relative: &str, template: &str) -> Self {
        Self::open(base.as_ref().join(relative), template)
    }

    /// 纯内存模式（测试或动态配置；不读写磁盘）。
    pub fn in_memory(value: T) -> Self {
        Self {
            inner: Arc::new(StoreInner {
                path: None,
                file: None,
                shared: Arc::new(RwLock::new(value)),
                update_lock: Mutex::new(()),
            }),
        }
    }

    /// 是否文件模式（`false` = 纯内存）。
    pub fn is_persistent(&self) -> bool {
        self.inner.file.is_some()
    }

    /// 配置文件路径（纯内存模式返回 `None`）。
    pub fn path(&self) -> Option<&Path> {
        self.inner.path.as_deref()
    }

    /// 当前配置快照（克隆；多线程安全）。
    pub fn value(&self) -> T {
        self.inner
            .shared
            .read()
            .map(|value| value.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    /// 共享配置快照（供发送器/客户端等长期持有）。
    pub fn shared(&self) -> Arc<RwLock<T>> {
        Arc::clone(&self.inner.shared)
    }

    /// 是否首次生成（或损坏后重建）；纯内存模式返回 `false`。
    pub fn is_new(&self) -> bool {
        self.inner
            .file
            .as_ref()
            .map(|file| {
                file.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .is_new()
            })
            .unwrap_or(false)
    }

    /// 取走加载/保存期间的提示（生成/补齐/迁移等）；纯内存模式为空。
    pub fn take_notes(&self) -> Vec<String> {
        self.inner
            .file
            .as_ref()
            .map(|file| {
                file.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take_notes()
            })
            .unwrap_or_default()
    }

    /// 外部修改时热加载，并刷新共享快照；返回提示文本（空 = 未变化）。
    pub fn reload_if_changed(&self) -> Vec<String> {
        let _guard = self.lock_update();
        let Some(file) = self.inner.file.as_ref() else {
            return Vec::new();
        };
        let mut config = file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let notes = config.reload_if_changed();
        if !notes.is_empty() {
            // 解析失败时 `TomlConfig` 保持旧值，这里同步旧值也是安全的。
            self.replace_shared(config.value().clone());
        }
        notes
    }

    /// 启动后台热加载监视（默认轮询间隔 [`super::DEFAULT_POLL_INTERVAL`]）。
    ///
    /// 每个周期只比较文件版本戳（mtime + 长度），未变化时不读盘、不解析；检测到外部修改后
    /// 复用 [`Self::reload_if_changed`] 的模板自愈管线并刷新共享快照。提示文本（热加载、
    /// 缺键补齐、解析失败等）交给 `on_notes`。
    ///
    /// # 参数
    /// - `on_notes`：提示回调（在监视线程执行；回调 panic 会被隔离，不杀监视线程）。
    ///
    /// # 返回值
    /// 监视句柄（丢弃即停止后台线程；也可显式 [`TomlConfigWatch::stop`]）。
    pub fn watch<F>(&self, on_notes: F) -> TomlConfigWatch
    where
        T: 'static,
        F: Fn(&[String]) + Send + Sync + 'static,
    {
        self.watch_with(super::DEFAULT_POLL_INTERVAL, on_notes)
    }

    /// 启动后台热加载监视（自定义轮询间隔，下限 100ms）。
    ///
    /// # 参数
    /// - `poll_interval`：轮询间隔。
    /// - `on_notes`：提示回调（在监视线程执行；回调 panic 会被隔离，不杀监视线程）。
    ///
    /// # 返回值
    /// 监视句柄。
    pub fn watch_with<F>(&self, poll_interval: Duration, on_notes: F) -> TomlConfigWatch
    where
        T: 'static,
        F: Fn(&[String]) + Send + Sync + 'static,
    {
        let store = self.clone();
        let interval = poll_interval.max(Duration::from_millis(100));
        let (stop_tx, stop_rx) = channel::<()>();
        let join = std::thread::Builder::new()
            .name("cfg-hot-reload".to_string())
            .spawn(move || {
                loop {
                    match stop_rx.recv_timeout(interval) {
                        Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    let notes = store.reload_if_changed();
                    if notes.is_empty() {
                        continue;
                    }
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        on_notes(&notes);
                    }))
                    .is_err()
                    {
                        // 回调异常已隔离：监视线程继续运行
                    }
                }
            })
            .ok();
        TomlConfigWatch {
            stop: Some(stop_tx),
            join,
        }
    }

    /// 保存配置（标量 + 可选数组表），成功后同时刷新共享快照。
    ///
    /// `arrays` 的每个元素为 `(数组表名, 条目列表)`，语义同
    /// [`TomlConfig::save_with_arrays`]；纯内存模式只更新共享快照。
    pub fn save(&self, value: T, arrays: &[(&str, &[Value])]) -> Result<(), ConfigError> {
        let _guard = self.lock_update();
        self.save_unlocked(value, arrays)
    }

    /// 保存实现（调用方已持有 `update_lock`）。
    fn save_unlocked(&self, value: T, arrays: &[(&str, &[Value])]) -> Result<(), ConfigError> {
        if let Some(file) = self.inner.file.as_ref() {
            let mut config = file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let previous = config.value().clone();
            *config.value_mut() = value.clone();
            if let Err(error) = config.save_with_arrays(arrays) {
                // 保存失败时回滚文件句柄里的值，避免“内存改了、磁盘没改”的不一致。
                *config.value_mut() = previous;
                return Err(error);
            }
        }
        self.replace_shared(value);
        Ok(())
    }

    /// 串行化的读-改-写：在配置锁内读取当前快照、应用修改并保存。
    ///
    /// 多个任务同时更新不同字段时不会互相覆盖；保存失败时返回错误，文件与共享快照保持原值。
    ///
    /// # 参数
    /// - `f`：修改闭包。
    ///
    /// # 返回值
    /// 保存结果。
    pub fn update<F>(&self, f: F) -> Result<(), ConfigError>
    where
        F: FnOnce(&mut T),
    {
        let _guard = self.lock_update();
        let mut value = self.value();
        f(&mut value);
        self.save_unlocked(value, &[])
    }

    /// 用共享快照的当前值保存（文件模式写盘；纯内存模式空操作）。
    pub fn save_current(&self, arrays: &[(&str, &[Value])]) -> Result<(), ConfigError> {
        let _guard = self.lock_update();
        let value = self.value();
        self.save_unlocked(value, arrays)
    }

    /// 只更新共享快照（不写盘；需要持久化时再调用 [`Self::save`] 或 [`Self::save_current`]）。
    pub fn set(&self, value: T) {
        let _guard = self.lock_update();
        self.replace_shared(value);
    }

    fn lock_update(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner
            .update_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn replace_shared(&self, value: T) {
        match self.inner.shared.write() {
            Ok(mut guard) => *guard = value,
            Err(poisoned) => *poisoned.into_inner() = value,
        }
    }
}

/// `TomlConfigStore` 后台热加载监视句柄（`Drop` 自动停止并回收监视线程）。
pub struct TomlConfigWatch {
    stop: Option<Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl TomlConfigWatch {
    /// 停止后台监视线程（幂等）。
    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for TomlConfigWatch {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    const TEMPLATE: &str = "# 示例\nvalue = 7\nname = \"\"\n\n[[items]]\nname = \"a\"\n";

    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Demo {
        value: i64,
        name: String,
        items: Vec<Item>,
    }

    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Item {
        name: String,
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dhrust-store-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建目录");
        dir
    }

    #[test]
    fn open_creates_file_and_exposes_shared_snapshot() {
        let dir = temp("open");
        let file = dir.join("Demo.toml");
        let store = TomlConfigStore::<Demo>::open(&file, TEMPLATE);
        assert!(store.is_persistent());
        assert!(store.is_new());
        assert_eq!(store.path(), Some(file.as_path()));
        assert_eq!(store.value().value, 7);
        assert_eq!(store.shared().read().unwrap().value, 7);
        assert!(file.is_file());
        assert!(store
            .take_notes()
            .iter()
            .any(|note| note.contains("生成默认配置")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_updates_file_and_shared_snapshot() {
        let dir = temp("save");
        let file = dir.join("Demo.toml");
        let store = TomlConfigStore::<Demo>::open(&file, TEMPLATE);
        let value = Demo {
            value: 9,
            name: "new".into(),
            items: vec![Item { name: "b".into() }],
        };
        let entries = vec![serde_json::json!({ "name": "b" })];
        let arrays: [(&str, &[Value]); 1] = [("items", entries.as_slice())];
        store.save(value.clone(), &arrays).expect("保存");
        assert_eq!(store.value(), value);
        assert_eq!(store.shared().read().unwrap().clone(), value);
        let text = std::fs::read_to_string(&file).expect("读");
        assert!(text.contains("# 示例"), "模板注释应保留：{text}");
        assert!(text.contains("value = 9"));
        assert!(text.contains("[[items]]"));
        assert!(text.contains("name = \"b\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn in_memory_store_does_not_touch_disk() {
        let store = TomlConfigStore::<Demo>::in_memory(Demo {
            value: 3,
            ..Demo::default()
        });
        assert!(!store.is_persistent());
        assert_eq!(store.path(), None);
        assert_eq!(store.value().value, 3);
        store.set(Demo {
            value: 4,
            ..Demo::default()
        });
        assert_eq!(store.value().value, 4);
        store.save_current(&[]).expect("纯内存保存应成功");
        assert_eq!(store.value().value, 4);
    }

    #[test]
    fn reload_if_changed_refreshes_shared_snapshot() {
        let dir = temp("reload");
        let file = dir.join("Demo.toml");
        let store = TomlConfigStore::<Demo>::open(&file, TEMPLATE);
        std::fs::write(&file, "value = 42\nname = \"external\"\n").expect("写外部修改");
        let notes = store.reload_if_changed();
        assert!(
            notes.iter().any(|note| note.contains("热加载")),
            "{notes:?}"
        );
        assert_eq!(store.value().value, 42);
        assert_eq!(store.value().name, "external");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_serializes_concurrent_read_modify_write() {
        let store = TomlConfigStore::<Demo>::in_memory(Demo::default());
        let workers = 8;
        let rounds = 100;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(workers + 1));
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let store = store.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..rounds {
                    store
                        .update(|cfg| {
                            std::thread::yield_now();
                            cfg.value += 1;
                        })
                        .expect("配置更新应成功");
                }
            }));
        }
        barrier.wait();
        for handle in handles {
            handle.join().expect("配置更新线程应正常结束");
        }
        assert_eq!(store.value().value, (workers * rounds) as i64);
    }

    #[test]
    fn watch_reloads_external_change_and_reports_notes() {
        let dir = temp("watch");
        let file = dir.join("Demo.toml");
        let store = TomlConfigStore::<Demo>::open(&file, TEMPLATE);
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let sink = std::sync::Arc::clone(&seen);
        let watcher = store.watch_with(Duration::from_millis(50), move |notes| {
            sink.lock().unwrap().extend_from_slice(notes);
        });
        std::fs::write(&file, "value = 42\nname = \"watched\"\n").expect("写外部修改");
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(3) && store.value().value != 42 {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(store.value().value, 42);
        assert_eq!(store.value().name, "watched");
        assert!(
            seen.lock().unwrap().iter().any(|note| note.contains("热加载")),
            "应收到热加载提示：{seen:?}"
        );
        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

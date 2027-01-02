//! 配置项，对应 DH.NCore `NewLife.Configuration` / `NewLife.Setting`。
//!
//! - [`Setting`]：核心设置，与 C# `NewLife.Setting` 字段一一对应，默认配置文件为
//!   `Config/Core.config`（XML），也支持 `Config/Core.json`（JSON）。
//! - [`Config`]：通用配置文件，对应 C# `Config<TConfig>`；缺失自动生成、
//!   缺失属性自动补齐回存、损坏备份重建（DH.NCore `Configuration/Config.cs` 语义）。
//! - 辅助函数：[`file_stamp`]（文件版本戳，热加载检测）、[`FileWatcher`]（轮询式变更检测）、
//!   [`ConfigWatcher`]（**通用热重载器**：后台线程 + 快照 + 变更回调，格式无关），
//!   [`coerce_json`]（字段级容错转换，供 TOML 等其它格式复用）、[`save_value`]（原子保存）、
//!   [`save_if_changed`]（文本管线“渲染—比对—原子写回”；加载即补齐缺失项）。
//! - [`toml`] 子模块（`feature = "toml"`）：TOML 配置维护管线——保注释补齐、已有键缺注释按模板回填、
//!   类型修正回写、未知项识别、备份写入（tcp-scanner-server 实践沉淀，供现场可编辑配置复用）。
//! - [`TomlConfig<T>`]（`feature = "toml"`）：[`Config<T>`] 的 **TOML 版**（同样语义：缺失生成、
//!   缺键带注释补齐、已有键缺注释按模板回填、类型容错、损坏备份重建、外部改动热加载），并**自动迁移同目录同名旧版 `.json`**
//!   （写 TOML + 旧文件改名 `.json.bak`，各项目无需写迁移代码）。需要运维手工改的配置用它。
//! - [`TomlConfigStore<T>`]（`feature = "toml"`）：在 `TomlConfig<T>` 之上补上**共享快照 + 文件句柄**
//!   的常用编排（打开/保存/热加载/纯内存模式/后台热加载监视/串行原子更新），供服务 Facade 直接复用。
//! - [`SharedSnapshot<T>`]：**拉模式**快照槽（`Arc<T>` 共享 + 文件检查节流）：热路径零深拷贝、
//!   最多每 `interval_ms` 检查一次文件；与 `ConfigWatcher`（后台线程推模式）互补。
//! - Rust 读取 C# 写的配置文件、C# 读取 Rust 写的配置文件均保持兼容。
//!
//! # 示例
//!
//! ```no_run
//! use dhrust::config::Setting;
//!
//! // 读取 Config/Core.config（不存在时返回默认值）
//! let mut setting = Setting::load();
//! setting.log_level = "Debug".to_string();
//! setting.save().unwrap();
//! ```

mod file_config;
mod file_watch;
mod hot;
mod json;
mod setting;
mod snapshot;
mod xml;

#[cfg(feature = "toml")]
pub mod toml;
#[cfg(feature = "toml")]
mod toml_config;
#[cfg(feature = "toml")]
mod toml_store;

#[cfg(feature = "toml")]
pub use toml_config::TomlConfig;
#[cfg(feature = "toml")]
pub use toml_store::{TomlConfigStore, TomlConfigWatch};

pub use file_config::{
    coerce_json, file_stamp, save_if_changed, save_value, Config, ConfigOptions, FileStamp,
};
pub use file_watch::{FileChange, FileWatcher};
pub use hot::{ConfigWatcher, DerivedConfig, SharedConfig, DEFAULT_POLL_INTERVAL};
pub use setting::{ConfigError, Setting};
pub use snapshot::SharedSnapshot;
pub use xml::{read_to_json as read_xml_to_json, replace_root_section, upsert_root_values};

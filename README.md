# DH.RustBase（dhrust）

Pek 生态的 Rust 基础库，对应 C# 的 **DH.NCore**：为 Rust 项目提供与 DH 框架语义一致的基础设施，
让 C#/.NET 项目能够按模块渐进迁移到 Rust——两边可以**共享同一份配置文件、同一套定时与 Cron 语义**，
互不冲突地协同运行。

## 模块

| 模块 | 说明 | 对应 DH.NCore |
|------|------|----------------|
| `times` | 时间戳、与 C# 兼容的时间文本格式化/解析 | `Runtime` / `Convert.Trim` 等 |
| `io` | 文本文件读写（含 BOM 处理）；**部署根解析**：`app_base_dir`（cwd 优先）、`deploy_base_dir`（**严格版**：cwd 须含同名程序）、`base_from_exe` / `deploy_base_from_exe`（星尘影子副本→源程序/向上找同名源程序） | `File.ReadAllText/WriteAllText` 语义 |
| `sign` | 签名（SHA1 排序拼接）、随机串、MD5/SHA-256/HMAC-SHA1/HMAC-SHA256、FNV-1a | `Security` 扩展 |
| `random` | 安全随机（OS 熵）：URL 安全令牌、十六进制短标识 | — |
| `ratelimit` | 固定窗口限流：`CounterStore` 抽象 + `WindowLimiter` + 分片进程内 `FixedWindowStore`（首次创建过期、可注入 Redis 共享计数） | `DH.RateLimter`（计数器部分） |
| `lock` | **键控锁** `KeyedLock`：主后端（`LockBackend` trait，谁有能力谁实现）+ 进程内 `MemoryLock` 兜底 + **故障自动降级/恢复事件**（`LockEvent`，可接告警）；非阻塞 `try_acquire`、`Drop` 即释放 | — |
| `sync` | **锁中毒恢复**：`lock`/`read`/`write` 把 `Mutex`/`RwLock` 的 poisoned 状态转为「取回内部值 + 告警」，避免持锁线程 panic 后该能力永久不可用 | — |
| `upload` | **分片断点上传**（纯文件系统，不依赖解压库）：`upload_received`（已收字节/续传起点）、`upload_chunk`（按 `offset` 追加，收齐后原子落盘）、`upload_abort`；单片最大不限（限总量 2GB），供面板在线升级/文件管理共用 | — |
| `threading` | 不可重入定时器、调度器、Cron 表达式；**`BatchQueue<T>`（攒批写队列：入队无 IO、满批/间隔攒批落库、重置作废在途批次、退出前同步刷盘、pushed·written·failed 计数）** | `NewLife.Threading`（`TimerX`/`TimerScheduler`/`Cron`） |
| `config` | 核心设置 `Setting`，读写 `Config/Core.config`（XML）/ `Core.json`；TOML 配置 `TomlConfig<T>`（feature `toml`，含 `save_with_arrays` 数组表同步）；TOML 回写件：`toml::{merge_missing_keys, apply_type_fixes, sync_array_of_tables, backup_and_write}` + **`escape_basic`（基本字符串转义，含换行/控制字符）/ `quote_key`（不安全键加引号）** | `NewLife.Setting` / `Configuration` |
| `logs` | 分级日志：控制台/文本文件/复合输出、全局门面与 `info!` 等宏 | `NewLife.Log`（`XTrace`/`ILog`/`TextFileLog`/`ConsoleLog`/`CompositeLog`） |
| `text` | 通用文本：`truncate_chars`、`is_email`、`email_suffix`、`split_mail_addresses`、`mask_*` 系列（含**`mask_secret`**：首尾保留 + 中段 `****`，短值全遮）、**`mask_prefix`（前 N 位 + 调用方指定省略号）**、**`csv_cell`/`csv_row`（CSV 转义 + 公式注入防护）**、**`conn_same`（数据库连接串归一化判等：忽略大小写/段顺序/`ShowSql`）** | `ValidFormatHelper.IsEmail` / `MailHelper.GetEmailSuffix` |
| `web` | URL / 格式化工具：`url_encode`、**`url_decode` / `form_decode`（百分号解码，后者 `+`→空格）**、`form_encode`、`url_with_query`、**`query_params` / `query_param`（查询串解析与取值，保持顺序/保留重复键）**、`url_authority` / `url_host`、`json_escape`、`format_bytes*`、`uptime_text*`、`Paged<T>` | `NewLife.Web` 系列 |
| `zip` | 极简 ZIP 打包器（store 法；内存 + 流式落盘） | — |
| `excel` | **Excel（.xlsx）读写**（feature `excel`）：`Sheet`（标题/表头/数据/末尾说明）+ `build`/`build_to_file` 导出、`read` 读回（浮点整型归整、空整行剔除）、`column_index` 按表头名称匹配列、`cell` 安全取值；纯 Rust（`rust_xlsxwriter` + `calamine`），可 zig 交叉编 musl | — |
| `sys` | 系统信息与进程管理：磁盘过滤/网卡流量（第一批）；进程管理/指标采集/机器事实（第二批，[`process`/`monitor`/`machine`]） | — |
| `net` | 网络内核：HTTP 服务端/客户端、WebSocket（文本/二进制、可选服务端 Ping 保活与慢消费者断开）、RPC、**HTTP 控制器（MVC 风格动作分发 + 视图约定）与静态文件服务（目录/嵌入/SPA 回退）**、TCP 探活（`tcp_check`/`split_host_port`，零依赖）；**`Ctx` 取值：`form_value_ci` / `query_value` / `value_ci`（表单优先、键名大小写不敏感）**（feature `net`）；**`net::sse`（SSE 读写基础件，零依赖无条件可用）：`SseBuffer` 按行切分半包 + `data_of`/`json_of` 解析 + `frame`/`event_frame`/`json_frame`/`event_json_frame`/`done_frame` 帧构造 + `push_*` 复用缓冲**；**`net::tail_capture::TailCapture`（流式响应**尾部**滚动捕获：只保留最后 N 字节，`Bytes::slice` 零拷贝裁剪）**；**`net::body_budget::BodyBudget` + `HttpServerOptions.body_budget`（在途请求体预算：读 body 前按声明长度预留，超预算 503 + `Retry-After: 1`，`rejected()` 记拒绝数）** | `Http` / `Net` / `Remoting`（部分）/ `MapController` / `MapEmbedded` |
| `stun` | STUN 服务（RFC 5389 Binding；feature `stun`，`net` 自动包含） | — |
| `wecom` | 企业微信机器人（Webhook 推送：文本/Markdown/Markdown V2 + 响应解析；feature `http-client`，https 需 `http-tls`） | `Pek.WebHook`（`WeChatWorkRobot`） |
| `dingtalk` | 钉钉群机器人（Webhook 推送：text/markdown + **「加签」** `signed_url`/`sign` + 响应解析；feature `http-client`） | `Pek.WebHook`（钉钉机器人） |
| `alert` | **告警中心**：企业微信 + 钉钉双通道、**异步派发**（独立线程）、按 key 冷却 + 在途去重、发送统计、`send_test`（面板在线测试）；配置由调用方给 `AlertOptions` | — |
| `razor` | Razor 子集模板引擎（feature `razor`） | — |
| `staragent` | **星尘（StarAgent）**：注册/注销/`handle_cli`（影子条目 upsert，逐字节保原文件）+ **本地控制客户端** `services`/`local_port`/`locate_config`/`find_by_program`/`operate`/`restart_program`（走 `net::api_rpc` UDP 规范通道，与 C# 星尘字节级互通；面板“重启服务”一律用它，不要自己拼 HTTP `/RestartService`） | `DH.NStardust`（`LocalStarClient`） |
| `upgrade` | **自升级管线·应用层**：`{exe}.new`/`Update/` 双通道、静置判定、可执行魔数、自检、原子替换（Windows 改名让位+重试）、交接重启（Unix `execv` 原地接管 / 助手兜底）、外部替换指纹、资源目录同步（`index.html` 最后）、zip/tar.gz 包内找程序（feature `zip-extract`）、**影子模式判定 `shadow_deploy_base` 与源程序解析 `actual_program`** | — |

## HTTP 控制器与静态文件（net）

对齐 C# NewLife 的 `MapController<T>`、MVC 视图约定与 `MapEmbedded`：

```rust
use dhrust::net::controller::{arg, json_result, Controller};
use dhrust::net::http::{HttpOutcome, HttpResponse};
use dhrust::net::router::{route, Router};
use dhrust::net::static_files::StaticFiles;

let mut router = Router::new();

// 控制器：/api/{action}（动作名与方法大小写不敏感）
Controller::new("api")
    .get("ping", |_ctx| json_result(0, "", None))          // 统一信封 {code, message?, data?}
    .post("login", |ctx| {
        let user = arg(ctx, "user").unwrap_or_default();   // 路由参数→查询串→表单→JSON body
        json_result(0, "", Some(serde_json::json!({ "user": user })))
    })
    .mount(&mut router);

// 视图约定（feature `razor`）：Views/{Controller}/{Action}.cshtml，`view(model)` 渲染 HTML
// Controller::new("home").get("index", |_ctx| view(model)).mount(&mut router);

// Area（对齐 ASP.NET Core Areas）：控制器前缀可多段（/{area}/{controller}/{action}），
// 视图按段 Pascal 化（Views/Admin/Config/Index.cshtml）；配 with_fallback_area 后，
// 新区域（如 Biz）找不到视图时自动回退默认区域（Admin），不必复制一份默认视图：
// Controller::new("biz/config")
//     .with_fallback_area("Admin")
//     .get("index", |_ctx| view(serde_json::json!({ "Title": "站点设置" })))
//     .mount(&mut router);

// 静态文件 + SPA 一体化：嵌入构建产物（embed_many，嵌入优先→wwwroot 兜底）→
// 根目录由业务方决定（默认约定 wwwroot，可传任意路径）：StaticFiles::new("data/wwwroot")
// **默认不嵌入**：wwwroot 是运行期资源目录，不编译进二进制；单文件部署才显式：
// StaticFiles::with_embedded("wwwroot", SPA_FILES)
// 深链接回退 index.html（history 路由）；/api 前缀排除于回退之外（保持 JSON 404）；
// try_serve_request 自带 ETag/304 条件请求（重复打开零正文），响应自动 gzip 协商
let statics = StaticFiles::default()
    .embed_many(&[("index.html", include_bytes!("web/dist/index.html"))]) // 真实项目由 build.rs 生成整表
    .spa_fallback(true)
    .spa_excludes(&["/api"]);
router.fallback(route(move |ctx| {
    let statics = statics.clone();
    async move {
        if let Some(response) = statics.try_serve_request(&ctx.req) {
            return HttpOutcome::Response(response);
        }
        HttpOutcome::Response(HttpResponse::text(404, "Not Found"))
    }
}));
```

- 统一 JSON 信封：`json_result(code, message, data)` / `json_error(code, message)`（空 `message` 与 `None` data 自动省略）；
- 动作参数绑定顺序对齐 C#：路由参数 → 查询串 → 表单 → JSON body 字段（大小写不敏感）；路径穿越防护内置于静态文件服务；
- `HttpRequest.remote_addr`：客户端地址（`IP:Port`，未知为 `None`），可用于登录限流、审计等场景；
- **SPA 与 MVC 一体化**（对标 ASP.NET Core `UseStaticFiles` + `MapControllers` + `MapFallbackToFile`）：
  批量嵌入（`build.rs` 扫描前端 `dist` 生成表，零新依赖）、深链接/浏览器导航回退 `index.html`、
  后端前缀排除、非 GET/HEAD 仅服务真实文件；完整指南（含 build.rs 模板与开发/生产工作流）见
  [Doc/SPA与MVC一体化.md](Doc/SPA与MVC一体化.md)，可运行示例 `cargo run --features "net,razor" --example spa_server`。

## 系统信息与进程管理（sys）

跨平台（Windows / Linux，macOS 尽力而为），由 Pek.RAgent / DHDeploy.Agent.Rust 实践沉淀
（第二批下沉 2026-10-03）：

- `sys::process`：`spawn`（分离会话/日志重定向）、`is_alive`（Windows 僵尸进程安全判定）、
  `stop_process`（先温和后强制）、`process_name` / `memory_mb`、`set_oom_score_adjust` /
  `raise_priority` / `empty_working_set`、`Handle` / `SpawnRequest`；
- `sys::monitor`：`system_cpu_rate`（请求间差分，psutil/宝塔口径）、`load_average`、
  `tcp_counts`、`disk_io`（Linux `/proc/diskstats` / Windows `IOCTL_DISK_PERFORMANCE`）、
  `process_stats` / `process_cpu_seconds` / `top_processes`；
- `sys::machine`：`hostname` / `os_description` / `cpu_model` / `machine_guid` / `user_name`、
  `memory_info`（宝塔口径：free+buffers+cached）、`network_interfaces`（含累计收发）、
  `disks` / `disk_usages`、`set_system_time`（校时；Windows 自动启用特权，Unix 需 root）。

`net::tcp_check(host, port, timeout)`：TCP 探活（连接成功即 `Ok`）；`net::split_host_port` 解析 `host:port`。
`io::lexical_normalize`：词法路径归一化（不访问文件系统）。

## 限流（ratelimit）

通用固定窗口计数引擎，不依赖 HTTP；HTTP 接口级多策略限流见 `pek_rwaf::throttle`。

```rust
use std::time::Duration;
use dhrust::ratelimit::WindowLimiter;

let limiter = WindowLimiter::new();
let d = limiter.hit("api:login:1.2.3.4", 5, Duration::from_secs(60));
if !d.allowed {
    // 返回 429；d.reset_in 可直接用于 Retry-After
}
```

- 每个键首次命中开始独立窗口；窗口内后续命中**不会延长**过期时间；
- 正好放行 `limit` 次，第 `limit + 1` 次超限；`limit == 0` 或窗口为 0 视为关闭且不计数；
- 进程内存储按 CPU 并行度分片（4~16），每片键数有上限并自动清理过期键，防止内存无界增长；
- 多实例全局限流：实现 `CounterStore`（如 `Pek.RRedis`）并通过 `WindowLimiter::with_store` 注入。

## 定时与 Cron（threading）

```rust
use dhrust::threading::{Timer, TimerScheduler};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

let count = Arc::new(AtomicI32::new(0));
let c = count.clone();

// 1 秒后开始，每 2 秒执行一次（不可重入，执行完再计时）
let timer = Timer::new(1000, 2000, move |_| {
    c.fetch_add(1, Ordering::SeqCst);
});

// Cron 定时器：每天 2:30
let cron_timer = Timer::new_cron("0 30 2 * * *", |_| {
    // ...
}).unwrap();

// 延迟执行一次
let delay = Timer::delay(500, |_| {
    // ...
});

// 结束时销毁（对应 C# TimerX.Dispose）
timer.cancel();
cron_timer.cancel();
delay.cancel();
TimerScheduler::clear_all();
```

语义与 C# `TimerX` 对齐的要点：

- **不可重入**：上一次回调未结束时不会再次触发；
- **执行完成后计时**（非绝对定时器），回调耗时不会导致堆积；
- **异常隔离**：回调 panic 会被捕获，调度线程继续运行；
- **一次性任务**：`period <= 0` 执行一次后自动销毁；
- **小于 10ms 的周期任务**会被直接销毁（与 C# 一致，避免占用 CPU）；
- 绝对定时器与 Cron 定时器通过 `TimerScheduler::set_time_source` 可注入时间源（测试友好）。

Cron 表达式支持 `*`、`?`、`,`、`-`、`/`、`#`（第几个星期几）、`L`（倒数），
星期 `0` 表示周日，可通过 `sunday` 字段切换偏移，求值结果与 C# 逐项一致。

## 配置（config）

```rust
use dhrust::config::Setting;

// 读取 Config/Core.config，文件不存在或损坏时返回默认值
let mut setting = Setting::load();

// 修改后保存（原子替换；内容无变化时跳过写入）
setting.log_level = "Debug".to_string();
setting.save().unwrap();
```

- 默认文件与 C# 一致：`Config/Core.config`（XML），同时支持 `Config/Core.json`（JSON）；
- 兼容 C# `Description` 注释、空元素、大小写差异，以及 JSON 中的注释与“全字符串值”；
- 支持 C# `Setting.OnLoaded` 的目录补全逻辑（`Web/Api/Server/Service/Job` 应用共享上级目录）。

### TOML 配置（`TomlConfig<T>`，feature `toml`）

- 缺失生成、缺键带注释补齐、类型容错、损坏备份重建、外部修改热加载；
- 含**数组表**（`[[Data]]` 多账号、`[[Apps]]` 多应用等）的配置保存用 `save_with_arrays`：
  先写标量，再按条目同步数组表（更新同索引、删除多余、追加新增，字段注释沿用）。

```rust
use dhrust::config::TomlConfig;

let mut cfg = TomlConfig::<Cfg>::load("Config/Demo.toml", TEMPLATE);
cfg.value_mut().data = new_entries;
let entries: Vec<serde_json::Value> = /* 序列化后的数组条目 */;
cfg.save_with_arrays(&[("Data", &entries)])?;
```

### 拉模式快照槽（`SharedSnapshot<T>`）

高频读路径（每个请求都要读配置 / 白名单）用的 `Arc<T>` 快照：读只加一次读锁取 `Arc` 克隆，
文件检查**最多每 `interval_ms` 一次**（`0` = 每次都查），`loader` 返回 `None` 表示没变化 → 复用旧 `Arc`。
**不启后台线程**（与 `ConfigWatcher` 的 3 秒推模式互补：没请求就没有任何 `stat`）。

```rust
use dhrust::config::SharedSnapshot;

let snap = SharedSnapshot::new(initial_allow_list, 500);
let list = snap.throttled_refresh(|| reload_if_file_changed()); // 热路径
let now  = snap.refresh(|| reload_if_file_changed());          // 低频：立即检查
snap.publish(new_list);                                       // 保存后立即生效
```

消费方：`DH.CentralControl` 的 `ConfigStore`（`CentralControl.toml`）与 `SettingsStore`（`Settings.config` 白名单）。

## 文本（text）

```rust
use dhrust::text::{email_suffix, is_email, split_mail_addresses};

assert!(is_email("user.name+tag@example.com"));
assert_eq!(email_suffix("a@example.com"), Some("example.com"));
assert_eq!(split_mail_addresses("a@x.com; b@x.com"), vec!["a@x.com", "b@x.com"]);
```

`is_email` 对齐 C# `ValidFormatHelper.IsEmail` 的正则语义，但要求**整个字符串**是邮箱（C# 用
`Regex.Matches` 会接受前后带文本的输入）；`email_suffix` 对齐 `MailHelper.GetEmailSuffix`。

## 日志（logs）

对齐 DH.NCore `NewLife.Log`（`XTrace`/`ILog`/`TextFileLog`/`ConsoleLog`/`CompositeLog`）：
分级（All/Debug/Info/Warn/Error/Fatal/Off，默认 Info）、多路输出、异步队列落盘。

```rust
// 控制台输出；RUST_LOG=debug 调级别（默认 Info）
dhrust::logs::use_console();
dhrust::logs::set_level(dhrust::logs::level_from_env());

dhrust::logs::info!("服务已启动：端口 {port}", port = 8080);
dhrust::logs::warn!("磁盘空间不足");

// 文件日志：按天一个文件（文件名格式默认 {0:yyyy_MM_dd}.log，兼容 {date} 占位符），单文件 10MB 拆分（_2、_3…），最多保留 200 份
dhrust::logs::use_file("Log");
dhrust::logs::info!("写入 Log 目录");

// 控制台 + 文件同时输出（对应 XTrace.UseConsole）
dhrust::logs::use_console_options(true, true);
```

- 未设置时首次写入懒初始化为控制台日志（自动着色：终端且未设置 `NO_COLOR` 时启用）；
- 行格式与控制台一致：`HH:mm:ss.fff 线程ID 类型 名称 正文`（逐列对齐 DH.NCore 默认 `LogLineFormat`；线程池线程名显示 `P`）；
- 文件日志自带进程日志头（进程号/命令行/OS/CPU 等，字段与列序对齐 `GetHead`；Windows 下 `#OS` 用 `RtlGetVersion`，输出与 .NET `OSDescription` 一致）；
- 队列积压超过 1024 条时丢弃新日志（对齐 DH.NCore，防磁盘故障时内存无界）；
- 备份清理对齐 DH.NCore：空闲 5 秒检查目录、超量删除最旧的（提示行随下一批写入、大小千分位），候选文件全满（1023 个）时放弃本批写入。

## 部署目录与配置规范（所有 Rust 项目统一，2026-12-04 固化）

> 这一节是**唯一口径**。新增项目照抄；存量项目按 `tools/check-rust-conventions.ps1` 审计整改。
> 背景（用户原话）：「你的脚本以及日志等就不是和其他的一样么？感觉没有一个统一的规范，一个项目一个搞法」
> 「像这种是不是可以在 DH.RustBase 中固化下来，这样子所有的项目都完全按同样的规范规则」
> 「日志肯定是在项目目录下而不是在影子目录下的」「所有的都要有配置文件，要简单方便，直接项目目录下搞定」。

### 1. 目录约定（部署根 = base）

```
<root>/                 ← 部署根（= 星尘工作目录 = 安装脚本 -AddService 的第 3 个参数）
├─ bin/                 程序（打包/升级只替换这里）
├─ Config/              全部配置（Admin.toml / Database.toml / Waf.toml / Sms.toml / Deploy.toml / keys/）
├─ Log/                 日志（默认位置，可在配置里改 log_dir）
├─ Data/                数据库与上传（默认 SQLite 落这里）
└─ wwwroot/             前端静态资源（有 Web 面的项目）
```

**base 一律用 `dhrust::io::app_base_dir(&["XXX_BASE"])` 解析**：环境变量 → `<root>/bin/<exe>` 的上级 →
非影子 exe 目录 → 工作目录。**不要**用 `std::env::current_dir()` 当部署根。

**严格版 `deploy_base_dir(&["XXX_BASE"])`**：cwd **必须含同名程序**才采纳（程序可能被人从别的目录手动启动），
再做「影子副本 → 源程序 / 向上找同名源程序（`shadow/<Job>/<exe>`）」；代理/面板这类可手动执行的服务用它。

**为什么必须跳过影子目录**：星尘（StarAgent）影子模式运行 `shadow/<名>-<hash>/<exe>`，重启即轮换删除；
base 若落在影子里，日志与数据库会**每次重启整批消失**。`is_shadow_dir()` 判定任意一段路径名为 `shadow`。

### 2. 日志初始化（必须）

```rust
let base = dhrust::io::app_base_dir(&["MYAPP_BASE"]);
// 从配置读 log_dir（None / 空 = 默认 {base}/Log）；相对路径按 base 解析
let log_dir = dhrust::logs::bridge::init_from_config(&base, cfg.log_dir.as_deref(), true, dhrust::logs::LogLevel::Info);
log::info!("运行目录：日志={}", log_dir.display());
```

- **必须走 `logs::bridge::init` / `init_from_config`**：它们会安装 `log` 门面桥接。
  `init_console_and_file` **不装桥接**——项目里用 `log::info!` 会**静默全部丢弃**（2026-12-04 实测踩到）。
- `log_dir` 是配置项，不是硬编码：绝对路径直接用，相对路径按 base 拼接，空 → `{base}/Log`。
- 启动时把 **日志目录 + 配置目录 + 前端目录** 打进日志，并把 `Config/` 下每个配置文件
  标 `已有` / `缺`（配置清单），运维不用到处找。

### 3. 配置兼容（升级不丢内容）

1. **读取兼容**：配置结构体 `#[derive(Deserialize)]` 必须配 `#[serde(default)]`（结构级或字段级），
   新增字段一律 `Option<T>` + `#[serde(default)]` —— 旧文件缺新字段照样能加载。
   反例：加一个必填字段 = 老部署升级后直接起不来。
2. **写回保内容**：面板/API 保存配置必须用
   `dhrust::config::toml::parse_document()` 读成文档 → 只改用户点的键 → `doc.to_string()` 写回
   （`backup_and_write` 自动 `.bak`）。**不要**「反序列化成 struct 再整体 `to_string`」——
   那会丢注释、丢未知键、丢其它项目/版本写的字段。
3. 值未变化就不写（避免"只改一项"被误判成"整份配置都改了 → 需要重启"）。

### 4. 安装器约定

- 星尘注册：`-AddService <服务名> <程序绝对路径> <部署根> "--base <部署根>"`
  （第 3 参数是**工作目录**，第 4 参数保证影子模式下 base 仍是部署根）。
- 安装脚本负责创建 `bin / Config / Log / Data`，并把 `Config/Deploy.toml`（服务名/目录/监听/日志目录）写出来；
  结尾必须**打印日志目录与最新日志文件**（没有就写「尚未生成」）。
- 升级只替换 `bin/`，`Config/` 与 `Data/` 原样保留。

### 5. 自检（每个项目都要有）

`tools/check-rust-conventions.ps1`（UTF-8 **with BOM**）按下列规则扫 `src/**/*.rs`：

| 规则 | 判定 | 说明 |
|---|---|---|
| R1 | FAIL | 出现 `init_console_and_file(` |
| R1b | FAIL | 用 `log::*` 但仓库没有 `bridge::init` / `init_logging` / `install_log_bridge` |
| R2 | WARN | `std::env::current_dir()` 当 base（确属 cwd 语义则加 `// audit-allow: R2`） |
| R3 | WARN | 名字像配置的结构体缺 `#[serde(default)]` |
| R4 | WARN | 代码里手工拼 `shadow/` 当数据目录 |

接入 `tools/regression.ps1` 作为一个阶段；也可 `-RepoPath G:\Code\Rust -All` 跨仓巡检（**只报告不改**）。

## 互操作校验

`scripts/interop.ps1` 会成对调用 Rust 示例与 C# 工具（引用 DH.NCore NuGet 包），验证：

1. **配置互通**：C# 写 → Rust 读、Rust 写 → C# 读（XML 与 JSON 各一轮，13 个字段全量比对）；
2. **Cron 求值一致**：同一表达式与起点，双方 `next/previous` 输出逐字符相同；
3. **定时器冒烟**：两侧定时任务均按期触发。

```powershell
powershell -ExecutionPolicy Bypass -File scripts\interop.ps1
# 通过时输出：=== INTEROP PASSED ===
```

## 构建与测试

```powershell
cargo test --all-features    # 全部单元测试（含 Cron/调度器/配置读写/日志/网络）
cargo clippy --all-targets --all-features
```

> 依赖镜像：工程内 `.cargo/config.toml` 已配置 rsproxy（本机 crates.io 直连不稳定）。

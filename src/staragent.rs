//! 星尘（StarAgent）配置注册：把本程序注册为星尘守护代理（Pek.RAgent / C# StarAgent）的子服务，
//! 实现“安装即被星尘守护且自动拉起”。
//!
//! 星尘配置位于 `<星尘程序目录>/Config/StarAgent.config`，条目为属性形式的
//! `<ServiceInfo Name="..." FileName="..." ... />`（对齐 C# `Stardust.Models.ServiceInfo`，
//! Rust 版 Pek.RAgent 与 C# 版均可识别）。
//!
//! **固定规则（组织部署标准，有意写死、不提供选项）**：
//! - 条目固定采用 **Shadow 模式（Mode=11）**：星尘将程序复制到 `../shadow/` 运行，
//!   实际目录仅存配置与数据——升级时**直接覆盖实际目录中的二进制即自动重启生效**，
//!   运行中的文件不受占用（Windows/Linux 通用）；
//! - 固定 `ReloadOnChange="true"`：文件变动自动重启（影子升级的触发机制）。
//!
//! 编辑采用保守的“整行替换/插入”方式：除目标行外**逐字节保留**原文件
//! （兼容混合行尾、BOM、末尾无换行等情形）；写回前先在同目录留一份 `.bak`。
//!
//! 调用方（各服务 CLI 的 `-RegisterAgent` / `-UnregisterAgent`）只需
//! 提供 [`Entry`] 规格；核心逻辑由本模块统一承担（2026-10-07 自 Pek.RPanlServer
//! 与 HlktechIoT MQTT 的重复实现下沉）。

use std::path::{Path, PathBuf};

/// 星尘条目规格（渲染 `<ServiceInfo .../>` 所需的应用信息）。
#[derive(Debug, Clone)]
pub struct Entry<'a> {
    /// 条目名（全局唯一标识，如 `PekRPanlServer`；大小写不敏感匹配已有条目）。
    pub name: &'a str,
    /// 注入的数据目录环境变量名（如 `Some("PEK_RPANL_BASE")`）→ `Environments="<名>=<实际目录>"`；
    /// `None` 表示不注入（照常输出空的 `Environments=""`，对齐 C# 属性序）。
    pub base_env: Option<&'a str>,
    /// 健康检查地址（如 `http://127.0.0.1:5502/api/ping`）；空串表示不配置。
    pub health_check: &'a str,
}

/// 注册（upsert）服务条目：同名条目整行替换，不存在则插入 `<Services>` 段内。
///
/// 程序路径取 `current_exe()`，工作目录取其父目录（星尘以工作目录为实际目录）。
pub fn register(config_path: &Path, entry: &Entry) -> Result<String, String> {
    let text = read_config(config_path)?;
    let exe = current_exe()?;
    let work = exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let eol = detect_eol(&text);
    let line = render_entry(entry, &exe, &work);
    let updated = upsert_entry(&text, &line, entry.name, eol)?;
    write_config(config_path, &updated)?;

    let mut msg = format!(
        "已注册到星尘：{}\n  名称：{}\n  程序：{}\n  工作目录：{}",
        config_path.display(),
        entry.name,
        exe.display(),
        work.display(),
    );
    let health = entry.health_check.trim();
    if !health.is_empty() {
        msg.push_str(&format!("\n  健康检查：{health}"));
    }
    if let Some(env) = entry.base_env {
        msg.push_str(&format!("\n  数据目录变量：{env}={}", work.display()));
    }
    msg.push_str(
        "\n  模式：Shadow（Mode=11，影子目录运行，程序文件不被占用）+ 文件变动自动重启\n  升级方式：直接覆盖实际目录中的本程序即自动重启生效（无需停服）\n提示：注册已写入星尘配置；随后请求星尘重载并启动即可（install.sh 会自动执行），也可在星尘面板「子服务」页手动启动。",
    );
    Ok(msg)
}

/// 注销：从星尘配置移除服务条目（幂等，条目不存在也算成功）。
pub fn unregister(config_path: &Path, name: &str) -> Result<String, String> {
    let text = read_config(config_path)?;
    let (updated, removed) = remove_entry(&text, name)?;
    if removed {
        write_config(config_path, &updated)?;
        Ok(format!(
            "已从星尘注销：{}（条目 {} 已移除）",
            config_path.display(),
            name
        ))
    } else {
        Ok(format!(
            "星尘配置中没有条目 {}（无需注销）：{}",
            name,
            config_path.display()
        ))
    }
}

/// 星尘 CLI 的统一处理（`--RegisterAgent` / `--UnregisterAgent` / `--AgentName`）。
///
/// 各服务的命令行样板完全一致：命中注册/注销参数时打印结果并退出，否则继续走业务逻辑。
/// 把这段样板收到库里，服务侧只剩**一次调用**（HlktechIoT 四个服务、Pek.RPanlServer、
/// Pek.RAgent 等共用）。
///
/// # 参数
/// - `register_path`：`--RegisterAgent <StarAgent.config>` 的值（`None` = 未提供）。
/// - `unregister_path`：`--UnregisterAgent <StarAgent.config>` 的值。
/// - `name`：`--AgentName <条目名>`（同机多实例时区分；`None`/空串 = 用 `service_name`）。
/// - `service_name`：默认条目名（如 `HlktechIotHeartbeat`）。
/// - `base_env`：注入的数据目录环境变量名（如 `Some("HLKTECH_IOT_BASE")`）。
///
/// # 返回值
/// `Some(exit_code)` 表示命令已处理完（调用方直接 `exit(code)`）；
/// `None` 表示未命中，继续正常业务逻辑。
pub fn handle_cli(
    register_path: Option<&str>,
    unregister_path: Option<&str>,
    name: Option<&str>,
    service_name: &str,
    base_env: Option<&str>,
) -> Option<i32> {
    let entry_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(service_name);
    if let Some(path) = register_path {
        return Some(
            match register(
                Path::new(path),
                &Entry {
                    name: entry_name,
                    base_env,
                    health_check: "",
                },
            ) {
                Ok(msg) => {
                    println!("{msg}");
                    0
                }
                Err(e) => {
                    eprintln!("注册失败：{e}");
                    1
                }
            },
        );
    }
    if let Some(path) = unregister_path {
        return Some(match unregister(Path::new(path), entry_name) {
            Ok(msg) => {
                println!("{msg}");
                0
            }
            Err(e) => {
                eprintln!("注销失败：{e}");
                1
            }
        });
    }
    None
}

// ———— 星尘本地控制（客户端）：查询子服务 / 启停重启 ————
//
// 与「注册自己」相反的方向：**作为托管方的一方**（各服务的 Web 面板、部署工具）
// 需要「重启我这个服务」。规范通道是星尘本地 RPC（UDP，见 `crate::net::api_rpc`，
// 与 C# StarAgent 字节级互通；HTTP `/RestartService` 只在星尘开了 Web 面板时才有）。
//
// 2026-10-27 现场教训：hlktech-iot-mqtt 面板自己写了 HTTP `/GetServices` + `/RestartService`
// 一套，而 `api_rpc` 早已收编同一能力（DHDeploy.Agent.Rust 在用）——重复实现导致
// 「换台机器（未开 Web 面板/端口不同）就重启失败」。统一收到这里。

/// 需要执行的子服务动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceOp {
    /// 启动。
    Start,
    /// 停止。
    Stop,
    /// 重启。
    Restart,
}

impl ServiceOp {
    /// 中文动词（拼日志/提示用）。
    pub fn text(self) -> &'static str {
        match self {
            ServiceOp::Start => "启动",
            ServiceOp::Stop => "停止",
            ServiceOp::Restart => "重启",
        }
    }
}

/// 星尘配置里的一个子服务条目（`<ServiceInfo ... />` 的常用属性）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceEntry {
    /// 条目名（`/RestartService` 等的 `serviceName` 参数）。
    pub name: String,
    /// 程序路径（可能是相对 `WorkingDirectory` 的相对路径，也可能是命令名）。
    pub file_name: String,
    /// 工作目录。
    pub working_directory: String,
    /// 是否启用。
    pub enable: bool,
}

/// 解析配置里的 `<Services>` 段，取出所有子服务条目。
pub fn services(config_path: &Path) -> Result<Vec<ServiceEntry>, String> {
    let text = read_config(config_path)?;
    let mut out = Vec::new();
    for line in text.split_inclusive('\n') {
        let core = line_core(line);
        if !core.contains("<ServiceInfo") {
            continue;
        }
        let name = attr(core, "Name").unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        out.push(ServiceEntry {
            name,
            file_name: attr(core, "FileName").unwrap_or_default(),
            working_directory: attr(core, "WorkingDirectory").unwrap_or_default(),
            enable: !attr(core, "Enable")
                .map(|v| v.eq_ignore_ascii_case("false"))
                .unwrap_or(false),
        });
    }
    Ok(out)
}

/// 配置里的 `<LocalPort>`（UDP/TCP 控制端口）；缺失或非法时给 Rust 版默认 5501。
pub fn local_port(config_path: &Path) -> u16 {
    let Ok(text) = read_config(config_path) else {
        return DEFAULT_AGENT_PORT;
    };
    tag_text(&text, "LocalPort")
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(DEFAULT_AGENT_PORT)
}

/// 星尘默认控制端口（Rust 版 5501；C# 版为 5500，`local_port` 会优先取配置里的值）。
pub const DEFAULT_AGENT_PORT: u16 = 5501;

// ── 子服务**自己的**配置里应有的两项（每个接入星尘的项目都要有，键名/默认值统一在这里） ──
//
// 各项目自己写键名与默认端口 → 口径必然漂移；统一从本库取，模板只需贴一次 [`CONFIG_SNIPPET`]。

/// 子服务配置里的键名：星尘本地控制端口
pub const CONFIG_KEY_PORT: &str = "StarAgentPort";
/// 子服务配置里的键名：本服务在星尘里注册的名字（留空 = 用程序名）
pub const CONFIG_KEY_SERVICE: &str = "StarAgentService";

/// 可直接贴进项目配置（TOML）的标准片段（含注释）。
pub const CONFIG_SNIPPET: &str = concat!(
    "# 星尘（Pek.RAgent）本地控制端口 —— 后台「重启服务」靠它调 GET /RestartService\n",
    "# 安装脚本会根据星尘 Config/StarAgent.config 的 <LocalPort> 自动写入；也可以手工改\n",
    "# 手工改成非 5501 后，程序不再自动更正（只在日志提示与星尘实际端口不一致）；热加载生效\n",
    "StarAgentPort = 5501\n",
    "\n",
    "# 本服务在星尘里注册的子服务名；留空 = 用程序名\n",
    "# 名字不对时重启接口会列出星尘当前托管的所有服务名；热加载生效\n",
    "StarAgentService = \"\"\n",
);

/// 配置里的端口是否仍是默认值（= 用户没手改）→ 决定运行期探测到真实端口时要不要回写。
pub fn is_default_port(port: u16) -> bool {
    port == DEFAULT_AGENT_PORT
}

// ———— 配置解析：端口 / TLS / 回环明文放行 ————
//
// 与 Zig 版（`zzig/src/staragent.zig`）保持**同一口径**，供 HTTP 通道的调用方使用：
// 星尘开了 `<Tls>true</Tls>` 后，本机用 `http://127.0.0.1:端口` 调控制接口会拿到 301，
// 只有 `PlainAllowLoopbackPrefixes` 里列出的前缀（仅回环对端生效）才走明文不跳转。
// 走 UDP RPC 的调用方（`operate` / `restart_program`）不受 TLS 影响，无需关心这些。

/// 星尘的放行配置项名（默认值 `/ipdb`：本机 IP 库镜像内置项，不可关）。
pub const PLAIN_LOOPBACK_TAG: &str = "PlainAllowLoopbackPrefixes";
/// 旧/别名写法（早期文档与脚本用过）。
pub const PLAIN_LOOPBACK_TAG_LEGACY: &str = "plain_allow_loopback_prefixes";
/// 子服务调星尘所需的前缀（`/ipdb` 为内置项，始终保留）。
pub const PLAIN_LOOPBACK_PREFIXES: [&str; 3] = ["/ipdb", "/RestartService", "/star"];

/// 星尘配置里与「本地接口可达性」相关的部分。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerConfig {
    /// 配置文件路径（`None` = 没找到）
    pub path: Option<PathBuf>,
    /// `<LocalPort>`；0 = 没读到
    pub local_port: u16,
    /// `<Tls>true</Tls>`：该端口拒收明文（明文请求会被 301 到 HTTPS）
    pub tls: bool,
    /// 已放行回环明文（前缀表里同时含 `/RestartService` 与 `/star`）
    pub loopback_plain: bool,
}

/// 前缀表（`;` `,` 或换行分隔，去空白）里是否含某项（全等比较）。
pub fn has_prefix(list: &str, want: &str) -> bool {
    list.split([';', ',', '\n']).any(|p| p.trim() == want)
}

/// 合并前缀：`/ipdb;/RestartService;/star` 在前，保留用户额外项并去重。
fn merge_prefixes(raw: &str) -> String {
    let mut out: Vec<String> = PLAIN_LOOPBACK_PREFIXES.iter().map(|s| s.to_string()).collect();
    for p in raw.split([';', ',', '\n']) {
        let t = p.trim();
        if t.is_empty() || out.iter().any(|x| x == t) {
            continue;
        }
        out.push(t.to_string());
    }
    out.join(";")
}

/// `<tag>...</tag>` 之间内容的字节区间（`start..end`）。
fn tag_span(text: &str, tag: &str) -> Option<(usize, usize)> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some((start, end))
}

/// 解析星尘配置文本（`path` 由调用方填入）。
pub fn parse_server_config(path: Option<&Path>, text: &str) -> ServerConfig {
    let local_port = tag_text(text, "LocalPort")
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(0);
    let tls = tag_text(text, "Tls")
        .map(|v| v.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let loopback_plain = [PLAIN_LOOPBACK_TAG, PLAIN_LOOPBACK_TAG_LEGACY]
        .iter()
        .find_map(|tag| tag_text(text, tag))
        .map(|raw| has_prefix(&raw, "/RestartService") && has_prefix(&raw, "/star"))
        .unwrap_or(false);
    ServerConfig {
        path: path.map(Path::to_path_buf),
        local_port,
        tls,
        loopback_plain,
    }
}

/// 定位并解析星尘配置（找不到时返回 `path=None`、`local_port=0`）。
pub fn locate_server_config(hint: Option<&Path>) -> ServerConfig {
    let Some(path) = locate_config(hint) else {
        return ServerConfig::default();
    };
    let Ok(text) = read_config(&path) else {
        return ServerConfig {
            path: Some(path),
            ..Default::default()
        };
    };
    parse_server_config(Some(&path), &text)
}

/// 星尘开了 TLS、但还没放行回环明文 —— 此时调 HTTP 控制接口只会拿到 301。
pub fn need_loopback_plain(cfg: &ServerConfig) -> bool {
    cfg.tls && !cfg.loopback_plain
}

/// 把放行前缀写进星尘配置文本（**幂等**）：
/// 已有该项 → 合并到值里（不插重复标签）；已有旧写法 → 同样处理；都没有 → 插在根结束标签前。
pub fn add_loopback_plain_text(text: &str) -> String {
    for tag in [PLAIN_LOOPBACK_TAG, PLAIN_LOOPBACK_TAG_LEGACY] {
        if let Some((start, end)) = tag_span(text, tag) {
            let raw = &text[start..end];
            if has_prefix(raw, "/RestartService") && has_prefix(raw, "/star") {
                return text.to_string();
            }
            let merged = merge_prefixes(raw);
            return format!("{}{}{}", &text[..start], merged, &text[end..]);
        }
    }
    let line = format!(
        "<{PLAIN_LOOPBACK_TAG}>{}</{PLAIN_LOOPBACK_TAG}>",
        PLAIN_LOOPBACK_PREFIXES.join(";")
    );
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if let Some(i) = text
        .rfind("</StarAgent>")
        .or_else(|| text.rfind("</Config>"))
    {
        return format!("{}{}  {}{}{}", &text[..i], eol, line, eol, &text[i..]);
    }
    format!("{text}{eol}{line}{eol}")
}

/// 修补星尘配置的结果（调用方据此给不同文案）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchResult {
    /// 配置里已有必需前缀，未改动文件
    Already,
    /// 已合并并写回（原文件已备份为 `<path>.bak`）
    Patched,
    /// 找不到配置文件
    NoConfig,
}

/// 把放行回环明文写进星尘配置（**幂等**，写前自动留 `.bak`）。
/// 只改配置，**不会重启星尘** —— 需由调用方提示「重启星尘一次使放行生效」。
pub fn ensure_loopback_plain(cfg: &ServerConfig) -> Result<PatchResult, String> {
    let Some(path) = cfg.path.as_deref() else {
        return Ok(PatchResult::NoConfig);
    };
    if !path.is_file() {
        return Ok(PatchResult::NoConfig);
    }
    let text = read_config(path)?;
    let patched = add_loopback_plain_text(&text);
    if patched == text {
        return Ok(PatchResult::Already);
    }
    write_config(path, &patched)?;
    Ok(PatchResult::Patched)
}

/// 定位星尘配置：环境变量 `STARAGENT_CONFIG` → 常见安装目录（Rust 版优先，C# 版目录只在最后）。
///
/// 只解析**运行中**那一套的配置才算数，但本函数无法探测进程，故按安装目录顺序兜底；
/// 调用方若已知路径应直接传 `Some(path)`。
pub fn locate_config(hint: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = hint {
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    if let Some(p) = std::env::var_os("STARAGENT_CONFIG") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for d in [r"C:\StarAgent", r"C:\StarAgentRust"] {
            dirs.push(PathBuf::from(d));
        }
    } else {
        for d in [
            "/www/Agent",
            "/opt/StarAgentRust",
            "/opt/StarAgent",
            "/opt/staragent",
        ] {
            dirs.push(PathBuf::from(d));
        }
    }
    for dir in dirs {
        for name in ["StarAgent.config", "Agent.config"] {
            let p = dir.join("Config").join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// 按**程序路径**找条目（`FileName` 为相对路径时按 `WorkingDirectory` 解析；比较忽略大小写与斜杠方向）。
pub fn find_by_program<'a>(
    entries: &'a [ServiceEntry],
    program: &Path,
) -> Option<&'a ServiceEntry> {
    let want = normalize_path(&program.to_string_lossy());
    let program_name = program
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    entries.iter().find(|e| {
        let file = e.file_name.trim();
        if file.is_empty() {
            return false;
        }
        let path = Path::new(file);
        let resolved: PathBuf = if path.is_absolute() {
            path.to_path_buf()
        } else if file.contains('/') || file.contains('\\') {
            let work = e.working_directory.trim();
            if work.is_empty() {
                path.to_path_buf()
            } else {
                Path::new(work).join(path)
            }
        } else {
            // 纯命令名（如 `ping`）：按文件名比较
            return normalize_path(file) == normalize_path(&program_name);
        };
        normalize_path(&resolved.to_string_lossy()) == want
    })
}

/// 对某个子服务执行动作（走星尘本地 UDP RPC；`addr` 由 `local_port` 得出）。
pub fn operate(
    config_path: &Path,
    name: &str,
    op: ServiceOp,
    timeout: std::time::Duration,
) -> Result<String, String> {
    let port = local_port(config_path);
    do_operate(port, name, op, timeout)
}

/// 不依赖配置文件：依次尝试默认端口（Rust 星尘 5501 → C# 星尘 5500）。
///
/// 用于**找不到 `StarAgent.config`** 但机器上确实跑着星尘的场景（如只装了 C# 版、
/// 或配置文件放在非约定目录）。两个端口都失败才算失败，错误里带上各自原因。
pub fn operate_by_default_ports(
    name: &str,
    op: ServiceOp,
    timeout: std::time::Duration,
) -> Result<String, String> {
    let mut errors: Vec<String> = Vec::new();
    for port in [DEFAULT_AGENT_PORT, CSHARP_AGENT_PORT] {
        match do_operate(port, name, op, timeout) {
            Ok(m) => return Ok(m),
            Err(e) => errors.push(e),
        }
    }
    Err(errors.join("；"))
}

/// C# 版星尘默认控制端口。
pub const CSHARP_AGENT_PORT: u16 = 5500;

fn do_operate(
    port: u16,
    name: &str,
    op: ServiceOp,
    timeout: std::time::Duration,
) -> Result<String, String> {
    let addr = format!("127.0.0.1:{port}");
    let reply = match op {
        ServiceOp::Start => crate::net::api_rpc::start_service(&addr, name, timeout),
        ServiceOp::Stop => crate::net::api_rpc::stop_service(&addr, name, timeout),
        ServiceOp::Restart => crate::net::api_rpc::restart_service(&addr, name, timeout),
    }
    .map_err(|e| format!("星尘未响应（{addr}，{name}）：{e}"))?;
    if reply.success {
        Ok(format!("{name}：{}成功", op.text()))
    } else {
        Err(format!("{name}：{}失败 — {}", op.text(), reply.message))
    }
}

/// 让星尘**重启某个程序对应的子服务**（按程序路径找条目；找不到就明确报错，不瞎猜名字）。
pub fn restart_program(
    config_path: Option<&Path>,
    program: &Path,
    timeout: std::time::Duration,
) -> Result<String, String> {
    let config = locate_config(config_path)
        .ok_or_else(|| "未找到星尘配置（StarAgent.config）：本机可能没有星尘托管".to_string())?;
    let entries = services(&config)?;
    let entry = find_by_program(&entries, program).ok_or_else(|| {
        format!(
            "星尘条目里没有这个程序（{}），可能未由星尘托管",
            program.display()
        )
    })?;
    operate(&config, &entry.name, ServiceOp::Restart, timeout)
}

/// CLI 分派：`--RestartSelf`（让星尘重启**本程序**对应的子服务；命中返回退出码）。
///
/// 供安装/升级脚本调用——脚本只调程序，**不再自己拼 HTTP `/RestartService`**，
/// 与面板走同一实现（`restart_program` → `net::api_rpc` UDP）。
pub fn handle_self_action(args: &[String]) -> Option<i32> {
    let want = args.iter().any(|a| {
        matches!(
            a.trim(),
            "--RestartSelf" | "--restart-self" | "-RestartSelf"
        )
    });
    if !want {
        return None;
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    let result = restart_program(None, &exe, std::time::Duration::from_secs(20));
    match result {
        Ok(msg) => {
            println!("{}", msg);
            Some(0)
        }
        Err(e) => {
            eprintln!("重启失败：{e}");
            Some(1)
        }
    }
}

/// 读取 `<Tag>值</Tag>` 的文本（单行，取首个命中）。
fn tag_text(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let rest = &text[start..];
    let end = rest.find(&close)?;
    Some(rest[..end].to_string())
}

/// 取 `<ServiceInfo ... Name="x" ... />` 的属性值（属性名大小写不敏感，值**保持原样**）。
fn attr(line: &str, key: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let k = key.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(idx) = lower[from..].find(&k) {
        let pos = from + idx;
        // 必须是属性边界（前一个字符是空白），避免命中 FileName / UserName 这类含 Name 的属性
        let boundary = pos == 0
            || line[..pos]
                .chars()
                .next_back()
                .map(|c| c.is_whitespace())
                .unwrap_or(false);
        // 注意：只用 lower 定位，**取值必须切原文 line**（否则路径/名称会被转成小写）
        let after = line[pos + k.len()..].trim_start();
        if boundary {
            if let Some(rest) = after.strip_prefix('=') {
                let value = rest.trim_start();
                let value = value.strip_prefix('"').unwrap_or(value);
                let end = value.find('"').unwrap_or(value.len());
                return Some(value[..end].to_string());
            }
        }
        from = pos + k.len();
        if from >= lower.len() {
            break;
        }
    }
    None
}

/// 路径归一化（统一斜杠方向、转小写、去掉尾部分隔符），用于容错比较。
fn normalize_path(text: &str) -> String {
    let mut s = text.trim().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s.to_ascii_lowercase()
}

// ———— 内部实现 ————

fn read_config(path: &Path) -> Result<String, String> {
    if !path.is_file() {
        return Err(format!("找不到星尘配置文件：{}", path.display()));
    }
    std::fs::read_to_string(path).map_err(|e| format!("读取星尘配置失败：{e}"))
}

/// 写入（先在同目录留一份 `.bak` 覆盖式备份，便于排障与回滚）。
fn write_config(path: &Path, text: &str) -> Result<(), String> {
    let bak = PathBuf::from(format!("{}.bak", path.display()));
    let _ = std::fs::copy(path, &bak);
    std::fs::write(path, text).map_err(|e| format!("写入星尘配置失败：{e}"))
}

/// 当前程序绝对路径（Windows 下去掉 canonicalize 产生的 `\\?\` 前缀）。
fn current_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径：{e}"))?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let s = exe.display().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return Ok(PathBuf::from(rest));
    }
    Ok(exe)
}

fn detect_eol(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// 生成 ServiceInfo 条目（单行；属性序对齐 C# 声明序）。
///
/// `Mode="11"`（Shadow）：运行在影子目录，实际目录文件可随时覆盖替换；
/// `Environments` 传入调用方指定的数据目录变量，确保影子运行时 base 仍为实际目录
/// （否则影子模式下配置/数据会落到影子目录）。
fn render_entry(entry: &Entry, exe: &Path, work: &Path) -> String {
    let env_value = match entry.base_env {
        Some(name) => format!("{name}={}", work.display()),
        None => String::new(),
    };
    format!(
        "<ServiceInfo Priority=\"Normal\" Name=\"{name}\" FileName=\"{file}\" Arguments=\"\" WorkingDirectory=\"{work}\" UserName=\"\" Enable=\"true\" Mode=\"11\" AllowMultiple=\"false\" Environments=\"{env}\" AutoStop=\"false\" ReloadOnChange=\"true\" MaxMemory=\"0\" OomScoreAdjust=\"0\" HealthCheck=\"{health}\" Overwrite=\"\" Debug=\"false\" />",
        name = entry.name,
        file = escape_attr(&exe.display().to_string()),
        work = escape_attr(&work.display().to_string()),
        env = escape_attr(&env_value),
        health = escape_attr(entry.health_check.trim()),
    )
}

fn escape_attr(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 行首缩进（空格/制表符）。
fn indent_of(line: &str) -> String {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// 该行是否包含指定 Name 的 ServiceInfo 条目（属性值大小写不敏感）。
fn entry_line_matches(line: &str, name: &str) -> bool {
    if !line.contains("<ServiceInfo") {
        return false;
    }
    let lower = line.to_ascii_lowercase();
    let n = name.to_ascii_lowercase();
    lower.contains(&format!("name=\"{n}\"")) || lower.contains(&format!("name = \"{n}\""))
}

/// 行内容（去掉行尾 CR/LF）。
fn line_core(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

/// 行的原始行尾（`\r\n` / `\n` / 空）。
fn line_ending(line: &str) -> &str {
    &line[line_core(line).len()..]
}

/// upsert：找到 `<Services>` 段，将同名条目整行替换；不存在则插入。
///
/// 采用“按行切片（保留各自行尾）+ 拼接”方式：除目标行外**逐字节保留**原文件。
fn upsert_entry(text: &str, entry: &str, name: &str, eol: &str) -> Result<String, String> {
    let mut lines: Vec<String> = text.split_inclusive('\n').map(String::from).collect();
    let (open_idx, close_idx) = find_services(&lines)?;

    if open_idx == close_idx {
        // 单行段（`<Services></Services>`）：展开为多行，保留原行尾与行尾后缀
        let core = line_core(&lines[open_idx]).to_string();
        let ending = line_ending(&lines[open_idx]).to_string();
        let indent = indent_of(&core);
        let after = core
            .find("</Services>")
            .map(|i| core[i + "</Services>".len()..].to_string())
            .unwrap_or_default();
        let pieces = vec![
            format!("{indent}<Services>{eol}"),
            format!("{indent}  {entry}{eol}"),
            format!("{indent}</Services>{after}{ending}"),
        ];
        lines.splice(open_idx..=open_idx, pieces);
    } else {
        let mut target: Option<usize> = None;
        let mut first_svc: Option<usize> = None;
        for (i, line) in lines.iter().enumerate().take(close_idx).skip(open_idx + 1) {
            if line_core(line).contains("<ServiceInfo") {
                if first_svc.is_none() {
                    first_svc = Some(i);
                }
                if entry_line_matches(line, name) {
                    target = Some(i);
                    break;
                }
            }
        }
        match target {
            Some(i) => {
                // 整行替换（保留缩进与原有行尾）
                let indent = indent_of(line_core(&lines[i]));
                let ending = line_ending(&lines[i]);
                let ending = if ending.is_empty() { eol } else { ending };
                lines[i] = format!("{indent}{entry}{ending}");
            }
            None => {
                // 插入到 </Services> 之前（缩进继承段内首条目，空段则基于 <Services> 缩进 +2）
                let indent = match first_svc {
                    Some(fi) => indent_of(line_core(&lines[fi])).to_string(),
                    None => format!("{}  ", indent_of(line_core(&lines[open_idx]))),
                };
                lines.insert(close_idx, format!("{indent}{entry}{eol}"));
            }
        }
    }

    Ok(lines.concat())
}

/// 移除同名条目；返回（新文本, 是否移除）。除目标行外逐字节保留。
fn remove_entry(text: &str, name: &str) -> Result<(String, bool), String> {
    let lines: Vec<String> = text.split_inclusive('\n').map(String::from).collect();
    let (open_idx, close_idx) = find_services(&lines)?;
    if open_idx == close_idx {
        return Ok((text.to_string(), false));
    }
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut removed = false;
    for (i, line) in lines.iter().enumerate() {
        if !removed && i > open_idx && i < close_idx && entry_line_matches(line, name) {
            removed = true;
            continue;
        }
        out.push(line.clone());
    }
    if removed {
        Ok((out.concat(), true))
    } else {
        Ok((text.to_string(), false))
    }
}

/// 定位 `<Services>` 与 `</Services>` 所在行；单行空段时两者相同。
fn find_services(lines: &[String]) -> Result<(usize, usize), String> {
    let mut open_idx: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        match open_idx {
            None => {
                if t.starts_with("<Services") {
                    open_idx = Some(i);
                    if t.contains("</Services>") {
                        return Ok((i, i));
                    }
                }
            }
            Some(open) => {
                if t.starts_with("</Services") {
                    return Ok((open, i));
                }
            }
        }
    }
    match open_idx {
        Some(i) => Err(format!(
            "星尘配置第 {} 行有 <Services> 但缺少 </Services>",
            i + 1
        )),
        None => Err("星尘配置中找不到 <Services> 段".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<StarAgent>\n  <Debug>false</Debug>\n  <Services>\n    <ServiceInfo Priority=\"High\" Name=\"test\" FileName=\"ping\" Enable=\"false\" />\n  </Services>\n  <ServiceName>StarAgentRust</ServiceName>\n</StarAgent>\n";

    fn spec() -> Entry<'static> {
        Entry {
            name: "DemoSvc",
            base_env: Some("DEMO_BASE"),
            health_check: "",
        }
    }

    /// 完整合法的条目（含 Name 属性），供替换/删除匹配用。
    fn sample_entry(file: &str) -> String {
        format!("<ServiceInfo Priority=\"Normal\" Name=\"DemoSvc\" FileName=\"{file}\" Enable=\"true\" />")
    }

    /// 客户端：解析服务条目 / 端口 / 按程序路径匹配（面板重启靠这三样）。
    #[test]
    fn client_parses_services_and_matches_program() {
        let dir = std::env::temp_dir().join(format!("star-client-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建目录");
        let cfg = dir.join("StarAgent.config");
        std::fs::write(
            &cfg,
            concat!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<StarAgent>\n",
                "  <LocalPort>5601</LocalPort>\n",
                "  <Services>\n",
                "    <ServiceInfo Priority=\"Normal\" Name=\"HlktechIotMqtt\" FileName=\"/opt/iot/bin/hlktech-iot-mqtt\" Arguments=\"-f rmqtt.toml\" WorkingDirectory=\"/opt/iot/node1\" UserName=\"\" Enable=\"true\" Mode=\"11\" />\n",
                "    <ServiceInfo Priority=\"Normal\" Name=\"HlktechIotOta\" FileName=\"hlktech-iot-ota\" WorkingDirectory=\"/opt/iot/ota\" Enable=\"false\" />\n",
                "  </Services>\n</StarAgent>\n"
            ),
        )
        .expect("写配置");

        let list = services(&cfg).expect("解析服务条目");
        assert_eq!(list.len(), 2, "应解析出两个条目");
        assert_eq!(list[0].name, "HlktechIotMqtt");
        assert_eq!(list[0].working_directory, "/opt/iot/node1");
        assert!(list[0].enable);
        assert!(!list[1].enable, "Enable=false 应识别为未启用");
        // 属性名不能串味：FileName 里含 "name"，不能被当成 Name 属性
        assert_eq!(list[1].file_name, "hlktech-iot-ota");

        assert_eq!(local_port(&cfg), 5601, "端口取配置里的 LocalPort");

        // 绝对路径精确匹配（斜杠方向/大小写容错）
        let hit = find_by_program(&list, Path::new(r"\opt\iot\bin\hlktech-iot-mqtt"))
            .expect("应能按程序路径找到条目");
        assert_eq!(hit.name, "HlktechIotMqtt");
        // 相对 FileName 按 WorkingDirectory 解析
        let hit = find_by_program(&list, Path::new("/opt/iot/ota/hlktech-iot-ota"))
            .expect("相对 FileName 应能解析");
        assert_eq!(hit.name, "HlktechIotOta");
        // 不在清单里 → None（不瞎猜）
        assert!(find_by_program(&list, Path::new("/opt/iot/bin/not-installed")).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_after_existing_entry() {
        let e = sample_entry("x.exe");
        let out = upsert_entry(SAMPLE, &e, "DemoSvc", "\n").unwrap();
        assert!(out.contains("<ServiceInfo Priority=\"High\" Name=\"test\""));
        assert_eq!(out.matches("x.exe").count(), 1);
        // 新条目在 </Services> 之前、test 条目之后
        let a = out.find("Name=\"test\"").unwrap();
        let b = out.find("x.exe").unwrap();
        let c = out.find("</Services>").unwrap();
        assert!(a < b && b < c, "顺序错误：\n{out}");
        // 其余内容不受影响
        assert!(out.contains("<?xml version=\"1.0\" encoding=\"utf-8\"?>"));
        assert!(out.contains("<ServiceName>StarAgentRust</ServiceName>"));
    }

    #[test]
    fn replace_existing_same_name_is_idempotent() {
        let a = sample_entry("old.exe");
        let b = sample_entry("new.exe");
        let one = upsert_entry(SAMPLE, &a, "DemoSvc", "\n").unwrap();
        let two = upsert_entry(&one, &b, "DemoSvc", "\n").unwrap();
        assert_eq!(two.matches("new.exe").count(), 1);
        assert_eq!(two.matches("old.exe").count(), 0);
        assert_eq!(
            two.matches("<ServiceInfo").count(),
            2,
            "应只有 test + 服务两条：\n{two}"
        );
    }

    #[test]
    fn empty_single_line_expands() {
        let text = "<Root>\n  <Services></Services>\n</Root>";
        let out = upsert_entry(text, "ENTRY-X", "DemoSvc", "\n").unwrap();
        assert!(
            out.contains("  <Services>\n    ENTRY-X\n  </Services>"),
            "{out}"
        );
    }

    #[test]
    fn empty_multiline_inserts() {
        let text = "<Root>\n  <Services>\n  </Services>\n</Root>";
        let out = upsert_entry(text, "ENTRY-X", "DemoSvc", "\n").unwrap();
        assert!(
            out.contains("  <Services>\n    ENTRY-X\n  </Services>"),
            "{out}"
        );
    }

    #[test]
    fn case_insensitive_name_match() {
        let text = "<Root>\n  <Services>\n    <ServiceInfo Name=\"demosvc\" FileName=\"old\" />\n  </Services>\n</Root>";
        let e = sample_entry("new.exe");
        let out = upsert_entry(text, &e, "DemoSvc", "\n").unwrap();
        assert_eq!(out.matches("<ServiceInfo").count(), 1);
        assert!(out.contains("new.exe"));
        assert!(!out.contains("FileName=\"old\""));
    }

    #[test]
    fn remove_keeps_others() {
        let e = sample_entry("x.exe");
        let one = upsert_entry(SAMPLE, &e, "DemoSvc", "\n").unwrap();
        let (two, removed) = remove_entry(&one, "DemoSvc").unwrap();
        assert!(removed);
        assert_eq!(two.matches("<ServiceInfo").count(), 1);
        assert!(two.contains("Name=\"test\""));
        assert_eq!(two, SAMPLE, "注销后应与原始文本逐字节一致");
        // 幂等：再删一次
        let (three, removed2) = remove_entry(&two, "DemoSvc").unwrap();
        assert!(!removed2);
        assert_eq!(three, two);
    }

    #[test]
    fn crlf_style_preserved() {
        let text = SAMPLE.replace('\n', "\r\n");
        let e = sample_entry("x.exe");
        let out = upsert_entry(&text, &e, "DemoSvc", "\r\n").unwrap();
        assert!(out.contains("\r\n"));
        let lone_lf = out.replace("\r\n", "").matches('\n').count();
        assert_eq!(lone_lf, 0, "不应出现孤立 LF：\n{out:?}");
        let (removed_text, yes) = remove_entry(&out, "DemoSvc").unwrap();
        assert!(yes);
        assert_eq!(removed_text, text, "注销后应与原始文本逐字节一致");
    }

    #[test]
    fn unregister_restores_bytes_with_mixed_eol() {
        // 模拟真实环境：文件混有 LF/CRLF（星尘多次改写后可能出现），未动行必须逐字节保留
        let text = "<?xml version=\"1.0\"?>\n<Root>\r\n  <Services>\n    <ServiceInfo Name=\"keep\" FileName=\"k\" />\r\n  </Services>\n</Root>";
        let e = sample_entry("x.exe");
        let one = upsert_entry(text, &e, "DemoSvc", "\n").unwrap();
        assert!(one.contains("x.exe"));
        let (two, removed) = remove_entry(&one, "DemoSvc").unwrap();
        assert!(removed);
        assert_eq!(two, text, "注销后应与原始文本逐字节一致（混合行尾）");
    }

    #[test]
    fn missing_services_section_fails() {
        let err = upsert_entry(
            "<Root>\n  <Debug>false</Debug>\n</Root>",
            "E",
            "DemoSvc",
            "\n",
        )
        .unwrap_err();
        assert!(err.contains("找不到"), "{err}");
        let err2 = remove_entry("<Root/>", "DemoSvc").unwrap_err();
        assert!(err2.contains("找不到"), "{err2}");
    }

    #[test]
    fn render_entry_fixed_shadow_rule_and_escaping() {
        let e = render_entry(&spec(), Path::new(r"C:\a&b\demo.exe"), Path::new(r"C:\a&b"));
        assert!(e.contains("Name=\"DemoSvc\""));
        assert!(e.contains("FileName=\"C:\\a&amp;b\\demo.exe\""));
        assert!(e.contains("Mode=\"11\""), "固定影子模式");
        assert!(
            e.contains("Environments=\"DEMO_BASE=C:\\a&amp;b\""),
            "固定注入数据目录环境变量"
        );
        assert!(
            e.contains("ReloadOnChange=\"true\""),
            "固定文件变动自动重启"
        );
        assert!(e.contains("HealthCheck=\"\""), "未配置健康检查时为空串");
    }

    #[test]
    fn render_entry_with_health_check() {
        let with_health = Entry {
            name: "PekDemo",
            base_env: Some("DEMO_BASE"),
            health_check: "http://127.0.0.1:5502/api/ping",
        };
        let e = render_entry(&with_health, Path::new("/opt/demo"), Path::new("/opt/demo"));
        assert!(e.contains("HealthCheck=\"http://127.0.0.1:5502/api/ping\""));
        assert!(e.contains("Environments=\"DEMO_BASE=/opt/demo\""));
        // 不注入环境变量时输出空属性（保持属性序）
        let no_env = Entry {
            name: "PekDemo",
            base_env: None,
            health_check: "",
        };
        let e2 = render_entry(&no_env, Path::new("/opt/demo"), Path::new("/opt/demo"));
        assert!(e2.contains("Environments=\"\""));
    }

    /// 默认值 `/ipdb` 不算「已放行回环明文」——必须同时含 `/RestartService` 与 `/star`。
    #[test]
    fn server_config_default_ipdb_is_not_enough() {
        let text = "<StarAgent>\n  <LocalPort>5501</LocalPort>\n  <Tls>true</Tls>\n  <PlainAllowLoopbackPrefixes>/ipdb</PlainAllowLoopbackPrefixes>\n</StarAgent>\n";
        let cfg = parse_server_config(None, text);
        assert_eq!(cfg.local_port, 5501);
        assert!(cfg.tls);
        assert!(!cfg.loopback_plain);
        assert!(need_loopback_plain(&cfg));
    }

    /// 已有该项时**合并值**，不能插第二个同名标签（否则配置里出现两份）。 回归：默认模板就带 `/ipdb`。
    #[test]
    fn add_loopback_merges_into_existing_tag() {
        let text = "<StarAgent>\n  <PlainAllowLoopbackPrefixes>/ipdb</PlainAllowLoopbackPrefixes>\n</StarAgent>\n";
        let out = add_loopback_plain_text(text);
        assert!(out.contains("/ipdb;/RestartService;/star"));
        assert_eq!(out.matches(PLAIN_LOOPBACK_TAG).count(), 2); // 开标签 + 闭标签各一次
        assert!(parse_server_config(None, &out).loopback_plain);
    }

    /// 保留用户额外前缀，且重复调用幂等。
    #[test]
    fn add_loopback_keeps_extra_and_is_idempotent() {
        let text = "<StarAgent><PlainAllowLoopbackPrefixes>/ipdb;/health</PlainAllowLoopbackPrefixes></StarAgent>";
        let once = add_loopback_plain_text(text);
        assert!(once.contains("/ipdb;/RestartService;/star;/health"));
        assert_eq!(add_loopback_plain_text(&once), once);
    }

    /// 没有该项时插在根结束标签之前（兼容旧的 `</Config>` 根）。
    #[test]
    fn add_loopback_inserts_before_root_close() {
        let out = add_loopback_plain_text("<StarAgent>\n  <LocalPort>5599</LocalPort>\n</StarAgent>\n");
        let pos = out.find(PLAIN_LOOPBACK_TAG).expect("应插入");
        assert!(pos < out.find("</StarAgent>").unwrap());
        let cfg = parse_server_config(None, &out);
        assert_eq!(cfg.local_port, 5599);
        assert!(cfg.loopback_plain);

        let legacy = add_loopback_plain_text("<Config><LocalPort>5500</LocalPort></Config>");
        assert!(legacy.find(PLAIN_LOOPBACK_TAG).unwrap() < legacy.find("</Config>").unwrap());
    }

    /// 文件级：写入后原文件留 `.bak`，且幂等（第二次 Already）。
    #[test]
    fn ensure_loopback_patches_file_and_backs_up() {
        let dir = std::env::temp_dir().join(format!("star-loopback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建目录");
        let cfg_path = dir.join("StarAgent.config");
        std::fs::write(
            &cfg_path,
            "<StarAgent>\n  <Tls>true</Tls>\n  <PlainAllowLoopbackPrefixes>/ipdb</PlainAllowLoopbackPrefixes>\n</StarAgent>\n",
        )
        .expect("写配置");
        let cfg = locate_server_config(Some(&cfg_path));
        assert!(need_loopback_plain(&cfg));
        assert_eq!(
            ensure_loopback_plain(&cfg).expect("修补"),
            PatchResult::Patched
        );
        assert!(PathBuf::from(format!("{}.bak", cfg_path.display())).is_file());
        let after = locate_server_config(Some(&cfg_path));
        assert!(after.loopback_plain);
        assert!(!need_loopback_plain(&after));
        assert_eq!(
            ensure_loopback_plain(&after).expect("幂等"),
            PatchResult::Already
        );
    }

    /// 标准配置片段：两个键都在，且默认值与 `DEFAULT_AGENT_PORT` 同步（改一个忘另一个会让判定失效）。
    #[test]
    fn config_snippet_matches_defaults() {
        assert!(CONFIG_SNIPPET.contains(CONFIG_KEY_PORT));
        assert!(CONFIG_SNIPPET.contains(CONFIG_KEY_SERVICE));
        let expect = format!("{CONFIG_KEY_PORT} = {DEFAULT_AGENT_PORT}");
        assert!(CONFIG_SNIPPET.contains(&expect), "{CONFIG_SNIPPET}");
    }

    /// 只有默认端口才算「未手改」——运行期据此决定是否回写探测到的端口。
    #[test]
    fn is_default_port_only_for_default() {
        assert!(is_default_port(DEFAULT_AGENT_PORT));
        assert!(!is_default_port(DEFAULT_AGENT_PORT + 1));
        assert!(!is_default_port(0));
    }
}

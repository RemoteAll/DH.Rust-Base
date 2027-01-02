use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// 读取文本文件全文（UTF-8；自动去除 BOM，对齐 C# `File.ReadAllText` 行为）。
pub fn read_all_text<P: AsRef<Path>>(path: P) -> io::Result<String> {
    let text = fs::read_to_string(path)?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

/// 读取二进制文件，超过 `max_bytes` 直接报错（不整读超大文件）。
///
/// 先用 metadata 预检，再用 `take(max+1)` 读取，防止检查后文件增长导致无界读取。
pub fn read_file_limited<P: AsRef<Path>>(path: P, max_bytes: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;

    let path = path.as_ref();
    let metadata = fs::metadata(path)?;
    if metadata.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "文件 {} 大小 {} 字节，超过上限 {} 字节",
                path.display(),
                metadata.len(),
                max_bytes
            ),
        ));
    }

    let file = fs::File::open(path)?;
    let mut buf = Vec::with_capacity(metadata.len() as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("文件 {} 超过上限 {} 字节", path.display(), max_bytes),
        ));
    }
    Ok(buf)
}

/// 写入文本文件全文（UTF-8 不带 BOM，对齐 .NET Core `File.WriteAllText` 行为）。
pub fn write_all_text<P: AsRef<Path>>(path: P, text: &str) -> io::Result<()> {
    fs::write(path, text)
}

/// 原子写文本文件：先写 `.tmp` 再原子替换，避免中途失败留下半截内容。
///
/// 优先走 [`safe_replace_file`]（Windows 目标被占用时带重试）；
/// 替换失败时降级为直接写入（尽力而为），并清理临时文件。
pub fn write_all_text_atomic<P: AsRef<Path>>(path: P, text: &str) -> io::Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let tmp = std::path::PathBuf::from(format!("{}.tmp", path.display()));
    fs::write(&tmp, text)?;

    match safe_replace_file(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            // 目标被占用时降级为直接写入（尽力而为），并清理临时文件
            let rs = fs::write(path, text);
            let _ = fs::remove_file(&tmp);
            rs
        }
    }
}

/// 原子写二进制文件（升级暂存程序等）；`executable = true` 时 Unix 置 `0755`。
///
/// 为什么需要可执行位：[`crate::upgrade::replace_file`] 在 Unix 只做 `rename`，
/// **不会**补权限——暂存阶段不置位，替换后程序会因无执行权限而起不来。
pub fn write_all_bytes_atomic<P: AsRef<Path>>(
    path: P,
    bytes: &[u8],
    executable: bool,
) -> io::Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    fs::write(&tmp, bytes)?;
    if executable {
        set_executable(&tmp)?;
    }

    match safe_replace_file(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            // 目标被占用时降级为直接写入（尽力而为），并清理临时文件
            let rs = fs::write(path, bytes);
            if rs.is_ok() && executable {
                let _ = set_executable(path);
            }
            let _ = fs::remove_file(&tmp);
            rs
        }
    }
}

/// 置可执行位（Unix `0755`；Windows 无此概念，直接成功）。
fn set_executable(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// 简单通配匹配：`*`（任意串）与 `?`（单字符），ASCII 大小写不敏感。
///
/// 迭代 + 回溯实现（非线性递归）：多个 `*` 的长文本也不会指数级回溯。
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star: Option<usize> = None;
    let mut mark = 0usize;

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi].eq_ignore_ascii_case(&text[ti]))
        {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            pi += 1;
            mark = ti;
        } else if let Some(star_pos) = star {
            pi = star_pos + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

/// 拆分命令行参数字符串（支持双引号包裹；与 C# ProcessStartInfo 的常见用法对齐）。
///
/// 例：`urls=http://*:8080 "a b" c` → `["urls=http://*:8080", "a b", "c"]`
pub fn split_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    for c in text.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            ' ' | '\t' if !in_quotes => {
                if has_token {
                    out.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            _ => {
                cur.push(c);
                has_token = true;
            }
        }
    }

    if has_token {
        out.push(cur);
    }

    out
}

/// 解析 `k=v;k2=v2` 形式的环境变量串（C# `ServiceInfo.Environments` 语义）。
pub fn parse_environments(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for item in text.split(';') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if let Some(p) = item.find('=') {
            let key = item[..p].trim();
            let value = item[p + 1..].trim();
            if !key.is_empty() {
                out.push((key.to_string(), value.to_string()));
            }
        }
    }
    out
}

/// 词法归一化路径（不访问文件系统，可处理尚不存在的路径）：消除 `.` 与 `..`。
///
/// 前导 `..` 会保留（如 `../apps/x`）；空路径返回 `.`。
/// 来源：Pek.RAgent 服务注册路径归属校验/影子目录计算（2026-10-03 下沉）。
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                _ => out.push(".."),
            },
            other => out.push(other.as_os_str()),
        }
    }

    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// 读取文件尾部若干行（整文件读入；日志文件规模下可接受）。
pub fn read_tail<P: AsRef<Path>>(path: P, count: usize) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(count);
    lines[start..].iter().map(|s| s.to_string()).collect()
}

/// 目录下指定扩展名（不区分大小写）中文件名最大的文件（日志/快照等“找最新”场景）。
pub fn latest_file_by_ext<P: AsRef<Path>>(dir: P, extension: &str) -> Option<std::path::PathBuf> {
    let ext = extension.to_ascii_lowercase();
    let mut best: Option<(String, std::path::PathBuf)> = None;
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.to_ascii_lowercase().ends_with(&ext) {
            continue;
        }
        if best.as_ref().map(|(b, _)| name > *b).unwrap_or(true) {
            best = Some((name, path));
        }
    }
    best.map(|(_, path)| path)
}

/// 文件名安全校验（**用户输入的文件/目录名**用：上传、新建目录、重命名）。
///
/// 拒绝：空名、`.`/`..`、任何 `..` 片段、路径分隔符、Windows 非法字符
/// （`:` `*` `?` `"` `<` `>` `|` 与 NUL）、超过 `max_chars` 个字符（`0` = 不限）。
/// 通过时返回**去首尾空白后**的名字。
///
/// 覆盖 HLZX.EIP 文档管理与供应商附件两套口径；`dhrust::fileman::validate_name`
/// 是更宽松的通用校验（只拦路径分隔符），本函数用于"落盘名必须干净"的场景。
pub fn safe_file_name(raw: &str, max_chars: usize) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("名称不能为空".to_string());
    }
    if max_chars > 0 && name.chars().count() > max_chars {
        return Err(format!("名称过长（最多 {max_chars} 字）"));
    }
    if name == "." || name == ".." || name.contains("..") {
        return Err("名称不合法".to_string());
    }
    for c in ['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0'] {
        if name.contains(c) {
            return Err(format!("名称不能包含字符 {c}"));
        }
    }
    Ok(name.to_string())
}

/// 朴素文件名：仅 ASCII 字母数字与 `.-_`，且不含 `..`（对外下载/附件名白名单用）。
pub fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

/// 清洗为安全文件名：路径分隔符/控制字符等替换为 `_`，`..` 替换为 `__`，空名返回 `_`。
///
/// 与 [`safe_file_name`]（**拒绝**非法名）不同，本函数用于“必须生成一个名字”的场景
/// （如按类型名/标题落盘），保证结果无目录穿越风险。
pub fn sanitize_file_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => out.push('_'),
            c if c.is_control() => out.push('_'),
            c => out.push(c),
        }
    }
    while out.contains("..") {
        out = out.replace("..", "__");
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

/// 可执行文件所在目录（对齐 C# `AppDomain.CurrentDomain.BaseDirectory`；失败返回当前目录）。
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 探测目录是否可写（建目录 + 写删探测文件）；`None` = 可写，`Some(原因)` = 不可写。
///
/// **启动诊断必须先探测再初始化日志**：文件日志是后台线程异步开文件，目录不可写时
/// 只会静默丢日志，症状就是「程序在跑但一条日志都没有」，很难定位。
///
/// 下沉自 Pek.Proxy `main::probe_writable_dir`。
pub fn probe_writable_dir(dir: &Path) -> Option<String> {
    if let Err(err) = std::fs::create_dir_all(dir) {
        return Some(format!("创建目录失败：{err}"));
    }
    let probe = dir.join(".dhrust_write_probe");
    if let Err(err) = std::fs::write(&probe, b"ok") {
        return Some(format!("写入失败：{err}"));
    }
    let _ = std::fs::remove_file(&probe);
    None
}

/// 收紧敏感文件权限（Unix：目录 `0700`、文件 `0600`；Windows 无操作，返回 0）。
///
/// - `dirs`：相对 `base` 的目录名（如 `["Config", "Data", "Log"]`），存在则设 `0700`；
/// - `exts`：在上述目录下按**扩展名后缀**命中的普通文件设 `0600`
///   （如 `["toml", "bak", "db", "db-wal", "db-shm", "log"]`，写成 `.db` 形式亦可）。
///
/// 为什么需要：`write_all_text_atomic` 只保证「原子」，**不管权限**；默认 umask 022 下
/// 这些文件是 `0644`，同机任何本地用户都能读到上游 Key / 数据库口令 / 口令散列。
/// 目录设 `0700` 还能挡住 SQLite 新建的 `-wal` / `-shm`（它们继承目录而非文件权限）。
///
/// 返回本次实际改动的目录/文件数（已是目标权限的不计），便于启动日志。
/// 幂等，启动时调一次即可。下沉自 Pek.Proxy `security::harden_permissions`。
pub fn harden_permissions(base: &Path, dirs: &[&str], exts: &[&str]) -> usize {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut changed = 0usize;
        let mut chmod = |path: &Path, mode: u32| {
            if !path.exists() {
                return;
            }
            let current = std::fs::metadata(path)
                .map(|meta| meta.permissions().mode() & 0o777)
                .unwrap_or(0);
            if current == mode {
                return;
            }
            if std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).is_ok() {
                changed += 1;
            }
        };

        for dir in dirs {
            chmod(&base.join(dir), 0o700);
        }
        // 扩展名统一去掉前导 `.`，比较时按 `.ext` 后缀
        let suffixes: Vec<String> = exts
            .iter()
            .map(|ext| {
                let trimmed = ext.trim().trim_start_matches('.');
                format!(".{}", trimmed.to_ascii_lowercase())
            })
            .collect();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(base.join(dir)) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if suffixes
                    .iter()
                    .any(|suffix| name.ends_with(suffix.as_str()))
                {
                    chmod(&path, 0o600);
                }
            }
        }
        changed
    }

    #[cfg(not(unix))]
    {
        // Windows 走 ACL（继承自目录），不在这里改；返回 0 表示无操作
        let _ = (base, dirs, exts);
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_file_name_replaces_illegal_chars() {
        assert_eq!(sanitize_file_name("Demo.User"), "Demo.User");
        assert_eq!(sanitize_file_name("a/b\\c:d"), "a_b_c_d");
        assert_eq!(sanitize_file_name(".."), "__");
        assert_eq!(sanitize_file_name("a..b"), "a__b");
        assert_eq!(sanitize_file_name(""), "_");
        assert_eq!(sanitize_file_name("a\nb"), "a_b");
        assert!(!exe_dir().as_os_str().is_empty());
    }

    #[test]
    fn write_all_bytes_atomic_sets_executable() {
        let dir = std::env::temp_dir().join(format!("dhrust-io-bytes-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("prog.bin");
        write_all_bytes_atomic(&file, &[0x7f, b'E', b'L', b'F'], true).unwrap();
        assert_eq!(fs::read(&file).unwrap(), vec![0x7f, b'E', b'L', b'F']);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_roundtrip_and_bom_strip() {
        let dir = std::env::temp_dir().join(format!("dhrust-io-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.txt");

        // 普通读写
        write_all_text(&file, "你好 hello").unwrap();
        assert_eq!(read_all_text(&file).unwrap(), "你好 hello");

        // 带 BOM 的文件（C# XmlWriter 等常见）读出时自动去掉 BOM
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("<?xml version=\"1.0\"?>".as_bytes());
        fs::write(&file, bytes).unwrap();
        assert_eq!(read_all_text(&file).unwrap(), "<?xml version=\"1.0\"?>");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_file_limited_accepts_small_and_rejects_large() {
        let dir = std::env::temp_dir().join(format!("dhrust-io-limited-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.bin");
        fs::write(&file, [1u8, 2, 3, 4]).unwrap();

        assert_eq!(read_file_limited(&file, 4).unwrap(), vec![1, 2, 3, 4]);
        let error = read_file_limited(&file, 3).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("超过上限"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wildcard_and_split_args() {
        assert!(wildcard_match("*.zip", "a.zip"));
        assert!(wildcard_match("*.ZIP", "a.zip")); // 大小写不敏感
        assert!(wildcard_match("a?c", "abc"));
        assert!(!wildcard_match("a?c", "abbc"));
        assert!(wildcard_match("*", ""));

        let args = split_args(r#"urls=http://*:8080 "a b" c"#);
        assert_eq!(args, vec!["urls=http://*:8080", "a b", "c"]);
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn environments_parse() {
        let envs = parse_environments("A=1; B=2 ;C=x=y;");
        assert_eq!(
            envs,
            vec![
                ("A".to_string(), "1".to_string()),
                ("B".to_string(), "2".to_string()),
                ("C".to_string(), "x=y".to_string()),
            ]
        );
        assert!(parse_environments("").is_empty());
    }

    #[test]
    fn lexical_normalize_handles_parent() {
        assert_eq!(
            lexical_normalize(Path::new("a/b/../c")),
            PathBuf::from("a/c")
        );
        assert_eq!(
            lexical_normalize(Path::new("../apps/x")),
            PathBuf::from("../apps/x")
        );
        assert_eq!(lexical_normalize(Path::new("")), PathBuf::from("."));
    }

    #[test]
    fn atomic_write_tail_and_latest() {
        let dir = std::env::temp_dir().join(format!("dhrust-ioutil-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let file = dir.join("a.log");
        write_all_text_atomic(&file, "l1\nl2\n").unwrap();
        write_all_text_atomic(&file, "l1\nl2\nl3\nl4\n").unwrap(); // 覆盖写
        assert_eq!(fs::read_to_string(&file).unwrap(), "l1\nl2\nl3\nl4\n");
        assert!(!dir.join("a.log.tmp").exists(), "临时文件应被清理");

        let tail = read_tail(&file, 2);
        assert_eq!(tail, vec!["l3".to_string(), "l4".to_string()]);
        assert!(read_tail(dir.join("missing.log"), 2).is_empty());

        // latest 场景：移除 a.log（'a' 的字母序大于日期文件名，避免干扰比较）
        fs::remove_file(&file).unwrap();
        write_all_text_atomic(dir.join("2026_10_01.log"), "x").unwrap();
        write_all_text_atomic(dir.join("2026_10_02.log"), "y").unwrap();
        write_all_text_atomic(dir.join("readme.txt"), "z").unwrap();
        let latest = latest_file_by_ext(&dir, ".log").unwrap();
        assert!(latest.ends_with("2026_10_02.log"), "{latest:?}");

        let _ = fs::remove_dir_all(&dir);
    }
}

/// 程序基础目录：环境变量（按序探测；非空优先，词法归一）→ 可执行文件目录 → 当前目录。
///
/// 收编自 Pek.RAgent（`PEK_RAGENT_BASE`）与 HlkProductTool（`HLK_TOOL_BASE`）的同款实现（2026-10-03）。
///
/// **注意**：本函数在没设环境变量时返回**可执行文件所在目录**。星尘影子模式下 exe 在
/// `/opt/shadow/<名>-<hash>/`，以它为准会把日志/配置写进会被轮换删除的影子目录 ——
/// 需要「部署根」语义请用 [`app_base_dir`]（它识别 `<dir>/bin/<exe>` 并排除影子目录）。
pub fn base_dir(env_names: &[&str]) -> PathBuf {
    for name in env_names {
        if let Ok(dir) = std::env::var(name) {
            let dir = dir.trim();
            if !dir.is_empty() {
                return lexical_normalize(Path::new(dir));
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.to_path_buf();
        }
    }

    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

#[cfg(test)]
mod app_base_dir_tests {
    use super::*;

    /// 影子目录识别：段名等于 shadow（忽略大小写），不是「包含 shadow 字样」。
    #[test]
    fn is_shadow_dir_matches_segment() {
        assert!(is_shadow_dir(Path::new("/opt/app/shadow/Svc-1a2b")));
        assert!(is_shadow_dir(Path::new("/opt/Shadow")));
        assert!(is_shadow_dir(Path::new("shadow")));
        assert!(!is_shadow_dir(Path::new("/opt/app")));
        assert!(!is_shadow_dir(Path::new("/opt/shadowed/app")));
    }

    /// 环境变量指向影子目录时**必须跳过**，不能把它当部署根。
    #[test]
    fn app_base_dir_skips_shadow_env() {
        let key = "DHRUST_TEST_APP_BASE";
        std::env::set_var(key, "/opt/app/shadow/Svc-1a2b");
        let got = app_base_dir(&[key]);
        std::env::remove_var(key);
        assert!(!is_shadow_dir(&got), "不应把影子目录当部署根：{got:?}");
    }

    /// 部署根从 exe 路径推断：`<root>/bin/<exe>` → `<root>`。
    #[test]
    fn base_from_exe_finds_deploy_root() {
        assert_eq!(
            base_from_exe(Path::new("/opt/app/bin/app")),
            Some(PathBuf::from("/opt/app"))
        );
        assert_eq!(
            base_from_exe(Path::new("/opt/app/bin/app.exe")),
            Some(PathBuf::from("/opt/app"))
        );
    }

    /// **星尘影子模式**：`<root>/shadow/<名>-<hash>/<exe>` 必须上溯到 `<root>`
    /// （否则 base 会退回工作目录，日志可能静默写不出来 —— 2026-12-04 现场）。
    #[test]
    fn base_from_exe_lifts_shadow_root() {
        assert_eq!(
            base_from_exe(Path::new("/opt/app/shadow/app-1a2b3c4d/app")),
            Some(PathBuf::from("/opt/app"))
        );
        // Windows 形态
        assert_eq!(
            base_from_exe(Path::new("D:\\apps\\Svc\\shadow\\Svc-9f8e7d6c\\Svc.exe")),
            Some(PathBuf::from("D:\\apps\\Svc"))
        );
        // 影子目录下的 bin/ 布局（升级包解到影子里）也取出实际根
        assert_eq!(
            base_from_exe(Path::new("/opt/app/shadow/app-1a2b3c4d/bin/app")),
            Some(PathBuf::from("/opt/app"))
        );
    }

    /// 普通目录（含名字带 shadow 字样的非影子形态）按父目录取，不误上溯。
    #[test]
    fn base_from_exe_plain_dir() {
        assert_eq!(
            base_from_exe(Path::new("/opt/app/app")),
            Some(PathBuf::from("/opt/app"))
        );
        // `/data/shadow/iot` 的下一级不是 `<名>-<hex>`，不算影子形态
        assert_eq!(
            base_from_exe(Path::new("/data/shadow/iot/app")),
            Some(PathBuf::from("/data/shadow/iot"))
        );
    }
}

/// 是否星尘**影子目录**（任一路径段名为 `shadow`，忽略大小写）。
///
/// 星尘（Pek.RAgent）影子模式会把程序复制到 `shadow/<名>-<hash>/` 运行；
/// 该目录在重启时会换 hash 并删除旧目录 —— 所以**绝不能**把配置/日志/数据写进去。
pub fn is_shadow_dir(path: &Path) -> bool {
    path.components().any(|c| match c {
        std::path::Component::Normal(s) => s.to_string_lossy().eq_ignore_ascii_case("shadow"),
        _ => false,
    })
}

/// 从「可执行文件路径」推断部署根（**纯函数**，便于测试与复用）。
///
/// 顺序：
/// 1. `<root>/shadow/<名>-<hash>[/...]/<exe>`（星尘影子）→ 上溯去掉 `shadow/<名>-<hash>`，取 `<root>`；
/// 2. `<root>/bin/<exe>` → 取 `<root>`；
/// 3. 其余情况 → exe 所在目录（如 `/data/shadow/iot/app` 这种普通目录照常认父目录）。
///
/// **为什么影子要上溯而不是丢弃**：星尘影子模式下程序跑在
/// `<root>/shadow/<名>-<hash>/<exe>`，重启即换 hash 并删旧目录；若因「是影子目录」
/// 就丢弃这条线索退回工作目录，而工作目录恰好不可写（如 `/`、或星尘未设工作目录）时
/// 日志会**静默写不出来**（2026-12-04 现场：业务系统装完看不到 Log/）。
/// 影子形态里 `<root>` 是可从路径直接算出来的，必须用它。
///
/// # 参数
/// - `exe`：可执行文件路径（通常 `std::env::current_exe()`；不存在于磁盘也可）。
///
/// # 返回值
/// 推断出的部署根；无法推断时为 `None`。
///
/// ```
/// use std::path::Path;
/// // 部署布局：<root>/bin/<exe>
/// assert_eq!(
///     dhrust::io::base_from_exe(Path::new("/opt/app/bin/app")),
///     Some(std::path::PathBuf::from("/opt/app"))
/// );
/// // 星尘影子布局：<root>/shadow/<名>-<hash>/<exe> → 仍然是 /opt/app
/// assert_eq!(
///     dhrust::io::base_from_exe(Path::new("/opt/app/shadow/app-1a2b3c4d/app")),
///     Some(std::path::PathBuf::from("/opt/app"))
/// );
/// ```
pub fn base_from_exe(exe: &Path) -> Option<PathBuf> {
    let exe = lexical_normalize(exe);
    // 1) 影子目录：`.../shadow/<名>-<hash>/...` → 去掉 shadow 段及其下一级
    if let Some(root) = crate::upgrade::strip_shadow_dir(&exe) {
        if !is_shadow_dir(&root) {
            return Some(root);
        }
    }
    let parent = exe.parent()?;
    // 2) 部署根约定：`<root>/bin/<exe>`
    let is_bin = parent
        .file_name()
        .map(|n| n.eq_ignore_ascii_case("bin"))
        .unwrap_or(false);
    if is_bin {
        if let Some(root) = parent.parent() {
            if !is_shadow_dir(root) {
                return Some(root.to_path_buf());
            }
        }
    }
    // 3) exe 所在目录：走到这里说明**不是**可识别的星尘影子形态
    //    （严格形态 `<名>-<hex>` 已在第 1 步被上溯），所以即便目录名叫 shadow 也可信
    //    （例如 `/data/shadow/iot/app` 这种普通目录，不能因为名字含 shadow 就丢弃）。
    Some(parent.to_path_buf())
}

/// **部署根解析（统一口径，各项目都该用它）**。
///
/// 顺序：
/// 1. 环境变量（按序，非空；**落在影子目录的一律跳过**）；
/// 2. [`base_from_exe`]：`<root>/bin/<exe>` → `<root>`；`<root>/shadow/<名>-<hash>/<exe>` → `<root>`；
///    其它非影子 exe 目录 → 该目录；
/// 3. 当前工作目录。
///
/// 为什么不用 [`base_dir`]：影子模式下 exe 在 `shadow/<名>-<hash>/`，
/// 以「exe 所在目录」为 base 会把日志/配置写进影子目录（重启即丢，2026-12-04 现场）。
///
/// # 参数
/// - `env_names`：按序探测的环境变量名（如 `&["HLKTECH_IOT_BASE"]`）。
///
/// # 返回值
/// 部署根目录（词法归一；不做存在性检查）。
///
/// ```
/// use std::path::Path;
/// assert!(dhrust::io::is_shadow_dir(Path::new("/opt/app/shadow/Svc-1a2b")));
/// assert!(dhrust::io::is_shadow_dir(Path::new("/opt/Shadow")));
/// assert!(!dhrust::io::is_shadow_dir(Path::new("/opt/app")));
/// ```
pub fn app_base_dir(env_names: &[&str]) -> PathBuf {
    // 1) 显式指定（`--base` / 环境变量）—— 最可信
    for name in env_names {
        if let Ok(dir) = std::env::var(name) {
            let dir = dir.trim();
            if !dir.is_empty() {
                let p = lexical_normalize(Path::new(dir));
                if !is_shadow_dir(&p) {
                    return p;
                }
            }
        }
    }

    let exe = std::env::current_exe().ok().map(|e| lexical_normalize(&e));

    // 2) `<root>/bin/<exe>` —— 最可靠的部署布局
    if let Some(exe) = &exe {
        if let Some(root) = deploy_root_from_bin(exe) {
            return root;
        }
    }

    // 3) 工作目录。**排在影子上溯之前**：星尘的影子目录是 `<部署根>/../shadow/<名>-<hash>/`，
    //    与部署根**同级**（如部署根 `/opt/app`、影子 `/opt/shadow/app-1a2b3c4d`），
    //    从影子路径上溯只能得到 `/opt`，不是部署根。而星尘把工作目录设为部署根
    //    （或 `<root>/bin`），这才是可靠线索（2026-12-04 现场实测）。
    if let Ok(cwd) = std::env::current_dir() {
        let cwd = lexical_normalize(&cwd);
        if !is_shadow_dir(&cwd) {
            if let Some(root) = deploy_root_from_bin(&cwd.join("__probe__")) {
                return root;
            }
            return cwd;
        }
    }

    // 4) 兜底：影子路径上溯（只有当影子确实在部署根之下时才对，故放最后）
    if let Some(exe) = &exe {
        if let Some(dir) = base_from_exe(exe) {
            return dir;
        }
    }

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    lexical_normalize(&cwd)
}

/// 按「`<root>/bin/<exe>`」布局取部署根；其它形态返回 `None`。
///
/// # 参数
/// - `path`：可执行文件路径（或 `<目录>/<占位>`，只要上一级目录名是 `bin` 即可）。
///
/// # 返回值
/// `<root>`；目录名不是 `bin`、或上级落在影子目录里时返回 `None`。
///
/// ```
/// use std::path::Path;
/// assert_eq!(
///     dhrust::io::deploy_root_from_bin(Path::new("/opt/app/bin/app")),
///     Some(std::path::PathBuf::from("/opt/app"))
/// );
/// assert_eq!(dhrust::io::deploy_root_from_bin(Path::new("/opt/app/app")), None);
/// ```
pub fn deploy_root_from_bin(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    if !parent
        .file_name()
        .map(|n| n.eq_ignore_ascii_case("bin"))
        .unwrap_or(false)
    {
        return None;
    }
    let root = parent.parent()?;
    if is_shadow_dir(root) {
        return None;
    }
    Some(root.to_path_buf())
}

// ————— 部署根解析·严格版（2026-12-29 下沉：Pek.DeepSeekProxy `settings::base_dir`）—————

/// 由可执行文件路径推断**真实部署根**（[`deploy_base_dir`] 的可测部分，不读环境变量与工作目录）。
///
/// 顺序：
/// 1. 星尘影子副本 → [`crate::upgrade::actual_program`] 给出的**源程序**所在目录；
/// 2. 向上找「哪个目录里放着同名源程序」——覆盖 `shadow/<程序>` 与 `shadow/<Job>/<程序>` 两种布局；
/// 3. 影子目录形态 `<前缀>/shadow/<名>-<hash>/...` → 去掉 `shadow/<...>` 取实际目录。
///
/// 与 [`base_from_exe`] 的区别：`base_from_exe` 只看**路径形态**（`bin/`、`shadow/<名>-<hash>`），
/// 本函数还会**看磁盘**（同名源程序是否真的存在），用于「影子副本与源程序不在同一父目录」的部署。
///
/// # 参数
/// - `exe`：可执行文件路径（通常 `std::env::current_exe()`）。
///
/// # 返回值
/// 源程序所在目录；找不到（说明当前就是源程序本身、且没有上层同名文件）时返回 `None`。
pub fn deploy_base_from_exe(exe: &Path) -> Option<PathBuf> {
    // ① 公共库的精确推断（影子副本 → 源程序）
    let real = crate::upgrade::actual_program(exe, None);
    if real != exe && real.is_file() {
        if let Some(parent) = real.parent() {
            return Some(parent.to_path_buf());
        }
    }

    // ② 兜底：向上找「哪个目录里放着同名源程序」
    if let Some(name) = exe.file_name() {
        let mut cursor = exe.parent();
        while let Some(dir) = cursor {
            let candidate = dir.join(name);
            if candidate.as_path() != exe && candidate.is_file() {
                return Some(dir.to_path_buf());
            }
            cursor = dir.parent();
        }
    }

    // ③ 影子目录形态（`shadow/<名>-<hash>/`）：直接退回实际目录
    crate::upgrade::strip_shadow_dir(exe)
}

/// **部署根解析（严格版）**：只采纳「确实像部署根」的目录，宁缺毋滥。
///
/// 顺序：
/// 1. 环境变量（按序，非空；落在影子目录的一律去掉 `shadow/<...>` 段）；
/// 2. **进程工作目录**——仅当「该目录下确实放着同名程序」才采纳（星尘 `WorkingDirectory` = 部署根，
///    是最可靠的现成信息；但运维可能从任意目录启动，那种 cwd 不能当部署根）；
/// 3. [`deploy_base_from_exe`]（影子副本 → 源程序 / 向上找同名源程序 / 影子形态上溯）；
/// 4. 回退 [`exe_dir`]。
///
/// 与 [`app_base_dir`] 的区别：`app_base_dir` **无条件**采纳 cwd；本函数要求 cwd 里能看见同名程序。
/// 适用于「程序可能被人从别的目录手动启动」的场景（面板 / 代理这类服务）。
///
/// # 参数
/// - `env_names`：按序探测的环境变量名（如 `&["PEK_PROXY_BASE"]`）。
///
/// # 返回值
/// 部署根目录（词法归一；不做写权限检查）。
pub fn deploy_base_dir(env_names: &[&str]) -> PathBuf {
    // ① 显式指定（注册星尘时写进 Environments / 部署脚本传入）——最可信
    for name in env_names {
        if let Ok(value) = std::env::var(name) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                let path = Path::new(trimmed);
                return crate::upgrade::strip_shadow_dir(path)
                    .unwrap_or_else(|| path.to_path_buf());
            }
        }
    }

    let exe = std::env::current_exe().unwrap_or_default();
    let exe_name = exe.file_name().map(|n| n.to_os_string());

    // ② 进程工作目录：要求「该目录下确实放着同名程序」才采纳
    if let (Ok(cwd), Some(name)) = (std::env::current_dir(), exe_name.as_ref()) {
        let candidate = cwd.join(name);
        if candidate.is_file() {
            return crate::upgrade::strip_shadow_dir(&cwd).unwrap_or(cwd);
        }
    }

    // ③ 按 exe 路径推断源程序所在目录
    let from_exe = deploy_base_from_exe(&exe).unwrap_or_else(exe_dir);
    crate::upgrade::strip_shadow_dir(&from_exe).unwrap_or(from_exe)
}

#[cfg(test)]
mod deploy_base_tests {
    use super::*;

    /// 造一份「部署根/<exe_rel>」目录树（`<部署根>` 下放一份同名源程序）
    fn temp_deploy(tag: &str, exe_rel: &str) -> (PathBuf, PathBuf) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "dhrust_deploy_{tag}_{}_{stamp}",
            std::process::id()
        ));
        let deploy = root.join("zzz.example.com");
        std::fs::create_dir_all(&deploy).unwrap();
        std::fs::write(deploy.join("svc"), b"src").unwrap();
        let shadow_exe = deploy.join(exe_rel);
        std::fs::create_dir_all(shadow_exe.parent().unwrap()).unwrap();
        std::fs::write(&shadow_exe, b"shadow").unwrap();
        (root, shadow_exe)
    }

    /// 星尘影子（Mode=11）：`<部署根>/shadow/<Job>/<程序>` → 部署根
    #[test]
    fn deploy_base_from_exe_lifts_shadow_job_dir() {
        let (root, exe) = temp_deploy("job", "shadow/Job1/svc");
        let expected = exe.parent().unwrap().parent().unwrap().parent().unwrap();
        let base = deploy_base_from_exe(&exe).expect("影子副本必须能推断出源目录");
        assert_eq!(base, expected.to_path_buf());
        assert!(base.join("svc").is_file(), "源程序应在推断出的目录里");
        assert_ne!(base, exe.parent().unwrap().to_path_buf(), "绝不能落回影子目录");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 老布局：`<部署根>/shadow/<程序>` → 部署根
    #[test]
    fn deploy_base_from_exe_lifts_flat_shadow_dir() {
        let (root, exe) = temp_deploy("flat", "shadow/svc");
        let expected = exe.parent().unwrap().parent().unwrap();
        let base = deploy_base_from_exe(&exe).expect("影子副本必须能推断出源目录");
        assert_eq!(base, expected.to_path_buf());
        assert_ne!(base, exe.parent().unwrap().to_path_buf(), "绝不能落回影子目录");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 非影子（当前就是源程序本身、上层没有同名文件）→ `None`（交给调用方回退 `exe_dir()`）
    #[test]
    fn deploy_base_from_exe_none_for_plain_run() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "dhrust_deploy_plain_{}_{stamp}",
            std::process::id()
        ));
        let deploy = root.join("deploy");
        std::fs::create_dir_all(&deploy).unwrap();
        let exe = deploy.join("svc");
        std::fs::write(&exe, b"src").unwrap();

        assert!(deploy_base_from_exe(&exe).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}

// ————— 安全替换（2026-10-03 下沉：Pek.RAgent deploy 的“运行中文件替换”语义；2026-10-09 收编三处消费方统一）—————

/// 替换文件（可处理“目标被占用（运行中）”场景）。
///
/// 1. 目标不存在：直接改名就位（跨设备时退化为 copy + 删除源）；
/// 2. 先原地改名（Unix 覆盖运行中文件合法；Windows 目标未占用时亦可）；
/// 3. 失败（目标被占用）时把目标让位改名为 `backup` 后再就位；失败自动回滚。
///
/// 成功后 `backup` 为让位下来的旧文件（被占用时删除会失败，由调用方决定清理或留待
/// 下次替换/启动时处理）；固定 `backup` 名（如 `{exe}.old`）会在让位前先清掉上一次
/// 遗留的同名备份。
pub fn replace_file(src: &Path, dst: &Path, backup: &Path) -> io::Result<()> {
    if !dst.exists() {
        return fs::rename(src, dst).or_else(|_| {
            fs::copy(src, dst)?;
            let _ = fs::remove_file(src);
            Ok(())
        });
    }

    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }

    // 目标被占用：让位（先清掉可能遗留的同名备份）后再就位；失败回滚
    let _ = fs::remove_file(backup);
    fs::rename(dst, backup)?;
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::rename(backup, dst);
            Err(e)
        }
    }
}

/// 安全替换文件（[`replace_file`] 的便捷封装：让位备份用唯一 `*.del` 名，成功后尽力清理）。
///
/// 1. 原子改名（Unix 可直接覆盖；Windows 目标未占用时亦可）；
/// 2. 目标被占用（运行中）时，把目标改名为 `*.del` 再写入新文件（Windows 允许重命名运行中的文件）；
///    `*.del` 删除失败不报错，待应用停止后由调用方的清理逻辑处理。
pub fn safe_replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    let bak = del_path(dst);
    replace_file(src, dst, &bak)?;
    // 运行中的文件删除会失败，留给后续清理
    let _ = fs::remove_file(&bak);
    Ok(())
}

/// 生成唯一的 `*.del` 路径。
fn del_path(dst: &Path) -> PathBuf {
    let base = PathBuf::from(format!("{}.del", dst.display()));
    if !base.exists() {
        return base;
    }

    for i in 1..10_000 {
        let candidate = PathBuf::from(format!("{}.{}.del", dst.display(), i));
        if !candidate.exists() {
            return candidate;
        }
    }

    base
}

#[cfg(test)]
mod base_dir_tests {
    use super::*;

    #[test]
    fn base_dir_falls_back_to_exe_parent() {
        // 环境变量未设置（用不可能存在的名字）→ 回退到可执行文件目录
        let dir = base_dir(&["DHRUST_TEST_BASE_DIR_NOT_SET_XYZ"]);
        let exe = std::env::current_exe().unwrap();
        assert_eq!(dir, exe.parent().unwrap().to_path_buf());
        assert!(dir.is_absolute());
    }
}

#[cfg(test)]
mod safe_replace_tests {
    use super::*;

    #[test]
    fn safe_replace_overwrites_and_creates() {
        let dir = std::env::temp_dir().join(format!("dhrust-saferp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 目标存在：覆盖
        let src = dir.join("new.txt");
        let dst = dir.join("old.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(&dst, b"old").unwrap();
        safe_replace_file(&src, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"new");
        assert!(!src.exists());

        // 目标不存在：创建
        let src2 = dir.join("fresh.txt");
        let dst2 = dir.join("missing.txt");
        fs::write(&src2, b"fresh").unwrap();
        safe_replace_file(&src2, &dst2).unwrap();
        assert_eq!(fs::read(&dst2).unwrap(), b"fresh");

        let _ = fs::remove_dir_all(&dir);
    }

    /// `replace_file`：目标不存在（直接就位）、正常替换（不产生备份）、就位失败（让位后回滚）。
    #[test]
    fn replace_file_variants_and_rollback() {
        let dir = std::env::temp_dir().join(format!("dhrust-replacefile-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let dst = dir.join("app.bin");
        let bak = dir.join("app.bin.old");

        // 目标不存在：直接就位，不产生备份
        let src = dir.join("v1.bin");
        fs::write(&src, b"v1").unwrap();
        replace_file(&src, &dst, &bak).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"v1");
        assert!(!bak.exists());

        // 正常替换：原地改名，不产生备份
        let src2 = dir.join("v2.bin");
        fs::write(&src2, b"v2").unwrap();
        replace_file(&src2, &dst, &bak).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"v2");
        assert!(!bak.exists());

        // 就位失败（源缺失）：目标先让位、失败后必须回滚恢复，备份不残留
        let missing = dir.join("not-exist.bin");
        let err = replace_file(&missing, &dst, &bak).unwrap_err();
        let _ = err;
        assert!(dst.exists(), "失败后目标必须回滚恢复");
        assert_eq!(fs::read(&dst).unwrap(), b"v2");
        assert!(!bak.exists(), "回滚后备份不应残留");

        let _ = fs::remove_dir_all(&dir);
    }

    /// 文件名安全校验（用户输入落盘名）。
    #[test]
    fn safe_file_name_rejects_traversal_and_illegal_chars() {
        assert_eq!(safe_file_name("  报表.xlsx ", 200).unwrap(), "报表.xlsx");
        assert!(safe_file_name("", 200).is_err());
        assert!(safe_file_name("   ", 200).is_err());
        assert!(safe_file_name(".", 200).is_err());
        assert!(safe_file_name("..", 200).is_err());
        assert!(safe_file_name("a..b", 200).is_err(), "含 .. 一律拒绝");
        for bad in [
            "a/b", "a\\b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b",
        ] {
            assert!(safe_file_name(bad, 200).is_err(), "应拒绝：{bad}");
        }
        // 长度按字符计（中文 1 字 = 1）
        assert!(safe_file_name("一二三四五", 5).is_ok());
        assert!(safe_file_name("一二三四五六", 5).is_err());
        assert!(safe_file_name("任意长度", 0).is_ok(), "0 = 不限长度");
    }

    /// 朴素文件名（对外附件名白名单）。
    #[test]
    fn plain_file_name_allows_only_ascii_word_chars() {
        assert!(is_plain_file_name("license-2026_01.png"));
        assert!(!is_plain_file_name(""));
        assert!(!is_plain_file_name("../a.png"));
        assert!(!is_plain_file_name("a b.png"), "空格不允许");
        assert!(!is_plain_file_name("附件.png"), "非 ASCII 不允许");
    }
}

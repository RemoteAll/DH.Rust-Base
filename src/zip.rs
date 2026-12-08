//! 极简 ZIP 打包器（store 存储法、零依赖）：内存构建与流式落盘两种形态。
//!
//! 来源：原 DHDeploy.Agent.Rust `service::zip`（迁移验收后收编为框架通用件，2026-09-29）。
//!
//! - [`ZipWriter`]：内存构建（`finish()` 返回完整字节；小体量打包）
//! - [`ZipFileWriter`]：流式写入文件（大目录/大文件不驻留内存；local header 回填 CRC/size）
//! - [`pack_directory`] / [`pack_single_file`]：内存打包（对齐 C# `ZipFile.CreateFromDirectory` 语义）
//! - [`pack_directory_to_file`] / [`pack_single_file_to_file`]：流式打包到目标文件
//!
//! 限制：store 法不压缩（体积与源相当）；单文件/条目 4GB 上限（未实现 Zip64）；条目数 65535 上限。

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// CRC-32（IEEE 802.3；ZIP 规范必需）。
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    update_crc32(&mut crc, data);
    !crc
}

/// 增量 CRC-32（流式读取时逐块更新；初值为 `0xFFFF_FFFF`，最终取反由调用方处理）。
pub fn update_crc32(crc: &mut u32, data: &[u8]) {
    let mut c = *crc;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            let mask = (c & 1).wrapping_neg();
            c = (c >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    *crc = c;
}

struct DosTime {
    date: u16,
    time: u16,
}

fn dos_now() -> DosTime {
    let now = chrono::Local::now();
    use chrono::{Datelike, Timelike};
    let year = now.year().clamp(1980, 2107) as u16;
    let date = ((year - 1980) << 9) | ((now.month() as u16) << 5) | now.day() as u16;
    let time = (now.hour() as u16) << 11 | (now.minute() as u16) << 5 | (now.second() as u16 / 2);
    DosTime { date, time }
}

fn push_central_entry(
    central: &mut Vec<u8>,
    name: &[u8],
    crc: u32,
    size: u32,
    local_offset: u32,
    dt: &DosTime,
) {
    central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    central.extend_from_slice(&20u16.to_le_bytes()); // version made by
    central.extend_from_slice(&20u16.to_le_bytes()); // version needed
    central.extend_from_slice(&0u16.to_le_bytes());
    central.extend_from_slice(&0u16.to_le_bytes());
    central.extend_from_slice(&dt.time.to_le_bytes());
    central.extend_from_slice(&dt.date.to_le_bytes());
    central.extend_from_slice(&crc.to_le_bytes());
    central.extend_from_slice(&size.to_le_bytes());
    central.extend_from_slice(&size.to_le_bytes());
    central.extend_from_slice(&(name.len() as u16).to_le_bytes());
    central.extend_from_slice(&0u16.to_le_bytes()); // extra
    central.extend_from_slice(&0u16.to_le_bytes()); // comment
    central.extend_from_slice(&0u16.to_le_bytes()); // disk
    central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
    central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
    central.extend_from_slice(&local_offset.to_le_bytes());
    central.extend_from_slice(name);
}

fn write_eocd(buf: &mut Vec<u8>, count: u16, central_size: u32, central_offset: u32) {
    buf.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&central_size.to_le_bytes());
    buf.extend_from_slice(&central_offset.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // comment len
}

/// ZIP 构建器（store 法、内存）。
pub struct ZipWriter {
    buf: Vec<u8>,
    central: Vec<u8>,
    count: u16,
    offset: u32,
}

impl Default for ZipWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl ZipWriter {
    /// 创建。
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            central: Vec::new(),
            count: 0,
            offset: 0,
        }
    }

    /// 添加一个文件条目（`name` 使用 `/` 分隔的相对路径）。
    pub fn add_file(&mut self, name: &str, data: &[u8]) {
        let crc = crc32(data);
        let dt = dos_now();
        let name_bytes = name.as_bytes();
        let local_offset = self.offset;

        // 本地文件头
        self.buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        self.buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // flags
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // method = store
        self.buf.extend_from_slice(&dt.time.to_le_bytes());
        self.buf.extend_from_slice(&dt.date.to_le_bytes());
        self.buf.extend_from_slice(&crc.to_le_bytes());
        self.buf
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.buf
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.buf
            .extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        self.buf.extend_from_slice(name_bytes);
        self.buf.extend_from_slice(data);
        self.offset = self.buf.len() as u32;

        // 中央目录项
        push_central_entry(
            &mut self.central,
            name_bytes,
            crc,
            data.len() as u32,
            local_offset,
            &dt,
        );
        self.count += 1;
    }

    /// 添加目录条目（以 `/` 结尾；部分解压工具依赖显式目录）。
    pub fn add_dir(&mut self, name: &str) {
        let mut n = name.to_string();
        if !n.ends_with('/') {
            n.push('/');
        }
        let name_bytes = n.as_bytes();
        let dt = dos_now();
        let local_offset = self.offset;

        self.buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        self.buf.extend_from_slice(&20u16.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes());
        self.buf.extend_from_slice(&dt.time.to_le_bytes());
        self.buf.extend_from_slice(&dt.date.to_le_bytes());
        self.buf.extend_from_slice(&0u32.to_le_bytes()); // crc=0
        self.buf.extend_from_slice(&0u32.to_le_bytes());
        self.buf.extend_from_slice(&0u32.to_le_bytes());
        self.buf
            .extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes());
        self.buf.extend_from_slice(name_bytes);
        self.offset = self.buf.len() as u32;

        push_central_entry(&mut self.central, name_bytes, 0, 0, local_offset, &dt);
        self.count += 1;
    }

    /// 完成：返回完整 ZIP 字节。
    pub fn finish(mut self) -> Vec<u8> {
        let central_offset = self.buf.len() as u32;
        let central_size = self.central.len() as u32;
        self.buf.extend_from_slice(&self.central);
        write_eocd(&mut self.buf, self.count, central_size, central_offset);
        self.buf
    }
}

/// ZIP 流式写入器（store 法，直接写文件、不驻留内存）。
///
/// 用途：大目录/大文件的下载打包（`DownloadFile`/`PrepareTransfer`）与部署备份，
/// 内存占用与文件总量无关（仅 256KB 读缓冲）。
pub struct ZipFileWriter {
    w: BufWriter<File>,
    central: Vec<u8>,
    count: u16,
    offset: u32,
}

impl ZipFileWriter {
    /// 创建并打开目标文件（已存在时截断）。
    pub fn create(path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            w: BufWriter::with_capacity(256 * 1024, File::create(path)?),
            central: Vec::new(),
            count: 0,
            offset: 0,
        })
    }

    /// 添加一个文件条目（`name` 使用 `/` 分隔的相对路径）。
    pub fn add_file(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        let mut cursor = std::io::Cursor::new(data);
        self.add_file_reader(name, &mut cursor).map(|_| ())
    }

    /// 流式添加文件内容（读一段写一段，CRC 增量计算）；返回写入字节数。
    pub fn add_file_reader<R: Read>(&mut self, name: &str, r: &mut R) -> std::io::Result<u64> {
        let name_bytes = name.as_bytes();
        if name_bytes.len() > u16::MAX as usize {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "ZIP 条目名过长",
            ));
        }
        let dt = dos_now();
        let header_offset = self.offset;

        // 本地文件头（crc/size 先占位，数据写完回填）
        self.w.write_all(&0x0403_4b50u32.to_le_bytes())?;
        self.w.write_all(&20u16.to_le_bytes())?;
        self.w.write_all(&0u16.to_le_bytes())?;
        self.w.write_all(&0u16.to_le_bytes())?;
        self.w.write_all(&dt.time.to_le_bytes())?;
        self.w.write_all(&dt.date.to_le_bytes())?;
        self.w.write_all(&0u32.to_le_bytes())?; // crc 占位
        self.w.write_all(&0u32.to_le_bytes())?; // 压缩大小占位
        self.w.write_all(&0u32.to_le_bytes())?; // 原始大小占位
        self.w.write_all(&(name_bytes.len() as u16).to_le_bytes())?;
        self.w.write_all(&0u16.to_le_bytes())?;
        self.w.write_all(name_bytes)?;

        // 流式写数据 + CRC
        let mut crc = 0xFFFF_FFFFu32;
        let mut size: u64 = 0;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            update_crc32(&mut crc, &buf[..n]);
            self.w.write_all(&buf[..n])?;
            size += n as u64;
        }
        if size > u32::MAX as u64 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "单个文件超过 4GB，暂不支持 Zip64",
            ));
        }
        let crc = !crc;

        // 回填 crc/size（local header 偏移 14 处），再回到文件尾
        let end_pos = self.w.stream_position()?;
        self.w.seek(SeekFrom::Start(header_offset as u64 + 14))?;
        self.w.write_all(&crc.to_le_bytes())?;
        self.w.write_all(&(size as u32).to_le_bytes())?;
        self.w.write_all(&(size as u32).to_le_bytes())?;
        self.w.seek(SeekFrom::Start(end_pos))?;
        self.offset = end_pos as u32;

        push_central_entry(
            &mut self.central,
            name_bytes,
            crc,
            size as u32,
            header_offset,
            &dt,
        );
        self.count += 1;
        Ok(size)
    }

    /// 添加目录条目（以 `/` 结尾）。
    pub fn add_dir(&mut self, name: &str) -> std::io::Result<()> {
        let mut n = name.to_string();
        if !n.ends_with('/') {
            n.push('/');
        }
        let name_bytes = n.as_bytes();
        let dt = dos_now();
        let header_offset = self.offset;

        self.w.write_all(&0x0403_4b50u32.to_le_bytes())?;
        self.w.write_all(&20u16.to_le_bytes())?;
        self.w.write_all(&0u16.to_le_bytes())?;
        self.w.write_all(&0u16.to_le_bytes())?;
        self.w.write_all(&dt.time.to_le_bytes())?;
        self.w.write_all(&dt.date.to_le_bytes())?;
        self.w.write_all(&0u32.to_le_bytes())?;
        self.w.write_all(&0u32.to_le_bytes())?;
        self.w.write_all(&0u32.to_le_bytes())?;
        self.w.write_all(&(name_bytes.len() as u16).to_le_bytes())?;
        self.w.write_all(&0u16.to_le_bytes())?;
        self.w.write_all(name_bytes)?;
        let pos = self.w.stream_position()?;
        self.offset = pos as u32;

        push_central_entry(&mut self.central, name_bytes, 0, 0, header_offset, &dt);
        self.count += 1;
        Ok(())
    }

    /// 完成：写中央目录与 EOCD 并落盘。
    pub fn finish(mut self) -> std::io::Result<()> {
        let central_offset = self.offset;
        let central_size = self.central.len() as u32;
        self.w.write_all(&self.central)?;
        let mut eocd = Vec::with_capacity(22);
        write_eocd(&mut eocd, self.count, central_size, central_offset);
        self.w.write_all(&eocd)?;
        self.w.flush()?;
        Ok(())
    }
}

/// 递归打包目录到 ZIP（内存版；对齐 C# `ZipFile.CreateFromDirectory(..., includeBaseDirectory)`）。
///
/// - `include_base`: true 时归档内包含基础目录名（对齐 C# 目录打包语义）。
pub fn pack_directory(dir: &Path, include_base: bool) -> std::io::Result<Vec<u8>> {
    let base_name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut zip = ZipWriter::new();
    let root_prefix = if include_base && !base_name.is_empty() {
        format!("{base_name}/")
    } else {
        String::new()
    };
    if !root_prefix.is_empty() {
        zip.add_dir(base_name.as_str());
    }
    add_dir_recursive(&mut zip, dir, &root_prefix)?;
    Ok(zip.finish())
}

/// 打包单个文件为 ZIP（内存版；归档内仅含该文件，对齐 C# 文件打包语义）。
pub fn pack_single_file(file: &Path) -> std::io::Result<Vec<u8>> {
    let data = std::fs::read(file)?;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let mut zip = ZipWriter::new();
    zip.add_file(&name, &data);
    Ok(zip.finish())
}

/// 递归打包目录到 ZIP 文件（流式版；`include_base` 语义同 [`pack_directory`]）。
pub fn pack_directory_to_file(dir: &Path, include_base: bool, dest: &Path) -> std::io::Result<()> {
    let base_name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut zip = ZipFileWriter::create(dest)?;
    let root_prefix = if include_base && !base_name.is_empty() {
        zip.add_dir(base_name.as_str())?;
        format!("{base_name}/")
    } else {
        String::new()
    };
    add_dir_recursive_to_file(&mut zip, dir, &root_prefix)?;
    zip.finish()
}

/// 打包单个文件为 ZIP 文件（流式版；归档内仅含该文件）。
pub fn pack_single_file_to_file(file: &Path, dest: &Path) -> std::io::Result<()> {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let mut zip = ZipFileWriter::create(dest)?;
    let mut f = std::fs::File::open(file)?;
    zip.add_file_reader(&name, &mut f)?;
    zip.finish()
}

// ————— 目录备份（按过滤规则打包 + 保留 N 份；feature `zip-extract`）—————
//
// 2026-12-08 下沉：Pek.RAgent `backup`（部署前备份）与 DHDeploy.Agent.Rust
// `service::deploy`（覆盖部署前备份）此前各写一份「按 C# `CompressWithFilter` 规则
// 过滤打包 + 保留 N 份」的实现，规则清单逐条相同；现统一到这里，差异用
// [`BackupFilter`] 的附加项表达（本仓多 `bin/debug|release`、DHDeploy 多用户 NotBak 附加项）。

/// 备份过滤规则（对齐 C# `DeployService.CompressWithFilter`）。
///
/// - `skip_dir_names`：任意层级按**目录名**精确匹配（不区分大小写），命中整棵跳过；
/// - `skip_exts`：按扩展名（含点）匹配，命中文件跳过；
/// - `skip_paths`：按「相对备份根目录的路径」前缀匹配（`x` 命中 `x` 与 `x/…`），
///   用于 `Data/Log.db` 这类点名排除；
/// - `max_file_bytes`：单文件超限跳过（备份要能在分钟级完成，不是灾难备份）；
/// - `strict`：读取/写入失败时中止（`true`，部署前备份宁可不部署也不留残缺包）；
///   `false` 时记一次 skipped 继续（对齐 DHDeploy 原语义）。
#[derive(Debug, Clone)]
pub struct BackupFilter {
    /// 目录名黑名单（任意层级、按名称精确匹配）
    pub skip_dir_names: Vec<String>,
    /// 扩展名黑名单（含点，如 `.log`）
    pub skip_exts: Vec<String>,
    /// 相对路径黑名单（正斜杠、小写；按前缀匹配整棵子树）
    pub skip_paths: Vec<String>,
    /// 单文件大小上限（字节）
    pub max_file_bytes: u64,
    /// 遇 I/O 错误是否中止
    pub strict: bool,
}

impl Default for BackupFilter {
    /// C# `CompressWithFilter` 口径（`excludeDirs` / `excludeExts` / `excludePaths` / 100MB）。
    fn default() -> Self {
        Self {
            skip_dir_names: [
                "log",
                "logs",
                "temp",
                "cache",
                ".git",
                ".vs",
                "obj",
                "node_modules",
                "uploads",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            skip_exts: [
                ".log",
                ".tmp",
                ".temp",
                ".cache",
                ".bak",
                ".old",
                ".db-wal",
                ".db-shm",
                ".db-journal",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            skip_paths: vec!["data/log.db".to_string()],
            max_file_bytes: 100 * 1024 * 1024,
            strict: false,
        }
    }
}

impl BackupFilter {
    /// 默认规则（C# `CompressWithFilter` 口径）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一条相对路径排除项（去 `./`、`/` 前缀，`\` → `/`，小写；重复/空值忽略）。
    pub fn add_path(&mut self, rel: impl AsRef<str>) {
        let p = normalize_backup_rel(rel.as_ref());
        if !p.is_empty() && !self.skip_paths.contains(&p) {
            self.skip_paths.push(p);
        }
    }

    /// 追加一条目录名排除项（不区分大小写，重复/空值忽略）。
    pub fn add_dir_name(&mut self, name: impl AsRef<str>) {
        let n = name.as_ref().trim();
        if !n.is_empty() && !self.skip_dir_names.iter().any(|d| d.eq_ignore_ascii_case(n)) {
            self.skip_dir_names.push(n.to_string());
        }
    }

    /// 该相对路径（相对备份根目录、`/` 分隔、不含基础目录名）是否排除。
    pub fn is_excluded(&self, rel: &str, is_dir: bool) -> bool {
        let rel = rel.replace('\\', "/");
        if rel.is_empty() {
            return false;
        }
        let lower = rel.to_ascii_lowercase();
        if self.skip_paths.iter().any(|p| {
            lower == *p || (lower.len() > p.len() && lower.starts_with(p) && lower.as_bytes()[p.len()] == b'/')
        }) {
            return true;
        }
        if is_dir {
            let name = lower.rsplit('/').next().unwrap_or("");
            return self
                .skip_dir_names
                .iter()
                .any(|d| name.eq_ignore_ascii_case(d));
        }
        if let Some(ext) = Path::new(&lower).extension() {
            let dot = format!(".{}", ext.to_string_lossy());
            return self.skip_exts.iter().any(|e| dot.eq_ignore_ascii_case(e));
        }
        false
    }
}

/// 规范化备份排除路径（去 `./`、`/` 前缀，`\` → `/`，小写）。
fn normalize_backup_rel(text: &str) -> String {
    let mut s = text.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s.trim_start_matches('/').to_ascii_lowercase()
}

/// 备份打包统计。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BackupStats {
    /// 进入包的**文件**数（不含目录项）
    pub files: usize,
    /// 按排除规则或读取失败跳过的条目数
    pub skipped: usize,
    /// 进入包的文件总字节数
    pub bytes: u64,
}

#[cfg(feature = "zip-extract")]
fn backup_file_options() -> zip::write::SimpleFileOptions {
    zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(false)
        .unix_permissions(0o644)
}

#[cfg(feature = "zip-extract")]
fn pack_filtered_inner<W: Write + Seek>(
    writer: W,
    dir: &Path,
    filter: &BackupFilter,
    include_base: bool,
    mut on_file: Option<&mut dyn FnMut(usize)>,
) -> Result<(W, BackupStats), String> {
    let mut zip = zip::ZipWriter::new(writer);
    let opts = backup_file_options();
    let base_name = if include_base {
        dir.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    if !base_name.is_empty() {
        zip.add_directory(base_name.as_str(), opts)
            .map_err(|e| format!("写备份目录条目失败（{base_name}）：{e}"))?;
    }

    let mut stats = BackupStats::default();
    let mut stack: Vec<(PathBuf, String)> = vec![(dir.to_path_buf(), String::new())];
    while let Some((cur, prefix)) = stack.pop() {
        let rd = match std::fs::read_dir(&cur) {
            Ok(v) => v,
            Err(e) => {
                if filter.strict {
                    return Err(format!("读取目录失败（{}）：{e}", cur.display()));
                }
                stats.skipped += 1;
                continue;
            }
        };
        let mut entries: Vec<PathBuf> = rd.filter_map(|x| x.ok().map(|x| x.path())).collect();
        entries.sort();
        for path in entries {
            let name = match path.file_name() {
                Some(n) => n.to_string_lossy().to_string(),
                None => continue,
            };
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let archive_name = if base_name.is_empty() {
                rel.clone()
            } else {
                format!("{base_name}/{rel}")
            };
            let meta = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(e) => {
                    if filter.strict {
                        return Err(format!("读取条目信息失败（{}）：{e}", path.display()));
                    }
                    stats.skipped += 1;
                    continue;
                }
            };
            if filter.is_excluded(&rel, meta.is_dir()) {
                stats.skipped += 1;
                continue;
            }
            if meta.is_dir() {
                // 不写目录条目：解压时按需建父目录（与本模块既有打包语义一致）
                stack.push((path, rel));
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            if meta.len() > filter.max_file_bytes {
                stats.skipped += 1;
                continue;
            }
            let mut f = match File::open(&path) {
                Ok(f) => f,
                Err(e) => {
                    if filter.strict {
                        return Err(format!("打开文件失败（{}）：{e}", path.display()));
                    }
                    stats.skipped += 1;
                    continue;
                }
            };
            zip.start_file(archive_name.as_str(), opts)
                .map_err(|e| format!("写备份条目失败（{archive_name}）：{e}"))?;
            let written = std::io::copy(&mut f, &mut zip)
                .map_err(|e| format!("写备份内容失败（{archive_name}）：{e}"))?;
            stats.files += 1;
            stats.bytes += written;
            if let Some(cb) = on_file.as_mut() {
                cb(stats.files);
            }
        }
    }
    let writer = zip
        .finish()
        .map_err(|e| format!("写出备份包失败：{e}"))?;
    Ok((writer, stats))
}

/// 按过滤规则把目录打成 zip **流式写入目标文件**（deflate 压缩、先写临时无关；
/// 失败时调用方负责删除半成品）。
///
/// - `include_base`：为 `true` 时归档内包含基础目录名（对齐 C# `ZipFile.CreateFromDirectory`）；
/// - `on_file`：每打包一个文件回调一次「已打包文件数」（进度上报用）；
/// - 不写目录条目（解压按需建父目录），与 [`pack_directory`] 的条目形态保持一致。
#[cfg(feature = "zip-extract")]
pub fn pack_directory_filtered_to_file(
    dir: &Path,
    filter: &BackupFilter,
    include_base: bool,
    dest: &Path,
    on_file: Option<&mut dyn FnMut(usize)>,
) -> Result<BackupStats, String> {
    if !dir.is_dir() {
        return Err(format!("要打包的目录不存在：{}", dir.display()));
    }
    let file = File::create(dest).map_err(|e| format!("创建备份文件失败（{}）：{e}", dest.display()))?;
    let (file, stats) = pack_filtered_inner(file, dir, filter, include_base, on_file)?;
    drop(file);
    Ok(stats)
}

/// 按过滤规则把目录打成 zip（**内存版**，返回字节与统计）。
#[cfg(feature = "zip-extract")]
pub fn pack_directory_filtered(
    dir: &Path,
    filter: &BackupFilter,
    include_base: bool,
    on_file: Option<&mut dyn FnMut(usize)>,
) -> Result<(Vec<u8>, BackupStats), String> {
    if !dir.is_dir() {
        return Err(format!("要打包的目录不存在：{}", dir.display()));
    }
    let cursor = std::io::Cursor::new(Vec::new());
    let (cursor, stats) = pack_filtered_inner(cursor, dir, filter, include_base, on_file)?;
    Ok((cursor.into_inner(), stats))
}

/// 保留目录下最近 `keep` 个匹配 `prefix` + `suffix` 的文件（按修改时间，新的在前），
/// 删除其余；返回删除数。
///
/// 用于「同一应用只留 N 份部署前备份」。`prefix` 传空串表示不限前缀；
/// `suffix` 按扩展名口径比较（不区分大小写，如 `.zip`）。
pub fn prune_keep_newest(dir: &Path, prefix: &str, suffix: &str, keep: usize) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.starts_with(prefix) || !name.to_ascii_lowercase().ends_with(&suffix.to_ascii_lowercase()) {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        found.push((meta.modified().unwrap_or(std::time::UNIX_EPOCH), p));
    }
    if found.len() <= keep {
        return 0;
    }
    // 新的在前；同一时刻按文件名倒序，保证结果确定
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut removed = 0usize;
    for (_, p) in found.into_iter().skip(keep) {
        if std::fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 统计 ZIP 中的文件条目数（不含目录项；无法解析/超过防御上限时返回 0，不回退报错）。
pub fn count_file_entries(zip_path: &Path) -> std::io::Result<usize> {
    let mut f = std::fs::File::open(zip_path)?;
    let len = f.metadata()?.len();

    // 尾部 64KB+22 内定位 EOCD（注释上限 64KB）
    let tail_len = len.min(65_558) as usize;
    if tail_len < 22 {
        return Ok(0);
    }
    f.seek(SeekFrom::End(-(tail_len as i64)))?;
    let mut tail = vec![0u8; tail_len];
    f.read_exact(&mut tail)?;
    let eocd = match tail
        .windows(4)
        .rposition(|w| w == 0x0605_4b50u32.to_le_bytes())
    {
        Some(p) => p,
        None => return Ok(0),
    };
    let count = u16::from_le_bytes([tail[eocd + 10], tail[eocd + 11]]) as usize;
    let cd_offset = u32::from_le_bytes([
        tail[eocd + 16],
        tail[eocd + 17],
        tail[eocd + 18],
        tail[eocd + 19],
    ]) as u64;
    let cd_size = u32::from_le_bytes([
        tail[eocd + 12],
        tail[eocd + 13],
        tail[eocd + 14],
        tail[eocd + 15],
    ]) as usize;
    if cd_size == 0 || cd_size > 64 * 1024 * 1024 || cd_offset + cd_size as u64 > len {
        return Ok(0);
    }

    f.seek(SeekFrom::Start(cd_offset))?;
    let mut cd = vec![0u8; cd_size];
    f.read_exact(&mut cd)?;

    let mut pos = 0usize;
    let mut files = 0usize;
    for _ in 0..count {
        if pos + 46 > cd.len() || cd[pos..pos + 4] != 0x0201_4b50u32.to_le_bytes() {
            return Ok(0);
        }
        let name_len = u16::from_le_bytes([cd[pos + 28], cd[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([cd[pos + 30], cd[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([cd[pos + 32], cd[pos + 33]]) as usize;
        let name_start = pos + 46;
        if name_start + name_len > cd.len() {
            return Ok(0);
        }
        if !cd[name_start..name_start + name_len].ends_with(b"/") {
            files += 1;
        }
        pos = name_start + name_len + extra_len + comment_len;
    }
    Ok(files)
}

fn add_dir_recursive(zip: &mut ZipWriter, dir: &Path, prefix: &str) -> std::io::Result<()> {
    for (rel, path, is_dir) in walk_dir(dir, prefix)? {
        if is_dir {
            zip.add_dir(&rel);
        } else if let Ok(data) = std::fs::read(&path) {
            zip.add_file(&rel, &data);
        }
    }
    Ok(())
}

fn add_dir_recursive_to_file(
    zip: &mut ZipFileWriter,
    dir: &Path,
    prefix: &str,
) -> std::io::Result<()> {
    for (rel, path, is_dir) in walk_dir(dir, prefix)? {
        if is_dir {
            zip.add_dir(&rel)?;
        } else if let Ok(mut f) = std::fs::File::open(&path) {
            zip.add_file_reader(&rel, &mut f)?;
        }
    }
    Ok(())
}

/// 深度优先遍历目录（排序稳定：目录优先于同层文件，整体按名称排序）。
///
/// 返回 `(归档相对路径, 磁盘路径, 是否目录)` 序列；目录条目带 `/` 后缀。
fn walk_dir(root: &Path, prefix: &str) -> std::io::Result<Vec<(String, PathBuf, bool)>> {
    let mut out = Vec::new();
    walk_dir_into(root, prefix, &mut out)?;
    Ok(out)
}

fn walk_dir_into(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(String, PathBuf, bool)>,
) -> std::io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = format!("{prefix}{name}");
        let meta = entry.metadata()?;
        if meta.is_dir() {
            out.push((format!("{rel}/"), path.clone(), true));
            walk_dir_into(&path, &format!("{rel}/"), out)?;
        } else if meta.is_file() {
            out.push((rel, path, false));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn zip_structure_valid() {
        let mut z = ZipWriter::new();
        z.add_dir("root");
        z.add_file("root/a.txt", b"hello");
        z.add_file("b.bin", &[0u8, 1, 2, 3]);
        let bytes = z.finish();

        // EOCD 定位
        let eocd = bytes
            .windows(4)
            .rposition(|w| w == 0x0605_4b50u32.to_le_bytes())
            .expect("EOCD");
        assert_eq!(&bytes[eocd..eocd + 4], &0x0605_4b50u32.to_le_bytes());
        let count = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]);
        assert_eq!(count, 3);
        let size = u32::from_le_bytes([
            bytes[eocd + 12],
            bytes[eocd + 13],
            bytes[eocd + 14],
            bytes[eocd + 15],
        ]);
        let offset = u32::from_le_bytes([
            bytes[eocd + 16],
            bytes[eocd + 17],
            bytes[eocd + 18],
            bytes[eocd + 19],
        ]);
        assert_eq!((offset + size) as usize, eocd);
    }

    #[test]
    fn pack_directory_roundtrip_names() {
        let dir = std::env::temp_dir().join(format!("zip-test-{}", rand_suffix()));
        let sub = dir.join("pkg/child");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("x.txt"), "x").unwrap();
        std::fs::write(dir.join("pkg/y.txt"), "y").unwrap();

        let bytes = pack_directory(&dir.join("pkg"), true).unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        assert!(text.contains("pkg/y.txt"));
        assert!(text.contains("pkg/child/x.txt"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_writer_stream_roundtrip() {
        let dir = std::env::temp_dir().join(format!("zip-fw-test-{}", rand_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f.txt"), "stream-content").unwrap();

        let dest = dir.join("out.zip");
        pack_single_file_to_file(&dir.join("f.txt"), &dest).unwrap();

        // store 法：名字与内容明文可见；EOCD 可定位
        let bytes = std::fs::read(&dest).unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        assert!(text.contains("f.txt"));
        assert!(text.contains("stream-content"));
        assert!(bytes.windows(4).any(|w| w == 0x0605_4b50u32.to_le_bytes()));

        // 回填校验：local header 的 CRC 与独立计算一致
        let idx = bytes
            .windows(4)
            .position(|w| w == 0x0403_4b50u32.to_le_bytes())
            .unwrap();
        let crc = u32::from_le_bytes([
            bytes[idx + 14],
            bytes[idx + 15],
            bytes[idx + 16],
            bytes[idx + 17],
        ]);
        assert_eq!(crc, crc32(b"stream-content"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_writer_directory_roundtrip() {
        let dir = std::env::temp_dir().join(format!("zip-fw-dir-{}", rand_suffix()));
        let sub = dir.join("pkg/child");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("x.txt"), "x-stream").unwrap();
        std::fs::write(dir.join("pkg/y.txt"), "y-stream").unwrap();

        let dest = dir.join("pkg.zip");
        pack_directory_to_file(&dir.join("pkg"), true, &dest).unwrap();

        let bytes = std::fs::read(&dest).unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        assert!(text.contains("pkg/y.txt"));
        assert!(text.contains("pkg/child/x.txt"));
        assert!(text.contains("x-stream"));
        assert!(text.contains("y-stream"));

        // 文件条目计数：2 个文件 + 2 个目录（pkg/ 与 pkg/child/）
        assert_eq!(count_file_entries(&dest).unwrap(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn count_file_entries_single() {
        let dir = std::env::temp_dir().join(format!("zip-cnt-{}", rand_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        let dest = dir.join("a.zip");
        pack_single_file_to_file(&dir.join("a.txt"), &dest).unwrap();
        assert_eq!(count_file_entries(&dest).unwrap(), 1);

        // 非 ZIP 文件：回退 0
        std::fs::write(dir.join("bad.zip"), "not a zip").unwrap();
        assert_eq!(count_file_entries(&dir.join("bad.zip")).unwrap(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn rand_suffix() -> String {
        use rand::Rng;
        let n: u32 = rand::thread_rng().gen();
        format!("{n:08x}")
    }

    #[test]
    fn backup_filter_matches_csharp_rules() {
        let f = BackupFilter::new();
        assert!(f.is_excluded("Log", true));
        assert!(f.is_excluded("a/b/Temp", true));
        assert!(f.is_excluded("wwwroot/uploads", true));
        assert!(f.is_excluded("app.log", false));
        assert!(f.is_excluded("data/LOG.DB", false));
        assert!(f.is_excluded("Data/app.db-wal", false));
        assert!(f.is_excluded("Data/Log.db", false), "相对路径黑名单命中");
        // 不该误伤
        assert!(!f.is_excluded("App_Data", true));
        assert!(!f.is_excluded("bin", true));
        assert!(!f.is_excluded("appsettings.json", false));
        assert!(!f.is_excluded("bin/app.dll", false));
        assert!(!f.is_excluded("res/plugin.zip", false), "业务 zip 必须备份");

        // 附加排除项：`bin` 整棵 + 目录名 `tmp`
        let mut f2 = BackupFilter::new();
        f2.add_path("bin");
        f2.add_dir_name("tmp");
        assert!(f2.is_excluded("bin/app.dll", false));
        assert!(f2.is_excluded("bin/debug/x.pdb", false));
        assert!(f2.is_excluded("a/tmp", true));
        assert!(!f2.is_excluded("binder/x.dll", false), "前缀必须整段命中");
    }

    #[cfg(feature = "zip-extract")]
    #[test]
    fn pack_filtered_skips_rule_hits_and_oversize() {
        let root = std::env::temp_dir().join(format!("zip-bk-{}", rand_suffix()));
        let app = root.join("pkg");
        std::fs::create_dir_all(app.join("Logs")).unwrap();
        std::fs::create_dir_all(app.join("node_modules/x")).unwrap();
        std::fs::create_dir_all(app.join("bin/Debug")).unwrap();
        std::fs::create_dir_all(app.join("res")).unwrap();
        std::fs::write(app.join("App.dll"), b"dll").unwrap();
        std::fs::write(app.join("Data.db"), b"db").unwrap();
        std::fs::write(app.join("run.log"), b"noise").unwrap();
        std::fs::write(app.join("Logs/today.log"), b"noise").unwrap();
        std::fs::write(app.join("node_modules/x/i.js"), b"noise").unwrap();
        std::fs::write(app.join("bin/Debug/App.pdb"), b"noise").unwrap();
        std::fs::write(app.join("res/plugin.zip"), b"zipdata").unwrap();

        let mut filter = BackupFilter::new();
        filter.add_path("bin/debug");
        filter.strict = true;
        let mut seen = 0usize;
        let dest = root.join("out.zip");
        let stats = pack_directory_filtered_to_file(
            &app,
            &filter,
            false,
            &dest,
            Some(&mut |n| seen = n),
        )
        .unwrap();
        assert_eq!(stats.files, 3, "只应有 App.dll / Data.db / res/plugin.zip");
        assert_eq!(seen, 3, "进度回调应被逐个文件调用");
        assert!(stats.bytes > 0);
        assert_eq!(count_file_entries(&dest).unwrap(), 3);

        let text = String::from_utf8_lossy(&std::fs::read(&dest).unwrap()).to_string();
        assert!(text.contains("res/plugin.zip"));
        assert!(!text.contains("run.log"));
        assert!(!text.contains("App.pdb"));

        // include_base：归档内带基础目录名
        let (bytes, _) = pack_directory_filtered(&app, &filter, true, None).unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        assert!(text.contains("pkg/App.dll"));

        // 超限单文件被跳过
        let mut tiny = BackupFilter::new();
        tiny.max_file_bytes = 2;
        let (_, st) = pack_directory_filtered(&app, &tiny, false, None).unwrap();
        assert!(st.skipped > 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_keep_newest_respects_limit() {
        let dir = std::env::temp_dir().join(format!("zip-prune-{}", rand_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        for (i, name) in [".backup-100.zip", ".backup-200.zip", ".backup-300.zip"]
            .iter()
            .enumerate()
        {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            // 显式错开 mtime，避免同秒导致排序不确定
            let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000 + i as u64);
            let times = std::fs::FileTimes::new().set_modified(t);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_times(times)
                .unwrap();
        }
        std::fs::write(dir.join("keep.txt"), b"x").unwrap();

        assert_eq!(prune_keep_newest(&dir, ".backup-", ".zip", 2), 1);
        assert!(!dir.join(".backup-100.zip").exists(), "最旧的一份应被删除");
        assert!(dir.join(".backup-200.zip").exists());
        assert!(dir.join(".backup-300.zip").exists());
        assert!(dir.join("keep.txt").exists(), "不匹配 prefix/suffix 的文件不动");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ————— ZIP 解压（feature `zip-extract`；2026-10-03 下沉：Pek.RAgent deploy / DHDeploy.Agent 共用）—————

/// 解压 zip 到目标目录（防目录穿越；占用文件安全替换；保留可执行位；返回写入文件数）。
///
/// - 目录穿越条目（`enclosed_name()` 为 None）直接跳过；
/// - 每个文件先写 `{path}.{pid}.{i}.tmp` 再经 [`crate::io::safe_replace_file`] 替换，
///   运行中的目标文件在 Windows 上也会被改名让位（详见该函数文档）；
/// - Unix 下保留可执行位（`mode & 0o111` 时 `| 0o755`）。
#[cfg(feature = "zip-extract")]
pub fn extract_zip(zip_path: &std::path::Path, target: &std::path::Path) -> Result<usize, String> {
    extract_zip_limited(zip_path, target, u64::MAX, usize::MAX)
}

/// 解压 zip 到目标目录，并限制**实际解压字节数**与条目数（防 zip bomb）。
///
/// `max_unpacked_bytes` 按实际写入字节累计（不信任中央目录声明的 size）；
/// 超过上限立即失败并删除当前临时文件。`max_entries` 为条目数上限。
#[cfg(feature = "zip-extract")]
pub fn extract_zip_limited(
    zip_path: &std::path::Path,
    target: &std::path::Path,
    max_unpacked_bytes: u64,
    max_entries: usize,
) -> Result<usize, String> {
    let file = std::fs::File::open(zip_path)
        .map_err(|e| format!("打开压缩包失败 {}：{}", zip_path.display(), e))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("读取压缩包失败：{}", e))?;
    if archive.len() > max_entries {
        return Err(format!(
            "压缩包条目过多（{}，上限 {max_entries}）",
            archive.len()
        ));
    }

    std::fs::create_dir_all(target).map_err(|e| format!("创建目录失败：{}", e))?;

    let mut count = 0usize;
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取压缩包条目失败：{}", e))?;

        let Some(rel) = entry.enclosed_name() else {
            continue; // 目录穿越条目，跳过
        };
        let out_path = target.join(rel);

        if entry.is_dir() {
            std::fs::create_dir_all(&out_path).map_err(|e| format!("创建目录失败：{}", e))?;
            continue;
        }
        // 符号链接条目不解压（避免后续写入被链接到目标目录之外）
        if entry
            .unix_mode()
            .map(|m| m & 0o170000 == 0o120000)
            .unwrap_or(false)
        {
            return Err(format!(
                "压缩包包含符号链接（拒绝）：{}",
                entry
                    .name()
                    .map(|n| n.to_string())
                    .unwrap_or_else(|_| "?".to_string())
            ));
        }

        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{}", e))?;
        }

        let remaining = max_unpacked_bytes.saturating_sub(total);
        let tmp = std::path::PathBuf::from(format!(
            "{}.{}.{}.tmp",
            out_path.display(),
            std::process::id(),
            i
        ));
        // 流式写入临时文件：不把整个条目读进内存；`Take` 上限为「剩余额度 + 1」，
        // 超出即判定超限（声明的 size 不可信，按实际字节累计）。
        let written = {
            let mut out =
                std::fs::File::create(&tmp).map_err(|e| format!("创建临时文件失败：{e}"))?;
            let mut limited = (&mut entry).take(remaining.saturating_add(1));
            let n = std::io::copy(&mut limited, &mut out)
                .map_err(|e| format!("解压数据失败：{}", e))?;
            out.flush().map_err(|e| format!("刷新临时文件失败：{e}"))?;
            n
        };
        if written > remaining {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "解压后总大小超过上限（{} 字节）",
                max_unpacked_bytes
            ));
        }
        total += written;
        crate::io::safe_replace_file(&tmp, &out_path)
            .map_err(|e| format!("替换文件失败 {}：{}", out_path.display(), e))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(mode) = entry.unix_mode() {
                if mode & 0o111 != 0 {
                    let _ = std::fs::set_permissions(
                        &out_path,
                        std::fs::Permissions::from_mode(mode | 0o755),
                    );
                }
            }
        }

        count += 1;
    }

    Ok(count)
}

#[cfg(all(test, feature = "zip-extract"))]
mod extract_tests {
    use super::*;

    #[test]
    fn extract_zip_roundtrip() {
        let dir = std::env::temp_dir().join(format!("dhrust-zipx-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let zip_path = dir.join("a.zip");

        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options: zip::write::FileOptions<()> = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer.start_file("sub/hello.txt", options).unwrap();
            use std::io::Write;
            writer.write_all(b"hello").unwrap();
            writer.finish().unwrap();
        }

        let out = dir.join("out");
        let n = extract_zip(&zip_path, &out).unwrap();
        assert_eq!(n, 1);
        assert_eq!(std::fs::read(out.join("sub/hello.txt")).unwrap(), b"hello");

        // 实际解压字节限制：声明 size 不可信，超限必须失败（不留下半成品）
        let out2 = dir.join("out2");
        assert!(extract_zip_limited(&zip_path, &out2, 2, 10).is_err());
        assert!(!out2.join("sub/hello.txt").exists());
        // 条目数限制
        assert!(extract_zip_limited(&zip_path, &dir.join("out3"), 1024, 0).is_err());
        // 正常上限可通过
        assert_eq!(
            extract_zip_limited(&zip_path, &dir.join("out4"), 5, 10).unwrap(),
            1
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

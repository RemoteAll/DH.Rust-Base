//! 分片断点上传（纯文件系统操作，**无解压依赖**）。
//!
//! 从 `fileman` 的「分片上传」部分拆出（原 2026-10-31 实现）。独立成模块的原因：
//! `fileman` 依赖 `archive-extract`（zip / 7z / lzma / bzip2），而分片上传只需要
//! 读文件 + 原子替换——只要「上传」能力的消费方（如面板在线升级）不应为此背上整套解压依赖。
//!
//! 协议（前端按 8MB/片，服务端只限制总量 [`MAX_UPLOAD_SIZE`]）：
//! 1. 先 [`upload_received`] 查已收字节数（断点续传起点）；
//! 2. 按 `offset` 顺序调 [`upload_chunk`]，服务端只往 `{dir}/.pek-upload-{id}.part` 追加；
//! 3. 收齐后自动原子落盘到 `{dir}/{name}`（`UploadProgress.done = true`）；
//! 4. 放弃时调 [`upload_abort`]。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// 单文件上传上限（2GB；分片上传——服务端只按片接收，内存不随文件大小增长）。
pub const MAX_UPLOAD_SIZE: u64 = 2 * 1024 * 1024 * 1024;

/// 分片上传的临时文件前缀（目录列表隐藏；`upload_abort` / 空闲清理按此前缀识别）。
pub const UPLOAD_TMP_PREFIX: &str = ".pek-upload-";

/// 校验文件/目录名称（无分隔符、非 `.`/`..`、长度合理）。
pub fn validate_name(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("名称不能为空".to_string());
    }
    if name == "." || name == ".." {
        return Err("名称不合法".to_string());
    }
    if name.contains('/') || name.contains('\\') {
        return Err("名称不能包含路径分隔符".to_string());
    }
    if name.len() > 255 {
        return Err("名称过长".to_string());
    }
    Ok(())
}

/// 分片上传进度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadProgress {
    /// 服务端已接收字节数
    pub received: u64,
    /// 文件总大小
    pub total: u64,
    /// 是否已收齐并落盘
    pub done: bool,
    /// 落盘后的最终路径（`done=true` 时有效）
    pub path: Option<PathBuf>,
}

fn upload_part_path(dir: &Path, upload_id: &str) -> Result<PathBuf, String> {
    let id = upload_id.trim();
    let valid = (8..=64).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid {
        return Err("上传会话标识无效（应为 8~64 位字母/数字/连字符）".to_string());
    }
    Ok(dir.join(format!("{UPLOAD_TMP_PREFIX}{id}.part")))
}

/// 查询某会话已接收字节数（0 = 未开始或已清理；供断点续传）。
pub fn upload_received(dir: &Path, upload_id: &str) -> Result<u64, String> {
    let part = upload_part_path(dir, upload_id)?;
    Ok(match fs::metadata(&part) {
        Ok(md) if md.is_file() => md.len(),
        _ => 0,
    })
}

/// 写入一个分片；返回进度（`done=true` 表示已落盘到目标文件名）。
///
/// - `offset` 必须等于服务端已接收字节数（防乱序/重复；断点续传时先查 `upload_received`）；
/// - `overwrite=false` 时：首片即检查目标是否存在（不白传 2GB 再失败），末片再检查一次；
/// - 收齐前只写 `{dir}/.pek-upload-{id}.part`，收齐后原子替换到目标（占用时安全让位）。
pub fn upload_chunk(
    dir: &Path,
    name: &str,
    upload_id: &str,
    offset: u64,
    total: u64,
    data: &[u8],
    overwrite: bool,
) -> Result<UploadProgress, String> {
    validate_name(name)?;
    if !dir.is_dir() {
        return Err(format!("目录不存在：{}", dir.display()));
    }
    let dst = dir.join(name.trim());
    if dst.is_dir() {
        return Err("目标是目录，无法覆盖".to_string());
    }
    if total == 0 {
        return Err("文件为空（0 字节），无需分片上传".to_string());
    }
    if total > MAX_UPLOAD_SIZE {
        return Err(format!("文件过大（上限 2GB）：{total} 字节"));
    }
    let part = upload_part_path(dir, upload_id)?;
    let received = upload_received(dir, upload_id)?;
    if received != offset {
        return Err(format!(
            "分片位置不匹配（服务端已收 {received} 字节，本次 offset={offset}）：请查询已收字节后续传"
        ));
    }
    if !overwrite && received == 0 && dst.exists() {
        return Err(format!(
            "目标已存在：{}（确认覆盖后可继续上传）",
            dst.display()
        ));
    }
    if data.is_empty() {
        return Err("分片内容为空".to_string());
    }
    let next = received
        .checked_add(data.len() as u64)
        .ok_or_else(|| "分片长度溢出".to_string())?;
    if next > total {
        return Err(format!("分片超出文件大小（{next} > {total}）"));
    }
    {
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part)
            .map_err(|e| format!("写入临时分片失败（{}）：{e}", part.display()))?;
        f.write_all(data)
            .map_err(|e| format!("写入临时分片失败（{}）：{e}", part.display()))?;
        if let Err(e) = f.flush() {
            return Err(format!("刷新临时分片失败（{}）：{e}", part.display()));
        }
    }
    if next < total {
        return Ok(UploadProgress {
            received: next,
            total,
            done: false,
            path: None,
        });
    }
    if !overwrite && dst.exists() {
        return Err(format!(
            "目标已存在：{}（确认覆盖后重发最后一片即可）",
            dst.display()
        ));
    }
    crate::io::safe_replace_file(&part, &dst).map_err(|e| format!("保存失败：{e}"))?;
    Ok(UploadProgress {
        received: next,
        total,
        done: true,
        path: Some(dst),
    })
}

/// 放弃上传会话（删除临时分片）。
pub fn upload_abort(dir: &Path, upload_id: &str) -> Result<(), String> {
    let part = upload_part_path(dir, upload_id)?;
    let _ = fs::remove_file(&part);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dhrust-upload-{tag}-{}-{}",
            std::process::id(),
            crate::times::getmilltimestamp()
        ));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    #[test]
    fn chunks_assemble_and_reject_bad_offset() {
        let dir = temp_dir("assemble");
        let id = "abcdefgh1234";
        let p = upload_chunk(&dir, "a.bin", id, 0, 5, b"ab", false).unwrap();
        assert!(!p.done);
        assert_eq!(p.received, 2);
        assert_eq!(upload_received(&dir, id).unwrap(), 2);
        // offset 与服务端已收字节不一致 → 拒绝（防乱序/重复）
        assert!(upload_chunk(&dir, "a.bin", id, 0, 5, b"x", false).is_err());
        // 超出总大小 → 拒绝
        assert!(upload_chunk(&dir, "a.bin", id, 2, 5, b"cdef", false).is_err());
        let p = upload_chunk(&dir, "a.bin", id, 2, 5, b"cde", false).unwrap();
        assert!(p.done);
        assert_eq!(fs::read(dir.join("a.bin")).unwrap(), b"abcde");
        // 临时分片已合入目标并被移除
        assert_eq!(upload_received(&dir, id).unwrap(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn respects_overwrite_flag() {
        let dir = temp_dir("overwrite");
        fs::write(dir.join("a.bin"), b"old").unwrap();
        let id = "abcdefgh5678";
        let err = upload_chunk(&dir, "a.bin", id, 0, 3, b"new", false).unwrap_err();
        assert!(err.contains("已存在"), "{err}");
        assert_eq!(fs::read(dir.join("a.bin")).unwrap(), b"old");
        let p = upload_chunk(&dir, "a.bin", id, 0, 3, b"new", true).unwrap();
        assert!(p.done);
        assert_eq!(fs::read(dir.join("a.bin")).unwrap(), b"new");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bad_id_and_oversize() {
        let dir = temp_dir("bad");
        // 会话 id 非法（含路径分隔符 / 过短）→ 拒绝，防写到目录外
        assert!(upload_chunk(&dir, "a.bin", "../escape", 0, 1, b"x", true).is_err());
        assert!(upload_chunk(&dir, "a.bin", "short", 0, 1, b"x", true).is_err());
        // 超过 2GB 上限 → 首片即拒，不白传
        assert!(upload_chunk(
            &dir,
            "a.bin",
            "abcdefgh1",
            0,
            MAX_UPLOAD_SIZE + 1,
            b"x",
            true
        )
        .is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn abort_removes_partial_file() {
        let dir = temp_dir("abort");
        let id = "abcdefgh9999";
        upload_chunk(&dir, "a.bin", id, 0, 5, b"ab", false).unwrap();
        assert_eq!(upload_received(&dir, id).unwrap(), 2);
        upload_abort(&dir, id).unwrap();
        assert_eq!(upload_received(&dir, id).unwrap(), 0);
        let _ = fs::remove_dir_all(&dir);
    }
}

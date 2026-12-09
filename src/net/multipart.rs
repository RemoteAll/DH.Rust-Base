//! `multipart/form-data` 解析（纯字节，不依赖第三方 crate）。
//!
//! 用途：面板 / Agent 的文件上传接口（对齐 C# `IFormFile` 的表单形态）。
//! 收编来源：`DH.IOT/crates/hlktech-iot-web/src/util.rs` 的 `parse_multipart` /
//! `boundary_of` / `multipart_file`（三份同款实现的第一次沉淀）。
//!
//! ## 与既有实现的差异（必须按字节，否则会损坏二进制）
//!
//! 既有实现先用 `String::from_utf8_lossy(body)` 把整段 body 转成字符串再定位分段，
//! 再拿「字符串里的字节偏移」去切原始 body。`from_utf8_lossy` 会把 1 个非法 UTF-8
//! 字节替换成 3 字节的 `U+FFFD`，偏移随之漂移 —— 上传的图片 / 压缩包只要有非 UTF-8
//! 字节就会**错位或截断**。本实现全程按字节查找与切片，文本字段在取值时才做 UTF-8 解码。
//!
//! ## 用法
//!
//! ```ignore
//! if let Some(boundary) = multipart::boundary_of(&ctx.req.header("content-type")) {
//!     let form = multipart::parse(&ctx.req.body, &boundary);
//!     let remark = form.field("remark").unwrap_or_default();
//!     if let Some(file) = form.file("file") {
//!         // file.file_name / file.content_type / file.data
//!     }
//! }
//! ```

/// 表单里的一个文件段。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MultipartFile {
    /// 表单字段名（`Content-Disposition: form-data; name="file"` 里的 `name`）。
    pub name: String,
    /// 客户端提交的文件名（可能为空，也可能带路径；清洗交调用方）。
    pub file_name: String,
    /// 段自带的 `Content-Type`（未声明时为空）。
    pub content_type: String,
    /// 文件原始字节（去掉了段尾的 `\r\n` 分隔符）。
    pub data: Vec<u8>,
}

/// 解析结果：文本字段 + 文件段，保持提交顺序。
#[derive(Debug, Clone, Default)]
pub struct MultipartForm {
    /// 文本字段（无 `filename` 的段）。
    pub fields: Vec<(String, String)>,
    /// 文件段（带 `filename` 的段，含 `filename=""` 的空文件）。
    pub files: Vec<MultipartFile>,
}

impl MultipartForm {
    /// 取文本字段（同名多值时返回第一个）。
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// 取文本字段，缺失返回空串。
    pub fn field_or_empty(&self, name: &str) -> &str {
        self.field(name).unwrap_or("")
    }

    /// 取同名文本字段的全部值（多选 / 多值场景）。
    pub fn field_all(&self, name: &str) -> Vec<&str> {
        self.fields
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    /// 取文件段（同名多文件时返回第一个）。
    pub fn file(&self, name: &str) -> Option<&MultipartFile> {
        self.files.iter().find(|item| item.name == name)
    }

    /// 取同名文件段全部（多文件上传）。
    pub fn file_all(&self, name: &str) -> Vec<&MultipartFile> {
        self.files
            .iter()
            .filter(|item| item.name == name)
            .collect()
    }

    /// 是否存在任何内容（用于「未上传文件」判定）。
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.files.is_empty()
    }
}

/// 从 `Content-Type` 取 boundary（兼容带引号与不带引号；不区分大小写）。
pub fn boundary_of(content_type: &str) -> Option<String> {
    for part in content_type.split(';') {
        let part = part.trim();
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("boundary") {
            let value = value.trim().trim_matches('"');
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// `Content-Type` 是否为 `multipart/form-data`。
pub fn is_multipart(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .map(|kind| kind.trim().eq_ignore_ascii_case("multipart/form-data"))
        .unwrap_or(false)
}

/// 解析 `multipart/form-data` body。
///
/// `boundary` 用 [`boundary_of`] 从 `Content-Type` 取；传空串或格式不合法时返回空表单。
pub fn parse(body: &[u8], boundary: &str) -> MultipartForm {
    let mut form = MultipartForm::default();
    let boundary = boundary.trim().trim_matches('"');
    if body.is_empty() || boundary.is_empty() {
        return form;
    }
    let marker = format!("--{boundary}").into_bytes();
    let mut cursor = 0usize;
    while let Some(pos) = find_from(body, &marker, cursor) {
        let after_marker = pos + marker.len();
        // 收尾分隔符：`--boundary--`
        if body[after_marker..].starts_with(b"--") {
            break;
        }
        // 分隔符后必须是 CRLF（或 LF），否则不是合法边界（避免撞上内容里的近似串）
        let head_start = match skip_line_break(body, after_marker) {
            Some(next) => next,
            None => {
                cursor = after_marker;
                continue;
            }
        };
        let Some(head_end_rel) = find_from(body, b"\r\n\r\n", head_start) else {
            break;
        };
        let content_start = head_end_rel + 4;
        let Some(next_rel) = find_from(body, &marker, content_start) else {
            // 没有下一个分隔符：内容取到末尾
            push_part(&mut form, &body[head_start..head_end_rel], &body[content_start..]);
            break;
        };
        let mut content_end = next_rel;
        // 段内容与分隔符之间的 CRLF 不属于内容
        if content_end >= content_start + 2 && &body[content_end - 2..content_end] == b"\r\n" {
            content_end -= 2;
        }
        push_part(
            &mut form,
            &body[head_start..head_end_rel],
            &body[content_start..content_end],
        );
        cursor = next_rel;
    }
    form
}

/// 解析单段的头部并按有无 `filename` 归类。
fn push_part(form: &mut MultipartForm, head: &[u8], content: &[u8]) {
    let head_text = String::from_utf8_lossy(head);
    let mut name = String::new();
    let mut file_name: Option<String> = None;
    let mut content_type = String::new();
    for line in head_text.split("\r\n") {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key.eq_ignore_ascii_case("content-disposition") {
            for segment in value.split(';') {
                let segment = segment.trim();
                if let Some(rest) = segment.strip_prefix("name=") {
                    name = rest.trim().trim_matches('"').to_string();
                } else if let Some(rest) = segment.strip_prefix("filename=") {
                    file_name = Some(decode_star_or_plain(rest));
                } else if let Some(rest) = segment.strip_prefix("filename*=") {
                    // RFC 5987：filename*=UTF-8''%E4%B8%AD.txt
                    file_name = Some(decode_star_or_plain(rest));
                }
            }
        } else if key.eq_ignore_ascii_case("content-type") {
            content_type = value.trim().to_string();
        }
    }
    if name.is_empty() {
        return;
    }
    match file_name {
        Some(file_name) => form.files.push(MultipartFile {
            name,
            file_name,
            content_type,
            data: content.to_vec(),
        }),
        None => form.fields.push((
            name,
            String::from_utf8_lossy(content).into_owned(),
        )),
    }
}

/// 处理 `filename=` 的值：`UTF-8''%XX%XX`（RFC 5987）走百分号解码，否则去掉引号。
fn decode_star_or_plain(raw: &str) -> String {
    let raw = raw.trim().trim_matches('"');
    if let Some((charset, rest)) = raw.split_once("''") {
        if charset.eq_ignore_ascii_case("utf-8") {
            return percent_decode(rest);
        }
    }
    raw.to_string()
}

/// 百分号解码（非法序列按原样保留）。
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
            if let Ok(value) = u8::from_str_radix(hex, 16) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 从 `from` 起查找子串，返回绝对偏移。
fn find_from(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= hay.len() {
        return None;
    }
    let mut index = from;
    let last = hay.len().saturating_sub(needle.len());
    while index <= last {
        if &hay[index..index + needle.len()] == needle {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// 跳过分隔符后的行结束（`\r\n` 或 `\n`），返回头部起点。
fn skip_line_break(body: &[u8], from: usize) -> Option<usize> {
    if body[from..].starts_with(b"\r\n") {
        Some(from + 2)
    } else if body[from..].starts_with(b"\n") {
        Some(from + 1)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 拼一段 multipart body（模拟浏览器提交）。
    fn build(boundary: &str, parts: &[(&str, Option<&str>, &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (name, file_name, data) in parts {
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            match file_name {
                Some(file_name) => body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                    )
                    .as_bytes(),
                ),
                None => body.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                ),
            }
            body.extend_from_slice(data);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        body
    }

    #[test]
    fn boundary_of_handles_quotes_and_case() {
        assert_eq!(
            boundary_of("multipart/form-data; boundary=----abc123"),
            Some("----abc123".to_string())
        );
        assert_eq!(
            boundary_of("multipart/form-data; boundary=\"----abc123\""),
            Some("----abc123".to_string())
        );
        assert_eq!(
            boundary_of("multipart/form-data;charset=utf-8; Boundary=xYz"),
            Some("xYz".to_string())
        );
        assert_eq!(boundary_of("application/json"), None);
        assert_eq!(boundary_of("multipart/form-data; boundary="), None);
    }

    #[test]
    fn is_multipart_ignores_parameters() {
        assert!(is_multipart("multipart/form-data; boundary=x"));
        assert!(is_multipart("Multipart/Form-Data"));
        assert!(!is_multipart("application/x-www-form-urlencoded"));
        assert!(!is_multipart(""));
    }

    #[test]
    fn parse_text_fields_and_binary_file() {
        // 二进制内容里带 \0 \xff \xfe，以及近似分隔符的字节串
        let payload: &[u8] = b"\x00\xff\xfe\r\n--not-a-boundary\r\nPNG\x00tail";
        let body = build(
            "XyZ",
            &[
                ("remark", None, "备注说明".as_bytes()),
                ("projectId", None, b"7"),
                ("file", Some("报告.txt"), payload),
                ("accessLevel", None, b"2"),
            ],
        );
        let form = parse(&body, "XyZ");
        assert_eq!(form.field("remark"), Some("备注说明"));
        assert_eq!(form.field_or_empty("projectId"), "7");
        assert_eq!(form.field_all("accessLevel"), vec!["2"]);
        let file = form.file("file").expect("应解析到文件段");
        assert_eq!(file.file_name, "报告.txt");
        // 关键：二进制内容必须逐字节保持（旧实现用 lossy 字符串定位会错位）
        assert_eq!(file.data, payload);
        assert!(file.data.starts_with(b"\x00\xff\xfe"));
        assert!(!form.is_empty());
    }

    #[test]
    fn parse_multiple_files_and_empty_file() {
        let body = build(
            "b1",
            &[
                ("file", Some("a.bin"), b"AAA"),
                ("file", Some("b.bin"), b"BBB"),
                ("file", Some(""), b""),
            ],
        );
        let form = parse(&body, "b1");
        assert_eq!(form.files.len(), 3);
        let all = form.file_all("file");
        assert_eq!(all[0].data, b"AAA");
        assert_eq!(all[1].data, b"BBB");
        assert_eq!(all[2].file_name, "");
        assert!(all[2].data.is_empty());
        // 只有文件没有文本字段
        assert!(form.field("file").is_none());
    }

    #[test]
    fn parse_text_without_trailing_newline_and_utf8_value() {
        // 段内容以中文结尾，且原样保留（不做 trim）
        let body = build("bd", &[("name", None, " 前后有空格 ".as_bytes())]);
        let form = parse(&body, "bd");
        assert_eq!(form.field("name"), Some(" 前后有空格 "));
    }

    #[test]
    fn parse_filename_star_rfc5987() {
        let body = b"--bd\r\nContent-Disposition: form-data; name=\"file\"; filename*=UTF-8''%E4%B8%AD%E6%96%87.txt\r\n\r\nX\r\n--bd--\r\n";
        let form = parse(body, "bd");
        assert_eq!(form.file("file").map(|f| f.file_name.as_str()), Some("中文.txt"));
    }

    #[test]
    fn parse_invalid_input_returns_empty() {
        assert!(parse(b"", "bd").is_empty());
        assert!(parse(b"--bd\r\n\r\n", "").is_empty());
        assert!(parse(b"not a multipart body", "bd").is_empty());
        // 只有收尾分隔符
        assert!(parse(b"--bd--\r\n", "bd").is_empty());
    }
}

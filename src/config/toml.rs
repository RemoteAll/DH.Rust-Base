//! TOML 配置维护管线：为“现场手工编辑”的配置文件提供保注释的补齐/修正/识别能力。
//!
//! 与本模块 JSON 版 [`Config`](super::Config) 语义对齐、面向 TOML 格式复用：
//! - [`parse_document`]：解析文本为可编辑文档（保留注释与排版）
//! - [`merge_missing_keys`]：以示例模板补齐缺失配置项（连注释与键装饰一起带入）
//! - [`restore_missing_comments`]：已有键整条无注释时按模板回填注释（不改值、不覆盖人工注释）
//! - [`apply_type_fixes`]：把字段级容错（[`coerce_json`](super::coerce_json)）结果回写文档
//! - [`unknown_keys`]：收集无法识别的配置项（键名拼错/放错 `[段]`，支持自由映射段豁免）
//! - [`backup_and_write`]：先备份 `.bak` 再覆盖写入
//! - [`sanitize_control_chars`]：清掉 TOML 里**任何位置都不接受**的 ASCII 控制字符（先备份，自愈而非报错）
//!
//! 完整流程编排（加载/热解析/损坏重建/未知项提示）由调用方组合，参考
//! tcp-scanner-server 的 config.rs（本模块的实践来源）。
//!
//! 启用方式：`dhrust = { path = "…", features = ["toml"] }`。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde_json::Value;
use toml_edit::{DocumentMut, Item, Table};

/// 解析 TOML 文本为可编辑文档（保留注释与排版）。
///
/// 自动剥离 UTF-8 BOM（Windows 记事本 / PowerShell 5.1 保存的文件会带 BOM，TOML 解析器不认）。
pub fn parse_document(text: &str) -> Result<DocumentMut, String> {
    text.trim_start_matches('\u{feff}')
        .parse::<DocumentMut>()
        .map_err(|e| format!("TOML 语法错误：{e}"))
}

/// 文档 → JSON 值（经 toml::Value 转换，与运行时解析语义一致）。
pub fn document_to_json(doc: &DocumentMut) -> Result<Value, String> {
    let value: toml::Value =
        toml::from_str(&doc.to_string()).map_err(|e| format!("TOML 语法错误：{e}"))?;
    serde_json::to_value(&value).map_err(|e| format!("配置转换失败：{e}"))
}

/// 收集 JSON 中无法识别的配置项（返回形如 `server.heartbeat` 的路径，已排序）。
///
/// - `template`：默认配置序列化（字段名基准）
/// - `free_form_sections`：自由映射段（键名由用户自定义，如设备别名表），不做识别校验
pub fn unknown_keys(json: &Value, template: &Value, free_form_sections: &[&str]) -> Vec<String> {
    let mut out = Vec::new();

    let Some(obj) = json.as_object() else {
        return out;
    };
    let tmpl = template.as_object();

    for (section, value) in obj {
        if let Some(inner) = value.as_object() {
            let Some(known) = tmpl
                .and_then(|t| t.get(section))
                .and_then(|v| v.as_object())
            else {
                // 整段无法识别（如把 [frame] 拼成 [frames]）
                out.push(section.clone());
                continue;
            };
            if free_form_sections.contains(&section.as_str()) {
                continue;
            }
            // 模板里声明为**空表**的段（如示例 `[aliases]` 只有注释）＝ 自由段：
            // 键名由用户自定义，模板无从校验，不能当成「未识别」删掉。
            if known.is_empty() {
                continue;
            }
            for key in inner.keys() {
                if !known.contains_key(key) {
                    out.push(format!("{section}.{key}"));
                }
            }
        } else if tmpl.is_some_and(|t| !t.contains_key(section)) {
            out.push(section.clone());
        }
    }

    out.sort();
    out
}

/// 删除无法识别的配置项（入参就是 [`unknown_keys`] 的返回值，形如 `server.heartbeat`）。
///
/// 与 [`merge_missing_keys`] **对称**：缺的补、多的删 —— 加载后文件里只剩
/// 「模板定义的键 + 用户填的值」，不会留下「读了但不用」的残行。
///
/// 删除是**整键移除**（`Table::remove`/`Table::remove_entry` 的语义）：该键上方的注释行
/// 随键一起消失。这是刻意的 —— 留下孤儿注释比删键更容易误导人。
///
/// # 参数
/// - `doc`：目标文档。
/// - `keys`：要删除的点分路径列表。
///
/// # 返回值
/// 实际删掉的键数量（路径不存在的不计）。
pub fn remove_keys(doc: &mut DocumentMut, keys: &[String]) -> usize {
    let mut removed = 0;
    for path in keys {
        if remove_path(doc.as_table_mut(), path) {
            removed += 1;
        }
    }
    removed
}

/// 删除单条点分路径（`a.b.c`）；返回是否真的删到。
fn remove_path(table: &mut Table, path: &str) -> bool {
    match path.split_once('.') {
        None => table.remove(path).is_some(),
        Some((head, rest)) => match table.get_mut(head) {
            // 点分键（`a.b = 1`）在 toml_edit 里同样是隐式 Table，走这一支
            Some(Item::Table(inner)) => remove_path(inner, rest),
            _ => false,
        },
    }
}

/// 把配置文件**收敛到「实际字段集合」**：删掉模板里没有的键（幂等，有变化才回写）。
///
/// 用于**配置加载器不在我们手里**的场合（例如 broker 的插件配置由外部程序读取，
/// 走不到 [`TomlConfig`](super::TomlConfig) 的自动剪枝）。调用方只要给出
/// 「实际字段序列化出来的 JSON」（通常是 `serde_json::to_value(Config::default())`），
/// 文件就会自动与代码保持一致 —— **不需要逐键特判**，也不会留下「读了但不用」的残行。
///
/// # 参数
/// - `path`：配置文件路径（不存在直接返回 `Ok(0)`）。
/// - `template`：实际字段集合（字段名基准）。
/// - `free_form_sections`：自由映射段（键名由用户自定义，如设备别名表），不做删除。
///
/// # 返回值
/// 删除的键数量。
///
/// # 错误
/// 读取/解析/写回失败时返回 IO 错误；解析失败**不猜着改**，原文件保持不变。
pub fn prune_to_schema(
    path: &Path,
    template: &Value,
    free_form_sections: &[&str],
) -> io::Result<usize> {
    // 先自愈非法控制字符：它们会让解析**必然**失败，清理是唯一可做的事（有改动先备份）
    sanitize_control_chars(path)?;
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut doc = parse_document(&text).map_err(io::Error::other)?;
    let json = document_to_json(&doc).map_err(io::Error::other)?;
    let unknown = unknown_keys(&json, template, free_form_sections);
    if unknown.is_empty() {
        return Ok(0);
    }
    let removed = remove_keys(&mut doc, &unknown);
    if removed > 0 {
        backup_and_write(path, &doc.to_string())?;
    }
    Ok(removed)
}

/// 以示例模板为准补齐缺失配置项（保留模板中的注释与键装饰），返回补齐的键数量。
pub fn merge_missing_keys(target: &mut Table, template: &Table) -> usize {
    let mut added = 0;

    for (key, tmpl_item) in template.iter() {
        match tmpl_item {
            Item::Table(tmpl_table) => {
                // 仅含注释的空表（如示例 [aliases]）不主动补
                if tmpl_table.is_empty() {
                    continue;
                }
                match target.get_mut(key) {
                    Some(Item::Table(user_table)) => {
                        added += merge_missing_keys(user_table, tmpl_table);
                    }
                    // 类型不符的节交给类型容错处理
                    Some(_) => {}
                    None => {
                        if let Some(k) = template.key(key) {
                            added += count_leaves(tmpl_table);
                            target.insert_formatted(k, tmpl_item.clone());
                        }
                    }
                }
            }
            Item::Value(_) if target.get(key).is_none() => {
                if let Some(k) = template.key(key) {
                    added += 1;
                    target.insert_formatted(k, tmpl_item.clone());
                }
            }
            // 数组表等其它形态当前配置未使用
            _ => {}
        }
    }

    added
}

/// 给已有配置项回填模板注释（不改值、不覆盖已有注释），返回回填的条目数量。
///
/// 与 [`merge_missing_keys`] 分工：缺失键由前者连键带注释整体插入；本函数处理
/// **键已存在但整条没有注释** 的历史文件（例如早期版本生成、手工重写或从旧配置
/// 恢复出来的无注释文件），否则这类文件升级后永远不会重新出现模板注释。
///
/// 判定以「整条配置项」为单位：键上方注释与行内注释只要已有人工注释，就整体保留，
/// 不混入模板注释（避免同一项出现两套说明）。模板项本身没有注释时不动。
pub fn restore_missing_comments(target: &mut Table, template: &Table) -> usize {
    let mut restored = 0;

    for (key, tmpl_item) in template.iter() {
        let Some(user_item) = target.get(key) else {
            continue;
        };

        let user_has_comment = key_decor_has_comment(target, key) || item_decor_has_comment(user_item);
        let tmpl_has_comment =
            key_decor_has_comment(template, key) || item_decor_has_comment(tmpl_item);

        if !user_has_comment && tmpl_has_comment {
            copy_key_decor(target, template, key);
            match (target.get_mut(key), tmpl_item) {
                (Some(Item::Table(user_table)), Item::Table(tmpl_table)) => {
                    if decor_has_comment(tmpl_table.decor()) {
                        *user_table.decor_mut() = tmpl_table.decor().clone();
                    }
                }
                (Some(Item::Value(user_value)), Item::Value(tmpl_value)) => {
                    if decor_has_comment(tmpl_value.decor()) {
                        *user_value.decor_mut() = tmpl_value.decor().clone();
                    }
                }
                _ => {}
            }
            restored += 1;
        }

        if let (Some(Item::Table(user_table)), Item::Table(tmpl_table)) =
            (target.get_mut(key), tmpl_item)
        {
            restored += restore_missing_comments(user_table, tmpl_table);
        }
    }

    restored
}

/// 装饰（前后缀）中是否包含注释。
fn decor_has_comment(decor: &toml_edit::Decor) -> bool {
    decor
        .prefix()
        .into_iter()
        .chain(decor.suffix())
        .filter_map(|raw| raw.as_str())
        .any(|text| text.contains('#'))
}

/// 键的装饰中是否包含注释（含点分键装饰）。
fn key_decor_has_comment(table: &Table, key: &str) -> bool {
    table.key(key).is_some_and(|k| {
        decor_has_comment(k.leaf_decor()) || decor_has_comment(k.dotted_decor())
    })
}

/// 条目自身装饰中是否包含注释（表头注释、值行内注释等）。
fn item_decor_has_comment(item: &Item) -> bool {
    match item {
        Item::Table(table) => decor_has_comment(table.decor()),
        Item::Value(value) => decor_has_comment(value.decor()),
        _ => false,
    }
}

/// 复制模板键装饰（仅模板该键确有注释时调用）。
fn copy_key_decor(target: &mut Table, template: &Table, key: &str) {
    let Some(tmpl_key) = template.key(key) else {
        return;
    };
    if !(decor_has_comment(tmpl_key.leaf_decor()) || decor_has_comment(tmpl_key.dotted_decor())) {
        return;
    }
    let Some(mut user_key) = target.key_mut(key) else {
        return;
    };
    if decor_has_comment(tmpl_key.leaf_decor()) {
        *user_key.leaf_decor_mut() = tmpl_key.leaf_decor().clone();
    }
    if decor_has_comment(tmpl_key.dotted_decor()) {
        *user_key.dotted_decor_mut() = tmpl_key.dotted_decor().clone();
    }
}

/// 统计表内叶子配置项数量（含嵌套子表）。
pub fn count_leaves(table: &Table) -> usize {
    let mut n = 0;
    for (_, item) in table.iter() {
        match item {
            Item::Table(t) => n += count_leaves(t),
            Item::Value(_) => n += 1,
            _ => {}
        }
    }
    n
}

/// 把类型容错后的值回写到文档（保留原键装饰与行内注释），返回修正的键数量。
pub fn apply_type_fixes(doc: &mut DocumentMut, base: &Value, coerced: &Value) -> usize {
    let mut fixes = Vec::new();
    collect_fixes(base, coerced, &mut Vec::new(), &mut fixes);

    let mut applied = 0;
    for (path, value) in fixes {
        if let Some(new_value) = json_to_toml_edit(&value) {
            if set_at_path(doc, &path, new_value) {
                applied += 1;
            }
        }
    }
    applied
}

/// 对比转换前后的值，收集需要修正的叶子路径。
fn collect_fixes(
    base: &Value,
    coerced: &Value,
    path: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, Value)>,
) {
    match (base, coerced) {
        (Value::Object(b), Value::Object(c)) => {
            for (key, cv) in c {
                if let Some(bv) = b.get(key) {
                    path.push(key.clone());
                    collect_fixes(bv, cv, path, out);
                    path.pop();
                }
            }
        }
        (b, c) => {
            if b != c {
                out.push((path.clone(), c.clone()));
            }
        }
    }
}

/// 按路径替换文档中的值（沿用原值装饰，保留空格与行内注释）。
fn set_at_path(doc: &mut DocumentMut, path: &[String], value: toml_edit::Value) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return false;
    };
    let Some(mut item) = doc.get_mut(first) else {
        return false;
    };

    if rest.is_empty() {
        // 根级键（无节包裹的顶层配置项）
        return replace_item_value(item, value);
    }

    // 定位到父表（rest 的最后一段是目标键）
    let Some((last, parents)) = rest.split_last() else {
        return false;
    };
    for seg in parents {
        match item.as_table_like_mut().and_then(|t| t.get_mut(seg)) {
            Some(next) => item = next,
            None => return false,
        }
    }

    let Some(table) = item.as_table_like_mut() else {
        return false;
    };
    let Some(target) = table.get_mut(last) else {
        return false;
    };
    replace_item_value(target, value)
}

/// 替换条目值（仅对值条目有效；沿用原值装饰，保留注释与空白）。
fn replace_item_value(item: &mut Item, value: toml_edit::Value) -> bool {
    match item.as_value_mut() {
        Some(old) => {
            let mut new_value = value;
            *new_value.decor_mut() = old.decor().clone();
            *old = new_value;
            true
        }
        None => false,
    }
}

/// JSON 值 → toml_edit 值（用于类型修正回写）。
fn json_to_toml_edit(value: &Value) -> Option<toml_edit::Value> {
    use serde_json::Value as Json;
    use toml_edit::Value as Toml;

    Some(match value {
        Json::Null => return None,
        Json::Bool(b) => Toml::from(*b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Toml::from(i),
            None => Toml::from(n.as_f64()?),
        },
        Json::String(s) => Toml::from(s.as_str()),
        Json::Array(items) => {
            let mut arr = toml_edit::Array::new();
            for it in items {
                arr.push(json_to_toml_edit(it)?);
            }
            Toml::Array(arr)
        }
        Json::Object(map) => {
            let mut t = toml_edit::InlineTable::new();
            for (k, v) in map {
                t.insert(k, json_to_toml_edit(v)?);
            }
            Toml::InlineTable(t)
        }
    })
}

/// 就地同步文档中的数组表（`[[name]]`）：按索引对齐更新各段字段值（保留字段装饰与注释）、
/// 删除多余条目、追加新条目；`null` 值按空字符串 `""` 写入（TOML 无 null）。
///
/// 返回发生变更的条目/字段数。文档中该键不存在时会创建（即使 `entries` 为空）。
pub fn sync_array_of_tables(doc: &mut DocumentMut, name: &str, entries: &[Value]) -> usize {
    if !matches!(doc.get(name), Some(Item::ArrayOfTables(_))) {
        doc.insert(name, Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
    }
    let Some(Item::ArrayOfTables(tables)) = doc.get_mut(name) else {
        return 0;
    };

    let mut changed = 0;

    // 多余条目删除（配置里已移除的元素，如已删除的应用）
    while tables.len() > entries.len() {
        tables.remove(tables.len() - 1);
        changed += 1;
    }

    for (index, entry) in entries.iter().enumerate() {
        let Some(object) = entry.as_object() else {
            continue;
        };

        if index >= tables.len() {
            // 新增条目
            let mut table = Table::new();
            for (key, value) in object {
                let Some(new_value) = json_scalar_or_value(value) else {
                    continue;
                };
                table.insert(key, Item::Value(new_value));
            }
            tables.push(table);
            changed += 1;
            continue;
        }

        let Some(table) = tables.get_mut(index) else {
            continue;
        };
        for (key, value) in object {
            let Some(new_value) = json_scalar_or_value(value) else {
                continue;
            };
            match table.get_mut(key) {
                Some(Item::Value(old)) => {
                    // 在相同装饰下比较（行内注释相同则值相同判定准确；值变化时沿用原装饰写回）
                    let mut replacement = new_value.clone();
                    *replacement.decor_mut() = old.decor().clone();
                    if old.to_string() != replacement.to_string() {
                        *old = replacement;
                        changed += 1;
                    }
                }
                Some(_) => {}
                None => {
                    table.insert(key, Item::Value(new_value));
                    changed += 1;
                }
            }
        }
    }

    changed
}

/// JSON 值 → toml_edit 值；`null` 按空字符串处理（TOML 无 null）。
fn json_scalar_or_value(value: &Value) -> Option<toml_edit::Value> {
    if value.is_null() {
        Some(toml_edit::Value::from(""))
    } else {
        json_to_toml_edit(value)
    }
}

/// 备份文件路径：`xxx.toml` → `xxx.toml.bak`。
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".bak");
    PathBuf::from(name)
}

/// 先复制为 `.bak` 再覆盖写入，返回备份路径。
pub fn backup_and_write(path: &Path, content: &str) -> io::Result<PathBuf> {
    let bak = backup_path(path);
    fs::copy(path, &bak)?;
    fs::write(path, content)?;
    Ok(bak)
}

/// 该字节是否是 TOML **任何位置都不接受**的 ASCII 控制字符（`\t` / `\n` / `\r` 之外）。
fn is_forbidden_control(b: u8) -> bool {
    b <= 0x08 || b == 0x0B || b == 0x0C || (0x0E..=0x1F).contains(&b)
}

/// 修掉 TOML 配置文本里的**非法控制字符**（`\t` / `\n` / `\r` 之外的 ASCII 控制符）。
///
/// 为什么需要：任何 TOML 解析器都不接受这些字节（`invalid comment character,
/// expected printable characters`），而它们**不可能有任何合法用途**。现场来源之一是
/// PowerShell **双引号 here-string** 把反引号当转义写进文件（如注释里的 `` `a `` → BEL `0x07`），
/// 部署模板生成/手工粘贴都可能带进来。
///
/// 行为：
/// - 文件不存在 / 没有这类字节 → `Ok(0)`，**不碰文件**；
/// - 有 → 先备份为 `<file>.bak`（与 [`backup_and_write`] 同一约定）再覆盖写；
/// - 清理后不是合法 UTF-8 → 不写，返回错误（不猜着改）。
///
/// [`prune_to_schema`] 会先调用本函数，所以配置维护链路天然自愈；
/// 不走 prune 的调用方（只读解析自己的配置）可单独调用。
///
/// # 参数
/// - `path`：配置文件路径。
///
/// # 返回值
/// 删除的控制字符个数（0 = 无需处理）。
pub fn sanitize_control_chars(path: &Path) -> io::Result<usize> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let clean: Vec<u8> = bytes
        .iter()
        .copied()
        .filter(|b| !is_forbidden_control(*b))
        .collect();
    let removed = bytes.len().saturating_sub(clean.len());
    if removed == 0 {
        return Ok(0);
    }
    let text = String::from_utf8(clean)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("清理后不是合法 UTF-8：{e}")))?;
    backup_and_write(path, &text)?;
    Ok(removed)
}

/// TOML **基本字符串**转义（不含两端引号；写 `Key = "…"` 时用）。
///
/// 转义：`\` → `\\`、`"` → `\"`、`\n` → `\n`（字面两字符）、`\r`、`\t`，
/// 其余控制字符（`< 0x20` 与 `0x7F`）写成 `\u00XX`。
///
/// 注意：只处理转义，**不加引号**——要连引号一起要，请用 [`quote_key`] 或自行 `format!("\"{}\"", …)`。
/// 收编自 Pek.DeepSeekProxy 的 `Database.toml` 回写（原实现只转 `\` 与 `"`，
/// 连接串/备注里带换行时会写出非法 TOML）。
pub fn escape_basic(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 || ch == '\u{7F}' => {
                out.push_str(&format!("\\u{:04X}", ch as u32));
            }
            ch => out.push(ch),
        }
    }
    out
}

/// TOML 键写法：裸键安全（`A-Za-z0-9_-` 且非空）原样返回，否则加双引号并转义。
///
/// 用于 `[Connections.<名>]` 这类拼接：名字里带点、空格、中文时必须走引号形式，
/// 否则 TOML 会把它当成多层表。
pub fn quote_key(value: &str) -> String {
    let safe = !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    if safe {
        value.to_string()
    } else {
        format!("\"{}\"", escape_basic(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 非法控制字符（BEL 等）必须被清掉，而 Tab/换行/CR 原样保留；改动前留 `.bak`，且幂等。
    ///
    /// 现场来源：PowerShell 双引号 here-string 里的反引号被当转义 → BEL(`0x07`) 落进注释，
    /// TOML 报 `invalid comment character`（2026-11-25 生产）。
    #[test]
    fn sanitize_control_chars_removes_bel_and_keeps_whitespace() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("dhrust-toml-sanitize-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("cfg.toml");
        // BEL(0x07) + 制表符(Tab 保留) + 换行(Tab 后) + CRLF 里的 CR 都要保留
        std::fs::write(&p, b"# Seed the \x07rea table\tok\r\nkey = 1\n").unwrap();

        assert_eq!(sanitize_control_chars(&p).unwrap(), 1, "应清掉 1 个控制字符");
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text, "# Seed the rea table\tok\r\nkey = 1\n");
        assert!(!text.contains('\u{7}'));

        // 备份保留原始字节
        let bak = backup_path(&p);
        assert_eq!(
            std::fs::read(&bak).unwrap(),
            b"# Seed the \x07rea table\tok\r\nkey = 1\n"
        );

        // 幂等
        assert_eq!(sanitize_control_chars(&p).unwrap(), 0);
        // 不存在 = 0，不创建文件
        assert_eq!(sanitize_control_chars(&dir.join("none.toml")).unwrap(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_backfills_with_comments_and_keeps_values() {
        let mut doc: DocumentMut = "[server]\nport = 59090\n".parse().unwrap();
        let example: DocumentMut = "[server]\n# 端口\nport = 0\n# 监听地址\nbind = \"0.0.0.0\"\n"
            .parse()
            .unwrap();

        let added = merge_missing_keys(doc.as_table_mut(), example.as_table());
        assert_eq!(added, 1, "只应补齐 bind");

        let text = doc.to_string();
        assert!(text.contains("port = 59090"), "既有值不应被覆盖：{text}");
        assert!(text.contains("# 监听地址"), "注释应一并带入：{text}");
    }

    /// 已有键但整条没有注释时，要能回填模板注释；值保持不变，且二次执行幂等。
    #[test]
    fn restore_missing_comments_backfills_existing_keys_and_keeps_values() {
        let example: DocumentMut =
            "# 顶部说明\n\n[server]\n# 端口\nport = 0 # 行内端口\n# 地址\nbind = \"0.0.0.0\"\n"
                .parse()
                .unwrap();
        let mut doc: DocumentMut =
            "[server]\nport = 59090\nbind = \"127.0.0.1\"\n".parse().unwrap();

        let restored = restore_missing_comments(doc.as_table_mut(), example.as_table());
        assert!(restored >= 2, "两项都应回填注释：{restored}");

        let text = doc.to_string();
        assert!(text.contains("# 顶部说明"), "段头注释应回填：{text}");
        assert!(text.contains("# 端口"), "键上注释应回填：{text}");
        assert!(text.contains("# 行内端口"), "行内注释应回填：{text}");
        assert!(text.contains("# 地址"), "另一键注释应回填：{text}");
        assert!(text.contains("port = 59090"), "值不能被修改：{text}");
        assert!(text.contains("bind = \"127.0.0.1\""), "值不能被修改：{text}");

        let mut again: DocumentMut = text.parse().unwrap();
        assert_eq!(
            restore_missing_comments(again.as_table_mut(), example.as_table()),
            0,
            "回填后应幂等"
        );
    }

    /// 已有人工注释的条目不能被模板注覆盖（只在「整条无注释」时回填）。
    #[test]
    fn restore_missing_comments_keeps_user_comments() {
        let example: DocumentMut = "# 模板端口说明\nport = 0\n# 模板地址说明\nbind = \"0.0.0.0\"\n"
            .parse()
            .unwrap();
        let mut doc: DocumentMut = "# 我自己的端口说明\nport = 1\nbind = \"127.0.0.1\"\n"
            .parse()
            .unwrap();

        let restored = restore_missing_comments(doc.as_table_mut(), example.as_table());
        assert_eq!(restored, 1, "只应回填 bind 一项：{restored}");

        let text = doc.to_string();
        assert!(text.contains("# 我自己的端口说明"), "人工注释必须保留：{text}");
        assert!(!text.contains("# 模板端口说明"), "人工注释不能被覆盖：{text}");
        assert!(text.contains("# 模板地址说明"), "无注释项应回填：{text}");
    }

    #[test]
    fn type_fix_rewrites_value_and_keeps_inline_comment() {
        let mut doc: DocumentMut = "[server]\nport = \"59090\" # 端口\n".parse().unwrap();
        let base = serde_json::json!({ "server": { "port": "59090" } });
        let coerced = serde_json::json!({ "server": { "port": 59090 } });

        let fixed = apply_type_fixes(&mut doc, &base, &coerced);
        assert_eq!(fixed, 1);

        let text = doc.to_string();
        assert!(text.contains("port = 59090"), "类型应被修正：{text}");
        assert!(text.contains("# 端口"), "行内注释应保留：{text}");
    }

    #[test]
    fn unknown_keys_reports_and_skips_free_form_sections() {
        let template = serde_json::json!({ "server": { "port": 1 }, "aliases": {} });
        let json = serde_json::json!({
            "server": { "port": 1, "heartbeat": "x" },
            "frames": {},
            "aliases": { "192.168.1.1": "台1" }
        });

        let list = unknown_keys(&json, &template, &["aliases"]);
        assert_eq!(
            list,
            vec!["frames".to_string(), "server.heartbeat".to_string()]
        );
    }

    #[test]
    fn backup_and_write_creates_bak_and_overwrites() {
        let dir = std::env::temp_dir().join(format!("dhrust-toml-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        fs::write(&file, "old").unwrap();

        let bak = backup_and_write(&file, "new").unwrap();
        assert_eq!(bak, dir.join("config.toml.bak"));
        assert_eq!(fs::read_to_string(&bak).unwrap(), "old");
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn type_fix_handles_root_level_keys() {
        let mut doc: DocumentMut = "# 端口\nLocalPort = 5500\n".parse().unwrap();
        let base = serde_json::json!({ "LocalPort": 5500 });
        let coerced = serde_json::json!({ "LocalPort": 5599 });

        let fixed = apply_type_fixes(&mut doc, &base, &coerced);
        assert_eq!(fixed, 1);

        let text = doc.to_string();
        assert!(text.contains("LocalPort = 5599"), "根级键应被回写：{text}");
        assert!(text.contains("# 端口"), "注释应保留：{text}");
    }

    #[test]
    fn sync_array_of_tables_keeps_comments_updates_and_appends() {
        let mut doc: DocumentMut =
            "# 应用列表\n[[Apps]]\n# 应用A的注释\nName = \"a\"\nEnable = true\n"
                .parse()
                .unwrap();

        let entries = vec![
            serde_json::json!({ "Name": "a", "Enable": false }),
            serde_json::json!({ "Name": "b", "Enable": true, "Arguments": null }),
        ];
        let changed = sync_array_of_tables(&mut doc, "Apps", &entries);
        let text = doc.to_string();

        assert!(changed >= 2, "changed={changed}\n{text}");
        assert!(text.contains("# 应用A的注释"), "段内注释应保留：\n{text}");
        assert!(text.contains("Enable = false"), "值应更新：\n{text}");
        assert!(text.contains("Name = \"b\""), "新段应追加：\n{text}");
        assert!(
            text.contains("Arguments = \"\""),
            "null 应按空串写入：\n{text}"
        );

        // 删除多余条目
        let changed = sync_array_of_tables(&mut doc, "Apps", &[serde_json::json!({ "Name": "a" })]);
        let text = doc.to_string();
        assert!(changed >= 1, "应有变更：\n{text}");
        assert!(!text.contains("Name = \"b\""), "多余段应删除：\n{text}");
    }

    #[test]
    fn escape_basic_covers_quotes_newlines_and_controls() {
        assert_eq!(escape_basic(r#"a"b"#), r#"a\"b"#);
        assert_eq!(escape_basic(r"a\b"), r"a\\b");
        assert_eq!(escape_basic("a\nb"), r"a\nb");
        assert_eq!(escape_basic("a\rb\tc"), r"a\rb\tc");
        assert_eq!(escape_basic("a\u{1}b"), r"a\u0001b");
        assert_eq!(escape_basic("中文正常"), "中文正常");

        // 转义结果能被 TOML 解析回原值（含换行与引号的连接串）
        let raw = "Server=a;Pwd=\"x\\\\y\"\nNote=第二行";
        let text = format!("Conn = \"{}\"\n", escape_basic(raw));
        let doc = parse_document(&text).expect("转义后必须是合法 TOML");
        assert_eq!(doc["Conn"].as_str().unwrap(), raw);
    }

    #[test]
    fn quote_key_only_quotes_unsafe_names() {
        assert_eq!(quote_key("main"), "main");
        assert_eq!(quote_key("my-db_2"), "my-db_2");
        assert_eq!(quote_key(""), "\"\"");
        assert_eq!(quote_key("a.b"), "\"a.b\""); // 点必须引号，否则被当多层表
        assert_eq!(quote_key("数 据库"), "\"数 据库\"");

        // 引号化后的键仍能被解析（[Connections."a.b"]）
        let text = format!("[Connections.{}]\nX = 1\n", quote_key("a.b"));
        let doc = parse_document(&text).expect("引号键必须是合法 TOML");
        assert!(doc["Connections"]["a.b"]["X"].as_integer().is_some());
    }
}

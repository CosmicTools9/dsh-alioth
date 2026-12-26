//! file_load.rs — file job run 前置装载步（add-foundry-auto-file-import T4.2）。
//!
//! 职责：读 job `meta.pipeline` → 锚点 run `meta.filePath` + endpoint `settings.roots`
//! → 白名单校验（与 exchange-source 同口径，本 crate 内实现等价语义）→ 单次打开读取
//! （哈希 + 解析同一 buffer，消除 TOCTOU）→ 有界解析（字节上限 20 MiB、行数上限）。
//!
//! 安全口径（design D1）：白名单根 = file ConnectionEndpoint 的 `settings.roots`
//! （项目根路径，按项目配置）；realpath 归一后必须落在根内（拒 `../`、symlink 逃逸）。
//! 指纹校验：读取的同一 buffer 计算 sha256，与锚点 run `meta.sha256` 不一致即拒绝。

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use calamine::Reader;
use common::error::AliothError;

use crate::llm_adapter::FileAdapterDto;

/// 单次装载行数硬上限（防超大文件 OOM；超出即拒绝，不静默截断）。
pub const MAX_LOAD_ROWS: usize = 200_000;
/// 单文件字节上限（读取前按 metadata 预检，读取时再按实际长度兜底）。
pub const MAX_LOAD_BYTES: u64 = 20 * 1024 * 1024;
/// zip 中央目录声明的解压总大小上限（zip bomb 防护；覆盖 calamine 物化的
/// sharedStrings/styles/工作表全集）。
pub const MAX_UNCOMPRESSED_BYTES: u64 = 200 * 1024 * 1024;

/// 装载计划（preflight 收敛结果；`already_loaded` = 幂等跳过判据）。
#[derive(Debug, Clone)]
pub struct FileLoadPlan {
    /// 锚点 run id（= `meta.pipeline.runRef`）
    pub run_ref: i64,
    /// 锚点 run 指纹（文件内容 hash）
    pub sha256: String,
    /// 白名单校验后的绝对路径
    pub path: PathBuf,
    /// 组装时存入 job meta 的声明式 adapter
    pub adapter: FileAdapterDto,
    /// 同 runRef **且**同 sha256 已装载过（幂等跳过）
    pub already_loaded: bool,
}

/// 全量解析结果（列名 + 对象行）。
#[derive(Debug, Clone)]
pub struct LoadedRows {
    pub columns: Vec<String>,
    pub rows: Vec<serde_json::Map<String, serde_json::Value>>,
}

/// 幂等判据：job meta `fileLoad` MUST 同时命中 runRef 与 sha256。
///
/// 同 runRef 但 sha256 变化（文件被替换后重新锚定）⇒ 视为新装载，不跳过。
pub fn file_load_marker_matches(meta: &serde_json::Value, run_ref: i64, sha256: &str) -> bool {
    meta.get("fileLoad")
        .map(|marker| {
            marker.get("runRef").and_then(|v| v.as_i64()) == Some(run_ref)
                && marker
                    .get("sha256")
                    .and_then(|v| v.as_str())
                    .map(|s| s.eq_ignore_ascii_case(sha256.trim()))
                    .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// 项目根路径白名单：只取 file ConnectionEndpoint 的 `settings.roots`（按项目配置），
/// 保序去重；空输入 ⇒ 空集。MUST NOT 读取进程级环境变量白名单。
pub fn resolve_import_roots(settings_roots: &[String]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for root in settings_roots {
        let trimmed = root.trim();
        if !trimmed.is_empty() && !out.iter().any(|path| path.as_os_str() == trimmed) {
            out.push(PathBuf::from(trimmed));
        }
    }
    out
}

/// 最深已存在祖先 canonicalize（目标文件可不存在；symlink 在已存在段即被解析）。
fn canonicalize_best_effort(p: &Path) -> PathBuf {
    let mut cur = p.to_path_buf();
    let mut suffix: Vec<PathBuf> = Vec::new();
    loop {
        match cur.canonicalize() {
            Ok(c) => {
                let mut out = c;
                for s in suffix.iter().rev() {
                    out.push(s);
                }
                return out;
            }
            Err(_) => match (cur.parent(), cur.file_name()) {
                (Some(parent), Some(name)) => {
                    suffix.push(PathBuf::from(name));
                    cur = parent.to_path_buf();
                }
                _ => return p.to_path_buf(),
            },
        }
    }
}

/// 导入路径校验：绝对路径直判；相对路径逐根 join；canonicalize 后 MUST 落在白名单根内。
pub fn validate_import_path(allowed: &[PathBuf], requested: &str) -> Result<PathBuf, AliothError> {
    let req = Path::new(requested);
    let allowed_canon: Vec<PathBuf> = allowed
        .iter()
        .map(|r| canonicalize_best_effort(r))
        .collect();
    let candidates: Vec<PathBuf> = if req.is_absolute() {
        vec![req.to_path_buf()]
    } else {
        allowed.iter().map(|r| r.join(req)).collect()
    };
    for cand in &candidates {
        let canon = canonicalize_best_effort(cand);
        if allowed_canon.iter().any(|r| canon.starts_with(r)) {
            return Ok(canon);
        }
    }
    Err(AliothError::Forbidden(format!(
        "导入路径越界（白名单外或逃逸）：{requested}"
    )))
}

/// 单次打开读取 + 字节上限 + sha256 校验（哈希与解析共用同一 buffer，无 TOCTOU 窗口）。
fn read_verified_bytes(path: &Path, expected_sha256: &str) -> Result<Vec<u8>, AliothError> {
    use sha2::Digest;
    let meta = std::fs::metadata(path)
        .map_err(|e| AliothError::BadRequest(format!("源文件不可读：{e}")))?;
    if !meta.is_file() {
        return Err(AliothError::BadRequest(format!(
            "源路径不是文件：{}",
            path.display()
        )));
    }
    if meta.len() > MAX_LOAD_BYTES {
        return Err(AliothError::BadRequest(format!(
            "源文件字节数 {} 超过装载上限 {MAX_LOAD_BYTES}",
            meta.len()
        )));
    }
    let file = std::fs::File::open(path)
        .map_err(|e| AliothError::BadRequest(format!("源文件打开失败：{e}")))?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_LOAD_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| AliothError::BadRequest(format!("源文件读取失败：{e}")))?;
    if buf.len() as u64 > MAX_LOAD_BYTES {
        return Err(AliothError::BadRequest(format!(
            "源文件字节数超过装载上限 {MAX_LOAD_BYTES}"
        )));
    }
    let actual = hex::encode(sha2::Sha256::digest(&buf));
    if !actual.eq_ignore_ascii_case(expected_sha256.trim()) {
        return Err(AliothError::BadRequest(format!(
            "源文件指纹与锚点不一致（锚点 {expected_sha256}，实际 {actual}）"
        )));
    }
    Ok(buf)
}

fn header_index(adapter: &FileAdapterDto) -> usize {
    // schema：headerRow 从 1 起；缺省 = 第 1 行。
    adapter
        .header_row
        .map(|h| (h.max(1) - 1) as usize)
        .unwrap_or(0)
}

fn column_name(raw: &str, index: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        format!("column_{}", index + 1)
    } else {
        trimmed.to_string()
    }
}

fn cell_to_value(cell: Option<&calamine::Data>) -> serde_json::Value {
    match cell {
        Some(calamine::Data::Float(f)) => serde_json::Number::from_f64(*f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        Some(calamine::Data::Int(i)) => serde_json::Value::Number(serde_json::Number::from(*i)),
        Some(calamine::Data::Bool(b)) => serde_json::Value::Bool(*b),
        Some(calamine::Data::Empty) | None => serde_json::Value::Null,
        Some(other) => serde_json::Value::String(other.to_string()),
    }
}

fn row_limit_error(max_rows: usize) -> AliothError {
    AliothError::BadRequest(format!("源文件行数超过装载上限 {max_rows}"))
}

/// 单次读取 + 指纹校验 + 按 adapter（format/sheet/headerRow）有界解析全量行。
pub fn load_verified_file(
    path: &Path,
    adapter: &FileAdapterDto,
    expected_sha256: &str,
) -> Result<LoadedRows, AliothError> {
    let bytes = read_verified_bytes(path, expected_sha256)?;
    let header = header_index(adapter);
    match adapter.format.to_ascii_lowercase().as_str() {
        "csv" => load_csv(&bytes, header, MAX_LOAD_ROWS),
        "jsonl" | "ndjson" => load_jsonl(&bytes, MAX_LOAD_ROWS),
        "xlsx" | "xls" | "ods" => {
            load_spreadsheet(&bytes, adapter.sheet.as_deref(), header, MAX_LOAD_ROWS)
        }
        other => Err(AliothError::Validation {
            field: "format".into(),
            message: format!("不支持的 file adapter 格式：{other}"),
        }),
    }
}

fn load_csv(bytes: &[u8], header: usize, max_rows: usize) -> Result<LoadedRows, AliothError> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(bytes);
    let mut columns: Option<Vec<String>> = None;
    let mut rows: Vec<serde_json::Map<String, serde_json::Value>> = Vec::new();
    for (index, record) in reader.records().enumerate() {
        let record = record.map_err(|e| AliothError::BadRequest(format!("CSV 行解析失败：{e}")))?;
        if index < header {
            continue;
        }
        if index == header {
            columns = Some(
                record
                    .iter()
                    .enumerate()
                    .map(|(i, h)| column_name(h, i))
                    .collect(),
            );
            continue;
        }
        if rows.len() >= max_rows {
            return Err(row_limit_error(max_rows));
        }
        let columns = columns.as_ref().ok_or_else(|| AliothError::Validation {
            field: "headerRow".into(),
            message: format!("表头行超出文件范围（headerRow={}）", header + 1),
        })?;
        let mut obj = serde_json::Map::new();
        for (i, column) in columns.iter().enumerate() {
            let value = record.get(i).unwrap_or_default();
            obj.insert(column.clone(), serde_json::Value::String(value.to_string()));
        }
        rows.push(obj);
    }
    let columns = columns.ok_or_else(|| AliothError::Validation {
        field: "headerRow".into(),
        message: format!("表头行超出文件范围（headerRow={}）", header + 1),
    })?;
    Ok(LoadedRows { columns, rows })
}

fn load_jsonl(bytes: &[u8], max_rows: usize) -> Result<LoadedRows, AliothError> {
    let content = std::str::from_utf8(bytes)
        .map_err(|e| AliothError::BadRequest(format!("JSONL 非 UTF-8：{e}")))?;
    let mut columns: Vec<String> = Vec::new();
    let mut rows = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if rows.len() >= max_rows {
            return Err(row_limit_error(max_rows));
        }
        let obj: serde_json::Map<String, serde_json::Value> = serde_json::from_str(line)
            .map_err(|e| AliothError::BadRequest(format!("JSONL 行解析失败：{e}")))?;
        for key in obj.keys() {
            if !columns.iter().any(|c| c == key) {
                columns.push(key.clone());
            }
        }
        rows.push(obj);
    }
    Ok(LoadedRows { columns, rows })
}

/// 读取 zip 内文本（有界；不存在/超限/非法 UTF-8 ⇒ None）。
fn read_zip_text(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    name: &str,
    limit: u64,
) -> Option<String> {
    let file = archive.by_name(name).ok()?;
    if file.size() > limit {
        return None;
    }
    let mut out = String::new();
    file.take(limit).read_to_string(&mut out).ok()?;
    Some(out)
}

/// XLSX 工作表 XML 路径（workbook.xml + rels；无法解析 ⇒ None）。
fn xlsx_sheet_path(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    sheet: Option<&str>,
) -> Option<String> {
    let workbook = read_zip_text(archive, "xl/workbook.xml", 256 * 1024)?;
    let sheets = find_xml_tags(&workbook, "sheet");
    let rid = match sheet {
        Some(name) => sheets.iter().find_map(|tag| {
            if xml_attr(tag, "name").as_deref() == Some(name) {
                xml_attr(tag, "r:id")
            } else {
                None
            }
        })?,
        None => xml_attr(sheets.first()?, "r:id")?,
    };
    let rels = read_zip_text(archive, "xl/_rels/workbook.xml.rels", 256 * 1024)?;
    for tag in find_xml_tags(&rels, "Relationship") {
        if xml_attr(tag, "Id").as_deref() == Some(rid.as_str()) {
            let target = xml_attr(tag, "Target")?;
            let trimmed = target.trim_start_matches('/');
            return Some(if trimmed.starts_with("xl/") {
                trimmed.to_string()
            } else {
                format!("xl/{trimmed}")
            });
        }
    }
    None
}

/// `<tag ...>` 内单属性值（属性名边界 = 空白 + `=`；无该属性 ⇒ None）。
fn xml_attr(tag: &str, key: &str) -> Option<String> {
    let mut rest = tag;
    loop {
        let pos = rest.find(key)?;
        let before_ok = pos == 0 || rest.as_bytes()[pos - 1].is_ascii_whitespace();
        let after = &rest[pos + key.len()..];
        if before_ok {
            let after_trim = after.trim_start();
            if let Some(value) = after_trim.strip_prefix('=') {
                let value = value.trim_start();
                let quote = value.chars().next()?;
                if quote == '"' || quote == '\'' {
                    let inner = &value[1..];
                    if let Some(end) = inner.find(quote) {
                        return Some(inner[..end].to_string());
                    }
                }
            }
        }
        rest = &rest[pos + key.len()..];
    }
}

/// 查找所有 `<name ...>` 标签切片（名字边界严格；自闭合标签同样返回）。
fn find_xml_tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let needle = format!("<{name}");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find(&needle) {
        let candidate = &rest[pos..];
        let next = candidate.as_bytes().get(needle.len()).copied();
        let boundary = matches!(
            next,
            Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n') | Some(b'>') | Some(b'/')
        );
        if boundary {
            if let Some(end) = candidate.find('>') {
                out.push(&candidate[..=end]);
                rest = &candidate[end + 1..];
                continue;
            }
        }
        rest = &candidate[needle.len()..];
    }
    out
}

/// `A1:A205` / `A205` → 205。
fn reference_row(reference: &str) -> Option<usize> {
    let last = reference.rsplit(':').next()?.trim();
    let digits: String = last.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// XLSX sheet 维度行数（zip 级读取 `<dimension ref>`，**不物化 Range**）。
///
/// calamine 0.27 无 dimension API，故直接读包内 sheet XML 的维度记录；无法判定
/// （非 xlsx / rels 缺失 / 无 dimension）⇒ None，由调用方回退到有界迭代。
/// 解压后 sheet 超字节上限 ⇒ 4xx（zip 膨胀不绕过源文件字节帽）。
fn xlsx_dimension_rows(bytes: &[u8], sheet: Option<&str>) -> Result<Option<usize>, AliothError> {
    if !bytes.starts_with(b"PK") {
        return Ok(None);
    }
    let mut archive = match zip::ZipArchive::new(Cursor::new(bytes)) {
        Ok(archive) => archive,
        Err(_) => return Ok(None),
    };
    let Some(path) = xlsx_sheet_path(&mut archive, sheet) else {
        return Ok(None);
    };
    let file = match archive.by_name(&path) {
        Ok(file) => file,
        Err(_) => return Ok(None),
    };
    if file.size() > MAX_LOAD_BYTES {
        return Err(AliothError::BadRequest(format!(
            "工作表解压后超过装载上限 {MAX_LOAD_BYTES} 字节"
        )));
    }
    let mut head = String::new();
    if file.take(64 * 1024).read_to_string(&mut head).is_err() {
        return Ok(None);
    }
    let Some(tag) = find_xml_tags(&head, "dimension").into_iter().next() else {
        return Ok(None);
    };
    let Some(reference) = xml_attr(tag, "ref") else {
        return Ok(None);
    };
    Ok(reference_row(&reference))
}

/// zip 中央目录声明的解压总大小（只读 central directory，不解压任何条目）。
///
/// 非 zip / 解析失败 ⇒ None（交由 calamine 报格式错误，不改变既有错误面）。
fn zip_uncompressed_total(bytes: &[u8]) -> Option<u64> {
    if !bytes.starts_with(b"PK") {
        return None;
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut total: u64 = 0;
    for index in 0..archive.len() {
        let file = archive.by_index(index).ok()?;
        total = total.saturating_add(file.size());
    }
    Some(total)
}

fn load_spreadsheet(
    bytes: &[u8],
    sheet: Option<&str>,
    header: usize,
    max_rows: usize,
) -> Result<LoadedRows, AliothError> {
    // zip bomb 防护：中央目录解压总大小超帽 ⇒ 4xx，**先于** calamine 物化 sharedStrings/styles。
    if let Some(total) = zip_uncompressed_total(bytes) {
        if total > MAX_UNCOMPRESSED_BYTES {
            return Err(AliothError::BadRequest(format!(
                "解压后超限（zip bomb 防护）：{total} > {MAX_UNCOMPRESSED_BYTES} 字节"
            )));
        }
    }
    let mut workbook = calamine::open_workbook_auto_from_rs(Cursor::new(bytes))
        .map_err(|e| AliothError::BadRequest(format!("电子表格打开失败：{e}")))?;
    let sheet_name = match sheet {
        Some(name) => {
            if workbook.sheet_names().iter().any(|n| n == name) {
                name.to_string()
            } else {
                return Err(AliothError::Validation {
                    field: "sheet".into(),
                    message: format!("adapter.sheet 不存在：{name}"),
                });
            }
        }
        None => workbook
            .sheet_names()
            .first()
            .cloned()
            .ok_or_else(|| AliothError::BadRequest("电子表格无工作表".into()))?,
    };
    // 维度预检（cheap，不物化 Range）：声明行数超上限 ⇒ 4xx；探测失败 ⇒ 回退有界迭代。
    if let Some(row_count) = xlsx_dimension_rows(bytes, Some(&sheet_name))? {
        let allowed = header.saturating_add(1).saturating_add(max_rows);
        if row_count > allowed {
            return Err(row_limit_error(max_rows));
        }
    }
    let range = workbook
        .worksheet_range(&sheet_name)
        .map_err(|e| AliothError::BadRequest(format!("工作表读取失败：{e}")))?;
    let mut columns: Option<Vec<String>> = None;
    let mut rows: Vec<serde_json::Map<String, serde_json::Value>> = Vec::new();
    // 维度可能谎报（少报）⇒ 迭代仍 take(上限+越界探测行) 兜底。
    let take_rows = header.saturating_add(max_rows).saturating_add(2);
    for (index, row) in range.rows().take(take_rows).enumerate() {
        if index < header {
            continue;
        }
        if index == header {
            columns = Some(
                row.iter()
                    .enumerate()
                    .map(|(i, cell)| column_name(&cell.to_string(), i))
                    .collect(),
            );
            continue;
        }
        if rows.len() >= max_rows {
            return Err(row_limit_error(max_rows));
        }
        let columns = columns.as_ref().ok_or_else(|| AliothError::Validation {
            field: "headerRow".into(),
            message: format!("表头行超出工作表范围（headerRow={}）", header + 1),
        })?;
        let mut obj = serde_json::Map::new();
        for (i, column) in columns.iter().enumerate() {
            obj.insert(column.clone(), cell_to_value(row.get(i)));
        }
        rows.push(obj);
    }
    let columns = columns.ok_or_else(|| AliothError::Validation {
        field: "headerRow".into(),
        message: format!("表头行超出工作表范围（headerRow={}）", header + 1),
    })?;
    Ok(LoadedRows { columns, rows })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn adapter(format: &str, header_row: Option<u32>) -> FileAdapterDto {
        FileAdapterDto {
            format: format.into(),
            sheet: None,
            header_row,
            columns: Vec::new(),
            cleaning: Default::default(),
            confidence: 1.0,
        }
    }

    fn write_temp(dir: &Path, name: &str, content: &str) -> (PathBuf, String) {
        let p = dir.join(name);
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(content.as_bytes()).unwrap();
        let sha = {
            use sha2::Digest;
            hex::encode(sha2::Sha256::digest(content.as_bytes()))
        };
        (p, sha)
    }

    #[test]
    fn roots_from_endpoint_settings_dedup() {
        let roots = resolve_import_roots(&[
            "/data/imports".to_string(),
            "/data/imports".to_string(),
            "/data/extra".to_string(),
        ]);
        assert_eq!(
            roots,
            vec![PathBuf::from("/data/imports"), PathBuf::from("/data/extra"),]
        );
    }

    #[test]
    fn rejects_traversal_and_symlink_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        assert!(matches!(
            validate_import_path(&[tmp.path().to_path_buf()], "../../etc/passwd"),
            Err(AliothError::Forbidden(_))
        ));
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("escape")).unwrap();
        assert!(matches!(
            validate_import_path(&[tmp.path().to_path_buf()], "escape/file.csv"),
            Err(AliothError::Forbidden(_))
        ));
    }

    #[test]
    fn csv_header_row_and_rows_parse() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, sha) = write_temp(
            tmp.path(),
            "orders.csv",
            "skip,me\nid,name\n1,alice\n2,bob\n",
        );
        let loaded = load_verified_file(&p, &adapter("csv", Some(2)), &sha).unwrap();
        assert_eq!(loaded.columns, vec!["id", "name"]);
        assert_eq!(loaded.rows.len(), 2);
        assert_eq!(loaded.rows[0]["id"], serde_json::json!("1"));
        assert_eq!(loaded.rows[1]["name"], serde_json::json!("bob"));
    }

    #[test]
    fn jsonl_rows_parse() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, sha) = write_temp(tmp.path(), "rows.jsonl", "{\"id\":1}\n{\"id\":2}\n");
        let loaded = load_verified_file(&p, &adapter("jsonl", None), &sha).unwrap();
        assert_eq!(loaded.rows.len(), 2);
        assert_eq!(loaded.columns, vec!["id"]);
    }

    #[test]
    fn unknown_format_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, sha) = write_temp(tmp.path(), "x.txt", "a\n");
        assert!(matches!(
            load_verified_file(&p, &adapter("txt", None), &sha),
            Err(AliothError::Validation { .. })
        ));
    }

    #[test]
    fn fingerprint_mismatch_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, _sha) = write_temp(tmp.path(), "a.csv", "id\n1\n");
        assert!(load_verified_file(&p, &adapter("csv", None), "deadbeef").is_err());
    }

    #[test]
    fn oversize_file_is_rejected_before_parse() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("big.csv");
        let f = std::fs::File::create(&p).unwrap();
        f.set_len(MAX_LOAD_BYTES + 1).unwrap();
        let err = load_verified_file(&p, &adapter("csv", None), "deadbeef").unwrap_err();
        assert!(
            err.to_string().contains("超过装载上限"),
            "字节上限 MUST 前置拒绝：{err}"
        );
    }

    #[test]
    fn row_limit_is_enforced_while_streaming() {
        let tmp = tempfile::tempdir().unwrap();
        let mut content = String::from("id\n");
        for i in 0..=MAX_LOAD_ROWS {
            content.push_str(&format!("{i}\n"));
        }
        let (p, sha) = write_temp(tmp.path(), "rows.csv", &content);
        let err = load_verified_file(&p, &adapter("csv", None), &sha).unwrap_err();
        assert!(err.to_string().contains("行数超过装载上限"), "{err}");
    }

    fn xlsx_bytes(rows: usize) -> Vec<u8> {
        let mut workbook = rust_xlsxwriter::Workbook::new();
        let sheet = workbook.add_worksheet();
        sheet.write_string(0, 0, "id").unwrap();
        for row in 1..=rows {
            sheet.write_number(row as u32, 0, row as f64).unwrap();
        }
        workbook.save_to_buffer().unwrap()
    }

    #[test]
    fn xlsx_dimension_precheck_rejects_oversize_before_materialization() {
        let bytes = xlsx_bytes(205);
        // headerRow=1（index 0），limit=200 ⇒ 205 数据行超限，必须在 worksheet_range 前拒绝
        let err = load_spreadsheet(&bytes, Some("Sheet1"), 0, 200).unwrap_err();
        assert!(err.to_string().contains("行数超过装载上限"), "{err}");
    }

    #[test]
    fn xlsx_small_file_parses_rows_after_dimension_probe() {
        let bytes = xlsx_bytes(2);
        let loaded = load_spreadsheet(&bytes, Some("Sheet1"), 0, 200).unwrap();
        assert_eq!(loaded.columns, vec!["id"]);
        assert_eq!(loaded.rows.len(), 2);
        assert_eq!(loaded.rows[1]["id"], serde_json::json!(2.0));
    }

    /// 手工改 central directory 的 uncompressed size（不解压数据即可构造 zip-bomb 声明）。
    fn patch_first_central_uncompressed_size(bytes: &mut [u8], size: u32) {
        let eocd = bytes
            .windows(4)
            .rposition(|w| w == b"PK\x05\x06")
            .expect("EOCD");
        let offset = u32::from_le_bytes(
            bytes[eocd + 16..eocd + 20]
                .try_into()
                .expect("central directory offset"),
        ) as usize;
        assert_eq!(&bytes[offset..offset + 4], b"PK\x01\x02", "central header");
        bytes[offset + 24..offset + 28].copy_from_slice(&size.to_le_bytes());
    }

    #[test]
    fn zip_bomb_uncompressed_total_is_rejected() {
        let mut bytes = xlsx_bytes(2);
        patch_first_central_uncompressed_size(&mut bytes, (MAX_UNCOMPRESSED_BYTES + 1) as u32);
        let err = load_spreadsheet(&bytes, Some("Sheet1"), 0, 200).unwrap_err();
        assert!(err.to_string().contains("解压后超限"), "{err}");
    }
}

//! file_sample.rs — 源文件抽样读取器（add-foundry-auto-file-import D1）。
//!
//! 职责：识别格式（扩展名 + magic bytes）→ 抽取表头列与样例行（对象数组），
//! 截断可控（`truncated`）。只读文件系统，不落库、不调 LLM。

use std::path::Path;

use calamine::Reader;

use common::error::AliothError;

/// 支持抽样的源文件格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    Xlsx,
    Xls,
    Ods,
    Csv,
    Jsonl,
}

impl SampleFormat {
    /// 扩展名 → 格式；未知扩展名返回 None。
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "xlsx" => Some(Self::Xlsx),
            "xls" => Some(Self::Xls),
            "ods" => Some(Self::Ods),
            "csv" => Some(Self::Csv),
            "jsonl" | "ndjson" => Some(Self::Jsonl),
            _ => None,
        }
    }

    fn magic_prefix() -> &'static [u8] {
        // zip 魔数（xlsx/ods 是 zip 容器；xls 是 OLE2，另行判断）
        b"PK"
    }
}

/// 抽样结果：列（首见序）+ 样例行（对象）+ 是否截断。
#[derive(Debug, Clone)]
pub struct SampledFile {
    pub columns: Vec<String>,
    pub rows: Vec<serde_json::Map<String, serde_json::Value>>,
    pub truncated: bool,
    pub format: SampleFormat,
}

/// 按扩展名识别格式；`xlsx`/`ods` 额外校验 zip 魔数（防扩展名冒充）。
pub fn detect_sample_format(path: &Path) -> Option<SampleFormat> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let fmt = SampleFormat::from_extension(ext)?;
    if matches!(fmt, SampleFormat::Xlsx | SampleFormat::Ods) {
        let mut head = [0u8; 2];
        use std::io::Read;
        let ok = std::fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut head))
            .is_ok()
            && head == *SampleFormat::magic_prefix();
        if !ok {
            return None;
        }
    }
    Some(fmt)
}

/// 抽取表头与至多 `max_rows` 行样例。行值：文本列 String，数值/布尔保 JSON 原生型。
pub fn sample_file(
    path: &Path,
    max_rows: usize,
    header_row: usize,
) -> Result<SampledFile, AliothError> {
    let header_row = header_row.max(1);
    let fmt = detect_sample_format(path).ok_or_else(|| AliothError::Validation {
        field: "path".into(),
        message: format!(
            "不支持的源文件格式（扩展名无法识别或 magic 校验失败）：{}",
            path.display()
        ),
    })?;
    match fmt {
        SampleFormat::Csv => sample_csv(path, max_rows, header_row, fmt),
        SampleFormat::Jsonl => sample_jsonl(path, max_rows, fmt),
        SampleFormat::Xlsx | SampleFormat::Xls | SampleFormat::Ods => {
            sample_spreadsheet(path, max_rows, header_row, fmt)
        }
    }
}

fn sample_csv(
    path: &Path,
    max_rows: usize,
    header_row: usize,
    fmt: SampleFormat,
) -> Result<SampledFile, AliothError> {
    // `has_headers(false)`：表头行由 `header_row`（1 起）显式指定 ⇒ 对齐装载期
    // `file_load.rs` 的 `headerRow` 语义（真实导出文件常有标题行）。
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_path(path)
        .map_err(|e| AliothError::BadRequest(format!("CSV 解析失败：{e}")))?;
    let mut records = reader.records();
    let columns: Vec<String> = match records.nth(header_row - 1) {
        Some(Ok(record)) => record.iter().map(|h| h.to_string()).collect(),
        Some(Err(e)) => return Err(AliothError::BadRequest(format!("CSV 表头读取失败：{e}"))),
        None => Vec::new(),
    };
    let mut rows = Vec::new();
    let mut truncated = false;
    for record in records {
        let record = record.map_err(|e| AliothError::BadRequest(format!("CSV 行解析失败：{e}")))?;
        if rows.len() >= max_rows {
            truncated = true;
            break;
        }
        let mut obj = serde_json::Map::new();
        for (i, header) in columns.iter().enumerate() {
            if let Some(v) = record.get(i) {
                obj.insert(header.clone(), serde_json::Value::String(v.to_string()));
            }
        }
        rows.push(obj);
    }
    Ok(SampledFile {
        columns,
        rows,
        truncated,
        format: fmt,
    })
}

fn sample_jsonl(
    path: &Path,
    max_rows: usize,
    fmt: SampleFormat,
) -> Result<SampledFile, AliothError> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| AliothError::BadRequest(format!("JSONL 读取失败：{e}")))?;
    let mut columns: Vec<String> = Vec::new();
    let mut rows = Vec::new();
    let mut truncated = false;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if rows.len() >= max_rows {
            truncated = true;
            break;
        }
        let obj: serde_json::Map<String, serde_json::Value> = serde_json::from_str(line)
            .map_err(|e| AliothError::BadRequest(format!("JSONL 行解析失败：{e}")))?;
        // serde_json::Map 默认为有序字典（键排序）⇒ columns 语义 = 排序去重，
        // 不引 `preserve_order` 特性（特性统一会改变全 workspace 的对象键序行为）。
        for k in obj.keys() {
            if !columns.iter().any(|c| c == k) {
                columns.push(k.clone());
            }
        }
        rows.push(obj);
    }
    Ok(SampledFile {
        columns,
        rows,
        truncated,
        format: fmt,
    })
}

fn sample_spreadsheet(
    path: &Path,
    max_rows: usize,
    header_row: usize,
    fmt: SampleFormat,
) -> Result<SampledFile, AliothError> {
    let mut workbook = calamine::open_workbook_auto(path)
        .map_err(|e| AliothError::BadRequest(format!("电子表格打开失败：{e}")))?;
    let sheet_name = workbook
        .sheet_names()
        .first()
        .cloned()
        .ok_or_else(|| AliothError::BadRequest("电子表格无工作表".into()))?;
    let range = workbook
        .worksheet_range(&sheet_name)
        .map_err(|e| AliothError::BadRequest(format!("工作表读取失败：{e}")))?;
    let mut rows_iter = range.rows();
    // 表头行按 `header_row`（1 起）取；前导标题行不成列（对齐装载期 headerRow）。
    let columns: Vec<String> = rows_iter
        .nth(header_row - 1)
        .map(|header| {
            header
                .iter()
                .enumerate()
                .map(|(i, c)| match c.to_string() {
                    s if s.trim().is_empty() => format!("column_{}", i + 1),
                    s => s.trim().to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let mut rows = Vec::new();
    let mut truncated = false;
    for row in rows_iter {
        if rows.len() >= max_rows {
            truncated = true;
            break;
        }
        let mut obj = serde_json::Map::new();
        for (i, header) in columns.iter().enumerate() {
            let cell = row.get(i);
            let value = match cell {
                Some(calamine::Data::Float(f)) => serde_json::Number::from_f64(*f)
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null),
                Some(calamine::Data::Int(i)) => {
                    serde_json::Value::Number(serde_json::Number::from(*i))
                }
                Some(calamine::Data::Bool(b)) => serde_json::Value::Bool(*b),
                Some(other) => serde_json::Value::String(other.to_string()),
                None => serde_json::Value::Null,
            };
            obj.insert(header.clone(), value);
        }
        rows.push(obj);
    }
    Ok(SampledFile {
        columns,
        rows,
        truncated,
        format: fmt,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_temp(dir: &Path, name: &str, content: &[u8]) -> std::path::PathBuf {
        let p = dir.join(name);
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(content).unwrap();
        p
    }

    #[test]
    fn detect_rejects_unknown_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let p = write_temp(tmp.path(), "data.txt", b"hello");
        assert!(detect_sample_format(&p).is_none());
    }

    #[test]
    fn detect_rejects_fake_xlsx_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let p = write_temp(tmp.path(), "fake.xlsx", b"not a zip");
        assert!(detect_sample_format(&p).is_none());
    }

    #[test]
    fn csv_samples_headers_and_rows_with_truncation() {
        let tmp = tempfile::tempdir().unwrap();
        let p = write_temp(
            tmp.path(),
            "a.csv",
            b"id,name,amount\n1,alice,10.5\n2,bob,20\n3,carol,30\n",
        );
        let s = sample_file(&p, 2, 1).unwrap();
        assert_eq!(s.format, SampleFormat::Csv);
        assert_eq!(s.columns, vec!["id", "name", "amount"]);
        assert_eq!(s.rows.len(), 2);
        assert_eq!(s.rows[0]["name"], serde_json::json!("alice"));
        assert!(s.truncated);
    }

    #[test]
    fn jsonl_samples_sorted_unique_columns() {
        let tmp = tempfile::tempdir().unwrap();
        let p = write_temp(
            tmp.path(),
            "a.jsonl",
            b"{\"b\":2,\"a\":1}\n{\"c\":3}\n{\"d\":4}\n",
        );
        let s = sample_file(&p, 10, 1).unwrap();
        assert_eq!(s.format, SampleFormat::Jsonl);
        assert_eq!(s.columns, vec!["a", "b", "c", "d"]);
        assert_eq!(s.rows.len(), 3);
        assert!(!s.truncated);
    }

    #[test]
    fn xlsx_samples_first_sheet_with_typed_cells() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("book.xlsx");
        let mut wb = rust_xlsxwriter::Workbook::new();
        let sheet = wb.add_worksheet();
        sheet.write(0, 0, "id").unwrap();
        sheet.write(0, 1, "name").unwrap();
        sheet.write(1, 0, 1).unwrap();
        sheet.write(1, 1, "alice").unwrap();
        sheet.write(2, 0, 2).unwrap();
        sheet.write(2, 1, "bob").unwrap();
        wb.save(&p).unwrap();
        let s = sample_file(&p, 10, 1).unwrap();
        assert_eq!(s.format, SampleFormat::Xlsx);
        assert_eq!(s.columns, vec!["id", "name"]);
        assert_eq!(s.rows[0]["name"], serde_json::json!("alice"));
        assert!(s.rows[0]["id"].is_number());
        assert!(!s.truncated);
    }

    #[test]
    fn blank_spreadsheet_header_cells_get_generated_names() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("book.xlsx");
        let mut wb = rust_xlsxwriter::Workbook::new();
        let sheet = wb.add_worksheet();
        sheet.write(0, 0, "id").unwrap();
        // B 列表头留空
        sheet.write(1, 0, 1).unwrap();
        sheet.write(1, 1, "x").unwrap();
        wb.save(&p).unwrap();
        let s = sample_file(&p, 10, 1).unwrap();
        assert_eq!(s.columns, vec!["id", "column_2"]);
        assert_eq!(s.rows[0]["column_2"], serde_json::json!("x"));
    }
}

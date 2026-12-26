//! 证据包独立核验器行为测试（Task 10）。
//!
//! 覆盖：合法包（有/无回执）、成员篡改、缺件、多余成员、重复/危险路径、
//! 保管链顺序断链、`contentDigest`/`packageDigest` 双哈希、错误回执与格式错误。
//! 测试只用标准 zip 解析与内存字节，不接触业务数据库。

use std::io::{Cursor, Read, Write};

use alioth_service_exchange_archive::evidence_package::{
    content_digest, verify_package, CustodyRecord, DigestMember, PackageMember, Receipt,
    VerificationReport, VerificationStatus, FORMAT_VERSION,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

const FIXTURE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

// ── 构建工具 ───────────────────────────────────────────────────────────────

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn pinned_timestamp() -> DateTime {
    DateTime::default()
}

#[derive(Clone)]
struct Member {
    path: String,
    kind: String,
    media_type: Option<String>,
    content: Vec<u8>,
}

fn member(path: &str, kind: &str, media_type: Option<&str>, content: &[u8]) -> Member {
    Member {
        path: path.to_string(),
        kind: kind.to_string(),
        media_type: media_type.map(str::to_string),
        content: content.to_vec(),
    }
}

fn custody_bytes(events: &[CustodyRecord]) -> Vec<u8> {
    let mut buf = Vec::new();
    for event in events {
        buf.extend_from_slice(
            serde_json::to_vec(event)
                .expect("custody 序列化")
                .as_slice(),
        );
        buf.push(b'\n');
    }
    buf
}

fn standard_custody() -> Vec<CustodyRecord> {
    vec![
        CustodyRecord {
            seq: 1,
            at: "2026-01-01T00:00:00Z".to_string(),
            action: "acquired".to_string(),
            actor: "4001".to_string(),
            evidence_ref: Some("5001".to_string()),
            note: None,
        },
        CustodyRecord {
            seq: 2,
            at: "2026-01-01T01:00:00Z".to_string(),
            action: "sealed".to_string(),
            actor: "4001".to_string(),
            evidence_ref: Some("5001".to_string()),
            note: None,
        },
    ]
}

fn standard_members() -> Vec<Member> {
    vec![
        member(
            "originals/5001/statement.txt",
            "original",
            Some("text/plain"),
            b"wire transfer 1000 CNY on 2026-01-01",
        ),
        member(
            "derived/5001/canonical.json",
            "derived",
            Some("application/json"),
            br#"{"amount":"1000.00","currency":"CNY"}"#,
        ),
        member(
            "custody.jsonl",
            "custody",
            Some("application/x-ndjson"),
            &custody_bytes(&standard_custody()),
        ),
        member(
            "report.html",
            "report",
            Some("text/html"),
            b"<html><body>escaped &amp; report</body></html>",
        ),
        member(
            "verification.json",
            "verification",
            Some("application/json"),
            br#"{"format":"cta-evidence-package/v1","status":"baseline-passed","checkedAt":"2026-01-01T00:00:00Z"}"#,
        ),
    ]
}

struct Built {
    bytes: Vec<u8>,
    manifest: Value,
    receipt: Receipt,
}

fn write_zip(entries: &[(String, Vec<u8>)], timestamp_for: &dyn Fn(&str) -> DateTime) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (path, content) in entries {
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(timestamp_for(path))
            .unix_permissions(0o600);
        writer.start_file(path, options).expect("写入成员");
        writer.write_all(content).expect("写入成员内容");
    }
    writer.finish().expect("完成 zip").into_inner()
}

/// 写入一个包含符号链接条目的包（zip 写入器拒绝重名，但允许 symlink）。
fn write_zip_with_symlink(
    entries: &[(String, Vec<u8>)],
    link_name: &str,
    link_target: &str,
) -> Vec<u8> {
    let mut ordered: Vec<(String, Option<Vec<u8>>)> = entries
        .iter()
        .map(|(path, content)| (path.clone(), Some(content.clone())))
        .collect();
    ordered.push((link_name.to_string(), None));
    ordered.sort_by(|left, right| left.0.cmp(&right.0));

    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (path, content) in ordered {
        match content {
            Some(content) => {
                let options = SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Deflated)
                    .last_modified_time(pinned_timestamp())
                    .unix_permissions(0o600);
                writer.start_file(&path, options).expect("写入成员");
                writer.write_all(&content).expect("写入成员内容");
            }
            None => {
                let options = SimpleFileOptions::default()
                    .last_modified_time(pinned_timestamp())
                    .unix_permissions(0o777);
                writer
                    .add_symlink(&path, link_target, options)
                    .expect("写入符号链接");
            }
        }
    }
    writer.finish().expect("完成 zip").into_inner()
}

fn read_entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).expect("读取 zip");
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).expect("成员索引");
        // zip 9：`ZipFile::name()` 返回 `Result<Cow<str>, ZipError>`。
        let path = file.name().expect("成员名").into_owned();
        let mut content = Vec::new();
        file.read_to_end(&mut content).expect("读取成员字节");
        entries.push((path, content));
    }
    entries
}

fn build(members: Vec<Member>) -> Built {
    let mut sorted = members;
    sorted.sort_by(|left, right| left.path.cmp(&right.path));

    let digest_members: Vec<DigestMember<'_>> = sorted
        .iter()
        .map(|m| DigestMember {
            path: &m.path,
            kind: &m.kind,
            media_type: m.media_type.as_deref(),
            content: &m.content,
        })
        .collect();
    let digest = content_digest(&digest_members);

    let manifest_members: Vec<PackageMember> = sorted
        .iter()
        .map(|m| PackageMember {
            path: m.path.clone(),
            kind: m.kind.clone(),
            size: m.content.len() as u64,
            sha256: sha256_hex(&m.content),
            media_type: m.media_type.clone(),
            source_ref: None,
        })
        .collect();

    let manifest = json!({
        "format": FORMAT_VERSION,
        "packageId": "1001",
        "caseId": "2001",
        "selectionId": "3001",
        "version": 1,
        "generatorVersion": "cta-evidence-package/v1+generator-1",
        "classification": "confidential",
        "sharePolicy": "case-members-only",
        "createdAt": "2026-01-01T00:00:00Z",
        "createdBy": "4001",
        "contentDigest": digest,
        "members": serde_json::to_value(&manifest_members).expect("manifest 成员"),
    });

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    entries.push((
        "manifest.json".to_string(),
        serde_json::to_vec_pretty(&manifest).expect("manifest 序列化"),
    ));
    for m in &sorted {
        entries.push((m.path.clone(), m.content.clone()));
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));

    let bytes = write_zip(&entries, &|_| pinned_timestamp());
    let package_digest = sha256_hex(&bytes);
    let receipt = Receipt {
        format: FORMAT_VERSION.to_string(),
        package_id: "1001".to_string(),
        version: 1,
        content_digest: digest,
        package_digest,
        generator_version: Some("cta-evidence-package/v1+generator-1".to_string()),
        sealed_at: Some("2026-01-01T00:00:00Z".to_string()),
        sealed_by: Some("4001".to_string()),
        classification: Some("confidential".to_string()),
        share_policy: Some("case-members-only".to_string()),
    };

    Built {
        bytes,
        manifest,
        receipt,
    }
}

fn standard_package() -> Built {
    build(standard_members())
}

fn issue_codes(report: &VerificationReport) -> Vec<String> {
    report
        .issues
        .iter()
        .map(|issue| issue.code.clone())
        .collect()
}

fn assert_has_issue(report: &VerificationReport, code: &str) {
    let codes = issue_codes(report);
    assert!(
        codes.iter().any(|candidate| candidate == code),
        "期望问题码 {code}，实际 {codes:?}"
    );
}

fn assert_issue_for(report: &VerificationReport, code: &str, member: &str) {
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.code == code && issue.member.as_deref() == Some(member)),
        "期望成员 {member} 的问题码 {code}，实际 {:?}",
        report
            .issues
            .iter()
            .map(|issue| (issue.code.as_str(), issue.member.as_deref()))
            .collect::<Vec<_>>()
    );
}

fn rewrite(bytes: &[u8], mutate: impl FnOnce(&mut Vec<(String, Vec<u8>)>)) -> Vec<u8> {
    let mut entries = read_entries(bytes);
    mutate(&mut entries);
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    write_zip(&entries, &|_| pinned_timestamp())
}

// ── 双哈希与合法包 ─────────────────────────────────────────────────────────

#[test]
fn content_digest_matches_pinned_vector() {
    let members = [
        DigestMember {
            path: "originals/1/a.txt",
            kind: "original",
            media_type: Some("text/plain"),
            content: b"hello",
        },
        DigestMember {
            path: "derived/1/b.json",
            kind: "derived",
            media_type: None,
            content: b"{}",
        },
    ];
    assert_eq!(
        content_digest(&members),
        "6342fae1876370f513183089e07872f6285f4b7f3f98afa834af115c40cad839"
    );
}

#[test]
fn valid_package_with_matching_receipt_is_verified() {
    let built = standard_package();
    assert_eq!(
        built.manifest["contentDigest"],
        built.receipt.content_digest
    );

    let report = verify_package(&built.bytes, Some(&built.receipt));
    assert_eq!(report.status, VerificationStatus::Verified);
    assert!(report.issues.is_empty(), "{:?}", issue_codes(&report));
    assert!(report.trusted_origin);
    assert_eq!(report.receipt_matched, Some(true));
    assert_eq!(report.package_digest, built.receipt.package_digest);
    assert_eq!(
        report.content_digest.as_deref(),
        Some(built.receipt.content_digest.as_str())
    );
    assert_eq!(report.members_checked, 5);
}

#[test]
fn valid_package_without_receipt_is_only_internal_consistent() {
    let built = standard_package();
    let report = verify_package(&built.bytes, None);
    assert_eq!(report.status, VerificationStatus::InternalConsistent);
    assert!(report.issues.is_empty(), "{:?}", issue_codes(&report));
    assert!(!report.trusted_origin);
    assert_eq!(report.receipt_matched, None);
}

// ── 篡改 / 缺件 / 多余 / 危险路径 ──────────────────────────────────────────

#[test]
fn tampered_member_content_is_detected() {
    let built = standard_package();
    let tampered = rewrite(&built.bytes, |entries| {
        for (path, content) in entries.iter_mut() {
            if path == "originals/5001/statement.txt" {
                let last = content.len() - 1;
                content[last] ^= 0x01;
            }
        }
    });

    let report = verify_package(&tampered, Some(&built.receipt));
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "member.digest-mismatch");
    assert_has_issue(&report, "content.digest-mismatch");
    assert_has_issue(&report, "receipt.package-digest-mismatch");
    assert!(!report.trusted_origin);
}

#[test]
fn missing_member_is_detected() {
    let built = standard_package();
    let missing = rewrite(&built.bytes, |entries| {
        entries.retain(|(path, _)| path != "derived/5001/canonical.json");
    });

    let report = verify_package(&missing, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "member.missing");
}

#[test]
fn unlisted_extra_member_is_detected() {
    let built = standard_package();
    let extra = rewrite(&built.bytes, |entries| {
        entries.push((
            "originals/9999/injected.txt".to_string(),
            b"injected bytes".to_vec(),
        ));
    });

    let report = verify_package(&extra, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "member.unlisted");
}

#[test]
fn duplicate_member_names_are_rejected() {
    // zip 写入器拒绝重名，用等长名称字节替换构造真实重名包。
    let entries = vec![
        ("dup/a.txt".to_string(), b"first".to_vec()),
        ("dup/b.txt".to_string(), b"second".to_vec()),
    ];
    let bytes = write_zip(&entries, &|_| pinned_timestamp());
    let duplicate = replace_bytes(&bytes, b"dup/b.txt", b"dup/a.txt");

    let report = verify_package(&duplicate, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "member.duplicate");
}

fn replace_bytes(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(from) {
            out.extend_from_slice(to);
            index += from.len();
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    out
}

#[test]
fn unsafe_paths_are_rejected() {
    for unsafe_name in [
        "../escape.txt",
        "/report.html",
        r"C:\report.html",
        "a/./b.txt",
        "a//b.txt",
    ] {
        let built = standard_package();
        let renamed = rewrite(&built.bytes, |entries| {
            for (path, _) in entries.iter_mut() {
                if path == "report.html" {
                    *path = unsafe_name.to_string();
                }
            }
        });

        let report = verify_package(&renamed, None);
        assert_eq!(report.status, VerificationStatus::Failed, "{unsafe_name}");
        assert_has_issue(&report, "member.unsafe-path");
    }
}

#[test]
fn directory_entries_are_rejected() {
    let built = standard_package();
    let with_dir = rewrite(&built.bytes, |entries| {
        entries.push(("originals/5001/".to_string(), Vec::new()));
    });

    let report = verify_package(&with_dir, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "member.directory-entry");
}

#[test]
fn missing_required_structure_is_detected() {
    let members: Vec<Member> = standard_members()
        .into_iter()
        .filter(|m| m.path != "report.html")
        .collect();
    let built = build(members);

    let report = verify_package(&built.bytes, Some(&built.receipt));
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "member.structure-missing");
}

// ── 保管链 ─────────────────────────────────────────────────────────────────

#[test]
fn custody_sequence_break_is_detected() {
    let built = standard_package();
    let broken = rewrite(&built.bytes, |entries| {
        for (path, content) in entries.iter_mut() {
            if path == "custody.jsonl" {
                *content = b"{\"seq\":1,\"at\":\"2026-01-01T00:00:00Z\",\"action\":\"acquired\",\"actor\":\"4001\"}\n{\"seq\":3,\"at\":\"2026-01-01T02:00:00Z\",\"action\":\"sealed\",\"actor\":\"4001\"}\n".to_vec();
            }
        }
    });

    let report = verify_package(&broken, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "custody.sequence-break");
}

#[test]
fn custody_time_regression_is_detected() {
    let built = standard_package();
    let broken = rewrite(&built.bytes, |entries| {
        for (path, content) in entries.iter_mut() {
            if path == "custody.jsonl" {
                *content = b"{\"seq\":1,\"at\":\"2026-01-02T00:00:00Z\",\"action\":\"acquired\",\"actor\":\"4001\"}\n{\"seq\":2,\"at\":\"2026-01-01T00:00:00Z\",\"action\":\"sealed\",\"actor\":\"4001\"}\n".to_vec();
            }
        }
    });

    let report = verify_package(&broken, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "custody.time-regression");
}

#[test]
fn custody_invalid_line_is_detected() {
    let built = standard_package();
    let broken = rewrite(&built.bytes, |entries| {
        for (path, content) in entries.iter_mut() {
            if path == "custody.jsonl" {
                *content = b"{\"seq\":1}\nnot-json\n".to_vec();
            }
        }
    });

    let report = verify_package(&broken, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "custody.invalid-line");
}

// ── 双哈希 / 回执 ──────────────────────────────────────────────────────────

#[test]
fn zip_byte_tampering_breaks_package_digest() {
    let built = standard_package();
    // 只改 DOS 时间戳：成员内容与 manifest 不变，ZIP 字节哈希变化由 packageDigest
    // 比对捕获，元数据漂移由确定性生成器契约捕获。
    let mut entries = read_entries(&built.bytes);
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let drift_bytes = write_zip(&entries, &|_| {
        DateTime::from_date_and_time(2001, 2, 3, 4, 5, 6).expect("合法时间戳")
    });
    assert_ne!(drift_bytes, built.bytes);

    let report = verify_package(&drift_bytes, Some(&built.receipt));
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "receipt.package-digest-mismatch");
    assert_has_issue(&report, "member.metadata-drift");
}

#[test]
fn wrong_receipt_digest_is_detected() {
    let built = standard_package();
    let mut receipt = built.receipt.clone();
    receipt.package_digest = sha256_hex(b"not-the-package");
    let report = verify_package(&built.bytes, Some(&receipt));
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "receipt.package-digest-mismatch");
    assert_eq!(report.receipt_matched, Some(false));
}

#[test]
fn wrong_receipt_identity_is_detected() {
    let built = standard_package();
    let mut receipt = built.receipt.clone();
    receipt.package_id = "9999".to_string();
    receipt.version = 2;
    let report = verify_package(&built.bytes, Some(&receipt));
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "receipt.package-id-mismatch");
    assert_has_issue(&report, "receipt.version-mismatch");
}

#[test]
fn receipt_parsing_round_trips() {
    let built = standard_package();
    let bytes = serde_json::to_vec_pretty(&built.receipt).expect("回执序列化");
    let parsed = Receipt::from_json_bytes(&bytes).expect("回执解析");
    assert_eq!(parsed, built.receipt);
    assert!(Receipt::from_json_bytes(b"{}").is_err());
}

// ── 格式错误（CLI 退出码 2 面）────────────────────────────────────────────

#[test]
fn malformed_manifest_is_an_input_error() {
    let built = standard_package();
    let broken = rewrite(&built.bytes, |entries| {
        for (path, content) in entries.iter_mut() {
            if path == "manifest.json" {
                *content = b"{not a manifest".to_vec();
            }
        }
    });

    let report = verify_package(&broken, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert!(report.has_input_error());
    assert_has_issue(&report, "input.invalid-manifest");
}

#[test]
fn missing_manifest_is_an_input_error() {
    let built = standard_package();
    let broken = rewrite(&built.bytes, |entries| {
        entries.retain(|(path, _)| path != "manifest.json");
    });

    let report = verify_package(&broken, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert!(report.has_input_error());
    assert_has_issue(&report, "input.missing-manifest");
}

#[test]
fn non_zip_bytes_are_an_input_error() {
    let report = verify_package(b"this is not a zip", None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert!(report.has_input_error());
    assert_has_issue(&report, "input.unreadable-zip");
}

// ── 数据驱动的篡改用例 ─────────────────────────────────────────────────────

#[test]
fn tamper_cases_are_all_detected() {
    let path = format!("{FIXTURE_DIR}/tamper-cases.json");
    let raw = std::fs::read(&path).expect("读取 tamper-cases.json");
    let cases: Value = serde_json::from_slice(&raw).expect("解析 tamper-cases.json");
    let cases = cases["cases"].as_array().expect("cases 数组");
    assert!(!cases.is_empty());

    for case in cases {
        let name = case["name"].as_str().expect("name");
        let mutation = case["mutation"].as_str().expect("mutation");
        let target = case["target"].as_str().expect("target");
        let expected = case["expectedIssue"].as_str().expect("expectedIssue");
        let built = standard_package();
        let tampered = apply_case(&built.bytes, mutation, target, case);
        let report = verify_package(&tampered, None);
        assert_eq!(report.status, VerificationStatus::Failed, "用例 {name}");
        assert!(
            issue_codes(&report).iter().any(|code| code == expected),
            "用例 {name} 期望 {expected}，实际 {:?}",
            issue_codes(&report)
        );
    }
}

fn apply_case(bytes: &[u8], mutation: &str, target: &str, case: &Value) -> Vec<u8> {
    match mutation {
        "flip-content" => rewrite(bytes, |entries| {
            for (path, content) in entries.iter_mut() {
                if path == target {
                    let last = content.len() - 1;
                    content[last] ^= 0x02;
                }
            }
        }),
        "drop-member" => rewrite(bytes, |entries| {
            entries.retain(|(path, _)| path != target);
        }),
        "add-extra" => rewrite(bytes, |entries| {
            entries.push((target.to_string(), b"injected".to_vec()));
        }),
        "duplicate-name" => {
            // 在内容之外追加一个与目标等长的诱饵名，再整体替换为目标名。
            let entries = read_entries(bytes);
            let mut poisoned = entries.clone();
            let decoy = equal_length_variant(target);
            poisoned.push((decoy.clone(), b"duplicate".to_vec()));
            poisoned.sort_by(|left, right| left.0.cmp(&right.0));
            let with_decoy = write_zip(&poisoned, &|_| pinned_timestamp());
            replace_bytes(&with_decoy, decoy.as_bytes(), target.as_bytes())
        }
        "rename-member" => {
            let replacement = case["replacement"].as_str().expect("replacement");
            rewrite(bytes, |entries| {
                for (path, _) in entries.iter_mut() {
                    if path == target {
                        *path = replacement.to_string();
                    }
                }
            })
        }
        "custody-sequence-gap" => rewrite(bytes, |entries| {
            for (path, content) in entries.iter_mut() {
                if path == target {
                    *content = b"{\"seq\":1,\"at\":\"2026-01-01T00:00:00Z\",\"action\":\"acquired\",\"actor\":\"4001\"}\n{\"seq\":3,\"at\":\"2026-01-01T02:00:00Z\",\"action\":\"sealed\",\"actor\":\"4001\"}\n".to_vec();
                }
            }
        }),
        "custody-time-regression" => rewrite(bytes, |entries| {
            for (path, content) in entries.iter_mut() {
                if path == target {
                    *content = b"{\"seq\":1,\"at\":\"2026-01-02T00:00:00Z\",\"action\":\"acquired\",\"actor\":\"4001\"}\n{\"seq\":2,\"at\":\"2026-01-01T00:00:00Z\",\"action\":\"sealed\",\"actor\":\"4001\"}\n".to_vec();
                }
            }
        }),
        "custody-invalid-line" => rewrite(bytes, |entries| {
            for (path, content) in entries.iter_mut() {
                if path == target {
                    *content = b"{\"seq\":1}\nnot-json\n".to_vec();
                }
            }
        }),
        other => panic!("未知篡改用例 {other}"),
    }
}

fn equal_length_variant(path: &str) -> String {
    let mut bytes = path.as_bytes().to_vec();
    // 把最后一个非分隔字符换成等长不同字符（'x' <-> 'y'）。
    for index in (0..bytes.len()).rev() {
        if bytes[index].is_ascii_alphabetic() {
            bytes[index] = if bytes[index] == b'x' { b'y' } else { b'x' };
            break;
        }
    }
    String::from_utf8(bytes).expect("等长名称")
}

// ── 已提交 fixture 与 CLI 冒烟面 ───────────────────────────────────────────

#[test]
fn committed_fixtures_verify_as_expected() {
    let package =
        std::fs::read(format!("{FIXTURE_DIR}/valid-package.zip")).expect("valid-package.zip");
    let receipt_bytes =
        std::fs::read(format!("{FIXTURE_DIR}/valid-receipt.json")).expect("valid-receipt.json");
    let receipt = Receipt::from_json_bytes(&receipt_bytes).expect("回执解析");

    let report = verify_package(&package, Some(&receipt));
    assert_eq!(
        report.status,
        VerificationStatus::Verified,
        "{:?}",
        issue_codes(&report)
    );

    let tampered =
        std::fs::read(format!("{FIXTURE_DIR}/tampered-package.zip")).expect("tampered-package.zip");
    let report = verify_package(&tampered, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_issue_for(
        &report,
        "member.digest-mismatch",
        "originals/5001/statement.txt",
    );
    assert_has_issue(&report, "content.digest-mismatch");
    assert!(!report.trusted_origin);
}

#[test]
#[ignore = "只在需要重生成提交 fixture 时运行：cargo test -- --ignored"]
fn regenerate_committed_fixtures() {
    let built = standard_package();
    std::fs::write(format!("{FIXTURE_DIR}/valid-package.zip"), &built.bytes)
        .expect("写入 valid-package.zip");
    let receipt = serde_json::to_vec_pretty(&built.receipt).expect("回执序列化");
    std::fs::write(format!("{FIXTURE_DIR}/valid-receipt.json"), receipt).expect("写入回执");

    let tampered = rewrite(&built.bytes, |entries| {
        for (path, content) in entries.iter_mut() {
            if path == "originals/5001/statement.txt" {
                let last = content.len() - 1;
                content[last] ^= 0x01;
            }
        }
    });
    std::fs::write(format!("{FIXTURE_DIR}/tampered-package.zip"), tampered)
        .expect("写入 tampered-package.zip");
}

// ── 加固用例（fix round 1）────────────────────────────────────────────────

#[test]
fn non_utf8_custody_fails_even_when_package_is_self_consistent() {
    let members: Vec<Member> = standard_members()
        .into_iter()
        .map(|mut member| {
            if member.path == "custody.jsonl" {
                member.content = b"\xff\xfe\x00not-utf8\n".to_vec();
            }
            member
        })
        .collect();
    let built = build(members);

    let report = verify_package(&built.bytes, Some(&built.receipt));
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_issue_for(&report, "custody.invalid-encoding", "custody.jsonl");
    assert!(!report.trusted_origin);
}

#[test]
fn non_utf8_verification_fails_even_when_package_is_self_consistent() {
    let members: Vec<Member> = standard_members()
        .into_iter()
        .map(|mut member| {
            if member.path == "verification.json" {
                member.content = b"\xff\xfe{}".to_vec();
            }
            member
        })
        .collect();
    let built = build(members);

    let report = verify_package(&built.bytes, Some(&built.receipt));
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_issue_for(
        &report,
        "verification.invalid-encoding",
        "verification.json",
    );
}

#[test]
fn symlink_member_is_rejected() {
    let built = standard_package();
    let entries = read_entries(&built.bytes);
    let with_link = write_zip_with_symlink(&entries, "originals/5001/link", "../outside");

    let report = verify_package(&with_link, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_issue_for(&report, "member.unsafe-type", "originals/5001/link");
}

#[test]
fn verification_format_is_required() {
    let cases: [(&str, &[u8]); 4] = [
        (
            "missing",
            br#"{"status":"baseline-passed","checkedAt":"2026-01-01T00:00:00Z"}"#,
        ),
        (
            "null",
            br#"{"format":null,"status":"baseline-passed","checkedAt":"2026-01-01T00:00:00Z"}"#,
        ),
        (
            "wrong-type",
            br#"{"format":1,"status":"baseline-passed","checkedAt":"2026-01-01T00:00:00Z"}"#,
        ),
        (
            "wrong-value",
            br#"{"format":"cta-evidence-package/v0","status":"baseline-passed","checkedAt":"2026-01-01T00:00:00Z"}"#,
        ),
    ];
    for (label, content) in cases {
        let members: Vec<Member> = standard_members()
            .into_iter()
            .map(|mut member| {
                if member.path == "verification.json" {
                    member.content = content.to_vec();
                }
                member
            })
            .collect();
        let built = build(members);

        let report = verify_package(&built.bytes, Some(&built.receipt));
        assert_eq!(report.status, VerificationStatus::Failed, "{label}");
        assert_has_issue(&report, "verification.invalid");
    }
}

#[test]
fn receipt_requires_sealing_metadata() {
    let built = standard_package();
    for field in [
        "generatorVersion",
        "sealedBy",
        "classification",
        "sharePolicy",
    ] {
        let mut receipt = built.receipt.clone();
        match field {
            "generatorVersion" => receipt.generator_version = None,
            "sealedBy" => receipt.sealed_by = None,
            "classification" => receipt.classification = None,
            "sharePolicy" => receipt.share_policy = None,
            other => panic!("未知回执字段 {other}"),
        }
        let report = verify_package(&built.bytes, Some(&receipt));
        assert_eq!(report.status, VerificationStatus::Failed, "{field}");
        assert_has_issue(&report, "receipt.missing-metadata");
        assert_eq!(report.receipt_matched, Some(false));
    }

    let mut receipt = built.receipt.clone();
    receipt.classification = Some("   ".to_string());
    let report = verify_package(&built.bytes, Some(&receipt));
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "receipt.missing-metadata");

    let mut receipt = built.receipt.clone();
    receipt.sealed_at = None;
    let report = verify_package(&built.bytes, Some(&receipt));
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "receipt.missing-metadata");

    let mut receipt = built.receipt.clone();
    receipt.sealed_at = Some("2026-01-01".to_string());
    let report = verify_package(&built.bytes, Some(&receipt));
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "receipt.invalid-sealed-at");
}

#[test]
fn reordered_members_fail_even_without_receipt() {
    let built = standard_package();
    let mut entries = read_entries(&built.bytes);
    entries.reverse();
    let reversed = write_zip(&entries, &|_| pinned_timestamp());
    assert_ne!(reversed, built.bytes);

    let report = verify_package(&reversed, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_has_issue(&report, "member.order-drift");
}

#[test]
fn manifest_must_not_embed_package_digest() {
    let built = standard_package();
    let poisoned = {
        let mut entries = read_entries(&built.bytes);
        for (path, content) in entries.iter_mut() {
            if path == "manifest.json" {
                let mut value: Value = serde_json::from_slice(content).expect("manifest");
                value["packageDigest"] = json!(built.receipt.package_digest);
                *content = serde_json::to_vec_pretty(&value).expect("manifest 序列化");
            }
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        write_zip(&entries, &|_| pinned_timestamp())
    };

    let report = verify_package(&poisoned, None);
    assert_eq!(report.status, VerificationStatus::Failed);
    assert_issue_for(
        &report,
        "manifest.package-digest-in-package",
        "manifest.json",
    );
}

// ── CLI 真实退出码 ─────────────────────────────────────────────────────────

fn cli_binary() -> &'static str {
    env!("CARGO_BIN_EXE_verify-evidence-package")
}

fn run_cli(args: &[&str]) -> std::process::Output {
    std::process::Command::new(cli_binary())
        .args(args)
        .output()
        .expect("运行 verify-evidence-package")
}

#[test]
fn cli_exits_zero_for_verified_package() {
    let package = format!("{FIXTURE_DIR}/valid-package.zip");
    let receipt = format!("{FIXTURE_DIR}/valid-receipt.json");
    let output = run_cli(&[&package, "--receipt", &receipt]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("receipt: matched"), "{stdout}");
    assert!(stdout.contains("result: verified"), "{stdout}");
}

#[test]
fn cli_exits_zero_for_internal_consistent_package() {
    let package = format!("{FIXTURE_DIR}/valid-package.zip");
    let output = run_cli(&[&package]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("result: internal-consistent"), "{stdout}");
    assert!(stdout.contains("origin: not established"), "{stdout}");
}

#[test]
fn cli_exits_one_for_failed_package() {
    let package = format!("{FIXTURE_DIR}/tampered-package.zip");
    let output = run_cli(&[&package]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("result: failed"), "{stdout}");
    assert!(stdout.contains("member.digest-mismatch"), "{stdout}");
}

#[test]
fn cli_exits_two_for_input_error() {
    let path = std::env::temp_dir().join(format!(
        "cta-evidence-input-error-{}.zip",
        std::process::id()
    ));
    std::fs::write(&path, b"this is not a zip").expect("写入坏输入");
    let output = run_cli(&[path.to_str().expect("临时路径")]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let _ = std::fs::remove_file(&path);
    assert_eq!(output.status.code(), Some(2), "{stdout}");
    assert!(stdout.contains("input.unreadable-zip"), "{stdout}");
    assert!(stdout.contains("result: failed"), "{stdout}");
}

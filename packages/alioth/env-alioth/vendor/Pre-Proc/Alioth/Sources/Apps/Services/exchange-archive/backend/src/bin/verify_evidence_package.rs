//! 独立证据包核验 CLI（无业务数据库、不执行包内脚本）。
//!
//! 用法：`verify-evidence-package <package.zip> [--receipt <receipt.json>]`
//!
//! 退出码：
//! - `0` — `verified`（包内自洽且回执的双哈希/包号/版本全部匹配）或
//!   `internal-consistent`（无回执/无服务端记录，仅包内一致；来源可信性未建立）；
//! - `1` — `failed`（篡改/缺件/危险路径/断链/回执不符）；
//! - `2` — 输入/格式错误（文件不可读、ZIP 或 manifest/回执不可解析）。

use std::process::ExitCode;

use alioth_service_exchange_archive::evidence_package::{
    verify_package, Receipt, VerificationReport, VerificationStatus, FORMAT_VERSION,
};

const USAGE: &str = "用法: verify-evidence-package <package.zip> [--receipt <receipt.json>]

核验 cta-evidence-package/v1 证据包：检查路径安全、成员哈希、内容/ZIP 双哈希、
保管链顺序与 manifest 引用；可选回执用于确认包号、版本与双哈希。

退出码: 0=verified 或 internal-consistent（无回执，来源未建立）, 1=核验失败, 2=输入/格式错误";

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("verify-evidence-package: {message}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }

    let mut package_path: Option<String> = None;
    let mut receipt_path: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--receipt" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--receipt 缺少回执文件路径".to_string())?;
                receipt_path = Some(value.clone());
            }
            flag if flag.starts_with('-') => {
                return Err(format!("未知参数 {flag}\n{USAGE}"));
            }
            value => {
                if package_path.is_some() {
                    return Err(format!("只接受一个证据包路径\n{USAGE}"));
                }
                package_path = Some(value.to_string());
            }
        }
        index += 1;
    }

    let package_path = package_path.ok_or_else(|| format!("缺少 <package.zip>\n{USAGE}"))?;
    let package_bytes = std::fs::read(&package_path)
        .map_err(|error| format!("读取 {package_path} 失败：{error}"))?;

    let receipt = match receipt_path.as_deref() {
        Some(path) => {
            let bytes =
                std::fs::read(path).map_err(|error| format!("读取 {path} 失败：{error}"))?;
            Some(Receipt::from_json_bytes(&bytes).map_err(|error| format!("{path}: {error}"))?)
        }
        None => None,
    };

    let report = verify_package(&package_bytes, receipt.as_ref());
    print_report(&report);
    Ok(exit_code(&report))
}

fn exit_code(report: &VerificationReport) -> ExitCode {
    // 输入/格式错误优先（报告状态同为 Failed，但 CLI 语义是 2）。
    if report.has_input_error() {
        ExitCode::from(2)
    } else if report.status == VerificationStatus::Failed {
        ExitCode::from(1)
    } else {
        // Verified 与 InternalConsistent 都是「核验运行成功」；后者不构成来源可信结论。
        ExitCode::SUCCESS
    }
}

fn print_report(report: &VerificationReport) {
    println!("format: {FORMAT_VERSION}");
    println!(
        "package: {} version {}",
        report.package_id.as_deref().unwrap_or("-"),
        report
            .version
            .map(|version| version.to_string())
            .unwrap_or_else(|| "-".to_string())
    );
    println!("members: {} checked", report.members_checked);
    println!(
        "contentDigest: {}",
        report.content_digest.as_deref().unwrap_or("unavailable")
    );
    println!("packageDigest: {}", report.package_digest);
    match report.receipt_matched {
        None => println!("receipt: absent"),
        Some(true) => println!("receipt: matched"),
        Some(false) => println!("receipt: mismatched"),
    }
    if !report.receipt_present && report.package_id.is_some() {
        println!("origin: not established (no receipt; internal consistency only)");
    }
    for issue in &report.issues {
        match issue.member.as_deref() {
            Some(member) => println!("issue: [{}] {}: {}", issue.code, member, issue.message),
            None => println!("issue: [{}] {}", issue.code, issue.message),
        }
    }
    println!("result: {}", report.status.as_str());
}

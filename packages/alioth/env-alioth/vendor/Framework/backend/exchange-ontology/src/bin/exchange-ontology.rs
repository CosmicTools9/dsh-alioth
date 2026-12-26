//! exchange-ontology CLI — 供 OMP / AppAgent / EmpAgent / 运维在**执行期**读取同一份
//! Framework 静态本体，并复用共享的关系判定实现（不复制解析逻辑）。
//!
//! 用法:
//!   exchange-ontology meta
//!   exchange-ontology concepts [q] [limit]
//!   exchange-ontology concept <table>
//!   exchange-ontology relations [q] [limit]
//!   exchange-ontology semantics [q] [limit]
//!   exchange-ontology decide <source> <relation> [left_key_value] [right_key_value]
//!   exchange-ontology semantic-packet [jsonld|turtle] [--limit N] [--out path]
//!   exchange-ontology semantic-packet validate <jsonld-file>
//!
//! 全局参数: `--root <repo-root>`（缺省 = 本仓根；也可用 env `ALIOTH_EXCHANGE_ONTOLOGY_DIR`）。
//! 输出统一 JSON；退出码 0 成功 / 1 读取失败 / 2 用法错误。

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::UNIX_EPOCH;

use exchange_ontology::{
    bound_package_jsonld, bound_package_turtle, default_root, exchange_act_jsonld,
    exchange_act_turtle, external_package_jsonld, external_package_turtle,
    validate_semantic_packet_json, ExchangeOntology,
};
use runtime_contract::exchange::{BoundPackage, ExchangeAct, ExternalPackage};
use serde_json::json;

fn usage() -> ExitCode {
    eprintln!(
        "用法: exchange-ontology [--root <repo-root>] \
         <meta|concepts|concept|relations|semantics|decide|semantic-packet|exchange-package> [args...]\n         semantic-packet validate <jsonld-file>\n         exchange-package <jsonld|turtle> <act|external|bound> <input.json> [--out <path>]"
    );
    ExitCode::from(2)
}

fn package_usage() -> ExitCode {
    eprintln!(
        "用法: exchange-ontology exchange-package <jsonld|turtle> <act|external|bound> <input.json> [--out <path>]"
    );
    ExitCode::from(2)
}

fn run_exchange_package(args: &[String]) -> ExitCode {
    let mut index = 0;
    let mut format = "jsonld";
    if matches!(args.first().map(String::as_str), Some("jsonld" | "turtle")) {
        format = args[0].as_str();
        index = 1;
    }
    let Some(kind) = args.get(index).map(String::as_str) else {
        return package_usage();
    };
    let Some(input) = args.get(index + 1).map(String::as_str) else {
        return package_usage();
    };
    index += 2;
    if !matches!(kind, "act" | "external" | "bound") {
        return package_usage();
    }
    let mut out: Option<PathBuf> = None;
    while index < args.len() {
        match args[index].as_str() {
            "--out" => {
                let Some(value) = args.get(index + 1) else {
                    return package_usage();
                };
                out = Some(PathBuf::from(value));
                index += 2;
            }
            other => {
                eprintln!("未知参数: {other}");
                return package_usage();
            }
        }
    }
    let text = match std::fs::read_to_string(input) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("读取失败（{input}）: {error}");
            return ExitCode::from(1);
        }
    };
    let rendered = match kind {
        "act" => match serde_json::from_str::<ExchangeAct>(&text) {
            Ok(act) => {
                if let Err(report) = act.validate() {
                    let _ = print_json(&serde_json::to_value(&report).unwrap_or_default());
                    return ExitCode::from(1);
                }
                if format == "jsonld" {
                    exchange_act_jsonld(&act)
                } else {
                    exchange_act_turtle(&act)
                }
            }
            Err(error) => {
                eprintln!("ExchangeAct 解析失败: {error}");
                return ExitCode::from(1);
            }
        },
        "external" => match serde_json::from_str::<ExternalPackage>(&text) {
            Ok(package) => {
                if let Err(report) = package.validate() {
                    let _ = print_json(&serde_json::to_value(&report).unwrap_or_default());
                    return ExitCode::from(1);
                }
                if format == "jsonld" {
                    external_package_jsonld(&package)
                } else {
                    external_package_turtle(&package)
                }
            }
            Err(error) => {
                eprintln!("ExternalPackage 解析失败: {error}");
                return ExitCode::from(1);
            }
        },
        "bound" => match serde_json::from_str::<BoundPackage>(&text) {
            Ok(package) => {
                if let Err(report) = package.validate() {
                    let _ = print_json(&serde_json::to_value(&report).unwrap_or_default());
                    return ExitCode::from(1);
                }
                if format == "jsonld" {
                    bound_package_jsonld(&package)
                } else {
                    bound_package_turtle(&package)
                }
            }
            Err(error) => {
                eprintln!("BoundPackage 解析失败: {error}");
                return ExitCode::from(1);
            }
        },
        _ => return package_usage(),
    };
    let text = match rendered {
        Ok(text) => text,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(1);
        }
    };
    if let Some(path) = out {
        if let Err(error) = std::fs::write(&path, text.as_bytes()) {
            eprintln!("写入失败（{}）: {error}", path.display());
            return ExitCode::from(1);
        }
        print_json(&json!({
            "format": format,
            "kind": kind,
            "out": path.display().to_string(),
            "bytes": text.len(),
        }))
    } else {
        println!("{text}");
        ExitCode::SUCCESS
    }
}

fn print_json(value: &serde_json::Value) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("JSON 序列化失败: {error}");
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut root: PathBuf = std::env::var("ALIOTH_EXCHANGE_ONTOLOGY_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_root);
    if let Some(index) = args.iter().position(|arg| arg == "--root") {
        if index + 1 >= args.len() {
            return usage();
        }
        root = PathBuf::from(args.remove(index + 1));
        args.remove(index);
    }
    if args.is_empty() {
        return usage();
    }
    let command = args.remove(0);
    if command == "exchange-package" {
        return run_exchange_package(&args);
    }
    let ontology = match ExchangeOntology::load(&root) {
        Ok(ontology) => ontology,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(1);
        }
    };

    match command.as_str() {
        "meta" => {
            let snapshot = ontology.snapshot();
            let stamps: Vec<serde_json::Value> = ontology
                .stamps()
                .iter()
                .map(|stamp| {
                    let modified = stamp
                        .modified
                        .duration_since(UNIX_EPOCH)
                        .map(|duration| duration.as_secs())
                        .unwrap_or(0);
                    json!({
                        "path": stamp.path.display().to_string(),
                        "bytes": stamp.bytes,
                        "modified_unix": modified,
                    })
                })
                .collect();
            print_json(&json!({
                "contract_version": snapshot.contract_version,
                "model_version": snapshot.model_version,
                "package_id": snapshot.package_id,
                "producer": format!("{}@{}", snapshot.producer.name, snapshot.producer.version),
                "counts": ontology.counts(),
                "mechanisms": ontology.mechanism_counts(),
                "lifecycle_relations": ontology.lifecycle_relation_count(),
                "junction_relations": ontology.junction_relation_count(),
                "dimensions": ontology.dimension_names(),
                "artifacts": stamps,
            }))
        }
        "concepts" => {
            let q = args.first().map(String::as_str).unwrap_or_default();
            let limit = args
                .get(1)
                .and_then(|value| value.parse().ok())
                .unwrap_or(50);
            let (total, items) = ontology.concept_page(q, 0, limit);
            print_json(&json!({ "total": total, "items": items }))
        }
        "concept" => {
            let Some(table) = args.first() else {
                return usage();
            };
            match ontology.concept_detail(table) {
                Some(detail) => print_json(&json!(detail)),
                None => {
                    eprintln!("概念不存在: {table}");
                    ExitCode::from(1)
                }
            }
        }
        "relations" => {
            let q = args.first().map(String::as_str).unwrap_or_default();
            let limit = args
                .get(1)
                .and_then(|value| value.parse().ok())
                .unwrap_or(50);
            let (total, items) = ontology.relation_page(q, "", "", "", 0, limit);
            print_json(&json!({ "total": total, "items": items }))
        }
        "semantics" => {
            let q = args.first().map(String::as_str).unwrap_or_default();
            let limit = args
                .get(1)
                .and_then(|value| value.parse().ok())
                .unwrap_or(50);
            match ontology.query(&json!({"action": "semantics", "q": q, "limit": limit})) {
                Ok(output) => print_json(&output),
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::from(1)
                }
            }
        }
        "semantic-packet" => {
            if args.first().map(String::as_str) == Some("validate") {
                let Some(path) = args.get(1) else {
                    return usage();
                };
                let text = match std::fs::read_to_string(path) {
                    Ok(text) => text,
                    Err(error) => {
                        eprintln!("读取失败（{path}）: {error}");
                        return ExitCode::from(1);
                    }
                };
                let report = validate_semantic_packet_json(&text);
                let valid = report.valid;
                let exit = print_json(&serde_json::to_value(&report).unwrap_or_default());
                if exit != ExitCode::SUCCESS {
                    return exit;
                }
                return if valid {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                };
            }
            let mut format = "jsonld".to_string();
            let mut limit = None;
            let mut out: Option<PathBuf> = None;
            let mut index = 0;
            while index < args.len() {
                match args[index].as_str() {
                    "jsonld" | "turtle" => {
                        format = args[index].clone();
                        index += 1;
                    }
                    "--limit" => {
                        let Some(value) = args.get(index + 1) else {
                            return usage();
                        };
                        match value.parse::<usize>() {
                            Ok(value) if value > 0 => limit = Some(value),
                            _ => return usage(),
                        }
                        index += 2;
                    }
                    "--out" => {
                        let Some(value) = args.get(index + 1) else {
                            return usage();
                        };
                        out = Some(PathBuf::from(value));
                        index += 2;
                    }
                    _ => return usage(),
                }
            }
            let packet = ontology.semantic_packet(limit);
            let text = match format.as_str() {
                "jsonld" => match packet.to_jsonld() {
                    Ok(text) => text,
                    Err(error) => {
                        eprintln!("{error}");
                        return ExitCode::from(1);
                    }
                },
                "turtle" => packet.to_turtle(),
                _ => return usage(),
            };
            if let Some(path) = out {
                if let Err(error) = std::fs::write(&path, text.as_bytes()) {
                    eprintln!("写入失败（{}）: {error}", path.display());
                    return ExitCode::from(1);
                }
                print_json(&json!({
                    "format": format,
                    "out": path.display().to_string(),
                    "bytes": text.len(),
                }))
            } else {
                println!("{text}");
                ExitCode::SUCCESS
            }
        }
        "decide" => {
            if args.len() < 2 {
                return usage();
            }
            let source = &args[0];
            let relation = &args[1];
            let left = args.get(2).map(String::as_str);
            let right = args.get(3).map(String::as_str);
            print_json(&json!(ontology.decide_result(source, relation, left, right)))
        }
        _ => usage(),
    }
}

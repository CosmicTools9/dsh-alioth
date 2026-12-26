//! `exchange-schema` — machine-readable JSON Schema export for the exchange contract.
//!
//! Why: the Rust types in `runtime_contract::exchange` are the single source for
//! the JSON Schema and the `@alioth/api` TypeScript types. This binary emits one
//! deterministic document containing every named definition reachable from the
//! three package roots, the exchange act aggregate and the read-only graph
//! projection root.
//!
//! Usage: `exchange-schema [--out <FILE>]` (default stdout).
//! Exit codes: 0 = success; 1 = serialization/write failure or unknown argument.

use runtime_contract::exchange::{
    BoundPackage, ExchangeAct, ExternalPackage, GraphProjection, GraphQuery, ModelSnapshot,
    ValidationReport, CONTRACT_VERSION,
};
use schemars::{schema_for, JsonSchema};
use serde_json::{json, Map, Value};

/// Synthetic root used only to make every public exchange type reachable from
/// one `schema_for!` call. Its own object schema is discarded; only `$defs` is
/// exported.
#[derive(JsonSchema)]
#[allow(dead_code)]
struct ExchangeContractDocument {
    model_snapshot: ModelSnapshot,
    external_package: ExternalPackage,
    bound_package: BoundPackage,
    exchange_act: ExchangeAct,
    validation_report: ValidationReport,
    graph_projection: GraphProjection,
    graph_query: GraphQuery,
}

fn main() {
    let schema = schema_for!(ExchangeContractDocument);
    let value = match serde_json::to_value(&schema) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("exchange-schema: schema serialization failed: {error}");
            std::process::exit(1);
        }
    };

    let defs = value
        .get("$defs")
        .cloned()
        .or_else(|| value.get("definitions").cloned())
        .unwrap_or_else(|| Value::Object(Map::new()));
    let schema_uri = value
        .get("$schema")
        .cloned()
        .unwrap_or_else(|| json!("https://json-schema.org/draft/2020-12/schema"));

    let document = json!({
        "contract": {
            "version": CONTRACT_VERSION,
            "$schema": schema_uri,
            "$defs": defs,
        }
    });

    let mut text = match serde_json::to_string_pretty(&document) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("exchange-schema: document serialization failed: {error}");
            std::process::exit(1);
        }
    };
    text.push('\n');

    let mut args = std::env::args().skip(1);
    let mut out: Option<String> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => {
                out = args.next();
                if out.is_none() {
                    eprintln!("exchange-schema: --out requires a path");
                    std::process::exit(1);
                }
            }
            other => {
                eprintln!("exchange-schema: unknown argument {other} (usage: exchange-schema [--out <FILE>])");
                std::process::exit(1);
            }
        }
    }

    match out {
        Some(path) => {
            if let Some(dir) = std::path::Path::new(&path).parent() {
                if !dir.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(dir);
                }
            }
            if let Err(error) = std::fs::write(&path, text.as_bytes()) {
                eprintln!("exchange-schema: write failed {path}: {error}");
                std::process::exit(1);
            }
        }
        None => print!("{text}"),
    }
}

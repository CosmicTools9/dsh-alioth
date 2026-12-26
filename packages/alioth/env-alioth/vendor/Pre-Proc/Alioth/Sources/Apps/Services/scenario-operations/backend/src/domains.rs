//! 父链五域继承（L/C/G/P/F，visited 防环）。
//!
//! 纯读投影：不持有任何状态机或状态阀值；`GET /targets/{id}/domains` 的唯一实现。

use common::AliothError;
use sqlx::PgPool;
use std::collections::BTreeMap;

use crate::models::{Scenario, Target};
use crate::repositories::read_entity;

pub const DOMAIN_KEYS: [&str; 5] = ["L", "C", "G", "P", "F"];

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainProvenance {
    pub key: String,
    pub value: Option<String>,
    /// `direct` / `inherited` / `missing`
    pub provenance: String,
    /// 来源节点（`target:<id>` / `scenario:<id>`）。
    pub source: Option<String>,
    pub missing_reason: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChainNode {
    pub kind: String,
    pub id: String,
    pub code: Option<String>,
    pub domains: Option<serde_json::Value>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainResolution {
    pub target_id: String,
    pub domains: Vec<DomainProvenance>,
    pub chain: Vec<ChainNode>,
}

fn domain_map(v: &Option<serde_json::Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(obj) = v.as_ref().and_then(|v| v.as_object()) {
        for key in DOMAIN_KEYS {
            if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
                if !s.trim().is_empty() {
                    out.insert(key.to_string(), s.to_string());
                }
            }
        }
    }
    out
}

fn parse_id(raw: &str, what: &str) -> Result<i64, AliothError> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| AliothError::BadRequest(format!("{what} 非法 string id: {raw}")))
}

/// `GET /targets/{id}/domains`：目标 → 上级目标 → 想定 → 上级想定，逐级至根；
/// visited 检出循环 ⇒ 409（不设固定层数）。
pub async fn resolve_domains(
    pool: &PgPool,
    target_id: i64,
) -> Result<DomainResolution, AliothError> {
    let mut chain: Vec<ChainNode> = Vec::new();
    let mut visited: Vec<(String, i64)> = Vec::new();
    let mut values: BTreeMap<String, (String, String)> = BTreeMap::new();

    enum Node {
        Target(Box<Target>),
        Scenario(Box<Scenario>),
    }

    let target = read_entity::<Target>(pool, target_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("target {target_id} 不存在")))?;
    let mut current = Node::Target(Box::new(target));
    loop {
        let (kind, id, code, domains, next) = match &current {
            Node::Target(t) => {
                let mut next = match t.parent_target_id.as_deref() {
                    Some(p) => {
                        let pid = parse_id(p, "parentTargetId")?;
                        read_entity::<Target>(pool, pid)
                            .await?
                            .map(|t| Node::Target(Box::new(t)))
                    }
                    None => None,
                };
                if next.is_none() {
                    if let Some(sid) = t.scenario_id.as_deref() {
                        let sid = parse_id(sid, "scenarioId")?;
                        next = read_entity::<Scenario>(pool, sid)
                            .await?
                            .map(|s| Node::Scenario(Box::new(s)));
                    }
                }
                ("target", t.id, t.code.clone(), t.domains.clone(), next)
            }
            Node::Scenario(s) => {
                let next = match s.parent_scenario_id.as_deref() {
                    Some(p) => {
                        let pid = parse_id(p, "parentScenarioId")?;
                        read_entity::<Scenario>(pool, pid).await?
                    }
                    None => None,
                };
                (
                    "scenario",
                    s.id,
                    s.code.clone(),
                    s.domains.clone(),
                    next.map(|s| Node::Scenario(Box::new(s))),
                )
            }
        };
        if visited.iter().any(|(k, i)| k == kind && *i == id) {
            let mut nodes: Vec<String> = visited.iter().map(|(k, i)| format!("{k}:{i}")).collect();
            nodes.push(format!("{kind}:{id}"));
            return Err(AliothError::Conflict(format!(
                "五域继承链检出循环，拒绝解析：{}",
                nodes.join(" → ")
            )));
        }
        visited.push((kind.to_string(), id));
        chain.push(ChainNode {
            kind: kind.to_string(),
            id: id.to_string(),
            code: code.clone(),
            domains: domains.clone(),
        });
        for (key, value) in domain_map(&domains) {
            values
                .entry(key)
                .or_insert_with(|| (value, format!("{kind}:{id}")));
        }
        match next {
            Some(n) => current = n,
            None => break,
        }
    }

    let domains = DOMAIN_KEYS
        .iter()
        .map(|key| match values.get(*key) {
            Some((value, source)) => {
                let direct = source == &format!("target:{target_id}");
                DomainProvenance {
                    key: (*key).to_string(),
                    value: Some(value.clone()),
                    provenance: if direct { "direct" } else { "inherited" }.to_string(),
                    source: Some(source.clone()),
                    missing_reason: None,
                }
            }
            None => DomainProvenance {
                key: (*key).to_string(),
                value: None,
                provenance: "missing".to_string(),
                source: None,
                missing_reason: Some("父链至根仍无该域值".to_string()),
            },
        })
        .collect();

    Ok(DomainResolution {
        target_id: target_id.to_string(),
        domains,
        chain,
    })
}

use actix_web::{web, HttpRequest, HttpResponse};
use sqlx::PgPool;
use std::collections::HashMap;

pub async fn evaluate(
    req_http: HttpRequest,
    pool: web::Data<PgPool>,
    body: web::Json<ngac_contract::PdpEvaluateRequest>,
) -> HttpResponse {
    let req = body.into_inner();
    if let Err(resp) = super::enforce_decision_subject(&req_http, req.user_id) {
        return resp;
    }
    // 属权点查表参覆盖（narrow + harden）：请求映射（主体可控输入，服务端白名单化：
    // 上限/正则/继承族成员目录校验）→ SSO 自有注册表 → NULL。映射仅影响点查目标表
    // （性能路径），不改判定语义。
    let tables = validated_resource_tables(pool.get_ref(), &req.resource_tables).await;
    let decision_type = req
        .decision
        .resource
        .split_once(':')
        .map(|(kind, _)| kind)
        .unwrap_or(&req.decision.resource);
    let decision_req = ngac_contract::PdpCheckRequest {
        user_id: req.user_id,
        resource: req.decision.resource.clone(),
        action: req.decision.action.clone(),
    };
    let decide_table = tables.get(decision_type).map(String::as_str);
    let db = pool.get_ref();
    let decide_fut = super::decide::evaluate_decision(db, &decision_req, decide_table);
    let list_futs = req.list_types.iter().map(|resource_type| {
        let list_req = ngac_contract::PdpListRequest {
            user_id: req.user_id,
            resource_type: resource_type.clone(),
            action: req.decision.action.clone(),
        };
        let list_table = tables.get(resource_type.as_str()).map(String::as_str);
        async move { super::list::evaluate_list(db, &list_req, list_table).await }
    });
    let lists_fut = futures::future::join_all(list_futs);
    let columns_fut = async {
        if req.columns {
            let resource_type = req
                .decision
                .resource
                .split_once(':')
                .map(|(kind, _)| kind)
                .unwrap_or(&req.decision.resource);
            let columns_req = ngac_contract::PdpColumnsRequest {
                user_id: req.user_id,
                resource_type: resource_type.to_string(),
            };
            super::list::evaluate_columns(db, &columns_req)
                .await
                .map(Some)
        } else {
            Ok(None)
        }
    };
    let ((decision, verdict), list_results, columns_result) =
        tokio::join!(decide_fut, lists_fut, columns_fut);
    super::audit_decision(
        pool.clone(),
        req.user_id,
        &req.decision.resource,
        &req.decision.action,
        verdict,
        &req_http,
    );
    let mut lists = Vec::with_capacity(req.list_types.len());
    let mut list_errors = Vec::with_capacity(req.list_types.len());
    for result in list_results {
        match result {
            Ok(response) => {
                lists.push(response);
                list_errors.push(None);
            }
            Err(e) => {
                let reason = evaluation_error("list", e);
                lists.push(ngac_contract::PdpListResponse {
                    permitted: false,
                    reason: reason.clone(),
                    visible_ids: None,
                    params: None,
                });
                list_errors.push(Some(reason));
            }
        }
    }
    let (columns, columns_error) = match columns_result {
        Ok(columns) => (columns, None),
        Err(e) => (None, Some(evaluation_error("columns", e))),
    };
    HttpResponse::Ok().json(ngac_contract::PdpEvaluateResponse {
        decision,
        lists,
        list_errors,
        columns,
        columns_error,
    })
}

fn evaluation_error(stage: &str, error: common::AliothError) -> String {
    log::error!("PDP evaluation {stage} failed: {error}");
    format!("{stage} evaluation failed: {error}")
}

/// 请求表映射上限（防御性；请求至多 decision + list 类型数）。
const RESOURCE_TABLES_MAX: usize = 32;

/// 校验请求映射（delta `evaluate-request-table-override`；harden 变更收紧）。
///
/// `resource_tables` 按被判定主体可控的**不可信输入**处理（端点接受自然人 token，
/// Gateway 转发用户 bearer——来源善意不参与校验依据）。三段校验：
/// 1. 条目数超上限 ⇒ 整表丢弃（保守 + 告警）；
/// 2. 表名 MUST 匹配 `^zc_id_[A-Za-z0-9_-]+$`（字符级判定，零 regex 依赖）——
///    非法条目丢弃；
/// 3. **继承族成员目录校验**：正则合法条目（去重）一次查询核对 ∈
///    `isahl.zc_id_lifecycle` 递归后代（`pg_inherits` + `to_regclass`，NULL 安全）；
///    非族/不存在条目丢弃——族外表走 `gen_next_uid(table_code)` 分区 uid 空间
///    （与族内 `gen_next_zuid()` 全局 ZUID 不同），指认族外表时 id 碰撞可期，
///    必须结构性排除；目录查询失败 ⇒ 整表丢弃（fail-closed 回退旧解析序）。
///
/// 全部丢弃路径均回退解析序、不拒请求；`lifecycle_own_res` 侧二次校验保留。
async fn validated_resource_tables(
    pool: &sqlx::PgPool,
    map: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut regex_ok = cap_and_regex_filter(map);
    if regex_ok.is_empty() {
        return regex_ok;
    }
    let candidates: Vec<String> = {
        let mut names: Vec<String> = regex_ok.values().cloned().collect();
        names.sort();
        names.dedup();
        names
    };
    // 单次目录查询：族成员交集（to_regclass 对不存在的表返回 NULL ⇒ 非族）。
    // 返回**入参名**而非 `c::text`：regclass 的文本渲染依赖连接 search_path——search_path 含 isahl 时
    // 渲染为未限定名（`zc_id_plan`），曾导致按 `isahl.` 前缀截取的成员集恒空 ⇒ 全部条目被丢弃
    // （2026-11-02 MAT 实测：resource_tables[schedule]/[tasks]/[global] 每请求两条丢弃告警，
    //  属权表映射随之失效）。按入参名回填与 search_path 无关。
    let family: Result<Vec<String>, sqlx::Error> = sqlx::query_scalar(
        "WITH RECURSIVE cand(n, c) AS ( \
             SELECT n, to_regclass(format('isahl.%I', n)) FROM unnest($1::text[]) AS n \
             UNION \
             SELECT cand.n, i.inhparent FROM cand JOIN pg_inherits i ON i.inhrelid = cand.c \
         ) SELECT DISTINCT n FROM cand \
           WHERE c = 'isahl.zc_id_lifecycle'::regclass",
    )
    .bind(&candidates)
    .fetch_all(pool)
    .await;
    match family {
        Ok(members) => {
            let member_set: std::collections::HashSet<String> = members.into_iter().collect();
            regex_ok.retain(|t, table| {
                let ok = member_set.contains(table);
                if !ok {
                    log::warn!(
                        "pdp evaluate: resource_tables[{t}] 表 {table:?} 非 zc_id_lifecycle 继承族成员——条目丢弃"
                    );
                }
                ok
            });
            regex_ok
        }
        Err(e) => {
            log::warn!("pdp evaluate: 继承族目录校验失败（{e}）—— 整表丢弃，回退解析序");
            HashMap::new()
        }
    }
}

/// 纯校验段（上限 + 表名白名单；无 IO，单测面）。
fn cap_and_regex_filter(map: &HashMap<String, String>) -> HashMap<String, String> {
    if map.len() > RESOURCE_TABLES_MAX {
        log::warn!(
            "pdp evaluate: resource_tables 条目 {} 超上限 {} —— 整表丢弃，回退解析序",
            map.len(),
            RESOURCE_TABLES_MAX
        );
        return HashMap::new();
    }
    map.iter()
        .filter(|(t, table)| {
            let ok = is_valid_table_name(table);
            if !ok {
                log::warn!("pdp evaluate: resource_tables[{t}] 表名非法（{table:?}）——条目丢弃");
            }
            ok
        })
        .map(|(t, table)| (t.clone(), table.clone()))
        .collect()
}

/// `^zc_id_[A-Za-z0-9_-]+$` 的字符级判定（零 regex 依赖；语义与 DB 侧白名单一致）。
fn is_valid_table_name(table: &str) -> bool {
    let Some(rest) = table.strip_prefix("zc_id_") else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_name_whitelist() {
        assert!(is_valid_table_name("zc_id_contract"));
        assert!(is_valid_table_name("zc_id_oper-transport_tracking"));
        assert!(!is_valid_table_name("zc_id_"));
        assert!(!is_valid_table_name("isahl.zc_id_contract"));
        assert!(!is_valid_table_name("zc_id_contract; DROP TABLE x"));
        assert!(!is_valid_table_name("random_table"));
        assert!(!is_valid_table_name("ZC_ID_contract"));
    }

    #[test]
    fn invalid_entries_dropped_valid_kept() {
        let mut map = HashMap::new();
        map.insert("contracts".to_string(), "zc_id_contract".to_string());
        map.insert("evil".to_string(), "pg_catalog.pg_proc".to_string());
        let validated = cap_and_regex_filter(&map);
        assert_eq!(validated.len(), 1);
        assert_eq!(
            validated.get("contracts").map(String::as_str),
            Some("zc_id_contract")
        );
    }

    #[test]
    fn oversized_map_dropped_whole() {
        let map: HashMap<String, String> = (0..33)
            .map(|i| (format!("t{i}"), format!("zc_id_table{i}")))
            .collect();
        assert!(cap_and_regex_filter(&map).is_empty());
    }
}

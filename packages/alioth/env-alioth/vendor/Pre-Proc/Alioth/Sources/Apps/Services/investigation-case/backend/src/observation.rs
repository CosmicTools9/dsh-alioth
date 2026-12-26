//! 派生案件观察（只读）—— `GET /cases/{id}/observation`。
//!
//! 语义（Task 3B）：
//! - **不建成员表、不存观察剖面**：案件上下文只来自请求路径；筛选只来自请求/URL。
//! - 读径 = 可见 canonical 交易事实（`canonical_exchange_row_filter!()`，与 ingest/archive/
//!   spacetime 单源）∩ 调用者对 `exchange_events` 的可见集。
//! - 派生对象（主体/场所/来源）分别与其注册资源类型（`subjects`/`exchange_places`/`files`）
//!   的可见集求交；不可见的派生对象一律不出现（不泄露存在性）。
//! - 响应固定标注 `view: "observation"` 并回显实际生效的筛选；无成员写入。

use actix_web::web;
use common::context::extract_user_id;
use common::AliothError;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

/// `canonical_exchange_row_filter!()` + `simulated_row_exclusion!()` 单源谓词（禁止 per-crate 复制）。
use alioth_service_exchange_ingest::{
    canonical_exchange_row_filter, canonical_statement_row_filter, simulated_row_exclusion,
};

/// 请求侧筛选（URL/query only，绝不落库）。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CaseObservationQuery {
    /// 输出 facets：`facts,parties,places,sources`（逗号分隔；缺省全部）。
    pub facets: Option<String>,
    /// 交换价值类型（本期无模型）：非空 ⇒ 400，并列入 `unavailable`。
    pub value_types: Option<String>,
    /// 主体范围（逗号分隔 id，字符串承载）。
    pub subject_scope: Option<String>,
    /// 账户范围（本期未建模 ⇒ 非空即 400，不静默忽略）。
    pub account_scope: Option<String>,
    /// 时间窗（`from`/`to`，`YYYY-MM-DD`；闭区间）。
    pub from: Option<String>,
    pub to: Option<String>,
    /// 金额范围（标量真值比较）。
    pub amount_min: Option<f64>,
    pub amount_max: Option<f64>,
    /// 方向（本期 canonical 事实未建模方向 ⇒ 非空即 400）。
    pub direction: Option<String>,
}

/// 派生主体/场所/来源条目。
#[derive(Debug, Clone, Serialize)]
pub struct ObservationRef {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
    pub fact_count: i64,
}

/// 派生事实条目（只发布可证字段，id 字符串）。
#[derive(Debug, Clone, Serialize)]
pub struct ObservationFact {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
    pub date: Option<String>,
    pub place_id: Option<String>,
    pub subject_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseObservationResponse {
    /// 固定语义标注：派生观察，不是成员快照。
    pub view: &'static str,
    pub case_id: String,
    /// 实际生效的筛选（回显；未生效的筛选不会出现在此处）。
    pub filters: AppliedFilters,
    pub facets: Vec<String>,
    pub facts: Vec<ObservationFact>,
    pub parties: Vec<ObservationRef>,
    pub places: Vec<ObservationRef>,
    pub sources: Vec<ObservationRef>,
    /// 本期不可派生的面（显式声明，不伪造空结果）。
    pub unavailable: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppliedFilters {
    pub subject_scope: Option<Vec<String>>,
    pub time_window: Option<(String, String)>,
    pub amount_range: Option<(f64, f64)>,
    /// 实际生效的输出 facets（回显）。
    pub facets: Vec<String>,
}

const KNOWN_VALUE_TYPES: [&str; 4] = ["facts", "parties", "places", "sources"];

/// 三态可见集：`None` = 无约束（admin/bootstrap），`Some(ids)` = 仅这些行可见。
async fn visible_scope(
    pool: &PgPool,
    user_id: i64,
    resource_type: &str,
) -> Result<Option<Vec<i64>>, AliothError> {
    let scope = common::ngac_org::resolve_visible_ids(pool, user_id, resource_type, "read").await?;
    Ok(scope.visible_ids)
}

/// `None` = 全部允许；`Some(ids)` = 仅集合内。
fn scope_allows(scope: &Option<Vec<i64>>, id: i64) -> bool {
    match scope {
        None => true,
        Some(ids) => ids.contains(&id),
    }
}

/// 事实可见集为空 ⇒ 零结果（仍保持响应形状与回显）。
fn empty_observation(
    case_id: i64,
    subject_scope: Option<Vec<i64>>,
    time_window: Option<(i64, i64, String, String)>,
    amount_range: Option<(f64, f64)>,
    facets: Vec<String>,
) -> CaseObservationResponse {
    CaseObservationResponse {
        view: "observation",
        case_id: case_id.to_string(),
        filters: AppliedFilters {
            subject_scope: subject_scope.map(|ids| ids.iter().map(i64::to_string).collect()),
            time_window: time_window.map(|(_, _, from, to)| (from, to)),
            amount_range,
            facets: facets.clone(),
        },
        facets,
        facts: Vec::new(),
        parties: Vec::new(),
        places: Vec::new(),
        sources: Vec::new(),
        unavailable: vec![
            "value_types (exchange value types: no model)".into(),
            "accounts (derivation not wired)".into(),
            "instruments (derivation not wired)".into(),
            "direction (semantics not modeled)".into(),
        ],
    }
}

/// canonical 事实读行（列白名单；id 在输出层转字符串）。
#[derive(Debug, sqlx::FromRow)]
struct FactRow {
    id: i64,
    code: Option<String>,
    notice: Option<String>,
    date: Option<String>,
    fk_place: Option<i64>,
    fk_subject: Option<i64>,
    ak_source: Option<Vec<i64>>,
}

/// `YYYY-MM-DD` → `yyyymmdd` 数值（`zc_id_scal-date.mark` 的口径）。
fn parse_day(raw: &str) -> Result<i64, AliothError> {
    let parts: Vec<&str> = raw.trim().split('-').collect();
    if parts.len() != 3 {
        return Err(AliothError::BadRequest(format!(
            "日期需为 YYYY-MM-DD：{raw}"
        )));
    }
    let mut digits = String::with_capacity(8);
    for part in parts {
        if part.len() < 2 && part != "0" {
            return Err(AliothError::BadRequest(format!("非法日期：{raw}")));
        }
        digits.push_str(&format!("{part:0>2}"));
    }
    digits
        .parse::<i64>()
        .map_err(|_| AliothError::BadRequest(format!("非法日期：{raw}")))
}

fn parse_ids(raw: &Option<String>) -> Result<Option<Vec<i64>>, AliothError> {
    let Some(raw) = raw else { return Ok(None) };
    let ids = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<i64>()
                .map_err(|_| AliothError::BadRequest(format!("非法 id：{s}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if ids.is_empty() {
        return Ok(None);
    }
    Ok(Some(ids))
}

/// 派生观察（只读；不写任何成员/观察行）。
pub async fn derive_observation(
    pool: &PgPool,
    user_id: i64,
    case_id: i64,
    case_visible: Option<&[i64]>,
    query: &CaseObservationQuery,
) -> Result<CaseObservationResponse, AliothError> {
    if let Some(visible) = case_visible {
        if !visible.contains(&case_id) {
            return Err(AliothError::NotFound(format!(
                "investigation_cases {case_id} not found"
            )));
        }
    }

    if let Some(value_types) = query.value_types.as_deref() {
        if !value_types.trim().is_empty() {
            return Err(AliothError::BadRequest(
                "value_types（交换价值类型）本期无模型，不得当作 facets 处理".into(),
            ));
        }
    }
    if let Some(account_scope) = query.account_scope.as_deref() {
        if !account_scope.trim().is_empty() {
            return Err(AliothError::BadRequest(
                "account_scope 观察派生尚未接线（fail-closed）".into(),
            ));
        }
    }
    if let Some(direction) = query.direction.as_deref() {
        if !direction.trim().is_empty() {
            return Err(AliothError::BadRequest(
                "direction 暂不可用：canonical 事实未建模方向语义".into(),
            ));
        }
    }

    let facets: Vec<String> = match query.facets.as_deref() {
        None | Some("") => KNOWN_VALUE_TYPES.iter().map(|s| (*s).to_string()).collect(),
        Some(raw) => {
            let types = raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>();
            for t in &types {
                if !KNOWN_VALUE_TYPES.contains(&t.as_str()) {
                    return Err(AliothError::BadRequest(format!(
                        "未知 facet：{t}（支持 {KNOWN_VALUE_TYPES:?}）"
                    )));
                }
            }
            types
        }
    };

    let subject_scope = parse_ids(&query.subject_scope)?;
    let time_window = match (query.from.as_deref(), query.to.as_deref()) {
        (Some(from), Some(to)) => Some((
            parse_day(from)?,
            parse_day(to)?,
            from.to_string(),
            to.to_string(),
        )),
        (None, None) => None,
        _ => {
            return Err(AliothError::BadRequest(
                "时间窗需同时给出 from 与 to".into(),
            ))
        }
    };
    let amount_range = match (query.amount_min, query.amount_max) {
        (Some(min), Some(max)) => Some((min, max)),
        (None, None) => None,
        _ => {
            return Err(AliothError::BadRequest(
                "金额区间需同时给出 amount_min 与 amount_max".into(),
            ))
        }
    };

    // `zc_id_scal-date.mark` 为 numeric（yyyymmdd）——按数值比较，不做字符串日期算术。
    let time_from = time_window.as_ref().map(|(f, _, _, _)| *f);
    let time_to = time_window.as_ref().map(|(_, t, _, _)| *t);
    let amount_min = amount_range.map(|(min, _)| min);
    let amount_max = amount_range.map(|(_, max)| max);

    // 可见集 = 三态 resolver（`None` = admin/bootstrap 无约束；`Some(空)` = 零行）。
    let visible_events = visible_scope(pool, user_id, "exchange_events").await?;
    let visible_statements = visible_scope(pool, user_id, "statements").await?;
    let visible_subjects = visible_scope(pool, user_id, "subjects").await?;
    let visible_places = visible_scope(pool, user_id, "exchange_places").await?;
    let visible_files = visible_scope(pool, user_id, "files").await?;
    if matches!(visible_events, Some(ref ids) if ids.is_empty())
        && matches!(visible_statements, Some(ref ids) if ids.is_empty())
    {
        return Ok(empty_observation(
            case_id,
            subject_scope,
            time_window,
            amount_range,
            facets,
        ));
    }

    let mut fact_rows: Vec<FactRow> = sqlx::query_as(concat!(
        r#"SELECT e.id, e.code, e.notice, d.mark::text AS date, e.fk_place, e.fk_subject, e.ak_source
             FROM isahl.zc_id_event e
             LEFT JOIN isahl."zc_id_scal-date" d ON d.id = e.qk_date
            WHERE e.deleted_at IS NULL
              AND "#,
        canonical_exchange_row_filter!(),
        " AND ",
        simulated_row_exclusion!("e.code"),
        r#"
              AND ($2::boolean OR e.id = ANY($1))
              AND ($3::int8[] IS NULL OR e.fk_subject = ANY($3))
              AND ($4::numeric IS NULL OR d.mark >= $4)
              AND ($5::numeric IS NULL OR d.mark <= $5)
              AND ($6::float8 IS NULL OR EXISTS (
                    SELECT 1 FROM jsonb_array_elements(e.timeline) s
                      JOIN isahl."zc_id_scal-amount" a ON a.id::text = s->>'amountId'
                     WHERE a.mark::float8 >= $6 AND a.mark::float8 <= $7))
            ORDER BY e.id
            LIMIT 500"#
    ))
    .bind(&visible_events)
    .bind(visible_events.is_none())
    .bind(&subject_scope)
    .bind(time_from)
    .bind(time_to)
    .bind(amount_min)
    .bind(amount_max)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;

    // statement 继承父表读径：与事件读径同筛选（D1 裁决 = 正式事实落 statement 叶）。
    // 父表读包含全部 statement 叶行；`canonical_statement_row_filter!()` 钉死 TX/FHC/↓_EP。
    let statement_rows: Vec<FactRow> = sqlx::query_as(concat!(
        r#"SELECT s.id, s.code, s.notice, d.mark::text AS date,
                  NULL::bigint AS fk_place, s.fk_subject, NULL::bigint[] AS ak_source
             FROM isahl.zc_id_statement s
             LEFT JOIN isahl."zc_id_scal-date" d ON d.id = s.qk_date
            WHERE s.deleted_at IS NULL
              AND "#,
        canonical_statement_row_filter!(),
        " AND ",
        simulated_row_exclusion!("s.code"),
        r#"
              AND ($2::boolean OR s.id = ANY($1))
              AND ($3::int8[] IS NULL OR s.fk_subject = ANY($3))
              AND ($4::numeric IS NULL OR d.mark >= $4)
              AND ($5::numeric IS NULL OR d.mark <= $5)
            ORDER BY s.id
            LIMIT 500"#
    ))
    .bind(&visible_statements)
    .bind(visible_statements.is_none())
    .bind(&subject_scope)
    .bind(time_from)
    .bind(time_to)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    fact_rows.extend(statement_rows);
    fact_rows.sort_by_key(|row| row.id);
    fact_rows.truncate(500);

    let facts: Vec<ObservationFact> = fact_rows
        .iter()
        .map(|row| ObservationFact {
            id: row.id.to_string(),
            code: row.code.clone(),
            name: row.notice.clone(),
            date: row.date.clone(),
            place_id: row.fk_place.map(|v| v.to_string()),
            subject_id: row.fk_subject.map(|v| v.to_string()),
        })
        .collect();

    // 派生主体：fk_subject ∩ subjects 可见集。
    let mut subject_counts: std::collections::BTreeMap<i64, i64> = Default::default();
    let mut place_counts: std::collections::BTreeMap<i64, i64> = Default::default();
    let mut source_counts: std::collections::BTreeMap<i64, i64> = Default::default();
    for row in &fact_rows {
        if let Some(s) = row.fk_subject {
            if scope_allows(&visible_subjects, s) {
                *subject_counts.entry(s).or_default() += 1;
            }
        }
        if let Some(p) = row.fk_place {
            if scope_allows(&visible_places, p) {
                *place_counts.entry(p).or_default() += 1;
            }
        }
        for f in row.ak_source.iter().flatten() {
            if scope_allows(&visible_files, *f) {
                *source_counts.entry(*f).or_default() += 1;
            }
        }
    }

    let parties = load_subject_refs(pool, &subject_counts).await?;
    let places = load_place_refs(pool, &place_counts).await?;
    let sources = load_file_refs(pool, &source_counts).await?;

    Ok(CaseObservationResponse {
        view: "observation",
        case_id: case_id.to_string(),
        filters: AppliedFilters {
            subject_scope: subject_scope.map(|ids| ids.iter().map(i64::to_string).collect()),
            time_window: time_window.map(|(_, _, from, to)| (from, to)),
            amount_range,
            facets: facets.clone(),
        },
        facets,
        facts,
        parties,
        places,
        sources,
        unavailable: vec![
            "value_types (exchange value types: no model)".into(),
            "accounts (derivation not wired)".into(),
            "instruments (derivation not wired)".into(),
            "direction (semantics not modeled)".into(),
        ],
    })
}

/// 主体引用行（`zc_id_subj-org`；只装本批 id）。
async fn load_subject_refs(
    pool: &PgPool,
    counts: &std::collections::BTreeMap<i64, i64>,
) -> Result<Vec<ObservationRef>, AliothError> {
    let ids: Vec<i64> = counts.keys().copied().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    fetch_refs(
        pool,
        concat!(
            r#"SELECT id, code, notice FROM isahl."zc_id_subj-org" WHERE id = ANY($1) AND "#,
            simulated_row_exclusion!()
        ),
        &ids,
        counts,
    )
    .await
}

/// 场所引用行（`zc_id_place`）。
async fn load_place_refs(
    pool: &PgPool,
    counts: &std::collections::BTreeMap<i64, i64>,
) -> Result<Vec<ObservationRef>, AliothError> {
    let ids: Vec<i64> = counts.keys().copied().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    fetch_refs(
        pool,
        concat!(
            r#"SELECT id, code, notice FROM isahl.zc_id_place WHERE id = ANY($1) AND "#,
            simulated_row_exclusion!()
        ),
        &ids,
        counts,
    )
    .await
}

/// 来源文件引用行（`zc_id_file-document`）。
async fn load_file_refs(
    pool: &PgPool,
    counts: &std::collections::BTreeMap<i64, i64>,
) -> Result<Vec<ObservationRef>, AliothError> {
    let ids: Vec<i64> = counts.keys().copied().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    fetch_refs(
        pool,
        concat!(
            r#"SELECT id, code, notice FROM isahl."zc_id_file-document" WHERE id = ANY($1) AND "#,
            simulated_row_exclusion!()
        ),
        &ids,
        counts,
    )
    .await
}

/// 静态 SQL 装载（表名不进 SQL，杜绝拼接）。
async fn fetch_refs(
    pool: &PgPool,
    sql: &'static str,
    ids: &[i64],
    counts: &std::collections::BTreeMap<i64, i64>,
) -> Result<Vec<ObservationRef>, AliothError> {
    let rows: Vec<(i64, Option<String>, Option<String>)> = sqlx::query_as(sql)
        .bind(ids)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(rows
        .into_iter()
        .map(|(id, code, name)| ObservationRef {
            id: id.to_string(),
            code,
            name,
            fact_count: counts.get(&id).copied().unwrap_or(0),
        })
        .collect())
}

/// 案件可见性（生产 resolver 三态）：不存在 ⇒ 404；不可见 ⇒ 404；admin/bootstrap（None）⇒
/// 仍要求行存在。调用方不得依赖 `X-Visible-Ids` 作为唯一判定面。
pub async fn ensure_case_visible(
    pool: &PgPool,
    user_id: i64,
    case_id: i64,
    header_visible: Option<&[i64]>,
) -> Result<Option<Vec<i64>>, AliothError> {
    let exists: bool = sqlx::query_scalar(concat!(
        r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_prjt-inte_ctrl-case"
                            WHERE id = $1 AND deleted_at IS NULL AND "#,
        simulated_row_exclusion!(),
        ")"
    ))
    .bind(case_id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    if !exists {
        return Err(AliothError::NotFound(format!(
            "investigation_cases {case_id} not found"
        )));
    }
    let scope =
        common::ngac_org::resolve_visible_ids(pool, user_id, "investigation_cases", "read").await?;
    match &scope.visible_ids {
        None => {} // admin/bootstrap：无约束，但存在性已在上方保证
        Some(ids) if ids.contains(&case_id) => {}
        Some(_) => {
            return Err(AliothError::NotFound(format!(
                "investigation_cases {case_id} not found"
            )))
        }
    }
    if let Some(header) = header_visible {
        if !header.contains(&case_id) {
            return Err(AliothError::NotFound(format!(
                "investigation_cases {case_id} not found"
            )));
        }
    }
    Ok(scope.visible_ids)
}

/// HTTP handler：`GET /cases/{id}/observation`。
pub async fn observation(
    req: actix_web::HttpRequest,
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    query: web::Query<CaseObservationQuery>,
) -> Result<web::Json<CaseObservationResponse>, AliothError> {
    let user_id =
        extract_user_id(&req).ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))?;
    let header_visible = crud::parse_visible_ids(&req);
    let case_id = path.into_inner();
    let scope =
        ensure_case_visible(pool.get_ref(), user_id, case_id, header_visible.as_deref()).await?;
    let resp = derive_observation(
        pool.get_ref(),
        user_id,
        case_id,
        scope.as_deref(),
        &query.into_inner(),
    )
    .await?;
    Ok(web::Json(resp))
}

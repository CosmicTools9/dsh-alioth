//! basis_invalidation — 显式修正失效动作（change `add-cta-investigation-evidence-loop` Task 5）。
//!
//! 语义（design D5 + delta「Fact correction invalidates dependent conclusions」）：
//! - 修正经**新事实版本**完成（Task 1 `materialize_exchange_fact` 同 code 内容变化 ⇒ 追加新
//!   版本行）；旧版本由状态桥标 superseded；**服务端显式把依赖旧事实的行标为
//!   `basis-changed` 并重算派生读值，不得假设数据库自动失效**（无触发器/无级联）。
//! - **类型化依赖登记机制**：依赖行型经 [`DependentRowKind`] 静态注册，各自声明失效载体：
//!   - `candidate_fact`（Task 4 候选行，`CF-` 码）：in-place timeline 标记
//!     （`basisStatus=basis-changed` + `basisChanged{supersededId, replacementId, changedAt}`）；
//!   - `causal_relation`（既有 `zc_id_event_rr_reason` 关系行）：该表**无 JSONB 载体** ⇒
//!     comments 追加人读可解析标记（`；basis-changed(superseded=<id>,replacement=<id>,at=<iso>)`；
//!     idempotent——同 (superseded,replacement) 已标记则不重复追加）；
//!   - `transaction_chain`（读模型）：无存储行，派生读值逐请求重算（spacetime
//!     `transaction_chain` 读面）——登记声明 `DerivedReadModel`，失效动作在摘要中声明重算面。
//!   - **Task 6/7 预留位**：`risk_finding` / `lead`（见 [`DependentRowKind::reserved`]）——
//!     实施时把各自实体接入同一机制、注册 InPlaceTimeline 载体并**扩展同一测试**
//!     （basis_invalidation_test 为验收基线）。
//! - **fail-closed**：旧版本/替换版本必须存在、canonical（`TX/FHC/↓_EP` + 数组 timeline）、
//!   同 code 且不同 id；任一不满足 ⇒ 整体 Err 且**零写入**（无部分标记）。
//! - **状态桥**：`zc_id_stus-trade` 字典供给 `TX-SUPERSEDED` 时，写主状态桥
//!   `zc_id_lifecycle_r_primary-status`（`common::status::upsert_status_tx` 唯一写径）；
//!   字典行由 ns 幂等种子供给（服务运行期不新建字典行）——未供给 ⇒ 显式跳过并在
//!   [`InvalidationSummary::status_bridge`] 披露原因（真实降级可见，不伪造）。

use common::status;
use common::AliothError;
use serde::Serialize;
use sqlx::PgPool;
use sqlx::Row;

/// canonical 谓词单源（ingest 宏；"事实版本" 判别的唯一依据）。
use alioth_service_exchange_ingest::{
    canonical_exchange_row_filter, canonical_statement_row_filter,
};

/// 状态字典（主状态桥族；行由 ns 种子供给）与 superseded 语义码。
const STATUS_DICT: &str = "zc_id_stus-trade";
pub const STATUS_SUPERSEDED: &str = "TX-SUPERSEDED";

/// 失效载体。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependentCarrier {
    /// 依赖行自带 JSONB timeline ⇒ in-place `basisStatus=basis-changed` 标记。
    InPlaceTimeline,
    /// 依赖行无 JSONB 载体 ⇒ comments 追加人读可解析标记（idempotent）。
    CommentsMarker,
    /// 读模型无存储行 ⇒ 派生读值逐请求重算（摘要声明，不落标记）。
    DerivedReadModel,
}

impl DependentCarrier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InPlaceTimeline => "in-place-timeline",
            Self::CommentsMarker => "comments-marker",
            Self::DerivedReadModel => "derived-read-model",
        }
    }
}

/// 类型化依赖登记项。
#[derive(Debug, Clone, Copy)]
pub struct DependentRowKind {
    /// 登记名（`candidate_fact` | `causal_relation` | `transaction_chain`；预留
    /// `risk_finding` / `lead`）。
    pub kind: &'static str,
    pub carrier: DependentCarrier,
}

/// 依赖登记表（**Task 6 已接入 risk_finding**；Task 7 扩展点：Lead 从 `reserved()`
/// 迁入 `active()` 并实现标记 SQL + 扩展 basis_invalidation_test）。
pub struct DependentRegistry {
    active: &'static [DependentRowKind],
    reserved: &'static [DependentRowKind],
}

/// 全局依赖登记表（静态单源）。
pub fn dependent_registry() -> &'static DependentRegistry {
    static REGISTRY: DependentRegistry = DependentRegistry {
        active: &[
            DependentRowKind {
                kind: "candidate_fact",
                carrier: DependentCarrier::InPlaceTimeline,
            },
            DependentRowKind {
                kind: "causal_relation",
                carrier: DependentCarrier::CommentsMarker,
            },
            DependentRowKind {
                kind: "transaction_chain",
                carrier: DependentCarrier::DerivedReadModel,
            },
            DependentRowKind {
                kind: "risk_finding",
                carrier: DependentCarrier::InPlaceTimeline,
            },
            DependentRowKind {
                kind: "lead",
                carrier: DependentCarrier::InPlaceTimeline,
            },
        ],
        reserved: &[],
    };
    &REGISTRY
}

impl DependentRegistry {
    /// 当前已注册并生效的依赖行型。
    pub fn active(&self) -> &'static [DependentRowKind] {
        self.active
    }

    /// 预留扩展位（Task 7 Lead 接入点；未注册 ⇒ 不参与失效动作）。
    pub fn reserved(&self) -> &'static [DependentRowKind] {
        self.reserved
    }
}

/// 单类依赖标记结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependentMark {
    pub kind: &'static str,
    pub carrier: &'static str,
    /// 本动作新标记的依赖行 id（重复动作 = 空集，幂等）。
    #[serde(with = "common::serde_zuid::seq")]
    pub ids: Vec<i64>,
}

/// 状态桥写径结果（真实降级显式可见）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusBridgeOutcome {
    /// true = 桥已写 `TX-SUPERSEDED`；false = 字典未供给/已处该态（原因见 `reason`）。
    pub marked: bool,
    pub reason: String,
}

/// 失效动作摘要（`invalidate_dependents_tx` 返回值；typed API）。
///
/// `marked` 各项 id 逐项可审计；`Debug` 为派生整形状（重复动作 = 各项 ids 空）。
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvalidationSummary {
    /// 被替代的旧事实版本行 id。
    #[serde(with = "common::serde_zuid")]
    pub superseded_id: i64,
    /// 替换事实版本行 id（fail-closed 校验通过后必为合法 canonical 行）。
    #[serde(with = "common::serde_zuid")]
    pub replacement_id: i64,
    /// 各依赖行型的本动作新标记集。
    pub marked: Vec<DependentMark>,
    /// 声明逐读重算的派生读模型（重算发生在下一次读取，非本动作内）。
    pub recomputed_read_models: Vec<&'static str>,
    /// 旧版本状态桥标记结果。
    pub status_bridge: StatusBridgeOutcome,
}

impl std::fmt::Debug for InvalidationSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvalidationSummary")
            .field("superseded_id", &self.superseded_id)
            .field("replacement_id", &self.replacement_id)
            .field(
                "marked",
                &self
                    .marked
                    .iter()
                    .map(|m| (m.kind, m.ids.len()))
                    .collect::<Vec<_>>(),
            )
            .field("recomputed_read_models", &self.recomputed_read_models)
            .field("status_bridge", &self.status_bridge.reason)
            .finish()
    }
}

/// canonical 事实版本行校验（fail-closed 的唯一事实判别：行存在 + canonical 谓词 + 返回 code）。
/// 双载体：晋级写径（`materialize_exchange_fact`，canonical leaf 必填）落 **statement 叶**；
/// 事件族行（timeline 数组 + 静态坐标）由既有/夹具写径供给——两载体任一命中即有效
/// （与 exchange-spacetime `chain_fact_rows` union 同口径；15b6f40e 未完成面收口）。
async fn canonical_fact_code<'c>(
    tx: &mut sqlx::Transaction<'c, sqlx::Postgres>,
    id: i64,
) -> Result<Option<String>, AliothError> {
    let code: Option<String> = sqlx::query_scalar(concat!(
        r#"SELECT code FROM isahl.zc_id_statement
            WHERE id = $1 AND deleted_at IS NULL AND "#,
        canonical_statement_row_filter!(),
        r#"
            UNION ALL
            SELECT code FROM isahl.zc_id_event
             WHERE id = $1 AND deleted_at IS NULL AND "#,
        canonical_exchange_row_filter!(),
        " LIMIT 1"
    ))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(code)
}

/// candidate_fact 依赖标记（in-place timeline；返回新标记 id 集）。
async fn mark_candidate_fact_dependents(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    superseded_id: i64,
    replacement_id: i64,
    changed_at: &str,
    user_id: i64,
) -> Result<Vec<i64>, AliothError> {
    let basis = serde_json::json!({
        "supersededId": superseded_id.to_string(),
        "replacementId": replacement_id.to_string(),
        "changedAt": changed_at
    });
    // WHERE 已排除「同 (superseded, replacement) 已标记」的行 ⇒ SET 即可（幂等由谓词承担）。
    let ids: Vec<i64> = sqlx::query(
        // 候选行已迁 ext_cta_extract（migrate-extraction-store-to-ext-adapter）。
        r#"UPDATE ext_cta_extract.candidate_fact
              SET timeline = jsonb_set(
                      jsonb_set(
                          timeline,
                          '{basisStatus}', '"basis-changed"'::jsonb, true),
                      '{basisChanged}', $4, true),
                  updated_at = NOW(), updated_by_id = $5
            WHERE id IN (
                  SELECT id FROM ext_cta_extract.candidate_fact
                   WHERE deleted_at IS NULL
                     AND timeline->>'reviewStatus' = 'promoted'
                     AND timeline->>'factId' = $2::text
                )
              -- NULL 安全（IS DISTINCT FROM）：未标记/他对标记的行都参与本动作；
              -- 同 (superseded, replacement) 已标记的行被排除（幂等）。
              AND (timeline->>'basisStatus' IS DISTINCT FROM 'basis-changed'
                   OR timeline->'basisChanged'->>'supersededId' IS DISTINCT FROM $2::text
                   OR timeline->'basisChanged'->>'replacementId' IS DISTINCT FROM $3::text)
            RETURNING id"#,
    )
    .bind(user_id)
    .bind(superseded_id.to_string())
    .bind(replacement_id.to_string())
    .bind(basis)
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(AliothError::from_sqlx)?
    .into_iter()
    .filter_map(|row| row.try_get::<i64, _>(0).ok())
    .collect();
    Ok(ids)
}

/// risk_finding 依赖标记（Task 6；in-place timeline，`zc_id_even-issue` `RF-` 行）。
///
/// 载体：`timeline.inputFactIds`（JSON 字符串数组）引用事实版本 id ⇒
/// `timeline->'inputFactIds' ? <id 文本>` 命中引用行；`basisStatus`/`basisChanged`
/// in-place 标记与候选依赖同形（幂等由 (superseded, replacement) 谓词承担）。
async fn mark_risk_finding_dependents(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    superseded_id: i64,
    replacement_id: i64,
    changed_at: &str,
    user_id: i64,
) -> Result<Vec<i64>, AliothError> {
    let basis = serde_json::json!({
        "supersededId": superseded_id.to_string(),
        "replacementId": replacement_id.to_string(),
        "changedAt": changed_at
    });
    let ids: Vec<i64> = sqlx::query(
        r#"UPDATE isahl."zc_id_even-issue"
              SET timeline = jsonb_set(
                      jsonb_set(
                          timeline,
                          '{basisStatus}', '"basis-changed"'::jsonb, true),
                      '{basisChanged}', $4, true),
                  updated_at = NOW(), updated_by_id = $5
            WHERE deleted_at IS NULL AND code LIKE 'RF-%'
              AND timeline->'inputFactIds' ? $2::text
              -- NULL 安全（IS DISTINCT FROM）：未标记/他对标记的行都参与本动作；
              -- 同 (superseded, replacement) 已标记的行被排除（幂等）。
              AND (timeline->>'basisStatus' IS DISTINCT FROM 'basis-changed'
                   OR timeline->'basisChanged'->>'supersededId' IS DISTINCT FROM $2::text
                   OR timeline->'basisChanged'->>'replacementId' IS DISTINCT FROM $3::text)
            RETURNING id"#,
    )
    .bind(user_id)
    .bind(superseded_id.to_string())
    .bind(replacement_id.to_string())
    .bind(basis)
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(AliothError::from_sqlx)?
    .into_iter()
    .filter_map(|row| row.try_get::<i64, _>(0).ok())
    .collect();
    Ok(ids)
}

/// lead 依赖标记（Task 7；in-place timeline，`zc_id_even-issue` `LD-` 行）。
///
/// 载体：`timeline.sources`（对象数组，`{resourceType,id,...}`，id 为 string）直接引用
/// 事实版本，或 `timeline.riskFindingId` 指向的发现行 `timeline.inputFactIds` 引用该版本
/// ⇒ 两种依赖都标 `basis-changed`（幂等由 (superseded, replacement) 谓词承担）。
async fn mark_lead_dependents(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    superseded_id: i64,
    replacement_id: i64,
    changed_at: &str,
    user_id: i64,
) -> Result<Vec<i64>, AliothError> {
    let basis = serde_json::json!({
        "supersededId": superseded_id.to_string(),
        "replacementId": replacement_id.to_string(),
        "changedAt": changed_at
    });
    let source_probe = serde_json::json!([
        {"resourceType": "exchange_events", "id": superseded_id.to_string()}
    ]);
    let ids: Vec<i64> = sqlx::query(
        r#"UPDATE isahl."zc_id_even-issue"
              SET timeline = jsonb_set(
                      jsonb_set(
                          timeline,
                          '{basisStatus}', '"basis-changed"'::jsonb, true),
                      '{basisChanged}', $4, true),
                  updated_at = NOW(), updated_by_id = $5
            WHERE deleted_at IS NULL AND code LIKE 'LD-%'
              AND (
                    timeline->'sources' @> $6::jsonb
                 OR timeline->>'riskFindingId' IN (
                        SELECT id::text FROM isahl."zc_id_even-issue"
                         WHERE deleted_at IS NULL AND code LIKE 'RF-%'
                           AND timeline->'inputFactIds' ? $2::text
                    )
              )
              -- NULL 安全（IS DISTINCT FROM）：未标记/他对标记的行都参与本动作；
              -- 同 (superseded, replacement) 已标记的行被排除（幂等）。
              AND (timeline->>'basisStatus' IS DISTINCT FROM 'basis-changed'
                   OR timeline->'basisChanged'->>'supersededId' IS DISTINCT FROM $2::text
                   OR timeline->'basisChanged'->>'replacementId' IS DISTINCT FROM $3::text)
            RETURNING id"#,
    )
    .bind(user_id)
    .bind(superseded_id.to_string())
    .bind(replacement_id.to_string())
    .bind(basis)
    .bind(user_id)
    .bind(source_probe)
    .fetch_all(&mut **tx)
    .await
    .map_err(AliothError::from_sqlx)?
    .into_iter()
    .filter_map(|row| row.try_get::<i64, _>(0).ok())
    .collect();
    Ok(ids)
}

/// causal_relation 依赖标记（comments 追加；idempotent）。
async fn mark_causal_relation_dependents(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    superseded_id: i64,
    replacement_id: i64,
    changed_at: &str,
    user_id: i64,
) -> Result<Vec<i64>, AliothError> {
    let marker = format!(
        "；basis-changed(superseded={superseded_id},replacement={replacement_id},at={changed_at})"
    );
    let ids: Vec<i64> = sqlx::query(
        r#"UPDATE isahl.zc_id_event_rr_reason
              SET comments = COALESCE(comments, '') || $2,
                  updated_at = NOW(), updated_by_id = $3
            WHERE deleted_at IS NULL
              AND (ref_left = $4 OR ref_right = $4)
              AND (comments IS NULL OR comments NOT LIKE '%' || $5 || '%')
            RETURNING id"#,
    )
    .bind(user_id)
    .bind(&marker)
    .bind(user_id)
    .bind(superseded_id)
    .bind(format!(
        "superseded={superseded_id},replacement={replacement_id}"
    ))
    .fetch_all(&mut **tx)
    .await
    .map_err(AliothError::from_sqlx)?
    .into_iter()
    .filter_map(|row| row.try_get::<i64, _>(0).ok())
    .collect();
    Ok(ids)
}

/// 显式失效动作：supersede 旧事实版本并把**已注册**依赖行型标为 `basis-changed`。
///
/// - 单事务：任一环节失败 ⇒ 全部回滚（无部分标记，fail-closed）；
/// - 前置校验（4xx 早于任何写）：旧/新版本均存在且 canonical、同 code、不同 id；
/// - 幂等：同 (superseded, replacement) 重复调用 = 零新标记；
/// - **非 DB 自动**：标记只发生在本动作内（无触发器/级联；晚到的依赖行由下一次显式动作覆盖）。
pub async fn invalidate_dependents_tx(
    pool: &PgPool,
    fact_version_id: i64,
    replacement_id: i64,
    user_id: i64,
) -> Result<InvalidationSummary, AliothError> {
    let mut tx = pool.begin().await.map_err(AliothError::from)?;

    // ── fail-closed 校验（任何写之前）──
    if fact_version_id == replacement_id {
        return Err(AliothError::BadRequest(
            "失效动作要求替换版本不同于被替代版本（同 id 拒绝）".into(),
        ));
    }
    let superseded_code = canonical_fact_code(&mut tx, fact_version_id)
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!(
                "canonical 事实版本 {fact_version_id} 不存在或非 canonical（fail-closed）"
            ))
        })?;
    let replacement_code = canonical_fact_code(&mut tx, replacement_id)
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!(
                "替换事实版本 {replacement_id} 不存在或非 canonical（fail-closed）"
            ))
        })?;
    if superseded_code != replacement_code {
        return Err(AliothError::BadRequest(format!(
            "替换版本必须与被替代版本同 code（同业务事实的新版本）：\
             {superseded_code} ≠ {replacement_code}"
        )));
    }

    let changed_at = chrono::Utc::now().to_rfc3339();

    // ── 类型化依赖标记（登记表逐项）──
    let mut marked = Vec::new();
    for entry in dependent_registry().active() {
        match entry.carrier {
            DependentCarrier::InPlaceTimeline if entry.kind == "candidate_fact" => {
                let ids = mark_candidate_fact_dependents(
                    &mut tx,
                    fact_version_id,
                    replacement_id,
                    &changed_at,
                    user_id,
                )
                .await?;
                marked.push(DependentMark {
                    kind: entry.kind,
                    carrier: entry.carrier.as_str(),
                    ids,
                });
            }
            DependentCarrier::InPlaceTimeline if entry.kind == "risk_finding" => {
                let ids = mark_risk_finding_dependents(
                    &mut tx,
                    fact_version_id,
                    replacement_id,
                    &changed_at,
                    user_id,
                )
                .await?;
                marked.push(DependentMark {
                    kind: entry.kind,
                    carrier: entry.carrier.as_str(),
                    ids,
                });
            }
            DependentCarrier::InPlaceTimeline if entry.kind == "lead" => {
                let ids = mark_lead_dependents(
                    &mut tx,
                    fact_version_id,
                    replacement_id,
                    &changed_at,
                    user_id,
                )
                .await?;
                marked.push(DependentMark {
                    kind: entry.kind,
                    carrier: entry.carrier.as_str(),
                    ids,
                });
            }
            DependentCarrier::CommentsMarker if entry.kind == "causal_relation" => {
                let ids = mark_causal_relation_dependents(
                    &mut tx,
                    fact_version_id,
                    replacement_id,
                    &changed_at,
                    user_id,
                )
                .await?;
                marked.push(DependentMark {
                    kind: entry.kind,
                    carrier: entry.carrier.as_str(),
                    ids,
                });
            }
            DependentCarrier::DerivedReadModel => {
                // 读模型无存储行：重算发生在下一次读取（摘要声明重算面）。
                marked.push(DependentMark {
                    kind: entry.kind,
                    carrier: entry.carrier.as_str(),
                    ids: Vec::new(),
                });
            }
            // Task 7 扩展点：新登记项在此补 arm；未实现的 (kind, carrier) 组合 fail-visible。
            _ => {
                return Err(AliothError::Internal(format!(
                    "依赖行型 {} 的载体 {} 未实现（登记表与标记 SQL 不同步）",
                    entry.kind,
                    entry.carrier.as_str()
                )));
            }
        }
    }

    // ── 旧版本状态桥 superseded（字典供给 ⇒ 写；未供给 ⇒ 显式跳过）──
    let status_bridge = write_superseded_status_bridge(&mut tx, fact_version_id, user_id).await?;

    tx.commit().await.map_err(AliothError::from)?;

    let recomputed_read_models: Vec<&'static str> = dependent_registry()
        .active()
        .iter()
        .filter(|entry| entry.carrier == DependentCarrier::DerivedReadModel)
        .map(|entry| entry.kind)
        .collect();

    Ok(InvalidationSummary {
        superseded_id: fact_version_id,
        replacement_id,
        marked,
        recomputed_read_models,
        status_bridge,
    })
}

/// 旧版本主状态桥标 superseded（best-effort + 显式降级；桥写径单源 `common::status`）。
///
/// 字典行 `TX-SUPERSEDED` 由 ns 种子供给；未供给 ⇒ 跳过并披露原因（不伪造成功）。
async fn write_superseded_status_bridge<'c>(
    tx: &mut sqlx::Transaction<'c, sqlx::Postgres>,
    fact_version_id: i64,
    user_id: i64,
) -> Result<StatusBridgeOutcome, AliothError> {
    let status_id = match status::status_id_by_code(&mut **tx, STATUS_DICT, STATUS_SUPERSEDED).await
    {
        Ok(Some(id)) => id,
        Ok(None) => {
            return Ok(StatusBridgeOutcome {
                marked: false,
                reason: format!(
                    "状态字典 {STATUS_DICT} 未供给 {STATUS_SUPERSEDED} 行（ns 种子未含）；桥写径跳过，\
                     旧版本 currency 由交易链读面逐请求派生"
                ),
            });
        }
        Err(e) => {
            return Ok(StatusBridgeOutcome {
                marked: false,
                reason: format!("状态字典不可用（{STATUS_DICT}）：{e}；桥写径跳过"),
            });
        }
    };
    let current = status::current_status_opt(&mut **tx, fact_version_id, STATUS_DICT)
        .await
        .unwrap_or(None);
    if current.as_deref() == Some(STATUS_SUPERSEDED) {
        return Ok(StatusBridgeOutcome {
            marked: false,
            reason: "主状态桥已处 superseded（幂等跳过）".into(),
        });
    }
    status::upsert_status_tx(tx, fact_version_id, status_id, user_id).await?;
    Ok(StatusBridgeOutcome {
        marked: true,
        reason: format!("主状态桥已标 {STATUS_SUPERSEDED}"),
    })
}

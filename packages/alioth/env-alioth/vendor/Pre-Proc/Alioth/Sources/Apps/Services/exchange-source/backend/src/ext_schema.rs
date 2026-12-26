//! `ext_cta_source` schema 与 `source_artifact` 表的幂等自愈。
//!
//! 契约（change `migrate-extraction-store-to-ext-adapter` design D1，仿
//! `Ext-adapter/wechat-pay` 的 `db_init` 范式）：本常量是该 schema 表结构的**唯一**建立通道
//! （幂等 `CREATE SCHEMA/TABLE IF NOT EXISTS`，事务级咨询锁串行化，fail-fast）；测试库同径
//! 调用 ⇒ 新库/测试库/他环境由同一函数长出相同形状。表结构**只**落 `ext_cta_source`，
//! 不触碰 `schema:isahl`（冻结）。
//!
//! 载体依据（`.planning/cta-model-decisions.md` D2）：原件接收回执（`SA-`）属 ext-adapter 层
//! 数据，不入 isahl；isahl 只承载已确认事实与声明模型实体。id 沿用 `isahl.gen_next_zuid()`
//! （跨 schema 函数调用，保持 NGAC 行 id 与 wire 契约的数值语义）。

use common::AliothError as ApiError;
use sqlx::PgPool;

/// 规范 DDL（`ext_cta_source` 的定义**唯一来源**；DDL 在代码内不落仓内 .sql 副本——双维护
/// 漂移面即 wechat-pay db_init 所禁）。
const EXT_CTA_SOURCE_SCHEMA_DDL: &str = r#"
SELECT pg_advisory_xact_lock(hashtext('ext_cta_source:ensure_schema')::bigint);

CREATE SCHEMA IF NOT EXISTS ext_cta_source;

-- 原件接收回执（原 isahl.zc_id_even-log 的 SA- 码段；数组列 ak_attachment/ak_source
-- 归一为标量 file_id/source_endpoint_id）。
CREATE TABLE IF NOT EXISTS ext_cta_source.source_artifact (
    id                  BIGINT PRIMARY KEY,
    code                TEXT NOT NULL,
    classification      TEXT,
    comments            TEXT,
    file_id             BIGINT NOT NULL,
    source_endpoint_id  BIGINT,
    timeline            JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_by_id       BIGINT,
    updated_by_id       BIGINT,
    deleted_by_id       BIGINT,
    deleted_at          TIMESTAMPTZ
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_cta_source_artifact_code
    ON ext_cta_source.source_artifact (code);
CREATE INDEX IF NOT EXISTS ix_cta_source_artifact_file
    ON ext_cta_source.source_artifact (file_id);
CREATE INDEX IF NOT EXISTS ix_cta_source_artifact_endpoint
    ON ext_cta_source.source_artifact (source_endpoint_id);
"#;

/// 进程内一次自愈（OnceCell 守护：首调用执行 DDL，后续 no-op）。
static ENSURED: std::sync::OnceLock<tokio::sync::OnceCell<()>> = std::sync::OnceLock::new();

/// 幂等自愈（fail-fast；可重复调用）。成功只执行一次（进程内 OnceCell）；
/// 失败不缓存——下一次调用重试 DDL（表不存在等瞬时错误可自愈）。
pub async fn ensure_ext_cta_source_schema(pool: &PgPool) -> Result<(), ApiError> {
    let cell = ENSURED.get_or_init(tokio::sync::OnceCell::new);
    cell.get_or_try_init(|| async {
        sqlx::raw_sql(EXT_CTA_SOURCE_SCHEMA_DDL)
            .execute(pool)
            .await
            .map_err(|e| {
                ApiError::Internal(format!("ext_cta_source 自愈失败（幂等 DDL 执行错误）: {e}"))
            })?;
        log::info!("ext_cta_source schema 自愈完成（source_artifact）");
        Ok(())
    })
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DDL 幂等可重放（同库二次执行 no-op 不报错）。
    #[tokio::test]
    async fn ext_cta_source_schema_is_idempotent() {
        let pool = common::testing::connect_test_db().await;
        ensure_ext_cta_source_schema(&pool).await.expect("首次自愈");
        ensure_ext_cta_source_schema(&pool)
            .await
            .expect("二次自愈 no-op");
        let table: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (
                   SELECT 1 FROM information_schema.tables
                    WHERE table_schema = 'ext_cta_source'
                      AND table_name = 'source_artifact')"#,
        )
        .fetch_one(&pool)
        .await
        .expect("表存在性探测");
        assert!(table, "ext_cta_source.source_artifact MUST 存在");
    }
}

//! `ext_cta_extract` schema 与抽取管线三表的幂等自愈。
//!
//! 契约（change `migrate-extraction-store-to-ext-adapter` design D1，仿
//! `Ext-adapter/wechat-pay` 的 `db_init` 范式）：本常量是该 schema 表结构的**唯一**建立通道
//! （幂等 DDL + 事务级咨询锁，fail-fast）；测试库同径调用。表结构**只**落 `ext_cta_extract`，
//! 不触碰 `schema:isahl`（冻结）。
//!
//! 载体依据（`.planning/cta-model-decisions.md` D2/D8）：抽取运行（`XR-`，原
//! `zc_id_oper-action_prj` 码段）、抽取片段（`FR-`）与候选事实（`CF-`，原 `zc_id_even-log`
//! 码段）均为 ext-adapter 层管线数据；isahl 只承载晋级后的人工确认事实（statement 叶）。
//! id 沿用 `isahl.gen_next_zuid()`（跨 schema 函数，保持 NGAC 行 id 与 wire 契约的数值语义）。

use common::AliothError as ApiError;
use sqlx::PgPool;

/// 规范 DDL（`ext_cta_extract` 的定义**唯一来源**）。
const EXT_CTA_EXTRACT_SCHEMA_DDL: &str = r#"
SELECT pg_advisory_xact_lock(hashtext('ext_cta_extract:ensure_schema')::bigint);

CREATE SCHEMA IF NOT EXISTS ext_cta_extract;

-- 抽取运行（原 zc_id_oper-action_prj 的 XR- 码段；meta 承载 pipeline/extraction 血缘）。
CREATE TABLE IF NOT EXISTS ext_cta_extract.extraction_run (
    id            BIGINT PRIMARY KEY,
    code          TEXT NOT NULL,
    notice        TEXT,
    meta          JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_by_id BIGINT,
    updated_by_id BIGINT,
    deleted_by_id BIGINT,
    deleted_at    TIMESTAMPTZ
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_cta_extract_run_code
    ON ext_cta_extract.extraction_run (code);
CREATE INDEX IF NOT EXISTS ix_cta_extract_run_created
    ON ext_cta_extract.extraction_run (created_at);

-- 文件装载记录（原 isahl."zc_id_even-log" 的 IngestRecord 行；管线数据，isahl 只留确认事实/归档事件）。
CREATE TABLE IF NOT EXISTS ext_cta_extract.file_load (
    id            BIGINT PRIMARY KEY DEFAULT isahl.gen_next_zuid(),
    code          TEXT,
    notice        TEXT,
    qk_date       BIGINT,
    fk_place      BIGINT,
    timeline      JSONB,
    ak_source     BIGINT[],
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_by_id BIGINT,
    updated_by_id BIGINT,
    deleted_by_id BIGINT,
    deleted_at    TIMESTAMPTZ
);

-- isahl schema 重建（DROP SCHEMA ... CASCADE）会连带丢掉跨 schema 引用
-- `isahl.gen_next_zuid()` 的列默认值；CREATE IF NOT EXISTS 不会修复既有表 ⇒ 幂等回填。
ALTER TABLE ext_cta_extract.file_load
    ALTER COLUMN id SET DEFAULT isahl.gen_next_zuid();

CREATE INDEX IF NOT EXISTS ix_cta_extract_file_load_code
    ON ext_cta_extract.file_load (code);
CREATE INDEX IF NOT EXISTS ix_cta_extract_file_load_job
    ON ext_cta_extract.file_load USING GIN (ak_source);

-- 抽取片段（原 zc_id_even-log 的 FR- 码段；body = 片段文本（原 comments），timeline = 定位器）。
CREATE TABLE IF NOT EXISTS ext_cta_extract.content_fragment (
    id            BIGINT PRIMARY KEY,
    code          TEXT NOT NULL,
    run_id        BIGINT NOT NULL,
    file_id       BIGINT NOT NULL,
    notice        TEXT,
    body          TEXT,
    timeline      JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_by_id BIGINT,
    updated_by_id BIGINT,
    deleted_by_id BIGINT,
    deleted_at    TIMESTAMPTZ
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_cta_extract_fragment_code
    ON ext_cta_extract.content_fragment (code);
CREATE INDEX IF NOT EXISTS ix_cta_extract_fragment_run
    ON ext_cta_extract.content_fragment (run_id);

-- 候选事实（原 zc_id_even-log 的 CF- 码段；summary = 提议摘要（原 comments），
-- timeline = proposed/confidence/review*/factId 全量复核状态）。
CREATE TABLE IF NOT EXISTS ext_cta_extract.candidate_fact (
    id            BIGINT PRIMARY KEY,
    code          TEXT NOT NULL,
    run_id        BIGINT NOT NULL,
    file_id       BIGINT NOT NULL,
    notice        TEXT,
    summary       TEXT,
    timeline      JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_by_id BIGINT,
    updated_by_id BIGINT,
    deleted_by_id BIGINT,
    deleted_at    TIMESTAMPTZ
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_cta_extract_candidate_code
    ON ext_cta_extract.candidate_fact (code);
CREATE INDEX IF NOT EXISTS ix_cta_extract_candidate_run
    ON ext_cta_extract.candidate_fact (run_id);
"#;

/// 进程内一次自愈（OnceCell 守护：首调用执行 DDL，后续 no-op）。
static ENSURED: std::sync::OnceLock<tokio::sync::OnceCell<()>> = std::sync::OnceLock::new();

/// 幂等自愈（fail-fast；可重复调用）。成功只执行一次（进程内 OnceCell）；
/// 失败不缓存——下一次调用重试 DDL（表不存在等瞬时错误可自愈）。
pub async fn ensure_ext_cta_extract_schema(pool: &PgPool) -> Result<(), ApiError> {
    let cell = ENSURED.get_or_init(tokio::sync::OnceCell::new);
    cell.get_or_try_init(|| async {
        sqlx::raw_sql(EXT_CTA_EXTRACT_SCHEMA_DDL)
            .execute(pool)
            .await
            .map_err(|e| {
                ApiError::Internal(format!(
                    "ext_cta_extract 自愈失败（幂等 DDL 执行错误）: {e}"
                ))
            })?;
        log::info!("ext_cta_extract schema 自愈完成（4 表）");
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
    async fn ext_cta_extract_schema_is_idempotent() {
        let pool = common::testing::connect_test_db().await;
        ensure_ext_cta_extract_schema(&pool)
            .await
            .expect("首次自愈");
        ensure_ext_cta_extract_schema(&pool)
            .await
            .expect("二次自愈 no-op");
        for table in [
            "extraction_run",
            "content_fragment",
            "candidate_fact",
            "file_load",
        ] {
            let exists: bool = sqlx::query_scalar(
                r#"SELECT EXISTS (
                       SELECT 1 FROM information_schema.tables
                        WHERE table_schema = 'ext_cta_extract' AND table_name = $1)"#,
            )
            .bind(table)
            .fetch_one(&pool)
            .await
            .unwrap_or(false);
            assert!(exists, "ext_cta_extract.{table} MUST 存在");
        }
    }
}

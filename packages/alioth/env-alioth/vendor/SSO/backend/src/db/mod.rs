use sqlx::postgres::{PgPool, PgPoolOptions};

#[derive(Clone)]
pub struct Database {
    pool: PgPool,
}

impl Database {
    pub async fn new(config: &crate::Config) -> anyhow::Result<Self> {
        log::info!(
            "Creating database pool: max_connections={}, database_url={}",
            config.db_pool_max,
            mask_database_url(&config.database_url)
        );
        let opts: sqlx::postgres::PgConnectOptions = config
            .database_url
            .parse::<sqlx::postgres::PgConnectOptions>()
            .map_err(|e| anyhow::anyhow!("DATABASE_URL 解析失败: {e}"))?
            // 连接自证身份（运维排查 pg_stat_activity / ns 重建活动连接时可见）
            .application_name("sso");
        let pool = PgPoolOptions::new()
            .max_connections(config.db_pool_max)
            .acquire_timeout(std::time::Duration::from_secs(30))
            // NGAC 属权 CTE 点查 `isahl.zc_id_lifecycle WHERE id=$3` 是 503 分支继承族：
            // 自定义计划每次要枚举全部子表（实测绑定阶段 1–3.3s）。强制通用计划后
            // 同一 prepared statement 只规划一次，单次降到 ~20ms（2026-10-26 合同提交 4s 定位）。
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    sqlx::query("SET plan_cache_mode = force_generic_plan")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(opts)
            .await?;

        log::info!("Database pool created successfully");
        Ok(Self { pool })
    }

    /// 返回数据库连接池大小与空闲连接数，用于诊断连接池是否耗尽。
    pub fn pool_stats(&self) -> (u32, usize) {
        (self.pool.size(), self.pool.num_idle())
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

/// 隐藏数据库 URL 中的密码，避免日志泄露敏感凭证。
fn mask_database_url(url: &str) -> String {
    if let Some(at) = url.find('@') {
        let prefix = &url[..at];
        if let Some(colon) = prefix.rfind(':') {
            // 确认前面有 `://`，避免把端口或 IPv6 误判为密码
            if prefix[..colon].contains("://") {
                return format!("{}:***@{}", &url[..colon], &url[at + 1..]);
            }
        }
    }
    url.to_string()
}

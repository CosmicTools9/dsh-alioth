//! ensure_ext_schema — 幂等自愈 `ext_cta_extract`（4 表；部署/迁移前置）。
//!
//! 用法：`DATABASE_URL=postgres://isahl@localhost:5432/alioth \
//!        cargo run -p alioth-service-exchange-ingest --bin ensure_ext_schema`

use sqlx::postgres::PgPoolOptions;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("DATABASE_URL")?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool).await?;
    println!("ext_cta_extract schema ensured");
    Ok(())
}

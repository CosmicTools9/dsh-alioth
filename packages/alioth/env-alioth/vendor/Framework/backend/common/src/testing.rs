//! 测试基础设施：共享的测试数据库连接与清理函数。
//!
//! WZ、Alioth 等 namespace 的集成测试通过 `helpers::setup()` 模式使用此模块，
//! 而非在每个 service 的 `tests/` 下复制一份连接逻辑。
//! 这符合项目「一次定义，到处使用」的框架规约。
//!
//! # 测试库强制隔离（harden-test-db-isolation）
//!
//! 所有连接入口强制目标库为 `*_test`：`test_database_url()` 在 URL 层校验
//! （库名非 `*_test` 结尾即 panic），`connect_test_db()` 在连接层再校验
//! （`SELECT current_database()`）。运行环境 `DATABASE_URL` 指向 dev/生产库
//! 时测试立即失败——杜绝测试 DDL/DML 污染非测试库（实测事故：
//! app-agent 集成测试曾把 `zc_id_alioth-e2e` 建进 dev 库）。
#![doc(hidden)]

use crate::sql_dispatch::{DynamicSql, Ident, SqlPart};
use sqlx::{Connection, PgConnection, PgPool};
use std::cell::RefCell;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex as StdMutex};
use std::time::{Duration, Instant};
use url::Url;

/// 校验测试库 URL：库名必须以 `_test` 结尾，否则 panic。
///
/// URL 解析用 `url` crate（NO_REGEX 规约：结构化格式用解析器）。
fn assert_test_db_url(url: &str) {
    let parsed = Url::parse(url).expect("test database URL 解析失败（应为 postgres://... 格式）");
    let db = parsed
        .path_segments()
        .and_then(|mut segs| segs.next_back())
        .unwrap_or("");
    if !db.ends_with("_test") {
        panic!(
            "测试禁止连接非测试库：目标库 '{db}'（URL: {url}）。\
             测试数据库连接 MUST 指向 *_test 库（四层隔离）。\
             修正：DATABASE_URL=postgres://<user>@localhost:5432/aliothstudio_test \
             或取消 DATABASE_URL 使用默认测试库。"
        );
    }
}

/// 测试身份推导：namespace 维度（库名 = `{ns_lower}_test`，唯一映射实现 =
/// `scripts/db/lib/ns-db-name.sh::ns_name_to_db <ns> test`）。
///
/// 判据顺序：`ALIOTH_TEST_NS`（显式）→ **测试二进制名**前缀（`{ns}_service_*`，覆盖 hub 检出与
/// ns 仓两种构建布局）→ **仓库形态**（`Pre-Proc/` 下恰一个非内部 ns 目录；`cargo test --test <name>`
/// 的二进制名是 `<name>-<hash>`，前缀判定不可得，由此兜底）。判不出 ⇒ `None`
/// （调用方回落到平台测试库 `aliothstudio_test`，即平台 crate 的既有语义）。
fn ns_lower_for_tests() -> Option<String> {
    if let Ok(ns) = std::env::var("ALIOTH_TEST_NS") {
        let s = ns.trim().to_lowercase().replace('-', "_");
        if !s.is_empty() {
            return Some(s);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let stem = exe.file_stem()?.to_str()?.to_lowercase();
    for ns in ["avic_caasec", "cosmic_tools", "alioth", "se", "wz"] {
        if stem.starts_with(&format!("{ns}_service_")) {
            return Some(ns.to_string());
        }
    }
    // 3) 仓形态兜底：`cargo test --test <name>` 的二进制名是 `<name>-<hash>`，上面按
    //    `{ns}_service_` 前缀判定必不可得（2026-10-30 台账缺陷）。改由**仓库形态**判定：
    //    ns 仓根只有一个 `Pre-Proc/<ns>`（平台仓有多个 ⇒ 不判定，保持平台默认库语义）。
    ns_lower_from_repo(exe.as_path())
}

/// 由仓库形态派生 ns：自可执行文件向上找第一个含 `Pre-Proc/` 的祖先目录，
/// 其下**恰有一个**非 `_` 前缀的 ns 目录时取该目录名（小写、`-`→`_`）。
fn ns_lower_from_repo(exe: &std::path::Path) -> Option<String> {
    let mut dir = exe.parent()?;
    loop {
        let pre = dir.join("Pre-Proc");
        if pre.is_dir() {
            let names = std::fs::read_dir(&pre)
                .ok()?
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect::<Vec<_>>();
            return ns_from_pre_proc_names(names);
        }
        dir = dir.parent()?;
    }
}

/// 纯判定（供单测）：`Pre-Proc/` 下恰有一个非内部 ns 目录 ⇒ 该 ns 的小写/下划线形态。
fn ns_from_pre_proc_names(names: Vec<String>) -> Option<String> {
    let mut found: Vec<String> = names.into_iter().filter(|n| !n.starts_with('_')).collect();
    if found.len() == 1 {
        return Some(found.remove(0).to_lowercase().replace('-', "_"));
    }
    None
}

/// 测试数据库 URL：优先 `DATABASE_URL`（必须指向 `*_test` 库，否则 panic），
/// fallback 到规范本地测试库 `postgres://<OS 用户>@localhost:5432/aliothstudio_test`
/// （与 scripts/test-all.sh ③ 一致）。
///
/// # per-ns 测试库隔离（enforce-ns-isolation-across-axes）
///
/// 单点解析顺序：
/// 1. `TEST_DATABASE_URL`（显式覆盖，必须 `*_test`）
/// 2. `DATABASE_URL`（存在且非空 → 必须 `*_test`，否则 panic；既有 fail-closed 语义不变）
/// 3. `ALIOTH_TEST_DB`（显式库名覆盖，必须 `*_test`）
/// 4. per-ns 派生 `{ns_lower}_test`（ns 身份见 [`ns_lower_for_tests`]）——ns 集成测试
///    MUST 只连本 ns 测试库，不得共享其他 ns 或平台测试库的数据
/// 5. 平台默认库 `aliothstudio_test`（平台 crate 测试 / 无法判定 ns）
///
/// 注：无用户的 `postgres://localhost/...` 会被 sqlx 解析为 `anonymous` 角色导致连接失败，
/// 因此必须显式携带当前 OS 用户名（`whoami`）。
pub fn test_database_url() -> String {
    if let Ok(url) = std::env::var("TEST_DATABASE_URL") {
        if !url.is_empty() {
            let url = with_os_user(url);
            assert_test_db_url(&url);
            return url;
        }
    }
    if let Ok(url) = std::env::var("DATABASE_URL") {
        if !url.is_empty() {
            let url = with_os_user(url);
            assert_test_db_url(&url);
            return url;
        }
    }
    let db = std::env::var("ALIOTH_TEST_DB")
        .ok()
        .filter(|d| !d.trim().is_empty())
        .or_else(|| ns_lower_for_tests().map(|ns| format!("{ns}_test")))
        .unwrap_or_else(|| "aliothstudio_test".to_string());
    // 规范测试用户 = isahl（非 OS 用户）：DB 层各角色/授权面按 isahl 供给（reset-db 写操作
    // 同用户）；且 `[isahl-ddl-guard]` 白名单 session_user ∈ {isahl, isahl_model}——夹具写
    // isahl_meta.meta_* 的授权通道（connect_test_db 的 after_connect 补 GUC 第二因子）以
    // isahl 登录为前提（OS 超管身份会被 guard 拦，2026-11-09 实测：collection 夹具全红）。
    format!("postgres://isahl@localhost:5432/{}", db)
}

/// 注入 OS 用户（sqlx 不读 PGUSER；无 user 的 URL 会退化为 `anonymous` 角色）。
/// 无 `@` 才注入；含 `@` 说明已有 user[:pass]，原样返回。
fn with_os_user(url: String) -> String {
    if url.contains('@') {
        return url;
    }
    if let Some(stripped) = url.strip_prefix("postgres://") {
        return format!("postgres://{}@{}", os_user(), stripped);
    }
    url
}

/// OS 用户（`USER` → `USERNAME` → `postgres`）。
///
/// 注意（2026-09-30 实测教训）：工具/CI 的非登录 shell 常**不设 `USER`**，此时会静默回退
/// `postgres` —— 而 `postgres` 对 `isahl_auth` 各表无 DML 授权，测试会以
/// `42501 … 权限不够` 形似「夹具缺陷」报错，掩盖真实原因。回退时打一行告警；
/// 需要确定性时显式传 `TEST_DATABASE_URL="postgres://<user>@host/db"`（URL 内含 `@` 时
/// [`with_os_user`] 不注入，见其实现）。
fn os_user() -> String {
    if let Ok(user) = std::env::var("USER").or_else(|_| std::env::var("USERNAME")) {
        if !user.trim().is_empty() {
            return user;
        }
    }
    eprintln!(
        "[testing] USER/USERNAME 未设置，测试库连接回退用户 `postgres`；若报 `42501 权限不够`，\
         请显式设置 TEST_DATABASE_URL=\"postgres://<user>@localhost:5432/<db>_test\""
    );
    "postgres".to_string()
}

/// 连接测试数据库。
///
/// 优先读取 `DATABASE_URL` 环境变量（必须指向 `*_test` 库），fallback 到规范本地
/// 测试库（见 [`test_database_url`]）。连接后校验 `current_database()` 为 `*_test`，
/// 防 URL 混淆/服务端默认库绕过。
pub async fn connect_test_db() -> PgPool {
    connect_test_db_with_options(sqlx::postgres::PgPoolOptions::new()).await
}

/// 使用自定义 `PgPoolOptions`（如 `.max_connections(1)`）连接测试库；其余契约与
/// [`connect_test_db`] 完全相同：`*_test` 双重校验 + 共享测试库跨进程锁 + 判定链 ensure。
///
/// 需要单连接池的用例（search_path / 会话级 GUC 夹具）MUST 走本入口，禁止直接 `PgPool::connect`。
pub async fn connect_test_db_with_options(pool_options: sqlx::postgres::PgPoolOptions) -> PgPool {
    let database_url = test_database_url();
    // 跨服务/跨进程共享测试库互斥：取得按库名分键的 advisory lock，持有到进程退出；
    // 不同 `*_test` 库各持一把锁，同进程可同时连接多个测试库。
    let locked_db = acquire_shared_test_db_lock(&database_url)
        .await
        .unwrap_or_else(|e| panic!("connect_test_db: {e}"));
    let pool = build_test_pool(pool_options, &database_url)
        .await
        .unwrap_or_else(|e| panic!("Failed to connect to test database: {e}"));
    verify_test_pool(&pool, &locked_db, &database_url, "connect_test_db")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    ensure_predicate_fns(&pool).await;
    pool
}

/// 使用显式 `*_test` URL 连接测试库（例如平台 `isahl_meta` 测试库）：与
/// [`connect_test_db`] 同样经过 `*_test` 校验与按库名分键的共享锁；允许同一进程同时
/// 持多个测试库（业务库 + 模型库）。
pub async fn connect_test_db_url(database_url: &str) -> PgPool {
    connect_test_db_url_with_options(database_url, sqlx::postgres::PgPoolOptions::new()).await
}

/// 显式 `*_test` URL + 自定义 `PgPoolOptions`（保留调用方 `max_connections` 等配置）：
/// 同样走 `*_test` 校验 + 按库名共享锁 + 统一 pool builder。
pub async fn connect_test_db_url_with_options(
    database_url: &str,
    pool_options: sqlx::postgres::PgPoolOptions,
) -> PgPool {
    let database_url = with_os_user(database_url.to_string());
    assert_test_db_url(&database_url);
    let locked_db = acquire_shared_test_db_lock(&database_url)
        .await
        .unwrap_or_else(|e| panic!("connect_test_db_url: {e}"));
    let pool = build_test_pool(pool_options, &database_url)
        .await
        .unwrap_or_else(|e| panic!("Failed to connect to test database: {e}"));
    verify_test_pool(&pool, &locked_db, &database_url, "connect_test_db_url")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    ensure_predicate_fns(&pool).await;
    pool
}

/// 判定链 PIP 段函数（effective_ua_ids / is_admin / lifecycle_own_res）为运行期 ensure
/// 创建、不在快照 DDL——reset 重建后的测试库必缺；缺失会让 NGAC 判定类用例以
/// 误导性 deny 文案整体翻红（2026-10-26 实测：lifecycle_own_res 缺失 ⇒ decide 链
/// SQL 报「函数不存在」⇒ fail-closed Deny）。进程内一次 ensure，失败即 panic（把
/// 环境缺口暴露在连接面而非判定面）。
async fn ensure_predicate_fns(pool: &PgPool) {
    static PREDICATE_FNS_ENSURED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if PREDICATE_FNS_ENSURED.get().is_none() {
        if let Err(e) = crate::permissions::ensure_ngac_predicate_fns(pool).await {
            panic!("connect_test_db: ensure_ngac_predicate_fns 失败：{e}");
        }
        let _ = PREDICATE_FNS_ENSURED.set(());
    }
}

/// 测试连接池语句缓存容量（有界 64）。
///
/// 为什么不再是 `statement_cache_capacity(0)`：sqlx 0.9.1 `StatementCache` 以 SQL 文本为键
/// （不同 SQL 不共享键，`executor.rs:187`），具名缓存不会串槽；反之容量 0 退化到 PG 无名语句 `""`，
/// 在 `CollectionRepository::create` 内含 DDL/`ALTER TABLE` 与异步 Close 交错时触发无名语句被提前关闭，
/// 报 `26000`（`exec_bind_message` 找不到语句，2026-12-25 隔离库实测必现）。有界 LRU 容量 64 既保留具名语句隔离，
/// 又避免高基数 SQL 频繁驱逐抖动。
const TEST_STATEMENT_CACHE_CAPACITY: usize = 64;

/// 构造统一测试连接池：有界语句缓存 + ddl-guard 会话级 GUC。
async fn build_test_pool(
    pool_options: sqlx::postgres::PgPoolOptions,
    database_url: &str,
) -> Result<PgPool, String> {
    let connect_options = sqlx::postgres::PgConnectOptions::from_str(database_url)
        .map_err(|e| format!("测试库 URL 解析失败：{e}"))?
        .statement_cache_capacity(TEST_STATEMENT_CACHE_CAPACITY);
    pool_options
        // ddl-guard 第二因子：池内每连接会话级 GUC（先例 = search/service.rs 夹具通道；
        // 对未部署 guard 的旧库为无害自定义 GUC）。第一因子（session_user ∈ {isahl,isahl_model}）
        // 由规范测试用户 isahl 满足——测试连接写 isahl_meta 夹具由此过 guard；生产/agent 面
        // 不经本函数（*_test 库硬校验），授权不外溢。
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("SET isahl.ddl_authorized = 'on'")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with(connect_options)
        .await
        .map_err(|e| format!("连接测试库失败（{database_url}）：{e}"))
}

/// 连接后校验：实际库为 `*_test`，且与共享锁持有的库一致。
async fn verify_test_pool(
    pool: &PgPool,
    locked_db: &str,
    database_url: &str,
    caller: &str,
) -> Result<(), String> {
    let db_name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(pool)
        .await
        .map_err(|e| format!("{caller}: 读取 current_database() 失败：{e}"))?;
    if !db_name.ends_with("_test") {
        panic!(
            "{caller} 连接后校验失败：实际落在非测试库 '{db_name}'（URL: {database_url}）。\
             测试数据库连接 MUST 指向 *_test 库。"
        );
    }
    if db_name != locked_db {
        panic!(
            "{caller} 连接后校验失败：连接库 '{db_name}' 与共享锁库 '{locked_db}' 不一致\
             （URL: {database_url}）。"
        );
    }
    Ok(())
}

/// 尝试连接测试数据库（跳过模式）。
///
/// 供"DB 不可用则跳过"测试使用：URL 校验与 [`connect_test_db`] 一致（非 `*_test`
/// 库同样 panic，不豁免），仅连接失败返回 `None`（测试跳过）。
pub async fn try_connect_test_db() -> Option<PgPool> {
    let database_url = test_database_url();
    let locked_db = match acquire_shared_test_db_lock(&database_url).await {
        Ok(db) => db,
        Err(SharedLockError::Unavailable(e)) => {
            eprintln!("[testing] try_connect_test_db 跳过：{e}");
            return None;
        }
        // 死锁（40P01）/ 锁等待任务异常不是「DB 不可达」：try 路径不得静默跳过。
        Err(e @ SharedLockError::Fatal(_)) => {
            panic!("try_connect_test_db: {e}");
        }
    };
    let pool = match build_test_pool(sqlx::postgres::PgPoolOptions::new(), &database_url).await {
        Ok(pool) => pool,
        Err(e) => {
            eprintln!("[testing] try_connect_test_db 跳过：{e}");
            return None;
        }
    };
    if let Err(e) = verify_test_pool(&pool, &locked_db, &database_url, "try_connect_test_db").await
    {
        eprintln!("[testing] try_connect_test_db 跳过：{e}");
        return None;
    }
    Some(pool)
}

/// 共享测试库进程级锁的保活连接：advisory lock 绑定会话，连接存活则锁保持；进程退出时
/// PostgreSQL 随会话关闭自动释放，不产生残留锁文件。`StdMutex` 仅用于满足静态变量的
/// `Sync` 约束，不参与互斥。
struct HeldSharedTestDbLock {
    _conn: StdMutex<PgConnection>,
}

/// 进程内已持有的测试库锁（按 `current_database()` 分键）：同一进程可同时持多个测试库锁
/// （例如 ns 业务测试库 + 平台 `isahl_meta` 测试库），各库独立互斥、互不阻塞。
static HELD_SHARED_TEST_DB_LOCKS: LazyLock<
    tokio::sync::Mutex<HashMap<String, HeldSharedTestDbLock>>,
> = LazyLock::new(|| tokio::sync::Mutex::new(HashMap::new()));

/// 共享测试库锁获取错误：仅连接不可达可被跳过模式吞掉；死锁/任务异常必须 fail-loud。
#[derive(Debug)]
enum SharedLockError {
    Unavailable(String),
    Fatal(String),
}

impl std::fmt::Display for SharedLockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SharedLockError::Unavailable(e) | SharedLockError::Fatal(e) => f.write_str(e),
        }
    }
}

/// 判定 advisory lock 等待错误是否为死锁（PG 40P01 / 文案 deadlock）。
fn is_deadlock_error_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("deadlock") || lower.contains("40p01") || message.contains("死锁")
}

/// 获取按测试库名分键的跨进程 advisory lock（进程生命周期内每库只取一次）。
///
/// 锁键 = `(hashtext('alioth-test-db'), hashtext(current_database()))`：
/// - 跨进程/跨服务/跨机器共享同一测试库的互斥（替代各服务各自写的进程内 Mutex/文件锁）；
/// - 不同 `*_test` 库键不同，可并行；同一进程可同时持多个库的锁；
/// - 连接失败 → `Unavailable`（`try_connect_test_db` 跳过返回 None）；死锁/任务异常/URL 非法 →
///   `Fatal`（`try_connect_test_db` 与 `connect_test_db` 均 fail-loud panic）。
async fn acquire_shared_test_db_lock(database_url: &str) -> Result<String, SharedLockError> {
    let mut held = HELD_SHARED_TEST_DB_LOCKS.lock().await;
    // 快速路径：常规 URL 的库名即锁键，重复连接不再额外建锁连接。
    if let Ok(parsed) = Url::parse(database_url) {
        if let Some(db_hint) = parsed.path_segments().and_then(|mut segs| segs.next_back()) {
            if held.contains_key(db_hint) {
                return Ok(db_hint.to_string());
            }
        }
    }
    let app_name = format!("alioth-test-lock:{}", std::process::id());
    let connect_options = sqlx::postgres::PgConnectOptions::from_str(database_url)
        .map_err(|e| SharedLockError::Fatal(format!("测试库锁连接 URL 解析失败：{e}")))?
        .statement_cache_capacity(0)
        .application_name(&app_name);
    let mut conn = PgConnection::connect_with(&connect_options)
        .await
        .map_err(|e| SharedLockError::Unavailable(format!("共享测试库锁连接失败：{e}")))?;
    let db_name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&mut conn)
        .await
        .map_err(|e| {
            SharedLockError::Unavailable(format!("读取测试库 current_database() 失败：{e}"))
        })?;
    if !db_name.ends_with("_test") {
        panic!(
            "共享测试库锁连接后校验失败：实际落在非测试库 '{db_name}'（URL: {database_url}）。\
             测试数据库连接 MUST 指向 *_test 库。"
        );
    }
    if held.contains_key(&db_name) {
        return Ok(db_name);
    }
    let started = Instant::now();
    let timeout_secs = std::env::var("ALIOTH_TEST_DB_LOCK_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(1800);
    let timeout = Duration::from_secs(timeout_secs);
    // 跨进程多库取锁用**阻塞** pg_advisory_lock：进程持有 A 再申请 B 时，PostgreSQL
    // 锁管理器把该等待登记进 wait-for graph；两端形成 A↔B 环路时由死锁检测器以
    // 40P01（deadlock detected）立即打破，不再靠 1800s 超时才发现。超时与持锁者诊断
    // 仍作为兜底保留。
    let db_for_task = db_name.clone();
    let mut conn_for_task = conn;
    let mut lock_task = tokio::spawn(async move {
        let res = sqlx::query("SELECT pg_advisory_lock(hashtext('alioth-test-db'), hashtext($1))")
            .bind(&db_for_task)
            .execute(&mut conn_for_task)
            .await;
        match res {
            Ok(_) => Ok(conn_for_task),
            Err(e) => Err(format!("获取共享测试库锁失败（{db_for_task}）：{e}")),
        }
    });
    let mut diag: Option<PgConnection> = None;
    let started_tokio = tokio::time::Instant::now();
    let deadline = started_tokio + timeout;
    let mut next_log = started_tokio + Duration::from_secs(1);
    let lock_result = loop {
        let next_wake = if next_log < deadline {
            next_log
        } else {
            deadline
        };
        tokio::select! {
            joined = &mut lock_task => {
                break joined;
            }
            _ = tokio::time::sleep_until(next_wake) => {
                if diag.is_none() {
                    diag = connect_lock_diagnostic(database_url).await;
                }
                let holder = match diag.as_mut() {
                    Some(conn) => query_shared_lock_holder(conn, &db_name).await,
                    None => "unknown".to_string(),
                };
                if tokio::time::Instant::now() >= deadline {
                    lock_task.abort();
                    let _ = lock_task.await;
                    panic!(
                        "等待共享测试库锁 {db_name} 超时（{}s；ALIOTH_TEST_DB_LOCK_TIMEOUT_SECS 可调），\
                         另一测试进程未释放锁（持锁者: {holder}）",
                        timeout_secs
                    );
                }
                eprintln!(
                    "[testing] 等待共享测试库锁 {db_name}：另一测试进程正在使用该库…已等待 {:.1}s（持锁者: {holder}）",
                    started.elapsed().as_secs_f64()
                );
                next_log = tokio::time::Instant::now() + Duration::from_secs(2);
            }
        }
    };
    let conn = match lock_result {
        Ok(Ok(conn)) => conn,
        Ok(Err(e)) => {
            if diag.is_none() {
                diag = connect_lock_diagnostic(database_url).await;
            }
            let holder = match diag.as_mut() {
                Some(conn) => query_shared_lock_holder(conn, &db_name).await,
                None => "unknown".to_string(),
            };
            let msg = format!("{e}（持锁者: {holder}）");
            return Err(if is_deadlock_error_message(&msg) {
                SharedLockError::Fatal(msg)
            } else {
                SharedLockError::Unavailable(msg)
            });
        }
        Err(join_err) => {
            return Err(SharedLockError::Fatal(format!(
                "共享测试库锁等待任务异常：{join_err}"
            )))
        }
    };
    let waited = started.elapsed();
    if waited >= Duration::from_secs(1) {
        eprintln!(
            "[testing] 已取得共享测试库锁 {db_name}（等待 {:.1}s，pid={}）",
            waited.as_secs_f64(),
            std::process::id()
        );
    }
    held.insert(
        db_name.clone(),
        HeldSharedTestDbLock {
            _conn: StdMutex::new(conn),
        },
    );
    Ok(db_name)
}

/// 等待日志用的独立诊断连接（不参与锁申请，仅查询持锁者）。
async fn connect_lock_diagnostic(database_url: &str) -> Option<PgConnection> {
    let app_name = format!("alioth-test-diag:{}", std::process::id());
    let opts = sqlx::postgres::PgConnectOptions::from_str(database_url)
        .ok()?
        .statement_cache_capacity(0)
        .application_name(&app_name);
    PgConnection::connect_with(&opts).await.ok()
}

/// 查询当前持有共享测试库锁的会话（`pid:application_name:state`）；查询不到返回 `unknown`。
async fn query_shared_lock_holder(conn: &mut PgConnection, db_name: &str) -> String {
    let holder: Option<String> = sqlx::query_scalar::<_, Option<String>>(
        "SELECT string_agg(a.pid::text || ':' || COALESCE(NULLIF(a.application_name, ''), '?') || ':' || COALESCE(a.state, '?'), ',') \
         FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
         WHERE l.locktype = 'advisory' AND l.granted \
           AND l.classid = hashtext('alioth-test-db')::oid \
           AND l.objid = hashtext($1)::oid AND l.objsubid = 2 \
           AND a.pid <> pg_backend_pid()",
    )
    .bind(db_name)
    .fetch_one(&mut *conn)
    .await
    .ok()
    .flatten();
    holder.unwrap_or_else(|| "unknown".to_string())
}

thread_local! {
    /// 当前测试线程的 run tag（同一测试内重复调用返回同一 tag）。
    static RUN_TAG: RefCell<Option<String>> = const { RefCell::new(None) };
}

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

/// 生成本测试线程的 run tag（纳秒 + pid + 进程内序号）并绑定到当前测试线程。
///
/// 同一测试内重复调用返回同一 tag（夹具命名与清理共用一把钥匙）；夹具的标识列
/// （如 `notice` / `code`）携带该 tag，run 级清理据此精确定位本 run 写入面。
pub fn run_tag() -> String {
    RUN_TAG.with(|cell| {
        if let Some(tag) = cell.borrow().as_ref() {
            return tag.clone();
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let tag = format!("rt-{nanos}-{}-{seq}", std::process::id());
        *cell.borrow_mut() = Some(tag.clone());
        tag
    })
}

/// run 级清理目标：显式枚举的 `(schema, table, tag 列)`；禁止 TRUNCATE / 全库扫描。
#[derive(Debug, Clone, Copy)]
pub struct CleanupTarget<'a> {
    /// 目标 schema（如 `isahl` / `isahl_auth`）。
    pub schema: &'a str,
    /// 目标表（显式枚举，非运行期用户输入）。
    pub table: &'a str,
    /// 携带 run tag 的文本列（如 `notice` / `code`）。
    pub column: &'a str,
}

impl<'a> CleanupTarget<'a> {
    pub const fn new(schema: &'a str, table: &'a str, column: &'a str) -> Self {
        Self {
            schema,
            table,
            column,
        }
    }
}

/// 把 tag 转成 `LIKE` 的包含匹配模式（转义 `\` `%` `_`，避免 tag 内通配符扩大删除面）。
fn like_contains_pattern(tag: &str) -> String {
    let mut escaped = String::with_capacity(tag.len() + 2);
    escaped.push('%');
    for c in tag.chars() {
        if matches!(c, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped.push('%');
    escaped
}

/// 装配清理 SQL 的错误转换（避免与 `DynamicSql::build` 同处一个 `let` 初始化式——
/// raw-sql-escape 判据把同语句内的 `format!` 视作装配来源）。
fn cleanup_sql_build_error(op: &str, e: crate::sql_dispatch::SqlBuildError) -> sqlx::Error {
    sqlx::Error::Protocol(format!("cleanup_run: 装配 {op} SQL 失败：{e}"))
}

/// 在给定连接上按 run tag 删除显式枚举目标表的夹具行，并复查零残留。
///
/// 仅作用于本 run 夹具行：tag 唯一 ⇒ 不误伤并行测试/历次 run；**禁** TRUNCATE。
/// 删除顺序 = 先 `statements`（调用方提供的编译期静态 SQL，`$1` 绑定 `%tag%`，用于依赖
/// join 清理）再 `targets`（显式 `(schema, table, column)` 直接清理）。`residues` 为额外
/// 残留复查 SQL（`SELECT COUNT(*) ... $1`，同样静态），与 target 自动复查一并判定零残留。
async fn cleanup_run_on_conn(
    conn: &mut PgConnection,
    tag: &str,
    targets: &[CleanupTarget<'_>],
    statements: &[&'static str],
    residues: &[&'static str],
) -> Result<u64, sqlx::Error> {
    if tag.is_empty() {
        return Err(sqlx::Error::Protocol(
            "cleanup_run: run tag 不能为空".to_string(),
        ));
    }
    let pattern = like_contains_pattern(tag);
    let mut removed = 0u64;
    for sql in statements {
        removed += sqlx::query(sqlx::AssertSqlSafe(*sql))
            .bind(&pattern)
            .execute(&mut *conn)
            .await?
            .rows_affected();
    }
    for target in targets {
        let schema = Ident::parse(target.schema)
            .map_err(|e| sqlx::Error::Protocol(format!("cleanup_run: {e}")))?;
        let table = Ident::parse(target.table)
            .map_err(|e| sqlx::Error::Protocol(format!("cleanup_run: {e}")))?;
        let column = Ident::parse(target.column)
            .map_err(|e| sqlx::Error::Protocol(format!("cleanup_run: {e}")))?;
        let delete_sql = DynamicSql::build(
            "DELETE FROM {}.{} WHERE {} LIKE $1 ESCAPE '\\'",
            &[
                SqlPart::Ident(schema),
                SqlPart::Ident(table),
                SqlPart::Ident(column),
            ],
        )
        .map_err(|e| cleanup_sql_build_error("DELETE", e))?;
        removed += sqlx::query(delete_sql.sql_safe())
            .bind(&pattern)
            .execute(&mut *conn)
            .await?
            .rows_affected();
    }
    let mut residue = 0u64;
    for target in targets {
        let schema = Ident::parse(target.schema)
            .map_err(|e| sqlx::Error::Protocol(format!("cleanup_run: {e}")))?;
        let table = Ident::parse(target.table)
            .map_err(|e| sqlx::Error::Protocol(format!("cleanup_run: {e}")))?;
        let column = Ident::parse(target.column)
            .map_err(|e| sqlx::Error::Protocol(format!("cleanup_run: {e}")))?;
        let count_sql = DynamicSql::build(
            "SELECT COUNT(*) FROM {}.{} WHERE {} LIKE $1 ESCAPE '\\'",
            &[
                SqlPart::Ident(schema),
                SqlPart::Ident(table),
                SqlPart::Ident(column),
            ],
        )
        .map_err(|e| cleanup_sql_build_error("COUNT", e))?;
        residue += sqlx::query_scalar::<_, i64>(count_sql.sql_safe())
            .bind(&pattern)
            .fetch_one(&mut *conn)
            .await? as u64;
    }
    for sql in residues {
        residue += sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(*sql))
            .bind(&pattern)
            .fetch_one(&mut *conn)
            .await? as u64;
    }
    if residue != 0 {
        return Err(sqlx::Error::Protocol(format!(
            "cleanup_run: run tag {tag} 清理后仍残留 {residue} 行（run 结束零残留判据不满足）"
        )));
    }
    Ok(removed)
}

/// 按 run tag 精确删除本 run 夹具行（显式目标表清单；删除后复查零残留）。
///
/// 清理失败返回 `Err`，由调用方 fail-loud（[`RunGuard`] 或测试断言）。
pub async fn cleanup_run(
    pool: &PgPool,
    tag: &str,
    targets: &[CleanupTarget<'_>],
) -> Result<u64, sqlx::Error> {
    cleanup_run_plan(pool, tag, &[], targets, &[]).await
}

/// 带静态 SQL 计划（依赖清理 + 额外残留复查）的 run 级清理入口。
///
/// `statements` / `residues` MUST 为编译期静态 SQL 字面量：`$1` 绑定 `%<run tag>%`，
/// 禁止拼接运行期输入、禁止 TRUNCATE / 全库扫描。
pub async fn cleanup_run_plan(
    pool: &PgPool,
    tag: &str,
    statements: &[&'static str],
    targets: &[CleanupTarget<'_>],
    residues: &[&'static str],
) -> Result<u64, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    cleanup_run_on_conn(&mut conn, tag, targets, statements, residues).await
}

/// 共享清理 SQL 执行宏：执行一条编译期静态清理 SQL，按顺序绑定参数并返回受影响行数。
///
/// 供固定 id/多参数依赖清理助手迁移使用（复杂先后依赖仍由调用方显式步骤表达）；
/// `$sql` MUST 为静态 SQL 字面量，禁止拼接运行期标识符 / TRUNCATE / 全库扫描。
#[macro_export]
macro_rules! cleanup_exec {
    ($pool:expr, sqlx::AssertSqlSafe($sql:expr) $(, $arg:expr)* $(,)?) => {{
        let mut query = ::sqlx::query(::sqlx::AssertSqlSafe($sql));
        $( query = query.bind($arg); )*
        query.execute($pool).await
    }};
    ($pool:expr, $sql:expr $(, $arg:expr)* $(,)?) => {{
        let sql: &'static str = $sql;
        let mut query = ::sqlx::query(::sqlx::AssertSqlSafe(sql));
        $( query = query.bind($arg); )*
        query.execute($pool).await
    }};
}
pub use crate::cleanup_exec;

/// 执行经 [`crate::sql_dispatch::DynamicSql`] 校验并包装的动态清理 SQL（仅限 DDL/动态表名）。
pub async fn cleanup_exec_safe<S>(
    pool: &PgPool,
    sql: sqlx::AssertSqlSafe<S>,
) -> Result<sqlx::postgres::PgQueryResult, sqlx::Error>
where
    sqlx::AssertSqlSafe<S>: sqlx::SqlSafeStr,
{
    sqlx::query(sql).execute(pool).await
}

/// 显式夹具键清理参数（固定 id / 业务键；用于无法使用 run tag 列的历史夹具清理）。
#[derive(Debug, Clone, Copy)]
pub enum CleanupArg<'a> {
    Id(i64),
    Key(&'a str),
    Ids(&'a [i64]),
    Keys(&'a [&'a str]),
    Timestamp(&'a chrono::DateTime<chrono::Utc>),
}

/// 单条清理 SQL 与绑定参数（SQL MUST 为编译期静态字面量，禁止拼接运行期输入/TRUNCATE）。
#[derive(Debug)]
pub struct CleanupStep<'a> {
    sql: &'static str,
    args: Vec<CleanupArg<'a>>,
}

impl<'a> CleanupStep<'a> {
    pub const fn new(sql: &'static str) -> Self {
        Self {
            sql,
            args: Vec::new(),
        }
    }

    pub fn id(mut self, id: i64) -> Self {
        self.args.push(CleanupArg::Id(id));
        self
    }

    pub fn key(mut self, key: &'a str) -> Self {
        self.args.push(CleanupArg::Key(key));
        self
    }

    pub fn ids(mut self, ids: &'a [i64]) -> Self {
        self.args.push(CleanupArg::Ids(ids));
        self
    }

    pub fn keys(mut self, keys: &'a [&'a str]) -> Self {
        self.args.push(CleanupArg::Keys(keys));
        self
    }

    pub fn timestamp(mut self, ts: &'a chrono::DateTime<chrono::Utc>) -> Self {
        self.args.push(CleanupArg::Timestamp(ts));
        self
    }
}

/// 执行显式静态清理步骤（按顺序绑定 `$1..`；用于固定 id/键型夹具清理）。
///
/// 与 [`cleanup_run_plan`] 一样只作用于调用方显式枚举的夹具行，禁止 TRUNCATE / 全库扫描；
/// 返回受影响行数，SQL 错误原样返回，由调用方 fail-loud。
pub async fn cleanup_steps(pool: &PgPool, steps: &[CleanupStep<'_>]) -> Result<u64, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let mut removed = 0u64;
    for step in steps {
        let mut query = sqlx::query(sqlx::AssertSqlSafe(step.sql));
        for arg in &step.args {
            query = match arg {
                CleanupArg::Id(v) => query.bind(*v),
                CleanupArg::Key(v) => query.bind(*v),
                CleanupArg::Ids(vs) => query.bind(vs.to_vec()),
                CleanupArg::Keys(vs) => {
                    query.bind(vs.iter().map(|s| (*s).to_string()).collect::<Vec<String>>())
                }
                CleanupArg::Timestamp(ts) => query.bind(*ts),
            };
        }
        removed += query.execute(&mut *conn).await?.rows_affected();
    }
    Ok(removed)
}

/// 按单个测试夹具 id 执行一组静态清理 SQL（每条 SQL 绑定同一 `$1 = id`）。
pub async fn cleanup_id(
    pool: &PgPool,
    id: i64,
    statements: &[&'static str],
) -> Result<u64, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let mut removed = 0u64;
    for sql in statements {
        removed += sqlx::query(sqlx::AssertSqlSafe(*sql))
            .bind(id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
    }
    Ok(removed)
}

/// 按单个测试夹具文本键执行一组静态清理 SQL（每条 SQL 绑定同一 `$1 = key`）。
pub async fn cleanup_key(
    pool: &PgPool,
    key: &str,
    statements: &[&'static str],
) -> Result<u64, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let mut removed = 0u64;
    for sql in statements {
        removed += sqlx::query(sqlx::AssertSqlSafe(*sql))
            .bind(key)
            .execute(&mut *conn)
            .await?
            .rows_affected();
    }
    Ok(removed)
}

/// 对一组 id 逐一执行同一组静态清理 SQL（`$1 = 当前 id`），保持插入顺序清理。
pub async fn cleanup_id_list(
    pool: &PgPool,
    ids: &[i64],
    statements: &[&'static str],
) -> Result<u64, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let mut removed = 0u64;
    for id in ids {
        for sql in statements {
            removed += sqlx::query(sqlx::AssertSqlSafe(*sql))
                .bind(*id)
                .execute(&mut *conn)
                .await?
                .rows_affected();
        }
    }
    Ok(removed)
}

/// 按显式 `(schema, table, key 列)` 精确匹配单个 id/文本键清理，并复查零残留。
///
/// 适用于历史 `cleanup(pool, table, id)` 形态；标识符经 [`Ident`] 校验双引号转义，
/// SQL 只接受 `Id`/`Key` 参数，禁止 TRUNCATE / 全库扫描。
pub async fn cleanup_targets_exact(
    pool: &PgPool,
    arg: CleanupArg<'_>,
    targets: &[CleanupTarget<'_>],
) -> Result<u64, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let mut removed = 0u64;
    for target in targets {
        let schema = Ident::parse(target.schema)
            .map_err(|e| sqlx::Error::Protocol(format!("cleanup_targets_exact: {e}")))?;
        let table = Ident::parse(target.table)
            .map_err(|e| sqlx::Error::Protocol(format!("cleanup_targets_exact: {e}")))?;
        let column = Ident::parse(target.column)
            .map_err(|e| sqlx::Error::Protocol(format!("cleanup_targets_exact: {e}")))?;
        let delete_sql = DynamicSql::build(
            "DELETE FROM {}.{} WHERE {} = $1",
            &[
                SqlPart::Ident(schema),
                SqlPart::Ident(table),
                SqlPart::Ident(column),
            ],
        )
        .map_err(|e| cleanup_sql_build_error("EXACT DELETE", e))?;
        let count_sql = DynamicSql::build(
            "SELECT COUNT(*) FROM {}.{} WHERE {} = $1",
            &[
                SqlPart::Ident(schema),
                SqlPart::Ident(table),
                SqlPart::Ident(column),
            ],
        )
        .map_err(|e| cleanup_sql_build_error("EXACT COUNT", e))?;
        removed += match arg {
            CleanupArg::Id(id) => sqlx::query(delete_sql.sql_safe())
                .bind(id)
                .execute(&mut *conn)
                .await?
                .rows_affected(),
            CleanupArg::Key(key) => sqlx::query(delete_sql.sql_safe())
                .bind(key)
                .execute(&mut *conn)
                .await?
                .rows_affected(),
            _ => {
                return Err(sqlx::Error::Protocol(
                    "cleanup_targets_exact: 仅支持 Id / Key 标量参数".to_string(),
                ))
            }
        };
        let residue: i64 = match arg {
            CleanupArg::Id(id) => {
                sqlx::query_scalar(count_sql.sql_safe())
                    .bind(id)
                    .fetch_one(&mut *conn)
                    .await?
            }
            CleanupArg::Key(key) => {
                sqlx::query_scalar(count_sql.sql_safe())
                    .bind(key)
                    .fetch_one(&mut *conn)
                    .await?
            }
            _ => unreachable!(),
        };
        if residue != 0 {
            return Err(sqlx::Error::Protocol(format!(
                "cleanup_targets_exact: {}.{} 清理后仍残留 {residue} 行",
                target.schema, target.table
            )));
        }
    }
    Ok(removed)
}

/// RunGuard Drop 期清理连接：复用与测试池一致的连接设定（语句缓存 0 + ddl-guard GUC）。
async fn connect_test_cleanup_connection(database_url: &str) -> Result<PgConnection, String> {
    let app_name = format!("alioth-test-cleanup:{}", std::process::id());
    let opts = sqlx::postgres::PgConnectOptions::from_str(database_url)
        .map_err(|e| format!("清理连接 URL 解析失败：{e}"))?
        .statement_cache_capacity(0)
        .application_name(&app_name);
    let mut conn = PgConnection::connect_with(&opts)
        .await
        .map_err(|e| format!("清理连接失败：{e}"))?;
    sqlx::query("SET isahl.ddl_authorized = 'on'")
        .execute(&mut conn)
        .await
        .map_err(|e| format!("清理连接设置 isahl.ddl_authorized 失败：{e}"))?;
    Ok(conn)
}

/// 清理测试数据（run 级入口）：按当前线程 [`run_tag`] 清理显式枚举的夹具表。
///
/// 与旧空操作不同：调用方 MUST 显式提供目标表清单（平台不感知业务表结构，禁止全库扫描 /
/// TRUNCATE）；清理后复查零残留，失败返回 `Err`。需要 Drop 期自动收尾时用 [`RunGuard`]。
pub async fn cleanup_test_db(
    pool: &PgPool,
    targets: &[CleanupTarget<'_>],
) -> Result<u64, sqlx::Error> {
    let tag = run_tag();
    cleanup_run(pool, &tag, targets).await
}

/// 测试 run 收尾守卫：测试体结束（含 panic 展开）时按 tag 清理本 run 夹具行。
///
/// 清理在独立线程 + 独立 runtime + 独立连接中执行（panic 展开期当前 runtime 已不可用）；
/// 清理失败 fail-loud：正常路径 `panic!`，panic 展开期 `abort`（禁静默吞错）。
pub struct RunGuard {
    tag: String,
    targets: Vec<CleanupTarget<'static>>,
    statements: Vec<&'static str>,
    residues: Vec<&'static str>,
}

impl RunGuard {
    /// 绑定当前线程的 run tag（须在任何夹具写入之前创建）。
    pub fn new(targets: &[CleanupTarget<'static>]) -> Self {
        Self {
            tag: run_tag(),
            targets: targets.to_vec(),
            statements: Vec::new(),
            residues: Vec::new(),
        }
    }

    /// 带显式 tag 的守卫（测试夹具 tag 非 [`run_tag`] 时使用；须与夹具标识列一致）。
    pub fn with_tag(tag: impl Into<String>, targets: &[CleanupTarget<'static>]) -> Self {
        Self::from_plan_with_tag(tag, &[], targets, &[])
    }

    /// 带静态 SQL 计划（依赖清理先于直接 targets；额外残留复查）的守卫。
    pub fn from_plan(
        statements: &[&'static str],
        targets: &[CleanupTarget<'static>],
        residues: &[&'static str],
    ) -> Self {
        Self::from_plan_with_tag(run_tag(), statements, targets, residues)
    }

    /// 带显式 tag 的静态 SQL 计划守卫。
    pub fn from_plan_with_tag(
        tag: impl Into<String>,
        statements: &[&'static str],
        targets: &[CleanupTarget<'static>],
        residues: &[&'static str],
    ) -> Self {
        Self {
            tag: tag.into(),
            targets: targets.to_vec(),
            statements: statements.to_vec(),
            residues: residues.to_vec(),
        }
    }

    /// 当前守卫持有的 run tag（夹具命名用）。
    pub fn tag(&self) -> &str {
        &self.tag
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let tag = self.tag.clone();
        let targets = self.targets.clone();
        let statements = self.statements.clone();
        let residues = self.residues.clone();
        let joined = std::thread::spawn(move || -> Result<u64, String> {
            let url = test_database_url();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("清理 runtime 构建失败：{e}"))?;
            rt.block_on(async move {
                let mut conn = connect_test_cleanup_connection(&url).await?;
                cleanup_run_on_conn(&mut conn, &tag, &targets, &statements, &residues)
                    .await
                    .map_err(|e| e.to_string())
            })
        })
        .join();
        let failure = match joined {
            Ok(Ok(_removed)) => return,
            Ok(Err(e)) => format!("cleanup_run 失败（fail-loud）: {e}"),
            Err(_) => "cleanup_run 线程 panic（fail-loud）".to_string(),
        };
        if std::thread::panicking() {
            eprintln!("[RunGuard] {failure}（测试已 panic）");
            std::process::abort();
        }
        panic!("{failure}");
    }
}

/// 开始测试事务。事务结束时自动回滚，不影响其他测试。
pub async fn begin_test_tx(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    pool.begin()
        .await
        .expect("Failed to begin test transaction")
}

/// 测试 schema 守门：断言当前连接是测试库。
///
/// 仅检查库名含 `_test`，不执行 TRUNCATE。
/// Alioth namespace 可通过自己的测试 helper 实现 TRUNCATE。
pub async fn setup_test_schema_light(pool: &PgPool) -> Result<(), Box<dyn std::error::Error>> {
    let db_name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(pool)
        .await?;
    if !db_name.contains("_test") {
        return Err(format!(
            "test db required (got '{}'); set DATABASE_URL={}",
            db_name,
            test_database_url()
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_url_rejects_non_test_db() {
        // harden-test-db-isolation：非 *_test 库必须 panic
        let r = std::panic::catch_unwind(|| {
            assert_test_db_url("postgres://isahl@localhost:5432/aliothstudio_dev")
        });
        assert!(r.is_err(), "非 *_test 库 URL 必须 panic");

        let r = std::panic::catch_unwind(|| {
            assert_test_db_url("postgres://isahl@localhost:5432/aliothstudio")
        });
        assert!(r.is_err(), "生产库名 URL 必须 panic");
    }

    #[test]
    fn test_url_accepts_test_db() {
        assert_test_db_url("postgres://isahl@localhost:5432/aliothstudio_test");
        assert_test_db_url("postgres://isahl@localhost:5432/wz_test?sslmode=disable");
        assert_test_db_url("postgres://isahl@localhost:5432/ns_test");
    }

    #[test]
    fn deadlock_error_message_classification() {
        assert!(is_deadlock_error_message(
            "获取共享测试库锁失败：deadlock detected (SQLSTATE 40P01)"
        ));
        assert!(is_deadlock_error_message("数据库死锁"));
        assert!(!is_deadlock_error_message(
            "共享测试库锁连接失败：Connection refused"
        ));
    }

    #[test]
    fn ns_from_pre_proc_names_requires_single_ns() {
        // ns 仓形态：恰一个 ns 目录 ⇒ 派生 `{ns}_test` 的库名前缀。
        assert_eq!(
            ns_from_pre_proc_names(vec!["WZ".into(), "_internal".into()]),
            Some("wz".to_string())
        );
        assert_eq!(
            ns_from_pre_proc_names(vec!["Cosmic-Tools".into()]),
            Some("cosmic_tools".to_string())
        );
        // 平台仓形态（多 ns）或空 ⇒ 不判定（回落平台测试库语义）。
        assert_eq!(ns_from_pre_proc_names(vec!["WZ".into(), "SE".into()]), None);
        assert_eq!(ns_from_pre_proc_names(vec!["_internal".into()]), None);
    }
}

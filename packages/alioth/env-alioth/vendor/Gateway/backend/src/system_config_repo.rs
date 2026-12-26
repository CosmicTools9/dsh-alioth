use async_trait::async_trait;
use ontology_binding::Coords;
use sqlx::{Error, PgPool};
use system_config::{
    CreateSystemConfigRequest, SystemConfig, SystemConfigRepository, UpdateSystemConfigRequest,
};
use trigger_registry::lifecycle::derive_form_type;

/// 前端请求分类（`_f_` 请求参数，业务枚举 llm/email/...）→ 目标表。
/// 注意：这是「请求参数 → 表」的翻译，与物理 `_f_` 列无关——活库
/// `zc_id_prot-*_config` 的 `_f_`/`_t_` 列由 `dk_function.code` 前缀自动派生
/// （ALIOTH_ONTOLOGY_SPEC §4.3），业务层禁止显式赋值。
/// 未知分类返回 None（由 service validate_request 兜底）。
///
/// 单族配置表投影（`_f_` 由分类字面量派生；正文单一来源）
macro_rules! live_fields {
    ($category:literal) => {
        concat!(
            "id, notice, code, '",
            $category,
            "' AS \"_f_\", settings->>'provider' AS \"_t_\", comments, \
             enc_fields AS credentials, settings, \
             COALESCE((settings->>'enabled')::boolean, false) AS enabled, \
             COALESCE((settings->>'is_default')::boolean, false) AS is_default, \
             settings->>'domain_' AS domain_, \
             created_at, updated_at, created_by_id, updated_by_id, deleted_at"
        )
    };
}

/// 八族配置表 → 分类 + 编译期 SQL（表名与投影同源；新增族 = 加一行）
///
/// 投影语义（见 [`live_fields`]）：`_f_` 由分类字面量派生（勿读物理列）；
/// `_t_`（provider）读 `settings->>'provider'`；enc_fields → credentials；
/// settings 内嵌 enabled/is_default/domain_。
///
/// **code 作用域**（env 族一表两分类，amap-system-config-category）：env 配置族表
/// 同时承载 approval 与 amap 两分类，第三参为编译期 code 谓词（WHERE 追加片段），
/// 两作用域互斥——`integration:amap` 行 MUST 标 `amap`、不得混入 approval。
struct ConfigFamilySql {
    category: &'static str,
    /// 表级坐标三元组。写径据此盖章 `dk_*`：坐标声明正本 = ns `service.json`
    /// （`check-ontology-coords` 判据），平台写径无 ns 面可读 ⇒ 在共享 Service 侧静态绑定
    /// （同 `ontology_binding` 契约；6 个集成配置族按语义取 prot 表先例值，
    /// 模型登记待 `MC-20261111-config-family-coords-class-gaps` 确认）。
    /// 未配置坐标的族为 `None`（`dk_*` 允许 NULL，保留给未来无坐标族）。
    coords: Option<Coords>,
    select_by_code: &'static str,
    select_by_id: &'static str,
    insert_sql: &'static str,
    update_sql: &'static str,
    soft_delete_sql: &'static str,
    /// 单 default 维护：清同族同 `domain_` 其他活行的 `settings.is_default`。
    /// 参数 `$1` = 本行 id（insert 传 0），`$2` = 行的 `domain_`（可 NULL）。
    clear_default_sql: &'static str,
}

macro_rules! config_family {
    ($category:literal, $table:literal $(,)?) => {
        config_family!($category, $table, "", None)
    };
    ($category:literal, $table:literal, $scope:literal $(,)?) => {
        config_family!($category, $table, $scope, None)
    };
    ($category:literal, $table:literal, $scope:literal, $coords:expr $(,)?) => {
        ConfigFamilySql {
            category: $category,
            coords: $coords,
            select_by_code: concat!(
                "SELECT ",
                live_fields!($category),
                " FROM isahl.\"",
                $table,
                "\" WHERE code = $1 AND deleted_at IS NULL",
                $scope,
                " LIMIT 1"
            ),
            select_by_id: concat!(
                "SELECT ",
                live_fields!($category),
                " FROM isahl.\"",
                $table,
                "\" WHERE id = $1 AND deleted_at IS NULL",
                $scope,
                " LIMIT 1"
            ),
            insert_sql: concat!(
                "INSERT INTO isahl.\"",
                $table,
                "\" \
                 (notice, code, comments, enc_fields, settings, created_by_id, \
                  dk_scene, dk_factor, dk_function, _f_, _t_) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) RETURNING ",
                live_fields!($category)
            ),
            update_sql: concat!(
                "UPDATE isahl.\"",
                $table,
                "\" SET \
                 notice = COALESCE($2, notice), code = COALESCE($3, code), \
                 comments = COALESCE($4, comments), enc_fields = COALESCE($5, enc_fields), \
                 settings = $6, updated_by_id = COALESCE($7, updated_by_id), updated_at = NOW(), \
                 dk_scene = COALESCE(dk_scene, $8), \
                 dk_factor = COALESCE(dk_factor, $9), \
                 dk_function = COALESCE(dk_function, $10), \
                 _f_ = COALESCE(_f_, $11), \
                 _t_ = COALESCE(_t_, $12) \
                 WHERE id = $1 AND deleted_at IS NULL",
                $scope,
                " RETURNING ",
                live_fields!($category)
            ),
            soft_delete_sql: concat!(
                "UPDATE isahl.\"",
                $table,
                "\" \
                 SET deleted_at = NOW(), updated_at = NOW() \
                 WHERE id = $1 AND deleted_at IS NULL",
                $scope
            ),
            clear_default_sql: concat!(
                "UPDATE isahl.\"",
                $table,
                "\" \
                 SET settings = jsonb_set(coalesce(settings, '{}'::jsonb), '{is_default}', 'false'::jsonb), \
                     updated_at = NOW() \
                 WHERE deleted_at IS NULL AND id <> $1 \
                   AND (settings->>'is_default')::boolean IS TRUE \
                   AND (settings->>'domain_') IS NOT DISTINCT FROM $2",
                $scope
            ),
        }
    };
}

/// 解析族坐标：未声明坐标 ⇒ `(None, None, None)`（`dk_*` 允许 NULL）；
/// 已声明却解析不到维度行 ⇒ fail-closed（MUST NOT 静默落 NULL 坐标）。
async fn resolve_family_coords(
    pool: &PgPool,
    fam: &ConfigFamilySql,
) -> Result<(Option<i64>, Option<i64>, Option<i64>), Error> {
    let Some(coords) = fam.coords else {
        return Ok((None, None, None));
    };
    let (scene, factor, function) = ontology_binding::resolve(pool, coords).await?;
    if scene.is_none() || factor.is_none() || function.is_none() {
        return Err(Error::Protocol(format!(
            "配置族 {} 坐标维度行缺失: {}/{}/{}",
            fam.category, coords.0, coords.1, coords.2
        )));
    }
    Ok((scene, factor, function))
}

/// 类列派生：`dk_function.code` 前缀 → (`_f_`, `_t_`)。
/// 裸 SQL 写径不经过 CRUD 触发器，MUST 自行派生后绑定（与 contract-writer /
/// consignment-writer / waybill-writer 同范式）；无坐标的族为 None。
fn family_form_layer(
    fam: &ConfigFamilySql,
) -> Result<(Option<&'static str>, Option<&'static str>), Error> {
    match fam.coords {
        Some(coords) => derive_form_type(coords.2)
            .map(|(form, layer)| (Some(form), Some(layer)))
            .ok_or_else(|| {
                Error::Protocol(format!(
                    "配置族 {} 的 function code {} 无法派生类列",
                    fam.category, coords.2
                ))
            }),
        None => Ok((None, None)),
    }
}

const CONFIG_FAMILIES: &[ConfigFamilySql] = &[
    // 语义坐标（按表语义 + prot 表既有先例；模型登记待
    // MC-20261111-config-family-coords-class-gaps 由模型中心确认）：
    //   llm = 智体对话 × 系统软件 × 集成设计（JD/GEA/↑_HF）
    //   email/im/webhook/sms = 数据传输 × 系统软件 × 集成设计（JB/GEA/↑_HF）
    //   storage = 数据存储 × 系统软件 × 集成设计（JA/GEA/↑_HF）
    // 先例：zc_id_protocol(ExternalSystem) = JB/GEA/↑_HF；zc_id_prot-openapi_config = JB/GEA/↓_HF。
    config_family!(
        "llm",
        "zc_id_prot-llm_config",
        "",
        Some(("JD", "GEA", "↑_HF"))
    ),
    config_family!(
        "email",
        "zc_id_prot-email_config",
        "",
        Some(("JB", "GEA", "↑_HF"))
    ),
    config_family!(
        "im",
        "zc_id_prot-im_config",
        "",
        Some(("JB", "GEA", "↑_HF"))
    ),
    config_family!(
        "webhook",
        "zc_id_prot-webhook_config",
        "",
        Some(("JB", "GEA", "↑_HF"))
    ),
    config_family!(
        "storage",
        "zc_id_prot-oss_config",
        "",
        Some(("JA", "GEA", "↑_HF"))
    ),
    config_family!(
        "sms",
        "zc_id_prot-sms_config",
        "",
        Some(("JB", "GEA", "↑_HF"))
    ),
    // env 族一表两分类：code 作用域互斥（approval:% ↔ integration:amap）
    // 坐标暂取**声明面/模型种子同值** JE/GEC/↑_DA（Alioth environment/language
    // service.json；seed-auth-approval-flows §5 / seed-platform-env-config）。
    // 注意：**不是终局正本**——共享 kernel identity-org 对同一张表实写 JC/GEC/↑_DA
    // （Framework/backend/identity-org/src/repository/ontology_binding.rs::coords_for_entity
    // 的 "Environment" 分支 + repository/environment.rs 直写），同 ns 两三元组待
    // `.planning/model-requests/MC-20261111-env-config-write-coords.json` 裁决；
    // 裁决后本常量与 identity-org 必须同批对齐（现有 `check-dk-binding-consistency`
    // 对实体名/小写 ENTITY_NAME 形态盲，检不出该分裂）。
    config_family!(
        "approval",
        "zc_id_prot-env_config",
        " AND code LIKE 'approval:%'",
        Some(("JE", "GEC", "↑_DA"))
    ),
    config_family!(
        "amap",
        "zc_id_prot-env_config",
        " AND code = 'integration:amap'",
        Some(("JE", "GEC", "↑_DA"))
    ),
];

/// 八族全量 UNION 列表 SQL（编译期固化；族成员、投影与 code 作用域同源）
macro_rules! live_config_union_sql {
    ($first_c:literal, $first_t:literal, $first_s:literal $(, $c:literal, $t:literal, $s:literal)* $(,)?) => {
        concat!(
            "SELECT * FROM (SELECT ", live_fields!($first_c), " FROM isahl.\"", $first_t,
            "\" WHERE deleted_at IS NULL", $first_s,
            $(
                " UNION ALL SELECT ", live_fields!($c), " FROM isahl.\"", $t,
                "\" WHERE deleted_at IS NULL", $s
            ),*
            , ") c ORDER BY updated_at DESC LIMIT $1 OFFSET $2"
        )
    };
}

const CONFIG_LIST_SQL: &str = live_config_union_sql!(
    "llm",
    "zc_id_prot-llm_config",
    "",
    "email",
    "zc_id_prot-email_config",
    "",
    "im",
    "zc_id_prot-im_config",
    "",
    "webhook",
    "zc_id_prot-webhook_config",
    "",
    "storage",
    "zc_id_prot-oss_config",
    "",
    "sms",
    "zc_id_prot-sms_config",
    "",
    "approval",
    "zc_id_prot-env_config",
    " AND code LIKE 'approval:%'",
    "amap",
    "zc_id_prot-env_config",
    " AND code = 'integration:amap'",
);

/// 分类 code → 族（`_f_` 值域）
fn family_of_category(category: &str) -> Option<&'static ConfigFamilySql> {
    CONFIG_FAMILIES.iter().find(|f| f.category == category)
}

/// 从请求合并 provider/enabled/is_default/domain_ 进 settings。
/// `_t_` 请求字段（provider 业务枚举）并入 settings，不写物理 `_t_` 列。
fn merge_request_flags(
    settings: &mut serde_json::Value,
    provider: Option<&str>,
    enabled: bool,
    is_default: bool,
    domain_: Option<&str>,
) {
    if settings.as_object().is_none() {
        *settings = serde_json::json!({});
    }
    let obj = settings.as_object_mut().expect("settings 已规范为 object");
    if let Some(p) = provider {
        obj.insert("provider".into(), serde_json::json!(p));
    }
    obj.insert("enabled".into(), serde_json::json!(enabled));
    obj.insert("is_default".into(), serde_json::json!(is_default));
    if let Some(d) = domain_ {
        obj.insert("domain_".into(), serde_json::json!(d));
    }
}

#[derive(Clone)]
pub struct SystemConfigRepo {
    pool: PgPool,
}

impl SystemConfigRepo {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl SystemConfigRepository for SystemConfigRepo {
    async fn find_by_code(&self, code: &str) -> Result<Option<SystemConfig>, Error> {
        // 跨全族表查找（未知 code 时逐表探测；通常行数极少）
        for fam in CONFIG_FAMILIES {
            let row = sqlx::query_as::<_, SystemConfig>(fam.select_by_code)
                .bind(code)
                .fetch_optional(&self.pool)
                .await?;
            if let Some(mut cfg) = row {
                cfg._f_ = Some(fam.category.to_string());
                return Ok(Some(cfg));
            }
        }
        Ok(None)
    }

    async fn insert(
        &self,
        req: &CreateSystemConfigRequest,
        actor_id: Option<i64>,
    ) -> Result<SystemConfig, Error> {
        let Some(fam) = req._f_.as_deref().and_then(family_of_category) else {
            return Err(Error::Protocol(format!("不支持的配置分类: {:?}", req._f_)));
        };
        let mut settings = req
            .settings
            .clone()
            .unwrap_or_else(|| serde_json::json!({}));
        merge_request_flags(
            &mut settings,
            req._t_.as_deref(),
            req.enabled,
            req.is_default,
            req.domain_.as_deref(),
        );
        // 不写 `_f_`/`_t_` 物理列（lifecycle 自动维度，业务禁止赋值）。
        // 坐标（声明了坐标的族）：platform 写径无 ns service.json 可读 ⇒ 族静态三元组
        // 经 ontology_binding 解析为 ZUID 后写入，与模型种子同口径（JE/GEC/↑_DA）。
        let (dk_scene, dk_factor, dk_function) = resolve_family_coords(&self.pool, fam).await?;
        let (form, layer) = family_form_layer(fam)?;
        let mut tx = self.pool.begin().await?;
        // 单 default 不变式（2026-12-08 故障）：保存 default 行时先清同族同 domain_ 其他活行，
        // 与 INSERT 同事务——清成功而写失败不会留下「无 default」的中间态。
        if req.is_default {
            sqlx::query(fam.clear_default_sql)
                .bind(0i64)
                .bind(req.domain_.as_deref())
                .execute(&mut *tx)
                .await?;
        }
        let row = sqlx::query_as::<_, SystemConfig>(fam.insert_sql)
            .bind(&req.notice)
            .bind(req.code.clone().or_else(|| {
                // 高德分类为单实例组织级配置：缺省时必须写入查询/注入共用的固定编码。
                (fam.category == "amap").then(|| "integration:amap".to_owned())
            }))
            .bind(&req.comments)
            .bind(&req.credentials) // service 层已加密 → enc_fields
            .bind(&settings)
            .bind(actor_id) // created_by_id = 操作者（PEP RequestContext；None 仅测试/脚本路径）
            .bind(dk_scene)
            .bind(dk_factor)
            .bind(dk_function)
            .bind(form)
            .bind(layer)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn find_by_id(&self, id: i64) -> Result<Option<SystemConfig>, Error> {
        // id 跨族表探测（id 为全局 ZUID，可跨表）
        for fam in CONFIG_FAMILIES {
            let row = sqlx::query_as::<_, SystemConfig>(fam.select_by_id)
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
            if let Some(mut cfg) = row {
                cfg._f_ = Some(fam.category.to_string());
                return Ok(Some(cfg));
            }
        }
        Ok(None)
    }

    async fn list(&self, limit: i64, offset: i64) -> Result<Vec<SystemConfig>, Error> {
        // 八族全量 UNION ALL（分类 = 编译期字面量；env 族两支按 code 作用域互斥）
        sqlx::query_as::<_, SystemConfig>(CONFIG_LIST_SQL)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await
    }

    async fn update(
        &self,
        id: i64,
        req: &UpdateSystemConfigRequest,
        actor_id: Option<i64>,
    ) -> Result<Option<SystemConfig>, Error> {
        let Some(f) = req._f_.as_deref() else {
            return Err(Error::Protocol("更新请求缺少 _f_ 分类".into()));
        };
        let Some(fam) = family_of_category(f) else {
            return Err(Error::Protocol(format!("不支持的配置分类: {}", f)));
        };
        // 现有行（取回 settings 以合并标志/provider）
        let existing = self.find_by_id(id).await?;
        let Some(existing) = existing else {
            return Ok(None);
        };
        let mut settings = req.settings.clone().unwrap_or_else(|| {
            existing
                .settings
                .clone()
                .unwrap_or_else(|| serde_json::json!({}))
        });
        let enabled = req.enabled.or(existing.enabled).unwrap_or(false);
        let is_default = req.is_default.or(existing.is_default).unwrap_or(false);
        let domain_ = req.domain_.clone().or(existing.domain_.clone());
        let provider = req._t_.clone().or_else(|| {
            existing
                .settings
                .as_ref()
                .and_then(|s| s.get("provider").and_then(|v| v.as_str()).map(String::from))
        });
        {
            if settings.as_object().is_none() {
                settings = serde_json::json!({});
            }
            let obj = settings.as_object_mut().expect("settings 已规范为 object");
            if let Some(p) = &provider {
                obj.insert("provider".into(), serde_json::json!(p));
            }
            obj.insert("enabled".into(), serde_json::json!(enabled));
            obj.insert("is_default".into(), serde_json::json!(is_default));
            if let Some(d) = &domain_ {
                obj.insert("domain_".into(), serde_json::json!(d));
            }
        }
        let (dk_scene, dk_factor, dk_function) = resolve_family_coords(&self.pool, fam).await?;
        let (form, layer) = family_form_layer(fam)?;
        let mut tx = self.pool.begin().await?;
        // 单 default 不变式：置本行为 default 时清同族同 domain_ 其他活行（同事务）。
        if is_default {
            sqlx::query(fam.clear_default_sql)
                .bind(id)
                .bind(domain_.as_deref())
                .execute(&mut *tx)
                .await?;
        }
        let row = sqlx::query_as::<_, SystemConfig>(fam.update_sql)
            .bind(id)
            .bind(&req.notice)
            .bind(&req.code)
            .bind(&req.comments)
            .bind(&req.credentials)
            .bind(&settings)
            .bind(actor_id) // updated_by_id = 操作者（COALESCE 保幂等：None 不改写既有值）
            .bind(dk_scene)
            .bind(dk_factor)
            .bind(dk_function)
            .bind(form)
            .bind(layer)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        if let Some(mut cfg) = row {
            cfg._f_ = Some(fam.category.to_string());
            Ok(Some(cfg))
        } else {
            Ok(None)
        }
    }

    async fn soft_delete(&self, id: i64) -> Result<u64, Error> {
        // 逐族表尝试软删（命中的表返回 1）
        for fam in CONFIG_FAMILIES {
            let n = sqlx::query(fam.soft_delete_sql)
                .bind(id)
                .execute(&self.pool)
                .await?
                .rows_affected();
            if n > 0 {
                return Ok(n);
            }
        }
        Ok(0)
    }
}

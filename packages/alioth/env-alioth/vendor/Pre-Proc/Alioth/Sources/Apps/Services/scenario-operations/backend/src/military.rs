//! 作战单元 / 指挥关系 / 评估数据只读投影。
//!
//! 数据来源全部是既有 `isahl` 模型表：`zc_id_mili-unit`（作战单元评估）、
//! `zc_id_subj-military` / `zc_id_team-military`（编制与团队）、
//! `zc_id_subj-team_rr_member` / `_rr_equipment`（`ck_command` 指挥关系）、
//! `zc_id_subj-military_rr_subordinate`（隶属树）与评估维度表。
//! 本模块不建表、不写库，端点只读。`zc_id_cate-team-orga-rlsp` 是模型字典；
//! 种子未发布时 `command_code` / `command_name` 保持 null，关系行仍返回，绝不在 ns 侧补行。

use std::collections::HashMap;

use actix_web::{web, HttpResponse};
use common::{AliothError, ApiResponse};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MilitaryOverview {
    pub units: Vec<MilitaryUnit>,
    pub organizations: Vec<MilitaryOrganization>,
    pub command_categories: Vec<CommandCategory>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MilitaryUnit {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    pub status: Option<String>,
    pub evaluation: Option<MilitaryEvaluation>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MilitaryEvaluation {
    pub standard_code: Option<String>,
    pub standard_name: Option<String>,
    pub criticality: Option<MilitaryLevel>,
    pub threat: Option<MilitaryLevel>,
    pub value: Option<MilitaryLevel>,
    pub vulnerability: Option<MilitaryLevel>,
    pub cost_effect_code: Option<String>,
    pub cost_effect_mark: Option<f64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MilitaryLevel {
    pub code: Option<String>,
    pub name: Option<String>,
    pub value: Option<f64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MilitaryOrganization {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    /// `military` = 军事主体；`team` = 军事团队（编制/配属）。
    pub kind: String,
    pub category_code: Option<String>,
    pub category_name: Option<String>,
    pub echelon_code: Option<String>,
    pub echelon_name: Option<String>,
    pub status: Option<String>,
    pub members: Vec<MilitaryAssetLink>,
    pub equipment: Vec<MilitaryAssetLink>,
    pub subordinates: Vec<MilitarySubordinate>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MilitaryAssetLink {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
    pub command_id: Option<String>,
    pub command_code: Option<String>,
    pub command_name: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MilitarySubordinate {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
    pub trunk: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandCategory {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, FromRow)]
struct UnitRow {
    id: i64,
    code: Option<String>,
    name: Option<String>,
    comments: Option<String>,
    status_code: Option<String>,
    standard_code: Option<String>,
    standard_name: Option<String>,
    criticality_code: Option<String>,
    criticality_name: Option<String>,
    criticality_value: Option<f64>,
    threat_code: Option<String>,
    threat_name: Option<String>,
    threat_value: Option<f64>,
    value_code: Option<String>,
    value_name: Option<String>,
    value_value: Option<f64>,
    vulnerability_code: Option<String>,
    vulnerability_name: Option<String>,
    vulnerability_value: Option<f64>,
    cost_effect_code: Option<String>,
    cost_effect_mark: Option<f64>,
}

#[derive(Debug, FromRow)]
struct OrganizationRow {
    id: i64,
    code: Option<String>,
    name: Option<String>,
    comments: Option<String>,
    kind: String,
    category_code: Option<String>,
    category_name: Option<String>,
    echelon_code: Option<String>,
    echelon_name: Option<String>,
    status_code: Option<String>,
}

#[derive(Debug, FromRow)]
struct AssetLinkRow {
    org_id: i64,
    id: i64,
    code: Option<String>,
    name: Option<String>,
    command_id: Option<i64>,
    command_code: Option<String>,
    command_name: Option<String>,
}

#[derive(Debug, FromRow)]
struct SubordinateRow {
    org_id: i64,
    id: i64,
    code: Option<String>,
    name: Option<String>,
    trunk: bool,
}

#[derive(Debug, FromRow)]
struct CommandCategoryRow {
    id: i64,
    code: Option<String>,
    name: Option<String>,
}

const UNITS_SQL: &str = r#"
SELECT
    u.id,
    u.code,
    u.notice AS name,
    u.comments,
    st.code AS status_code,
    std.code AS standard_code,
    std.notice AS standard_name,
    crit.code AS criticality_code,
    crit.notice AS criticality_name,
    crit.lv_value::float8 AS criticality_value,
    threat.code AS threat_code,
    threat.notice AS threat_name,
    threat.lv_value::float8 AS threat_value,
    val.code AS value_code,
    val.notice AS value_name,
    val.lv_value::float8 AS value_value,
    vuln.code AS vulnerability_code,
    vuln.notice AS vulnerability_name,
    vuln.lv_value::float8 AS vulnerability_value,
    cpe.code AS cost_effect_code,
    cpe.mark::float8 AS cost_effect_mark
FROM isahl."zc_id_mili-unit" u
LEFT JOIN isahl."zc_id_stan-performance" std
    ON std.id = u."fk_eval-std" AND std.deleted_at IS NULL
LEFT JOIN isahl."zc_id_leve-criticality" crit
    ON crit.id = u.lk_criticality AND crit.deleted_at IS NULL
LEFT JOIN isahl."zc_id_leve-threat" threat
    ON threat.id = u.lv_threat AND threat.deleted_at IS NULL
LEFT JOIN isahl."zc_id_leve-value" val
    ON val.id = u.lk_value AND val.deleted_at IS NULL
LEFT JOIN isahl."zc_id_leve-vulnerability" vuln
    ON vuln.id = u.lk_vulnerability AND vuln.deleted_at IS NULL
LEFT JOIN isahl."zc_id_scal-cpe" cpe
    ON cpe.id = u.qk_cpe AND cpe.deleted_at IS NULL
LEFT JOIN isahl."zc_id_status" st ON st.id = (
    SELECT ps.ref_right
    FROM isahl."zc_id_lifecycle_r_primary-status" ps
    WHERE ps.ref_left = u.id AND ps.deleted_at IS NULL
    ORDER BY ps.id DESC
    LIMIT 1
)
WHERE u.deleted_at IS NULL
ORDER BY u.code NULLS LAST, u.id
LIMIT 500
"#;

const ORGANIZATIONS_SQL: &str = r#"
SELECT
    o.id,
    o.code,
    o.notice AS name,
    o.comments,
    'military'::text AS kind,
    cat.code AS category_code,
    cat.notice AS category_name,
    lvl.code AS echelon_code,
    lvl.notice AS echelon_name,
    st.code AS status_code
FROM ONLY isahl."zc_id_subj-military" o
LEFT JOIN isahl."zc_id_cate-organization" cat
    ON cat.id = o.ck_category AND cat.deleted_at IS NULL
LEFT JOIN isahl."zc_id_leve-mili-org" lvl
    ON lvl.id = o.lk_structure AND lvl.deleted_at IS NULL
LEFT JOIN isahl."zc_id_status" st ON st.id = (
    SELECT ps.ref_right
    FROM isahl."zc_id_lifecycle_r_primary-status" ps
    WHERE ps.ref_left = o.id AND ps.deleted_at IS NULL
    ORDER BY ps.id DESC
    LIMIT 1
)
WHERE o.deleted_at IS NULL
UNION ALL
SELECT
    o.id,
    o.code,
    o.notice AS name,
    o.comments,
    'team'::text AS kind,
    cat.code AS category_code,
    cat.notice AS category_name,
    lvl.code AS echelon_code,
    lvl.notice AS echelon_name,
    st.code AS status_code
FROM isahl."zc_id_team-military" o
LEFT JOIN isahl."zc_id_cate-organization" cat
    ON cat.id = o.ck_category AND cat.deleted_at IS NULL
LEFT JOIN isahl."zc_id_leve-mili-org" lvl
    ON lvl.id = o.lk_structure AND lvl.deleted_at IS NULL
LEFT JOIN isahl."zc_id_status" st ON st.id = (
    SELECT ps.ref_right
    FROM isahl."zc_id_lifecycle_r_primary-status" ps
    WHERE ps.ref_left = o.id AND ps.deleted_at IS NULL
    ORDER BY ps.id DESC
    LIMIT 1
)
WHERE o.deleted_at IS NULL
ORDER BY code NULLS LAST, id
LIMIT 500
"#;

const MEMBERS_SQL: &str = r#"
SELECT
    m.ref_left AS org_id,
    e.id,
    e.code,
    e.notice AS name,
    c.id AS command_id,
    c.code AS command_code,
    c.notice AS command_name
FROM isahl."zc_id_subj-team_rr_member" m
JOIN isahl."zc_id_subj-employee" e
    ON e.id = m.ref_right AND e.deleted_at IS NULL
LEFT JOIN isahl."zc_id_cate-team-orga-rlsp" c
    ON c.id = m.ck_command AND c.deleted_at IS NULL
WHERE m.deleted_at IS NULL
ORDER BY m.ref_left, e.code NULLS LAST, e.id
"#;

const EQUIPMENT_SQL: &str = r#"
SELECT
    m.ref_left AS org_id,
    d.id,
    d.code,
    d.notice AS name,
    c.id AS command_id,
    c.code AS command_code,
    c.notice AS command_name
FROM isahl."zc_id_subj-team_rr_equipment" m
JOIN isahl."zc_id_device" d
    ON d.id = m.ref_right AND d.deleted_at IS NULL
LEFT JOIN isahl."zc_id_cate-team-orga-rlsp" c
    ON c.id = m.ck_command AND c.deleted_at IS NULL
WHERE m.deleted_at IS NULL
ORDER BY m.ref_left, d.code NULLS LAST, d.id
"#;

const SUBORDINATES_SQL: &str = r#"
SELECT
    s.ref_left AS org_id,
    s.ref_right AS id,
    child.code,
    child.notice AS name,
    COALESCE(s.trunk, false) AS trunk
FROM isahl."zc_id_subj-military_rr_subordinate" s
LEFT JOIN LATERAL (
    SELECT code, notice FROM ONLY isahl."zc_id_subj-military"
    WHERE id = s.ref_right AND deleted_at IS NULL
    UNION ALL
    SELECT code, notice FROM isahl."zc_id_team-military"
    WHERE id = s.ref_right AND deleted_at IS NULL
    LIMIT 1
) child ON true
WHERE s.deleted_at IS NULL
ORDER BY s.ref_left, s.ref_right
"#;

const COMMAND_CATEGORIES_SQL: &str = r#"
SELECT id, code, notice AS name
FROM isahl."zc_id_cate-team-orga-rlsp"
WHERE deleted_at IS NULL
ORDER BY code NULLS LAST, id
"#;

pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/military").route("/overview", web::get().to(overview)));
}

pub async fn overview(pool: web::Data<PgPool>) -> Result<HttpResponse, AliothError> {
    let units = sqlx::query_as::<_, UnitRow>(UNITS_SQL)
        .fetch_all(pool.get_ref())
        .await
        .map_err(AliothError::from_sqlx)?;

    let organizations = sqlx::query_as::<_, OrganizationRow>(ORGANIZATIONS_SQL)
        .fetch_all(pool.get_ref())
        .await
        .map_err(AliothError::from_sqlx)?;

    let members = sqlx::query_as::<_, AssetLinkRow>(MEMBERS_SQL)
        .fetch_all(pool.get_ref())
        .await
        .map_err(AliothError::from_sqlx)?;

    let equipment = sqlx::query_as::<_, AssetLinkRow>(EQUIPMENT_SQL)
        .fetch_all(pool.get_ref())
        .await
        .map_err(AliothError::from_sqlx)?;

    let subordinates = sqlx::query_as::<_, SubordinateRow>(SUBORDINATES_SQL)
        .fetch_all(pool.get_ref())
        .await
        .map_err(AliothError::from_sqlx)?;

    let command_categories = sqlx::query_as::<_, CommandCategoryRow>(COMMAND_CATEGORIES_SQL)
        .fetch_all(pool.get_ref())
        .await
        .map_err(AliothError::from_sqlx)?;

    Ok(HttpResponse::Ok().json(ApiResponse::success(build_overview(
        units,
        organizations,
        members,
        equipment,
        subordinates,
        command_categories,
    ))))
}

fn build_overview(
    units: Vec<UnitRow>,
    organizations: Vec<OrganizationRow>,
    members: Vec<AssetLinkRow>,
    equipment: Vec<AssetLinkRow>,
    subordinates: Vec<SubordinateRow>,
    command_categories: Vec<CommandCategoryRow>,
) -> MilitaryOverview {
    let units = units
        .into_iter()
        .map(|row| {
            let evaluation = evaluation_of(&row);
            MilitaryUnit {
                id: row.id.to_string(),
                code: row.code,
                name: row.name,
                comments: row.comments,
                status: row.status_code,
                evaluation,
            }
        })
        .collect();

    let mut organizations: Vec<MilitaryOrganization> = organizations
        .into_iter()
        .map(|row| MilitaryOrganization {
            id: row.id.to_string(),
            code: row.code,
            name: row.name,
            comments: row.comments,
            kind: row.kind,
            category_code: row.category_code,
            category_name: row.category_name,
            echelon_code: row.echelon_code,
            echelon_name: row.echelon_name,
            status: row.status_code,
            members: Vec::new(),
            equipment: Vec::new(),
            subordinates: Vec::new(),
        })
        .collect();

    let mut positions = HashMap::with_capacity(organizations.len());
    for (index, organization) in organizations.iter().enumerate() {
        positions.insert(organization.id.clone(), index);
    }

    for row in members {
        if let Some(&index) = positions.get(&row.org_id.to_string()) {
            organizations[index].members.push(asset_link(row));
        }
    }
    for row in equipment {
        if let Some(&index) = positions.get(&row.org_id.to_string()) {
            organizations[index].equipment.push(asset_link(row));
        }
    }
    for row in subordinates {
        if let Some(&index) = positions.get(&row.org_id.to_string()) {
            organizations[index].subordinates.push(MilitarySubordinate {
                id: row.id.to_string(),
                code: row.code,
                name: row.name,
                trunk: row.trunk,
            });
        }
    }

    MilitaryOverview {
        units,
        organizations,
        command_categories: command_categories
            .into_iter()
            .map(|row| CommandCategory {
                id: row.id.to_string(),
                code: row.code,
                name: row.name,
            })
            .collect(),
    }
}

fn evaluation_of(row: &UnitRow) -> Option<MilitaryEvaluation> {
    let has_level = row.criticality_code.is_some()
        || row.threat_code.is_some()
        || row.value_code.is_some()
        || row.vulnerability_code.is_some()
        || row.standard_code.is_some()
        || row.cost_effect_code.is_some();
    if !has_level {
        return None;
    }
    Some(MilitaryEvaluation {
        standard_code: row.standard_code.clone(),
        standard_name: row.standard_name.clone(),
        criticality: MilitaryLevel {
            code: row.criticality_code.clone(),
            name: row.criticality_name.clone(),
            value: row.criticality_value,
        }
        .into_option(),
        threat: MilitaryLevel {
            code: row.threat_code.clone(),
            name: row.threat_name.clone(),
            value: row.threat_value,
        }
        .into_option(),
        value: MilitaryLevel {
            code: row.value_code.clone(),
            name: row.value_name.clone(),
            value: row.value_value,
        }
        .into_option(),
        vulnerability: MilitaryLevel {
            code: row.vulnerability_code.clone(),
            name: row.vulnerability_name.clone(),
            value: row.vulnerability_value,
        }
        .into_option(),
        cost_effect_code: row.cost_effect_code.clone(),
        cost_effect_mark: row.cost_effect_mark,
    })
}

impl MilitaryLevel {
    fn into_option(self) -> Option<Self> {
        if self.code.is_none() && self.name.is_none() && self.value.is_none() {
            None
        } else {
            Some(self)
        }
    }
}

fn asset_link(row: AssetLinkRow) -> MilitaryAssetLink {
    MilitaryAssetLink {
        id: row.id.to_string(),
        code: row.code,
        name: row.name,
        command_id: row.command_id.map(|id| id.to_string()),
        command_code: row.command_code,
        command_name: row.command_name,
    }
}

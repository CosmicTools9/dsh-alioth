// ontology_binding（split 自 repository.rs 内嵌模块，④ 候选）
use common::AliothError as ApiError;
use sqlx::PgPool;

/// (scene_code, factor_code, function_code)
pub type Coords = (&'static str, &'static str, &'static str);

pub fn coords_for_entity(entity: &str) -> Result<Coords, ApiError> {
    match entity {
        "Identity" => Ok(("JE", "FJA", "↑_DA")),
        // env_config 的声明面三处一致（Alioth environment/language + WZ isahl-db 的
        // Environment 实体）= JE/GEC/↑_DA；原 JC 为同表异值，会使 JC 行在 JE 声明的
        // 实体列表（entity-coordinate-isolation 坐标过滤）中不可见 ⇒ 归一到声明值。
        "Environment" => Ok(("JE", "GEC", "↑_DA")),
        "License" => Ok(("JC", "GID", "↑_DA")),
        "Vehicle" => Ok(("GC", "FJA", "↓_GG")),
        "NaturalPerson" => Ok(("GC", "FJA", "↓_GG")),
        "TransportTracking" => Ok(("GC", "FJA", "↓_GG")),
        "TradeOrder" => Ok(("GC", "FJA", "↓_GG")),
        "BillCheck" => Ok(("GC", "FJA", "↓_GD")),
        "DetaBillCheck" => Ok(("GC", "FJA", "↓_GD")),
        "Invoice" => Ok(("GC", "FJA", "↓_GD")),
        "InvoiceDetail" => Ok(("GC", "FJA", "↓_GD")),
        "Payment" => Ok(("TX", "FJA", "↓_EV")),
        "SettlementBank" => Ok(("TX", "FJA", "↓_EV")),
        "SettlementCash" => Ok(("TX", "FJA", "↓_EV")),
        "SettlementChannel" => Ok(("TX", "FJA", "↓_EV")),
        // 运营线路 = 操作执行 `↓_GG`（实现·实例）：与 seed-wz-routes-places.sql 种子的
        // 6 条运营干线同态。原值 `↑_GG`（操作方案 / 设计·实例）令界面新建线路落设计态，
        // 与种子运营线路同名并列成「重复」，且本表无设计→实现类转换原语（无推进路径）。
        // scene/factor code 沿用既有取值（实测 dk_scene/dk_factor 与种子行落同一 id）。
        "TrafficLine" => Ok(("GC", "FJA", "↓_GG")),
        "FreightProduct" => Ok(("GC", "FJA", "↓_GG")),
        "PricingAgreement" => Ok(("GC", "FJA", "↓_GG")),
        // 铅封叶表：与 transport-operations 三单录入同款三元组（TX/FJA/↓_GG，
        // transport_ops.rs insert_three_info 与 wz-outgo-waybill-enrich.sql 一致）
        "Seal" => Ok(("TX", "FJA", "↓_GG")),
        // strengthen-identity-org 主体域叶表（scene/factor/function 均经 DB 维度表核实）：
        // ZB=组织架构 ZJ=行政人事 ZH=主体管理 UB=主权管理；LNC=权责主体 LNK=经营主体；
        // ↓_DA=权责复检 ↓_EH=人事劳动
        "SubjectGroup" => Ok(("ZB", "LNC", "↓_DA")),
        "SubjectEmployee" => Ok(("ZJ", "LNC", "↓_EH")),
        "EmploymentAgent" => Ok(("ZJ", "LNC", "↓_EH")),
        "SubjectCountry" => Ok(("UB", "LNC", "↓_DA")),
        "SubjectBank" => Ok(("ZH", "LNK", "↓_DA")),
        "NonBankingLegal" => Ok(("JE", "FJA", "↑_DA")),
        "CommercialBank" => Ok(("ZH", "LNK", "↓_DA")),
        "CentralBank" => Ok(("UB", "LNC", "↓_DA")),
        "Department" => Ok(("TX", "FJA", "↓_GG")),
        "Position" => Ok(("TX", "FJA", "↓_GG")),
        "SubjectMinistry" => Ok(("UB", "LNC", "↓_DA")),
        "SubjectSovereign" => Ok(("UB", "LNC", "↓_DA")),
        "SubjectSupranational" => Ok(("UB", "LNC", "↓_DA")),
        _ => Err(ApiError::Internal(format!(
            "no ontology coordinates for entity: {entity}"
        ))),
    }
}

pub async fn resolve(pool: &PgPool, entity: &str) -> Result<(i64, i64, Option<i64>), ApiError> {
    let coords = coords_for_entity(entity)?;
    let (scene_id, factor_id, function_id) = ontology_binding::resolve(pool, coords)
        .await
        .map_err(|e| ApiError::Internal(format!("resolve {:?}: {e}", coords)))?;
    let scene_id =
        scene_id.ok_or_else(|| ApiError::Internal(format!("resolve scene {}", coords.0)))?;
    let factor_id =
        factor_id.ok_or_else(|| ApiError::Internal(format!("resolve factor {}", coords.1)))?;
    Ok((scene_id, factor_id, function_id))
}

/// `dk_function.code` 前缀 → (`_f_`, `_t_`)：裸 SQL 写径不经 CRUD 触发器，MUST 自行派生。
pub fn form_layer(entity: &str) -> Result<(&'static str, &'static str), ApiError> {
    let coords = coords_for_entity(entity)?;
    trigger_registry::lifecycle::derive_form_type(coords.2).ok_or_else(|| {
        ApiError::Internal(format!("{entity} function code {} 无法派生类列", coords.2))
    })
}

/// 存量行回填：按实体绑定补齐缺失坐标，并按 `derive_form_type` 补齐类列
/// （COALESCE 不覆盖已有值）。`sql` MUST 是静态 UPDATE 模板，参数位序 =
/// `$1 id, $2 scene, $3 factor, $4 function, $5 _f_, $6 _t_`。
pub async fn backfill_entity(
    pool: &PgPool,
    sql: &'static str,
    id: i64,
    entity: &str,
) -> Result<(), ApiError> {
    let (scene, factor, function) = resolve(pool, entity).await?;
    let (form, layer) = form_layer(entity)?;
    sqlx::query(sql)
        .bind(id)
        .bind(scene)
        .bind(factor)
        .bind(function)
        .bind(form)
        .bind(layer)
        .execute(pool)
        .await
        .map_err(|e| ApiError::Internal(format!("backfill {entity} {id}: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个实体绑定 MUST 能由 function code 派生类列（裸 SQL 写径统一依赖）。
    #[test]
    fn every_bound_entity_derives_class() {
        for entity in [
            "BillCheck",
            "CentralBank",
            "CommercialBank",
            "Department",
            "DetaBillCheck",
            "EmploymentAgent",
            "Environment",
            "FreightProduct",
            "Identity",
            "Invoice",
            "InvoiceDetail",
            "License",
            "NaturalPerson",
            "NonBankingLegal",
            "Payment",
            "Position",
            "PricingAgreement",
            "Seal",
            "SettlementBank",
            "SettlementCash",
            "SettlementChannel",
            "SubjectBank",
            "SubjectCountry",
            "SubjectEmployee",
            "SubjectGroup",
            "SubjectMinistry",
            "SubjectSovereign",
            "SubjectSupranational",
            "TradeOrder",
            "TrafficLine",
            "TransportTracking",
            "Vehicle",
        ] {
            assert!(form_layer(entity).is_ok(), "{entity} MUST 可派生 _f_/_t_");
        }
    }

    #[test]
    fn unknown_entity_has_no_class() {
        assert!(form_layer("__no_such_entity__").is_err());
    }
}

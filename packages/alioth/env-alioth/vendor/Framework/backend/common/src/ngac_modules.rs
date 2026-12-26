//! Module-level NGAC object attributes.
//!
//! Modules are app-manifest identifiers, not isahl entity rows. The stable wire key is
//! `"{namespace}/{app_code}/{module_id}"`; the NGAC OA uniqueness contract additionally requires a
//! numeric `fk_resource`, so the helper derives a deterministic positive i64 digest from that wire
//! key and fails closed on any digest/identifier mismatch.

use crate::ngac_grants::{ensure_resource_oa, ResourceOaSpec};
use crate::ngac_org::accessible_resource_ids;
use crate::AliothError;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

pub const MODULE_RESOURCE_TYPE: &str = "module";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleKey {
    pub namespace: String,
    pub app_code: String,
    pub module_id: String,
}

impl ModuleKey {
    pub fn new(namespace: &str, app_code: &str, module_id: &str) -> Self {
        Self {
            namespace: namespace.to_string(),
            app_code: app_code.to_string(),
            module_id: module_id.to_string(),
        }
    }

    pub fn identifier(&self) -> String {
        format!("{}/{}/{}", self.namespace, self.app_code, self.module_id)
    }
}

/// Deterministic positive i64 resource key. SHA-256 is used only as a stable digest; authorization
/// still resolves by the stored `resource_identifier`, so a collision is detectable and fatal.
pub fn module_resource_id(identifier: &str) -> i64 {
    let digest = Sha256::digest(identifier.as_bytes());
    let raw = u64::from_be_bytes(digest[..8].try_into().expect("eight bytes"));
    (raw & i64::MAX as u64) as i64
}

/// Idempotently ensure one per-module OA. A different identifier already occupying the digest is a
/// hard error (fail-closed), never an implicit reuse.
pub async fn ensure_module_oa(
    pool: &PgPool,
    key: &ModuleKey,
    created_by: Option<i64>,
) -> Result<i64, AliothError> {
    let identifier = key.identifier();
    let resource_id = module_resource_id(&identifier);
    let existing: Option<(i64, Option<String>)> = sqlx::query_as(
        "SELECT id, resource_identifier FROM isahl_auth.ngac_object_attribute \
         WHERE resource_type=$1 AND (fk_resource=$2 OR resource_identifier=$3) \
           AND deleted_at IS NULL LIMIT 1",
    )
    .bind(MODULE_RESOURCE_TYPE)
    .bind(resource_id)
    .bind(&identifier)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;

    if let Some((id, existing_identifier)) = existing {
        if existing_identifier.as_deref() != Some(identifier.as_str()) {
            return Err(AliothError::Internal(format!(
                "NGAC module OA digest collision: fk_resource {resource_id} already belongs to {}",
                existing_identifier.unwrap_or_default()
            )));
        }
        return Ok(id);
    }

    let spec = ResourceOaSpec {
        o_name: format!(
            "module-{}/{}/{}",
            key.namespace, key.app_code, key.module_id
        ),
        resource_type: MODULE_RESOURCE_TYPE,
        resource_id,
        resource_identifier: Some(&identifier),
        created_by,
        policy_class_name: Some("default"),
    };
    ensure_resource_oa(pool, &spec)
        .await?
        .ok_or_else(|| AliothError::Internal("module OA insert produced no row".into()))
}

/// Resolve module identifiers accessible to `fk_user` for `action`, restricted to one app.
///
/// Evaluation delegates to the existing `accessible_resource_ids` pipeline. Only OAs whose
/// `resource_identifier` starts with `{namespace}/{app_code}/` are returned; the legacy
/// `module:0` collection OA has no identifier and is intentionally invisible here.
pub async fn accessible_module_ids(
    pool: &PgPool,
    fk_user: i64,
    key_namespace: &str,
    app_code: &str,
    action: &str,
) -> Result<Vec<String>, AliothError> {
    let prefix = format!("{key_namespace}/{app_code}/");
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT fk_resource, resource_identifier \
         FROM isahl_auth.ngac_object_attribute \
         WHERE resource_type=$1 AND resource_identifier LIKE $2 || '%' \
           AND deleted_at IS NULL",
    )
    .bind(MODULE_RESOURCE_TYPE)
    .bind(&prefix)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;

    let accessible = accessible_resource_ids(pool, fk_user, MODULE_RESOURCE_TYPE, action)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(rows
        .into_iter()
        .filter(|(resource_id, _)| accessible.contains(resource_id))
        .map(|(_, identifier)| identifier)
        .collect())
}

pub async fn has_module_access(
    pool: &PgPool,
    fk_user: i64,
    key: &ModuleKey,
    action: &str,
) -> Result<bool, AliothError> {
    ensure_module_oa(pool, key, None).await?;
    let wanted = key.identifier();
    Ok(
        accessible_module_ids(pool, fk_user, &key.namespace, &key.app_code, action)
            .await?
            .iter()
            .any(|id| id == &wanted),
    )
}

/// Ensure a named UA exists under the default policy class and return its id.
///
/// Module authorization seeds need dedicated UAs (for example IPSA `dispatcher`). Keeping this
/// write in the common NGAC module preserves the single-source rule for UA creation SQL.
pub async fn ensure_named_ua(pool: &PgPool, name: &str) -> Result<i64, AliothError> {
    sqlx::query(
        "INSERT INTO isahl_auth.ngac_user_attribute(o_name, fk_policy_class) \
         SELECT $1, id FROM isahl_auth.ngac_policy_class \
         WHERE o_name='default' \
           AND NOT EXISTS (SELECT 1 FROM isahl_auth.ngac_user_attribute \
                           WHERE o_name=$1 AND deleted_at IS NULL)",
    )
    .bind(name)
    .execute(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute \
         WHERE o_name=$1 AND deleted_at IS NULL ORDER BY id LIMIT 1",
    )
    .bind(name)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?
    .ok_or_else(|| AliothError::Internal(format!("UA {name} missing after ensure")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_identifier_and_digest_are_stable() {
        let key = ModuleKey::new("IPSA", "logistic-ipsa", "master-data");
        assert_eq!(key.identifier(), "IPSA/logistic-ipsa/master-data");
        assert_eq!(
            module_resource_id(&key.identifier()),
            module_resource_id("IPSA/logistic-ipsa/master-data")
        );
    }

    #[test]
    fn different_modules_have_different_digests() {
        let a = module_resource_id("IPSA/logistic-ipsa/master-data");
        let b = module_resource_id("IPSA/logistic-ipsa/shipment-assignment");
        assert_ne!(a, b);
    }
}

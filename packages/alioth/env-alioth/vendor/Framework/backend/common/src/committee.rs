//! 项目 CCB 委员会口径单源（AVIC 建模：`zc_id_subj-group_rr_project` code='ccb'
//! → 组 → 成员 → 员工，须绑登录账号）。
//!
//! 消费方：monitor `committee_members_by_project`（id+notice）与
//! approval `vote_ccb`（vote 节点票源，仅 id）——SQL 单源防漂移。

/// 项目 CCB 委员会成员（`$1` = 项目 id；只计 `fk_user` 非空——无账号成员无法投票）。
pub const CCB_COMMITTEE_MEMBERS_SQL: &str = r#"SELECT DISTINCT e.id, e.notice
   FROM isahl."zc_id_subj-group_rr_project" gp
   JOIN isahl."zc_id_subj-group" g
     ON g.id = gp.ref_left AND g.deleted_at IS NULL
   JOIN isahl."zc_id_subj-group_rr_member" gm
     ON gm.ref_left = g.id AND gm.deleted_at IS NULL
   JOIN isahl."zc_id_subj-employee" e
     ON e.id = gm.ref_right
    AND e.fk_user IS NOT NULL AND e.deleted_at IS NULL
   WHERE gp.ref_right = $1 AND gp.code = 'ccb' AND gp.deleted_at IS NULL
   ORDER BY e.id"#;

/// 项目 CCB 委员会**登录账号**集（`$1` = 项目 id；approval vote 节点票源消费——
/// 实例 `fk_operator` 契约 = 账号）。
pub const CCB_COMMITTEE_ACCOUNTS_SQL: &str = r#"SELECT DISTINCT e.fk_user
   FROM isahl."zc_id_subj-group_rr_project" gp
   JOIN isahl."zc_id_subj-group" g
     ON g.id = gp.ref_left AND g.deleted_at IS NULL
   JOIN isahl."zc_id_subj-group_rr_member" gm
     ON gm.ref_left = g.id AND gm.deleted_at IS NULL
   JOIN isahl."zc_id_subj-employee" e
     ON e.id = gm.ref_right
    AND e.fk_user IS NOT NULL AND e.deleted_at IS NULL
   WHERE gp.ref_right = $1 AND gp.code = 'ccb' AND gp.deleted_at IS NULL
   ORDER BY e.fk_user"#;

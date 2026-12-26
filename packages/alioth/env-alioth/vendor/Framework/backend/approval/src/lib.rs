//! # factor-commitment — 审批承诺因子
//!
//! Framework 审批承诺因子（跨 namespace 通用）: 审批流程、节点、实例、动作、委托规则实体管理。
//! 提供标准的 CRUD 操作。
//!
//! ## 对应本体表
//! - `isahl."zc_id_proc-approve"`   — 审批流程定义（zc_id_process 审批族子类；读经基表继承并集）
//! - `isahl.zc_id_process`          — 流程基表（与工艺路线共享流程系统）
//! - `isahl.zc_id_oper-approve`     — 发起审批事项（实例↔审批事件经 `zc_id_operation_rr_event` 桥）
//! - `isahl.zc_id_deta-opinion`     — 审批意见明细
//! - `isahl.zc_id_operation`        — 委托规则（公式驱动）
use actix_web::web;

pub mod advance;
pub mod completion;
pub mod context_domain;
pub mod context_meta;
mod dk;
pub mod dmn;
pub mod flow_delay;
pub mod handlers;
pub mod initiate;
pub mod llm_assist;
pub mod mermaid;
pub mod models;
pub mod ngac_ensure;
pub mod node_meta;
pub mod operation_contract;
pub mod operation_dispatch;
pub use operation_contract::{
    OperationCatalog, OperationContract, OperationResolver, OPERATION_NODE_TYPE,
};
pub mod probe;
pub mod repositories;
pub mod resume;
pub mod scan;
pub mod services;
pub mod simulate;
pub mod sla_timeout;
pub mod task_link;
pub mod transfer;
pub mod view_config;
pub mod vote_ccb;

/// 注册审批因子的所有 handler（不含 scope——由调用方自持 scope 路径）
pub fn configure_routes(cfg: &mut web::ServiceConfig) {
    cfg.configure(handlers::analytics::register)
        .configure(handlers::enriched_instance::register)
        // 所有 /approval-flows/{id}/* 子路径必须在 approval_flow CRUD scope 之前注册，
        // 避免被 web::scope 前缀匹配吞掉。
        .configure(handlers::publish::register)
        .configure(handlers::version::register)
        .configure(handlers::flow_node::register)
        .configure(handlers::flow_nodes::register)
        // /approval-flows/scope-options 必须在 approval_flow CRUD scope 之前注册，
        // 避免 "scope-options" 被当作 {id} 段吞掉
        .configure(handlers::scope_options::register)
        // /approval-flows/context-fields 同理，必须在 CRUD scope 之前
        .configure(handlers::context_fields::register)
        // /approval-flows/view-configs（字面路径 + {kind}/{code}）同理，须在 CRUD scope 之前
        .configure(handlers::view_config::register)
        .configure(handlers::operation_contract::register)
        .configure(handlers::context_field_domain::register)
        .configure(handlers::context_objects::register)
        // /approval-flows/validate 与 {id}/initiate 同理，必须在 CRUD scope 之前
        .configure(handlers::validate::register)
        .configure(handlers::initiate::register)
        // DMN AI 起草/修订（migrate-dmn-assist-to-framework）：`/approval-flows/dmn-*`
        // 字面路径须在 approval_flow CRUD scope（/approval-flows/{id}）之前注册，
        // 否则被 {id} 参数段吞掉 → 404。scope 由调用方委托（Gateway 主 / ns 服务）。
        .configure(handlers::dmn_assist::register)
        // /approval-flows/lifecycle/{class} 与 /{id}/generate-template 须在 CRUD scope 之前
        .configure(handlers::flow_lifecycle::register)
        // /approval-flows/{id}/simulate 字面路径须在 CRUD scope（/approval-flows/{id}）之前
        .configure(crate::simulate::register)
        .configure(handlers::approval_flow::register)
        // 所有 /approval-instances/{id}/* 子路径必须在 approval_instance CRUD scope 之前注册；
        // 字面路径（batch/approve、batch/reject）必须先于任何参数段（{id}/approve）注册——
        // actix-router 同层 param 先占位会遮蔽后注册字面路由（曾致 POST batch/approve
        // 落入 {id} 解析报 can not parse "batch" to a i64）
        .configure(handlers::batch_approve_reject::register)
        .configure(handlers::timeline::register)
        // /approval-instances/{id}/detail 须在 approval_instance CRUD scope 之前注册
        .configure(handlers::instance_detail::register)
        .configure(handlers::remind::register)
        .configure(handlers::approve_reject::register)
        .configure(handlers::cc_inbox::register)
        .configure(handlers::transfer_cc::register)
        // /approval-instances/{id}/add-approver 亦须在 approval_instance CRUD scope 之前
        .configure(handlers::add_approver::register)
        // /approval-instances/{id}/attachments（附件）同上，须在 CRUD scope 之前
        .configure(handlers::approval_attachment::register)
        // /approval-instances/{id}/remove-approver（减签）同上，须在 CRUD scope 之前
        .configure(handlers::remove_approver::register)
        // /approval-instances/{id}/terminate（管理员终止）同上，须在 CRUD scope 之前
        .configure(handlers::terminate::register)
        // /approval-instances/{id}/suspend|resume（人工暂停/恢复）同上
        .configure(handlers::suspend_resume::register)
        .configure(handlers::withdraw::register)
        .configure(handlers::approval_instance::register)
        .configure(handlers::approval_action::register)
        .configure(handlers::delegation_rule::register);
}

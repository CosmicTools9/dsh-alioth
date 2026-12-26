//! 规范打卡判定（门户 + 平台共用单一实现）。
//!
//! 仅做聚合/措辞；距离与围栏包含核 = [`crate::geo::judge_leg`]。

use crate::geo::{judge_leg, Fence};

pub struct StdCheckinLegs {
    pub dep: Option<(f64, f64)>,
    pub arr: Option<(f64, f64)>,
    pub origin_fence: Option<Fence>,
    pub dest_fence: Option<Fence>,
}

/// 逐腿判定（判定核 = `crate::geo::judge_leg`）。
/// 逐腿判定（判定核 = `common::geo::judge_leg`；聚合与措辞为门户呈现面，留在本 adapter）。
///
/// 规则（2026-10-23 + 2026-10-30 用户指令）：
/// - 腿进入判定 ⇔ 围栏齐备（中心+半径）**且运单状态已达该腿预期**；
///   预期 = 出发腿：已出发（ST-IN_TRANSIT 及之后，含事故）；
///   到达腿：已到达（ST-ARRIVED 及之后）——**在途运单缺到达打卡是正常时序，不判否**；
/// - 已达预期 + 缺打卡坐标 ⇒ 否 + 缺记录文案；围栏缺失腿不判；无可判腿 ⇒ 「-」。
pub fn judge_standard_checkin(d: &StdCheckinLegs, status_code: Option<&str>) -> (String, String) {
    // 已出发状态集（出发打卡被预期）：在途及之后，含事故（事故车已在途）。
    // 含 ST-UNLOADED（卸货，在到达之后）/ WZ-TRST-SIGNED（运输签收）/ ST-SHIPPED（已发货）。
    const STARTED: [&str; 11] = [
        "ST-IN_TRANSIT",
        "ST-ARRIVED",
        "ST-DELIVERED",
        "ST-SIGNED",
        "ST-COMPLETED",
        "ST-CLOSED",
        "ST-SETTLED",
        "ST-ACCIDENT",
        "ST-UNLOADED",
        "WZ-TRST-SIGNED",
        "ST-SHIPPED",
    ];
    // 已到达状态集（到达打卡被预期）：同 STARTED 去掉纯「在途/事故/发货」过程态
    const ARRIVED: [&str; 8] = [
        "ST-ARRIVED",
        "ST-DELIVERED",
        "ST-SIGNED",
        "ST-COMPLETED",
        "ST-CLOSED",
        "ST-SETTLED",
        "ST-UNLOADED",
        "WZ-TRST-SIGNED",
    ];
    let code = status_code.unwrap_or("");
    let dep_in = d.origin_fence.is_some() && STARTED.contains(&code);
    let arr_in = d.dest_fence.is_some() && ARRIVED.contains(&code);
    if !dep_in && !arr_in {
        return ("-".to_string(), String::new());
    }
    let mut out_parts: Vec<String> = Vec::new();
    let mut ok_parts: Vec<String> = Vec::new();
    if dep_in {
        match judge_leg(d.dep, d.origin_fence) {
            Some(j) if j.within => ok_parts.push("出发打卡在起点围栏内".to_string()),
            Some(j) => out_parts.push(format!(
                "出发打卡超出起点围栏范围（距起点约 {:.1} km，围栏半径 {:.1} km）",
                j.dist_km, j.radius_km
            )),
            None => out_parts.push("缺少出发打卡坐标记录（无法核对起点围栏）".to_string()),
        }
    }
    if arr_in {
        match judge_leg(d.arr, d.dest_fence) {
            Some(j) if j.within => ok_parts.push("到达打卡在终点围栏内".to_string()),
            Some(j) => out_parts.push(format!(
                "到达打卡超出终点围栏范围（距终点约 {:.1} km，围栏半径 {:.1} km）",
                j.dist_km, j.radius_km
            )),
            None => out_parts.push("缺少到达打卡坐标记录（无法核对终点围栏）".to_string()),
        }
    }
    if out_parts.is_empty() {
        ("是".to_string(), ok_parts.join("；"))
    } else {
        ("否".to_string(), out_parts.join("；"))
    }
}

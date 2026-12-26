//! 球面几何与围栏判定核（纯函数、零 IO）。
//!
//! 收敛自两处跨仓同构副本（OpenActivity 门户 `supplier.rs` 与 WZ
//! transport-operations `services/mod.rs`，原靠注释「同构，禁名称匹配」维系，
//! 2026-10-24 收编）：本模块只承载与业务措辞无关的三件套——
//! 距离公式 / 围栏包含 / 腿可判性（打卡坐标 + 围栏中心 + 半径三要素齐备）。
//! 判定规则的呈现与策略（是/否/- 聚合、自动置达、警告文案）各归消费侧 adapter，
//! MUST NOT 回流本模块（D-044：Framework = 基础设施；业务特征化实现独立于 Framework）。

/// 球面距离（haversine，km；WGS84 平均半径 6371）
pub fn haversine_km(lng1: f64, lat1: f64, lng2: f64, lat2: f64) -> f64 {
    let r = 6371.0_f64;
    let dlat = (lat2 - lat1).to_radians();
    let dlng = (lng2 - lng1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlng / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().asin()
}

/// 圆形围栏（中心经纬 + 半径 km）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fence {
    pub lng: f64,
    pub lat: f64,
    pub radius_km: f64,
}

impl Fence {
    /// 构造（lng/lat 为中心，radius_km 为半径公里数）
    pub fn new(lng: f64, lat: f64, radius_km: f64) -> Self {
        Self {
            lng,
            lat,
            radius_km,
        }
    }

    /// 点到围栏中心的球面距离（km）
    pub fn distance_km(&self, lng: f64, lat: f64) -> f64 {
        haversine_km(lng, lat, self.lng, self.lat)
    }

    /// 点是否在围栏内（含边界：距离 ≤ 半径）
    pub fn contains(&self, lng: f64, lat: f64) -> bool {
        self.distance_km(lng, lat) <= self.radius_km
    }
}

/// 可判腿的判定结果（距离 / 半径 / 是否在内）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LegJudgment {
    pub within: bool,
    pub dist_km: f64,
    pub radius_km: f64,
}

/// 腿可判 ⇔ 打卡坐标与围栏三要素齐备；齐备 ⇒ 给出 within/距离/半径，缺一 ⇒ `None`
/// （语义：不判，**不是**「否」——消费侧据此区分「无可判腿」与「出界」）。
pub fn judge_leg(point: Option<(f64, f64)>, fence: Option<Fence>) -> Option<LegJudgment> {
    let ((lng, lat), fence) = (point?, fence?);
    let dist_km = fence.distance_km(lng, lat);
    Some(LegJudgment {
        within: dist_km <= fence.radius_km,
        dist_km,
        radius_km: fence.radius_km,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haversine_known_distance() {
        // 北京(116.4, 39.9) → 上海(121.47, 31.23) ≈ 1067 km（公开参考值 ±1%）
        let d = haversine_km(116.4, 39.9, 121.47, 31.23);
        assert!((d - 1067.0).abs() / 1067.0 < 0.01, "实测 {d} km");
    }

    #[test]
    fn haversine_zero_for_same_point() {
        assert_eq!(haversine_km(120.0, 30.0, 120.0, 30.0), 0.0);
    }

    #[test]
    fn fence_contains_boundary_inclusive() {
        let f = Fence::new(120.0, 30.0, 1.0);
        // 正北 1 km 处 ≈ 0.008983° 纬度
        let lat = 30.0 + 1.0 / 111.32;
        let d = f.distance_km(120.0, lat);
        assert!((d - 1.0).abs() < 0.01, "边界距离 {d}");
        assert!(f.contains(120.0, 30.0), "中心恒在围栏内");
        assert!(f.contains(120.0, lat - 0.001), "边界内侧在围栏内");
        assert!(!f.contains(120.0, lat + 0.01), "边界外侧出界");
    }

    #[test]
    fn judge_leg_requires_all_three_elements() {
        let f = Fence::new(120.0, 30.0, 5.0);
        assert!(judge_leg(None, Some(f)).is_none(), "缺打卡坐标 ⇒ 不判");
        assert!(
            judge_leg(Some((120.0, 30.0)), None).is_none(),
            "缺围栏 ⇒ 不判"
        );
        assert!(judge_leg(None, None).is_none());
        let j = judge_leg(Some((120.0, 30.0)), Some(f)).expect("三要素齐备 ⇒ 可判");
        assert!(j.within && j.dist_km == 0.0 && j.radius_km == 5.0);
    }
}

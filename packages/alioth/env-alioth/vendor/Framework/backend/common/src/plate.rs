//! 号牌（车牌）规则 —— **全平台唯一实现**（服务端为准）。
//!
//! 口径来源（用户裁决 2026-09-18「新建车牌不能重复」「要符合国家车牌的规则」；
//! 载体口径见 change `align-vehicle-plate-identity` 2026-09-23）：
//! - 号牌号 MUST 存 `zc_id_identity.identity`（分类字典 `zc_id_cate-identity.code = 'plate'`，
//!   经 `zc_id_entity_rr_identity` 关联车辆）；MUST NOT 存车辆表的 `notice`/`code`。
//! - 入库值 = [`normalize_plate`] 归一值（去空白与分隔圆点 + ASCII 大写），
//!   形态由 [`plate_format_ok`] 校验（GA 36-2018 民用号牌）。
//!
//! 消费方：门户登记 `OpenActivity/backend/src/handlers/portal_write.rs`、
//! 平台号牌写径 `identity-org`（`plates.rs` / `handlers/vehicle_plates.rs`）。
//! 前端即时反馈镜像：`OpenActivity/frontend/src/lib/plate.ts`、
//! `Pre-Proc/WZ/Sources/Apps/Modules/fleet-wz/frontend/src/lib/plate.ts`（判据与本文逐条一致）。

/// 省级简称词表（31 个；GA 36-2018 民用号牌第一位）。
/// 不含 军/空/武警 等特种号牌首字（本平台登记的是公路营运车队，见 [`plate_format_ok`] 覆盖说明）。
pub const PLATE_PROVINCES: &str = "京津冀晋蒙辽吉黑沪苏浙皖闽赣鲁豫鄂湘粤桂琼渝川贵云藏陕甘青宁新";

/// 号牌字母位（发牌机关代号与序号字母同词表）：A-Z 去 I/O（GA 36-2018 规避与 1/0 混淆）。
pub fn is_plate_letter(c: char) -> bool {
    c.is_ascii_uppercase() && c != 'I' && c != 'O'
}

/// 序号位字符：阿拉伯数字或号牌字母。
pub fn is_plate_serial(c: char) -> bool {
    c.is_ascii_digit() || is_plate_letter(c)
}

/// 号牌归一（**入口唯一实现**）：去空白与分隔圆点 + ASCII 字母大写。
///
/// 目的 = 唯一性判定不被写法差异绕过（`蒙 b d22345` / `京A·12345` ≡ `蒙BD22345` / `京A12345`）；
/// 归一后的值即落库值（`zc_id_identity.identity`），故历史行只可能比新写法更「原始」，
/// 判重侧再以 `upper()` 兜一层（旧行小写亦命中）。
pub fn normalize_plate(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '.' | '·' | '•'))
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// 号牌类型（按既有号牌规则可判定的形态；不依赖图像/车辆用途）。
///
/// 说明：普通 7 位号牌无法仅凭号牌字符区分大型/小型汽车，故归为 [`Self::Standard`]；
/// 新能源按 GA 36-2018 的 D/F 位置区分小型/大型，另含挂车、教练车及字典声明的特殊号牌。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlateKind {
    Standard,
    NewEnergySmall,
    NewEnergyLarge,
    Trailer,
    Coach,
    Embassy,
    Consulate,
    Military,
    ArmedPolice,
}

impl PlateKind {
    /// 机读类型码（与 OCR 侧 `plateType` 同值）。
    pub fn code(self) -> &'static str {
        match self {
            Self::Standard => "STANDARD",
            Self::NewEnergySmall => "NEW_ENERGY_SMALL",
            Self::NewEnergyLarge => "NEW_ENERGY_LARGE",
            Self::Trailer => "TRAILER",
            Self::Coach => "COACH",
            Self::Embassy => "EMBASSY",
            Self::Consulate => "CONSULATE",
            Self::Military => "MILITARY",
            Self::ArmedPolice => "ARMED_POLICE",
        }
    }

    /// 展示用中文名（落 `zc_id_identity.dname`，前端后续可直接展示）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "普通号牌",
            Self::NewEnergySmall => "新能源小型车号牌",
            Self::NewEnergyLarge => "新能源大型车号牌",
            Self::Trailer => "挂车号牌",
            Self::Coach => "教练车号牌",
            Self::Embassy => "使馆号牌",
            Self::Consulate => "领馆号牌",
            Self::Military => "军车号牌",
            Self::ArmedPolice => "武警号牌",
        }
    }
}

/// 按号牌规则判定号牌类型；不符合已收录形态 → `None`。
///
/// 覆盖与 [`plate_format_ok`] 一致（标准/新能源小型/新能源大型/挂车/教练车），
/// 另沿用 OCR 字典声明的使领馆、军车、武警特殊号牌形态。
pub fn classify_plate(plate: &str) -> Option<PlateKind> {
    let normalized = normalize_plate(plate);
    let cs: Vec<char> = normalized.chars().collect();
    // 特殊号牌（与 scripts/ocr/ocr_dictionaries.json 的 plate_special_patterns 同口径）
    if (6..=7).contains(&cs.len())
        && matches!(cs[0], '使' | '领')
        && cs[1..].iter().all(|c| c.is_ascii_digit())
    {
        return Some(if cs[0] == '使' {
            PlateKind::Embassy
        } else {
            PlateKind::Consulate
        });
    }
    if cs.len() == 7
        && cs[0] == '军'
        && is_plate_letter(cs[1])
        && cs[2..].iter().all(|c| c.is_ascii_digit())
    {
        return Some(PlateKind::Military);
    }
    if cs.len() == 8
        && cs[0] == 'W'
        && cs[1] == 'J'
        && PLATE_PROVINCES.contains(cs[2])
        && cs[3..].iter().all(|c| c.is_ascii_digit())
    {
        return Some(PlateKind::ArmedPolice);
    }
    if !(7..=8).contains(&cs.len()) || !PLATE_PROVINCES.contains(cs[0]) || !is_plate_letter(cs[1]) {
        return None;
    }
    let tail = &cs[2..];
    match tail.len() {
        5 if tail[..4].iter().all(|&c| is_plate_serial(c)) => match tail[4] {
            '挂' => Some(PlateKind::Trailer),
            '学' => Some(PlateKind::Coach),
            c if is_plate_serial(c) => Some(PlateKind::Standard),
            _ => None,
        },
        6 if matches!(tail[0], 'D' | 'F') && tail[1..].iter().all(|c| c.is_ascii_digit()) => {
            Some(PlateKind::NewEnergySmall)
        }
        6 if tail[..5].iter().all(|c| c.is_ascii_digit()) && matches!(tail[5], 'D' | 'F') => {
            Some(PlateKind::NewEnergyLarge)
        }
        _ => None,
    }
}

/// 号牌类型展示名（写入号牌身份行 `dname` 的唯一取值入口）。
pub fn plate_kind_label(plate: &str) -> Option<&'static str> {
    classify_plate(plate).map(PlateKind::label)
}

/// 中国民用号牌形态校验（**本项目唯一实现**——平台号牌写径与门户登记共用；
/// 前端即时反馈镜像见 `OpenActivity/frontend/src/lib/plate.ts`，服务端为准）。
///
/// 规则依据 GA 36-2018《中华人民共和国机动车号牌》（民用号牌部分）：
/// - 标准号牌（7 位）：省简称 + 发牌机关字母 + 5 位序号（字母/数字混合，无 I/O）；
/// - 新能源号牌（8 位）：小型车 = 省简称 + 发牌机关字母 + `D`/`F` + 5 位数字；
///   大型车 = 省简称 + 发牌机关字母 + 5 位数字 + `D`/`F`；
/// - 民用特型（7 位）：省简称 + 发牌机关字母 + 4 位序号 + `挂`（挂车）/ `学`（教练车）。
///
/// **覆盖范围与排除**：覆盖上述公路营运常见民用形态（含新能源两类）；
/// **不覆盖**军车（军/空/武警白底）、临时行驶车号牌、使领馆（使/领）、港澳入出境（粤Z*港/澳）、
/// 民航/农用等非公路号牌，以及应急/试验等细分形态——本平台采集的是营运车队，
/// 上述形态既无对应业务场景，其序号规则也不在民用简称词表内（会被拒绝）。
pub fn plate_format_ok(plate: &str) -> bool {
    let cs: Vec<char> = plate.chars().collect();
    if !(7..=8).contains(&cs.len()) {
        return false;
    }
    if !PLATE_PROVINCES.contains(cs[0]) || !is_plate_letter(cs[1]) {
        return false;
    }
    let tail = &cs[2..];
    match tail.len() {
        // 标准 5 位序号；或 4 位序号 + 民用特型后缀（挂 / 学）
        5 => {
            tail.iter().all(|&c| is_plate_serial(c))
                || (tail[..4].iter().all(|&c| is_plate_serial(c)) && matches!(tail[4], '挂' | '学'))
        }
        // 新能源 6 位序号（小型 D/F 在前，大型 D/F 在后）
        6 => {
            (matches!(tail[0], 'D' | 'F') && tail[1..].iter().all(char::is_ascii_digit))
                || (tail[..5].iter().all(char::is_ascii_digit) && matches!(tail[5], 'D' | 'F'))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_separators_and_uppercases() {
        assert_eq!(normalize_plate(" 京a·12345 "), "京A12345");
        assert_eq!(normalize_plate("蒙 b d22345"), "蒙BD22345");
    }

    #[test]
    fn format_accepts_standard_new_energy_and_trailer() {
        for ok in [
            "京A12345",
            "蒙BD22345",
            "沪AD12345",
            "京A12345D",
            "京A1234挂",
            "京A1234学",
        ] {
            assert!(plate_format_ok(ok), "{ok} 应通过");
        }
    }

    #[test]
    fn classify_plate_kinds() {
        assert_eq!(classify_plate("京A12345"), Some(PlateKind::Standard));
        assert_eq!(classify_plate("蒙BD22345"), Some(PlateKind::NewEnergySmall));
        assert_eq!(classify_plate("京A12345D"), Some(PlateKind::NewEnergyLarge));
        assert_eq!(classify_plate("京A1234挂"), Some(PlateKind::Trailer));
        assert_eq!(classify_plate("京A1234学"), Some(PlateKind::Coach));
        assert_eq!(classify_plate("使12345"), Some(PlateKind::Embassy));
        assert_eq!(classify_plate("领123456"), Some(PlateKind::Consulate));
        assert_eq!(classify_plate("军A12345"), Some(PlateKind::Military));
        assert_eq!(classify_plate("WJ京12345"), Some(PlateKind::ArmedPolice));
        assert_eq!(classify_plate("京A1234"), None);
        assert_eq!(plate_kind_label("蒙BD22345"), Some("新能源小型车号牌"));
    }

    #[test]
    fn format_rejects_special_and_malformed() {
        for bad in [
            "",
            "京A1234",    // 位数不足
            "京A123456",  // 位数超出
            "使A12345",   // 使领馆不在民用简称词表
            "京I12345",   // I/O 位禁用
            "京AO1234",   // 发牌机关位禁用 O
            "蒙b d22345", // 未归一（小写/空白）
        ] {
            assert!(!plate_format_ok(bad), "{bad} 应被拒");
        }
    }
}

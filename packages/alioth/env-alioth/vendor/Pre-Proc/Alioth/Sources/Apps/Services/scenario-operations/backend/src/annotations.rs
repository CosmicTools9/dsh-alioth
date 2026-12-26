//! Mission intent annotation payload validation.
//!
//! The annotations are operator-authored map graphics stored in
//! `isahl."zc_id_oper-action_prj".meta.c4d.annotations`. They are not a model
//! entity, so the service boundary validates shape bounds instead of relying on
//! columns: an unbounded payload must never reach the mission row.

use serde_json::Value;

/// At most this many shapes per mission.
pub const MAX_SHAPES: usize = 80;
/// At most this many points in one shape.
pub const MAX_POINTS_PER_SHAPE: usize = 512;
/// At most this many points across the whole mission payload.
pub const MAX_POINTS_TOTAL: usize = 4096;
/// Label / id / metadata string cap (UTF-16-ish char count).
pub const MAX_TEXT_CHARS: usize = 160;
pub const MAX_ID_CHARS: usize = 128;
/// World coordinates are schematic (1600×900); this is a sanity bound only.
pub const MAX_COORDINATE: f64 = 1_000_000.0;

/// Validate one annotations array. Returns a human-readable reason on failure.
pub fn validate_annotations(value: &Value) -> Result<(), String> {
    let shapes = value
        .as_array()
        .ok_or_else(|| "annotations 必须是数组".to_string())?;
    if shapes.len() > MAX_SHAPES {
        return Err(format!("图形数量 {} 超过上限 {MAX_SHAPES}", shapes.len()));
    }
    let mut total_points = 0usize;
    for (index, shape) in shapes.iter().enumerate() {
        let object = shape
            .as_object()
            .ok_or_else(|| format!("annotations[{index}] 必须是对象"))?;
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("annotations[{index}].id 缺失"))?;
        if id.chars().count() > MAX_ID_CHARS {
            return Err(format!("annotations[{index}].id 过长"));
        }
        let kind = object
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("annotations[{index}].kind 缺失"))?;
        let points = object
            .get("points")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("annotations[{index}].points 缺失"))?;
        if points.len() > MAX_POINTS_PER_SHAPE {
            return Err(format!(
                "annotations[{index}] 点数 {} 超过上限 {MAX_POINTS_PER_SHAPE}",
                points.len()
            ));
        }
        total_points += points.len();
        if total_points > MAX_POINTS_TOTAL {
            return Err(format!("标注总点数超过上限 {MAX_POINTS_TOTAL}"));
        }
        for (point_index, point) in points.iter().enumerate() {
            let point = point
                .as_object()
                .ok_or_else(|| format!("annotations[{index}].points[{point_index}] 必须是对象"))?;
            for axis in ["x", "y"] {
                let value = point.get(axis).and_then(Value::as_f64).ok_or_else(|| {
                    format!("annotations[{index}].points[{point_index}].{axis} 必须是数值")
                })?;
                if !value.is_finite() || value.abs() > MAX_COORDINATE {
                    return Err(format!(
                        "annotations[{index}].points[{point_index}].{axis} 超出范围"
                    ));
                }
            }
        }
        match kind {
            // 自由指引箭头：至少 2 个点（可沿轨迹转弯），上限由 MAX_POINTS_PER_SHAPE 约束。
            "arrow" => {
                if points.len() < 2 {
                    return Err(format!("annotations[{index}] 的 arrow 至少 2 个点"));
                }
            }
            "area" => {
                if points.len() != 2 {
                    return Err(format!("annotations[{index}] 的 {kind} 必须恰好 2 个点"));
                }
            }
            "freehand" => {
                if points.len() < 2 {
                    return Err(format!("annotations[{index}] 的自由线至少 2 个点"));
                }
            }
            "text" => {
                if points.len() != 1 {
                    return Err(format!("annotations[{index}] 的文字标注必须恰好 1 个点"));
                }
                let text = object
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| format!("annotations[{index}] 的文字标注缺少 text"))?;
                if text.chars().count() > MAX_TEXT_CHARS {
                    return Err(format!("annotations[{index}].text 过长"));
                }
            }
            other => {
                return Err(format!("annotations[{index}].kind 非法：{other}"));
            }
        }
        if let Some(text) = object.get("text") {
            if !text.is_null() {
                let text = text
                    .as_str()
                    .ok_or_else(|| format!("annotations[{index}].text 必须是字符串"))?;
                if text.chars().count() > MAX_TEXT_CHARS {
                    return Err(format!("annotations[{index}].text 过长"));
                }
            }
        }
        for key in ["createdAt", "author"] {
            if let Some(field) = object.get(key) {
                if field.is_null() {
                    continue;
                }
                let field = field
                    .as_str()
                    .ok_or_else(|| format!("annotations[{index}].{key} 必须是字符串"))?;
                if field.chars().count() > MAX_ID_CHARS {
                    return Err(format!("annotations[{index}].{key} 过长"));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn arrow() -> Value {
        json!({
            "id": "a1",
            "kind": "arrow",
            "points": [{"x": 100.0, "y": 200.0}, {"x": 300.0, "y": 400.0}],
            "text": "main effort"
        })
    }

    #[test]
    fn accepts_supported_shapes() {
        assert!(validate_annotations(&json!([])).is_ok());
        assert!(validate_annotations(&json!([arrow()])).is_ok());
        assert!(validate_annotations(&json!([{
            "id": "f1", "kind": "freehand",
            "points": [{"x": 0, "y": 0}, {"x": 10, "y": 10}]
        }]))
        .is_ok());
        assert!(validate_annotations(&json!([{
            "id": "t1", "kind": "text",
            "points": [{"x": 5, "y": 5}], "text": "hold"
        }]))
        .is_ok());
    }

    #[test]
    fn accepts_explicit_nulls_for_optional_fields() {
        let value = json!([{
            "id": "a1", "kind": "arrow",
            "points": [{"x": 1, "y": 2}, {"x": 3, "y": 4}],
            "text": null, "createdAt": null, "author": null
        }]);
        assert!(validate_annotations(&value).is_ok());
    }

    #[test]
    fn accepts_multi_point_free_guidance_arrow() {
        let value = json!([{
            "id": "a2", "kind": "arrow",
            "points": [
                {"x": 0, "y": 0},
                {"x": 50, "y": 40},
                {"x": 120, "y": 10},
                {"x": 180, "y": 60}
            ]
        }]);
        assert!(validate_annotations(&value).is_ok());
    }

    #[test]
    fn rejects_unknown_kind() {
        let mut value = arrow();
        value["kind"] = json!("missile");
        assert!(validate_annotations(&json!([value])).is_err());
    }

    #[test]
    fn rejects_text_shape_without_text() {
        let value = json!([{
            "id": "t1", "kind": "text", "points": [{"x": 1, "y": 2}]
        }]);
        assert!(validate_annotations(&value).is_err());
    }

    #[test]
    fn rejects_out_of_range_or_non_numeric_coordinates() {
        let value = json!([{
            "id": "a1", "kind": "arrow",
            "points": [{"x": 0, "y": 0}, {"x": MAX_COORDINATE + 1.0, "y": 0}]
        }]);
        assert!(validate_annotations(&value).is_err());
        let text_coord = json!([{
            "id": "a1", "kind": "arrow",
            "points": [{"x": "0", "y": 0}, {"x": 1, "y": 1}]
        }]);
        assert!(validate_annotations(&text_coord).is_err());
    }

    #[test]
    fn rejects_wrong_point_counts() {
        let one = json!([{
            "id": "a1", "kind": "arrow", "points": [{"x": 0, "y": 0}]
        }]);
        assert!(validate_annotations(&one).is_err());
        let freehand = json!([{
            "id": "f1", "kind": "freehand", "points": [{"x": 0, "y": 0}]
        }]);
        assert!(validate_annotations(&freehand).is_err());
    }

    #[test]
    fn rejects_too_many_shapes() {
        let shapes: Vec<Value> = (0..=MAX_SHAPES)
            .map(|index| {
                json!({
                    "id": format!("t{index}"), "kind": "text",
                    "points": [{"x": 1, "y": 2}], "text": "x"
                })
            })
            .collect();
        assert!(validate_annotations(&json!(shapes)).is_err());
    }

    #[test]
    fn rejects_long_text() {
        let value = json!([{
            "id": "t1", "kind": "text",
            "points": [{"x": 1, "y": 2}], "text": "x".repeat(MAX_TEXT_CHARS + 1)
        }]);
        assert!(validate_annotations(&value).is_err());
    }
}

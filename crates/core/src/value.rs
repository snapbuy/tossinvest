//! API 응답 값 → 숫자 (토스·네이버·키움 공용)
//!
//! 토스는 숫자를 문자열로, 네이버는 쉼표 넣은 문자열로, 키움은 부호 붙인 문자열로 준다.

use serde_json::Value;

/// 숫자 문자열 ("70000", "1,234.5", "+70000", "-1,234", " 0") → 부호 있는 수.
/// 비었거나 숫자가 아니면 None. NaN·무한대도 None (평균·정렬·주문 계산에 섞이지 않게)
pub fn parse_num(s: &str) -> Option<f64> {
    let s = s.trim().replace(',', "");
    s.strip_prefix('+').unwrap_or(&s).parse::<f64>().ok().filter(|v| v.is_finite())
}

/// JSON 문자열([`parse_num`]) 또는 숫자 → f64. 그 밖의 값(null 등)은 None
pub fn num(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => parse_num(s),
        _ => v.as_f64(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_strings_and_numbers_alike() {
        for v in [json!("1234.5"), json!("1,234.5"), json!("+1,234.5"), json!(" 1234.5 "), json!(1234.5)] {
            assert_eq!(num(&v), Some(1234.5), "{v}");
        }
        assert_eq!(num(&json!("-1,234")), Some(-1234.0));
    }

    #[test]
    fn rejects_missing_and_non_finite() {
        for v in [json!(null), json!(""), json!("-"), json!("NaN"), json!("inf"), json!(true), json!(["1"])] {
            assert_eq!(num(&v), None, "{v}");
        }
    }
}

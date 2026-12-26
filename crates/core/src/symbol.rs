//! 종목코드·숫자 표기 (네트워크 없음)

/// 6자리 숫자면 국내(kr), 그 외는 해외(us).
pub fn is_kr(code: &str) -> bool {
    code.len() == 6 && code.chars().all(|c| c.is_ascii_digit())
}

/// "1234567.5" → "1,234,567.5". 숫자 문자열이 아니면 None
pub fn with_commas(s: &str) -> Option<String> {
    let (sign, rest) = s.strip_prefix('-').map_or(("", s), |r| ("-", r));
    let (int, frac) = rest.split_once('.').map_or((rest, None), |(i, f)| (i, Some(f)));
    if int.is_empty()
        || !int.bytes().all(|b| b.is_ascii_digit())
        || !frac.is_none_or(|f| f.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let mut out = String::from(sign);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    Some(out)
}

/// 국내 코드는 그대로, 해외 티커는 대문자로 정규화.
pub fn normalize_code(code: &str) -> String {
    let c = code.trim();
    if is_kr(c) {
        c.to_string()
    } else {
        c.to_uppercase()
    }
}

pub fn fmt_price(p: f64, krw: bool) -> String {
    let s = if krw {
        format!("{}", p.round() as i64)
    } else if p.abs() < 1.0 {
        format!("{p:.4}")
    } else {
        format!("{p:.2}")
    };
    with_commas(&s).unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_format_by_currency() {
        assert_eq!(fmt_price(71234.4, true), "71,234");
        assert_eq!(fmt_price(1234.567, false), "1,234.57");
        assert_eq!(fmt_price(0.12345, false), "0.1235");
    }
}

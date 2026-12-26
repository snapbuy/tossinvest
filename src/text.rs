//! 터미널 표 글자 맞춤: 표시 폭 계산·채움·자르기 (모든 화면 공용)
//!
//! 화면마다 폭 규칙이 다르면 `…`·`·`·`▲` 같은 기호가 낀 줄만 어긋난다. 폭은 여기서만 정한다.

/// 터미널 표시 폭: ANSI 색 코드는 0, 한글·CJK는 2, 나머지(선 그리기 문자·기호 포함)는 1
pub fn vis_w(s: &str) -> usize {
    let mut w = 0;
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            esc = !ch.is_ascii_alphabetic();
        } else if ch == '\x1b' {
            esc = true;
        } else {
            w += char_w(ch);
        }
    }
    w
}

fn char_w(ch: char) -> usize {
    match ch as u32 {
        0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFF00..=0xFF60 => 2,
        _ => 1,
    }
}

/// 표시 폭 w가 되게 오른쪽을 공백으로 채움 (왼쪽 맞춤, 넘치면 그대로)
pub fn pad(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(vis_w(s))))
}

/// 표시 폭 w가 되게 왼쪽을 공백으로 채움 (오른쪽 맞춤, 넘치면 그대로)
pub fn rpad(s: &str, w: usize) -> String {
    format!("{}{s}", " ".repeat(w.saturating_sub(vis_w(s))))
}

/// 색 없는 문자열을 표시 폭 w까지 자르기
pub fn clip(s: &str, w: usize) -> String {
    let mut used = 0;
    s.chars()
        .take_while(|&ch| {
            used += char_w(ch);
            used <= w
        })
        .collect()
}

/// 색 없는 문자열이 표시 폭 w를 넘으면 잘라 끝에 `…`를 붙임 (붙인 결과도 w 이하)
pub fn short(s: &str, w: usize) -> String {
    if vis_w(s) <= w {
        s.to_string()
    } else {
        clip(s, w.saturating_sub(1)) + "…"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_counts_hangul_twice_and_symbols_once() {
        assert_eq!(vis_w("\x1b[31m삼성\x1b[0m│"), 5);
        assert_eq!(vis_w("▲▼…·─→★σβ²"), 10);
        assert_eq!(vis_w("Ａ株"), 4);
    }

    #[test]
    fn padding_ignores_color_and_keeps_long_text() {
        assert_eq!(pad("삼성", 6), "삼성  ");
        assert_eq!(rpad("▲3", 4), "  ▲3");
        assert_eq!(rpad("\x1b[31m1\x1b[0m", 3), "  \x1b[31m1\x1b[0m");
        assert_eq!((pad("삼성전자", 4), rpad("삼성전자", 4)), ("삼성전자".into(), "삼성전자".into()));
    }

    #[test]
    fn clip_never_splits_a_wide_char() {
        assert_eq!((clip("삼성전자우", 7), clip("ABC", 7)), ("삼성전".to_string(), "ABC".to_string()));
        assert_eq!(clip("가a", 0), "");
        // 넘친 글자 뒤의 좁은 글자를 건너뛰어 붙이지 않음
        assert_eq!(clip("a가b", 2), "a");
    }

    #[test]
    fn short_marks_the_cut_and_fits() {
        assert_eq!(short("삼성전자", 8), "삼성전자");
        let s = short("아주아주아주긴종목이름입니다요", 20);
        assert!(s.ends_with('…') && vis_w(&s) <= 20, "{s}");
        // 줄임표가 붙어도 열 폭이 그대로
        assert_eq!(vis_w(&pad(&s, 20)), 20);
    }
}

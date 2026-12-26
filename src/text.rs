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

/// 실시간 화면 한 프레임을 터미널 크기에 맞춤: 각 줄을 `cols - 1` 표시 폭까지 자르고(색 코드는 유지, 잘랐으면
/// 색 초기화) `rows`줄까지만 남긴다. 줄 끝마다 남은 칸을 지우고(`ESC[K`), 마지막 줄 뒤에는 줄바꿈을 넣지 않는다.
/// 줄이 넘쳐 자동 줄바꿈되거나 마지막 줄의 개행으로 화면이 한 줄 스크롤되면, 매 프레임 위로 밀렸다가
/// `ESC[H`로 다시 그려져 화면 전체가 깜박이기 때문이다.
pub fn fit_screen(s: &str, cols: usize, rows: usize) -> String {
    let max_w = cols.saturating_sub(1).max(1);
    let mut out = String::with_capacity(s.len() + rows * 8);
    for (i, line) in s.trim_end_matches('\n').split('\n').take(rows.max(1)).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let mut w = 0;
        let mut esc = false;
        let mut cut = false;
        for ch in line.chars() {
            if esc {
                out.push(ch);
                if ch.is_ascii_alphabetic() {
                    esc = false;
                }
                continue;
            }
            if ch == '\x1b' {
                esc = true;
                out.push(ch);
                continue;
            }
            let mut buf = [0u8; 4];
            let cw = vis_w(ch.encode_utf8(&mut buf));
            if w + cw > max_w {
                cut = true;
                break;
            }
            w += cw;
            out.push(ch);
        }
        if cut && line.contains('\x1b') {
            out.push_str("\x1b[0m");
        }
        out.push_str("\x1b[K");
    }
    out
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

    #[test]
    fn fit_screen_clips_width_and_height_without_trailing_newline() {
        // 폭 10 → 한 줄 최대 9칸. 한글은 2칸, 색 코드는 0칸
        let s = "가나다라마바\n\x1b[31mabcdefghijkl\x1b[0m\nshort\nfourth\n";
        let out = fit_screen(s, 10, 3);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines.len(), 3, "rows까지만");
        assert!(!out.ends_with('\n'), "마지막 줄 뒤 개행이 있으면 화면이 스크롤됨");
        assert_eq!(lines[0], "가나다라\x1b[K");
        assert_eq!(lines[1], "\x1b[31mabcdefghi\x1b[0m\x1b[K", "잘린 색 줄은 색 초기화");
        assert_eq!(lines[2], "short\x1b[K");
        assert!(lines.iter().all(|l| vis_w(l) <= 9));
    }
}

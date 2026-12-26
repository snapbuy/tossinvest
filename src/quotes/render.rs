//! 시세 상자 그리기

use super::{Board, FxState, Item, State, FX_TITLE};
use crate::text::{clip, pad, vis_w};

const MIN_INNER: usize = 32; // 상자 안쪽 최소 폭(칸). 값이 길면 넓힘

const RED: &str = "\x1b[31m";
const BLUE: &str = "\x1b[34m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RST: &str = "\x1b[0m";

/// 상자 줄들. 모든 상자가 같은 폭
pub fn render(b: &Board, color: bool) -> Vec<String> {
    let bodies = |inner: usize| -> Vec<(&str, Vec<String>)> {
        let mut v: Vec<(&str, Vec<String>)> =
            b.items.iter().zip(&b.states).map(|(it, st)| (it.title, body(it, st, inner, color))).collect();
        if let Some(st) = &b.fx {
            v.push((FX_TITLE, fx_body(st, inner, color)));
        }
        v
    };
    let inner = bodies(MIN_INNER)
        .iter()
        .flat_map(|(t, ls)| ls.iter().map(|l| vis_w(l) + 2).chain(std::iter::once(vis_w(t) + 5)))
        .fold(MIN_INNER, usize::max);
    let mut out = Vec::new();
    for (title, lines) in &bodies(inner) {
        out.extend(frame(title, lines, inner, color));
    }
    out
}

/// 상자 안쪽 줄들 (테두리 없이). 등락은 안쪽 폭 `inner`의 오른쪽에 붙임
fn body(it: &Item, st: &State, inner: usize, color: bool) -> Vec<String> {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let mut out = Vec::new();
    match &st.quote {
        Some(q) => {
            let c = match (color, q.change.partial_cmp(&0.0)) {
                (true, Some(std::cmp::Ordering::Greater)) => RED,
                (true, Some(std::cmp::Ordering::Less)) => BLUE,
                _ => "",
            };
            let sign = if q.change > 0.0 {
                '▲'
            } else if q.change < 0.0 {
                '▼'
            } else {
                '-'
            };
            let px = format!("{:.2}", q.price);
            if q.limited {
                let t = kst_time(&q.at).unwrap_or_else(|| q.at.get(11..19).unwrap_or(&q.at).to_string());
                out.push(format!("{b}{px}{r}"));
                out.push(format!("{d}등락·시고저는 네이버 로그인 전용{r}"));
                out.push(format!("{d}{t} 가격 · 갱신이 드묾{r}"));
                if st.error.is_some() {
                    out.push(format!("{d}갱신 실패 — 이전 시세{r}"));
                }
                return out;
            }
            let chg = format!("{sign}{:.2} {:+.2}%", q.change.abs(), q.rate);
            let gap = (inner - 2).saturating_sub(px.chars().count() + vis_w(&chg)).max(1);
            out.push(format!("{b}{c}{px}{r}{}{c}{chg}{r}", " ".repeat(gap)));
            out.push(format!("{d}시{r} {:.2} {d}고{r} {:.2} {d}저{r} {:.2}", q.open, q.high, q.low));
            let vol = if q.volume.is_empty() || q.volume == "-" {
                "-".to_string()
            } else {
                format!("{}{}", q.volume, it.unit)
            };
            out.push(format!("{d}거래량{r} {vol}"));
            let t = kst_time(&q.at).unwrap_or_else(|| q.at.get(11..19).unwrap_or(&q.at).to_string());
            let state = if q.open_now { "장중" } else { "장 마감" };
            let delay =
                if q.delay_min > 0 { Some(format!("{}분 지연", q.delay_min)) } else { it.note.map(str::to_string) };
            let src = if q.source.is_empty() { String::new() } else { format!(" · {}", q.source) };
            out.push(match delay {
                Some(dl) => format!("{d}{t} · {state} · {dl}{src}{r}"),
                None => format!("{d}{t} · {state}{src}{r}"),
            });
            if st.error.is_some() {
                out.push(format!("{d}갱신 실패 — 이전 시세{r}"));
            }
        }
        None => {
            out.push(match &st.error {
                Some(_) => "시세 조회 실패".into(),
                None => "시세 받는 중…".into(),
            });
            if let Some(e) = &st.error {
                out.push(format!("{d}{}{r}", clip(e, MIN_INNER - 2)));
            }
        }
    }
    out
}

/// 환율 상자 안쪽 줄들. 토스는 등락 방향만 주므로 화살표만 붙임
fn fx_body(st: &FxState, inner: usize, color: bool) -> Vec<String> {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let mut out = Vec::new();
    match &st.fx {
        Some(f) => {
            let (c, dir) = match f.dir {
                1 => (if color { RED } else { "" }, "▲ 상승"),
                -1 => (if color { BLUE } else { "" }, "▼ 하락"),
                _ => ("", "-"),
            };
            let px = format!("{:.2}원", f.mid);
            let gap = (inner - 2).saturating_sub(vis_w(&px) + vis_w(dir)).max(1);
            out.push(format!("{b}{c}{px}{r}{}{c}{dir}{r}", " ".repeat(gap)));
            out.push(format!("{d}매수{r} {:.2}원 {d}· 위는 매매기준율{r}", f.buy));
            let t = kst_time(&f.at).unwrap_or_else(|| f.at.get(11..19).unwrap_or(&f.at).to_string());
            out.push(format!("{d}{t} 기준 · 1분마다 갱신{r}"));
            if st.error.is_some() {
                out.push(format!("{d}갱신 실패 — 이전 환율{r}"));
            }
        }
        None => {
            out.push(match &st.error {
                Some(_) => "환율 조회 실패".into(),
                None => "환율 받는 중…".into(),
            });
            if let Some(e) = &st.error {
                out.push(format!("{d}{}{r}", clip(e, MIN_INNER - 2)));
            }
        }
    }
    out
}

/// 테두리 두르기. 안쪽 폭 `inner`
fn frame(title: &str, lines: &[String], inner: usize, color: bool) -> Vec<String> {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let title = format!(" {title} ");
    let mut out = vec![format!("{d}┌─{r}{b}{title}{r}{d}{}┐{r}", "─".repeat(inner - 1 - vis_w(&title)))];
    out.extend(lines.iter().map(|s| format!("{d}│{r} {} {d}│{r}", pad(s, inner - 2))));
    out.push(format!("{d}└{}┘{r}", "─".repeat(inner)));
    out
}

/// 표 옆에 상자 붙이기. 표의 앞 `pair`줄(머리줄·종목 행)과 상자를 머리줄 높이부터 나란히 두고, 상자가 더 길면
/// 빈 줄을 끼운 뒤 나머지(각주)를 잇는다. 상자는 자기와 같은 줄에 있는 표 줄 바로 뒤(보통 알파 열 뒤)에 붙어,
/// 상자 아래 행의 긴 꼬리말(짧은 기간 표시 등) 때문에 오른쪽으로 밀리지 않는다.
/// 가로로는 머리줄(표의 마지막 열 끝)에서 `gap`칸 띄운다. 상자 옆 행에 꼬리말이 있어 그보다 길면
/// 그 끝에서 3칸 띄운다. 폭 `max_w`에 안 들어가면 상자를 표 위에 둔다.
pub fn beside(table: &str, pair: usize, bx: &[String], max_w: usize, gap: usize) -> String {
    const MIN_GAP: usize = 3;
    let lines: Vec<&str> = table.lines().collect();
    let pair = pair.min(lines.len());
    let head_w = lines.first().map(|l| vis_w(l)).unwrap_or(0);
    let rows_w = lines[..pair.min(bx.len())].iter().map(|l| vis_w(l)).max().unwrap_or(0);
    let box_w = bx.iter().map(|l| vis_w(l)).max().unwrap_or(0);
    // 폭이 모자라면 간격을 최소 3칸까지 줄여서라도 표 옆(머리줄 높이)에 둔다
    let min_col = head_w.max(rows_w) + MIN_GAP;
    let col = (head_w + gap).max(rows_w + MIN_GAP).min(max_w.saturating_sub(box_w)).max(min_col);
    let mut out = String::new();
    if col + box_w > max_w {
        for l in bx {
            out += l;
            out.push('\n');
        }
        out += table;
        return out;
    }
    for i in 0..pair.max(bx.len()) {
        let left = lines.get(i).filter(|_| i < pair).copied().unwrap_or("");
        match bx.get(i) {
            Some(b) => out += &format!("{left}{}{b}\n", " ".repeat(col - vis_w(left))),
            None => out += &format!("{left}\n"),
        }
    }
    for l in &lines[pair..] {
        out += l;
        out.push('\n');
    }
    out
}

/// "2026-12-15T18:33:57-06:00" → 한국 시각 "09:33:57". 형식이 다르면 None
pub fn kst_time(at: &str) -> Option<String> {
    let n = |r: std::ops::Range<usize>| at.get(r)?.parse::<i64>().ok();
    let secs = n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?;
    let tz = at.get(19..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let off = match tz {
        "Z" => 0,
        _ => {
            let sign = match tz.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            sign * (tz.get(1..3)?.parse::<i64>().ok()? * 3600 + tz.get(4..6)?.parse::<i64>().ok()? * 60)
        }
    };
    let k = (secs - off + 9 * 3600).rem_euclid(86400);
    Some(format!("{:02}:{:02}:{:02}", k / 3600, k / 60 % 60, k % 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_trade_time_to_kst() {
        assert_eq!(kst_time("2026-12-16T09:14:09+09:00").as_deref(), Some("09:14:09"));
        assert_eq!(kst_time("2026-12-15T18:33:57-06:00").as_deref(), Some("09:33:57"));
        assert_eq!(kst_time("2026-12-15T23:00:00.000Z").as_deref(), Some("08:00:00"));
        assert_eq!(kst_time("bogus"), None);
    }

    #[test]
    fn places_box_beside_or_above_table() {
        let bx: Vec<String> = vec!["[a]".into(), "[b]".into(), "[c]".into()];
        let t = "head\n1 x\n* note that is long\n";
        let out = beside(t, 2, &bx, 80, 3);
        assert_eq!(out, "head   [a]\n1 x    [b]\n       [c]\n* note that is long\n");
        // 머리줄 끝에서 8칸
        assert_eq!(
            beside(t, 2, &bx, 80, 8),
            "head        [a]\n1 x         [b]\n            [c]\n* note that is long\n"
        );
        // 상자 아래 행의 긴 꼬리말은 상자 위치에 영향 없음
        let t = "head\n1 x\n2 y\n3 z\n4 w *짧은 기간\n* note\n";
        assert_eq!(beside(t, 5, &bx, 80, 3), "head   [a]\n1 x    [b]\n2 y    [c]\n3 z\n4 w *짧은 기간\n* note\n");
        // 폭이 모자라면 위에
        assert_eq!(beside(t, 2, &bx, 8, 3), format!("[a]\n[b]\n[c]\n{t}"));
        // 8칸 간격이 안 들어가면 간격을 줄여 머리줄 높이에 그대로 둠
        let t2 = "head\n1 x\n* note that is long\n";
        assert_eq!(beside(t2, 2, &bx, 13, 8), "head      [a]\n1 x       [b]\n          [c]\n* note that is long\n");
        assert_eq!(vis_w("\x1b[31m삼성\x1b[0m│"), 5);
    }
}

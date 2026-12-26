//! 캔들·선 차트 그리기: 봉 → 문자열. 통신·터미널 상태를 쓰지 않는다

use tossinvest_core::candle::Candle;
use tossinvest_core::symbol::{fmt_price, with_commas};

pub const VOL_ROWS: usize = 3;

const RED: &str = "\x1b[31m"; // 한국식: 상승 빨강
const BLUE: &str = "\x1b[34m"; // 하락 파랑
pub const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
pub const RST: &str = "\x1b[0m";

pub struct View {
    pub width: usize,
    pub height: usize,
    pub line: bool,
    pub volume: bool,
    pub color: bool,
    pub minute: bool,
    pub krw: bool,
}

/// 전체 화면 문자열. cs는 오래된 봉이 먼저.
pub fn render(title: &str, cs: &[Candle], v: &View) -> String {
    let mut out = String::new();
    let (b, d, r) = if v.color { (BOLD, DIM, RST) } else { ("", "", "") };
    if cs.is_empty() {
        return format!("{b}{title}{r}\n받은 봉이 없습니다 (장 시작 전이거나 거래가 없는 기간일 수 있음)\n");
    }

    // 머리글: 종가, 등락, 기간 고저
    let last = &cs[cs.len() - 1];
    let (base, base_label) = if v.minute || cs.len() < 2 {
        (cs[0].o, "구간 시작 대비")
    } else {
        (cs[cs.len() - 2].c, "전일 대비")
    };
    let diff = last.c - base;
    let rate = if base != 0.0 { diff / base * 100.0 } else { 0.0 };
    let (arrow, col) = if diff > 0.0 {
        ("▲", RED)
    } else if diff < 0.0 {
        ("▼", BLUE)
    } else {
        ("-", "")
    };
    let col = if v.color { col } else { "" };
    let hi = cs.iter().map(|c| c.h).fold(f64::MIN, f64::max);
    let lo = cs.iter().map(|c| c.l).fold(f64::MAX, f64::min);
    out += &format!(
        "{b}{title}{r}  {d}{} ~ {} · {}개{r}\n",
        time_label(&cs[0].ts, v.minute, true),
        time_label(&last.ts, v.minute, true),
        cs.len()
    );
    let sign = if diff > 0.0 {
        "+"
    } else if diff < 0.0 {
        "-"
    } else {
        ""
    };
    out += &format!(
        "{b}{}{r}  {col}{arrow} {sign}{} ({rate:+.2}%){}{r} {d}{base_label}{r}   {d}고가{r} {}  {d}저가{r} {}\n\n",
        fmt_price(last.c, v.krw),
        fmt_price(diff.abs(), v.krw),
        if v.color && !col.is_empty() { RST } else { "" },
        fmt_price(hi, v.krw),
        fmt_price(lo, v.krw),
    );

    // 가격 축 라벨 폭을 먼저 정하고 남은 폭이 차트
    let label_w = [hi, lo].iter().map(|p| fmt_price(*p, v.krw).chars().count()).max().unwrap_or(6);
    let pw = v.width.saturating_sub(label_w + 3).max(10);
    let h = v.height.max(4);

    let (grid, xs, cs, k) = if v.line { line_grid(cs, pw, h, v.color) } else { candle_grid(cs, pw, h, v.color) };
    let (lo, hi) = range(&cs, v.line);

    // 가격 축: 위·아래·4줄마다 라벨, 마지막 종가가 있는 줄엔 종가를 굵게
    let row_of = |p: f64| -> usize {
        let t = if hi > lo { (p - lo) / (hi - lo) } else { 0.5 };
        let from_bottom = ((t * (h as f64 - 1.0)).round() as usize).min(h - 1);
        h - 1 - from_bottom
    };
    let last_row = row_of(cs[cs.len() - 1].c);
    for (ri, row) in grid.cells.iter().enumerate() {
        for &(ch, c) in row {
            paint(&mut out, ch, c, v.color);
        }
        let center = lo + (hi - lo) * ((h - 1 - ri) as f64 / (h as f64 - 1.0).max(1.0));
        if ri == last_row {
            let p = fmt_price(cs[cs.len() - 1].c, v.krw);
            out += &format!(" {col}◀{}{b}{p}{r}", if v.color && !col.is_empty() { RST } else { "" });
        } else if ri == 0 || ri == h - 1 || ri % 4 == 0 {
            out += &format!(" {d}┤{r}{}", fmt_price(center, v.krw));
        } else {
            out += &format!(" {d}│{r}");
        }
        out.push('\n');
    }

    // 거래량
    if v.volume && cs.iter().any(|c| c.v > 0.0) {
        out += &volume_rows(&cs, &xs, pw, v);
    }

    // 시간 축
    out += d;
    out += &"─".repeat(pw);
    out += r;
    out.push('\n');
    out += &time_axis(&cs, &xs, pw, v.minute);
    out.push('\n');
    if k > 1 {
        let unit = if v.minute { "분" } else { "일" };
        out += &format!("{d}화면 폭에 맞춰 {k}{unit}씩 한 칸으로 묶었습니다 (-n을 줄이거나 창을 넓히면 1칸=1봉){r}\n");
    }
    out
}

/// 봉이 cols개보다 많으면 연속된 k개씩 하나로 묶는다 (가장 최근 묶음이 꽉 차도록 오래된 쪽이 짧음)
pub fn merge(cs: &[Candle], cols: usize) -> (Vec<Candle>, usize) {
    let cols = cols.max(1);
    if cs.len() <= cols {
        return (cs.to_vec(), 1);
    }
    let k = cs.len().div_ceil(cols);
    let first = match cs.len() % k {
        0 => k,
        r => r,
    };
    let mut out = Vec::new();
    let mut start = 0;
    let mut size = first;
    while start < cs.len() {
        let g = &cs[start..start + size];
        out.push(Candle {
            ts: g[g.len() - 1].ts.clone(),
            o: g[0].o,
            h: g.iter().map(|c| c.h).fold(f64::MIN, f64::max),
            l: g.iter().map(|c| c.l).fold(f64::MAX, f64::min),
            c: g[g.len() - 1].c,
            v: g.iter().map(|c| c.v).sum(),
        });
        start += size;
        size = k;
    }
    (out, k)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    None,
    Wick,
    Body,
}

/// 한 칸의 위/아래 반쪽 상태 → 박스 문자 (세로 해상도 2배)
fn glyph(up: Part, down: Part) -> char {
    use Part::*;
    match (up, down) {
        (Body, Body) => '┃',
        (Body, Wick) => '╿',
        (Wick, Body) => '╽',
        (Wick, Wick) => '│',
        (Body, None) => '╹',
        (None, Body) => '╻',
        (Wick, None) => '╵',
        (None, Wick) => '╷',
        (None, None) => ' ',
    }
}

/// 날짜·시각 라벨. ts 예: 2026-12-10T09:31:00+09:00
fn time_label(ts: &str, minute: bool, long: bool) -> String {
    let date = ts.get(0..10).unwrap_or(ts);
    let mmdd = ts.get(5..10).unwrap_or(date);
    let hhmm = ts.get(11..16).unwrap_or("");
    match (minute, long) {
        (false, true) => date.to_string(),
        (false, false) => mmdd.to_string(),
        (true, true) => format!("{mmdd} {hhmm}"),
        (true, false) => hhmm.to_string(),
    }
}

struct Canvas {
    cells: Vec<Vec<(char, &'static str)>>, // [row][col] (문자, 색)
}

impl Canvas {
    fn new(rows: usize, cols: usize) -> Self {
        Self { cells: vec![vec![(' ', ""); cols]; rows] }
    }
}

fn paint(s: &mut String, ch: char, color: &str, use_color: bool) {
    if use_color && !color.is_empty() && ch != ' ' {
        s.push_str(color);
        s.push(ch);
        s.push_str(RST);
    } else {
        s.push(ch);
    }
}

fn range(cs: &[Candle], line: bool) -> (f64, f64) {
    let (mut lo, mut hi) = if line {
        (cs.iter().map(|c| c.c).fold(f64::MAX, f64::min), cs.iter().map(|c| c.c).fold(f64::MIN, f64::max))
    } else {
        (cs.iter().map(|c| c.l).fold(f64::MAX, f64::min), cs.iter().map(|c| c.h).fold(f64::MIN, f64::max))
    };
    if hi - lo <= f64::EPSILON * hi.abs().max(1.0) {
        let pad = if lo.abs() > 0.0 { lo.abs() * 0.01 } else { 1.0 };
        lo -= pad;
        hi += pad;
    }
    (lo, hi)
}

fn candle_color(c: &Candle, use_color: bool) -> &'static str {
    if !use_color {
        ""
    } else if c.c >= c.o {
        RED
    } else {
        BLUE
    }
}

/// 캔들차트: 한 봉 = 1칸 (여유 있으면 봉 사이 1칸 띄움). 반환: (그림, 봉별 x칸, 그린 봉, 묶음 크기)
fn candle_grid(cs: &[Candle], pw: usize, h: usize, color: bool) -> (Canvas, Vec<usize>, Vec<Candle>, usize) {
    let (cs, k) = merge(cs, pw);
    let step = if cs.len() * 2 <= pw { 2 } else { 1 };
    let xs: Vec<usize> = (0..cs.len()).map(|i| i * step).collect();
    let (lo, hi) = range(&cs, false);
    let units = 2 * h;
    let unit = |p: f64| -> usize {
        ((((p - lo) / (hi - lo)) * (units as f64 - 1.0)).round().max(0.0) as usize).min(units - 1)
    };
    let mut g = Canvas::new(h, pw);
    for (c, &x) in cs.iter().zip(&xs) {
        let (wl, wh) = (unit(c.l), unit(c.h));
        let (bl, bh) = (unit(c.o.min(c.c)), unit(c.o.max(c.c)));
        let part = |u: usize| {
            if bl <= u && u <= bh {
                Part::Body
            } else if wl <= u && u <= wh {
                Part::Wick
            } else {
                Part::None
            }
        };
        let col = candle_color(c, color);
        for (row, cells) in g.cells.iter_mut().enumerate().take(h) {
            let rb = h - 1 - row; // 아래에서 몇 번째 줄
            let ch = glyph(part(2 * rb + 1), part(2 * rb));
            cells[x] = (ch, col);
        }
    }
    (g, xs, cs, k)
}

/// 선차트: 점자(⠁) 문자로 한 칸에 가로 2 × 세로 4 점. 종가를 선으로 잇는다.
fn line_grid(cs: &[Candle], pw: usize, h: usize, color: bool) -> (Canvas, Vec<usize>, Vec<Candle>, usize) {
    let dw = pw * 2;
    let dh = h * 4;
    let (cs, k) = merge(cs, dw);
    let (lo, hi) = range(&cs, true);
    let n = cs.len();
    let x_of = |i: usize| if n <= 1 { 0 } else { i * (dw - 1) / (n - 1).max(1) };
    let x_of = |i: usize| x_of(i).min(dw - 1);
    let y_of = |p: f64| ((((p - lo) / (hi - lo)) * (dh as f64 - 1.0)).round().max(0.0) as usize).min(dh - 1);
    let mut bits = vec![vec![0u8; pw]; h];
    let mut dot = |x: usize, y: usize| {
        let top = dh - 1 - y; // 위에서부터
        const B: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
        bits[top / 4][x / 2] |= B[top % 4][x % 2];
    };
    let pts: Vec<(i64, i64)> = (0..n).map(|i| (x_of(i) as i64, y_of(cs[i].c) as i64)).collect();
    if n == 1 {
        dot(pts[0].0 as usize, pts[0].1 as usize);
    }
    for w in pts.windows(2) {
        // 브레젠험 직선
        let ((mut x0, mut y0), (x1, y1)) = (w[0], w[1]);
        let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
        let (sx, sy) = (if x0 < x1 { 1 } else { -1 }, if y0 < y1 { 1 } else { -1 });
        let mut err = dx + dy;
        loop {
            dot(x0 as usize, y0 as usize);
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }
    }
    let col = match (color, cs[n - 1].c.partial_cmp(&cs[0].c)) {
        (false, _) => "",
        (true, Some(std::cmp::Ordering::Less)) => BLUE,
        (true, _) => RED,
    };
    let mut g = Canvas::new(h, pw);
    for (row, line) in bits.iter().enumerate() {
        for (x, &b) in line.iter().enumerate() {
            if b != 0 {
                g.cells[row][x] = (char::from_u32(0x2800 + b as u32).unwrap_or(' '), col);
            }
        }
    }
    let xs = (0..n).map(|i| x_of(i) / 2).collect();
    (g, xs, cs, k)
}

/// 거래량 막대 (아래 3줄, 1/8 블록). 선차트처럼 한 칸에 여러 봉이 오면 평균.
fn volume_rows(cs: &[Candle], xs: &[usize], pw: usize, v: &View) -> String {
    const BLOCKS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let mut vol = vec![0.0f64; pw];
    let mut hits = vec![0u32; pw];
    let mut col: Vec<&'static str> = vec![""; pw];
    for (c, &x) in cs.iter().zip(xs) {
        if x < pw {
            vol[x] += c.v;
            hits[x] += 1;
            col[x] = if v.line {
                if v.color {
                    DIM
                } else {
                    ""
                }
            } else {
                candle_color(c, v.color)
            };
        }
    }
    for (v, &n) in vol.iter_mut().zip(&hits) {
        if n > 1 {
            *v /= n as f64;
        }
    }
    let max = vol.iter().cloned().fold(0.0, f64::max);
    let levels = VOL_ROWS * 8;
    let mut out = String::new();
    for row in 0..VOL_ROWS {
        let floor = (VOL_ROWS - 1 - row) * 8; // 이 줄 아래까지 채워진 단계 수
        for x in 0..pw {
            let lv = if max > 0.0 { ((vol[x] / max) * levels as f64).round() as usize } else { 0 };
            let lv = if vol[x] > 0.0 { lv.max(1) } else { lv };
            let ch = BLOCKS[lv.saturating_sub(floor).min(8)];
            paint(&mut out, ch, col[x], v.color);
        }
        if row == 0 {
            let (d, r) = if v.color { (DIM, RST) } else { ("", "") };
            out +=
                &format!(" {d}거래량 최대 {}{r}", with_commas(&format!("{}", max.round() as u64)).unwrap_or_default());
        }
        out.push('\n');
    }
    out
}

/// 시간 축: 처음·끝과 그 사이 몇 군데에 날짜/시각. 겹치면 건너뜀.
fn time_axis(cs: &[Candle], xs: &[usize], pw: usize, minute: bool) -> String {
    let mut line: Vec<char> = vec![' '; pw];
    let n = cs.len();
    let slots = (pw / 14).clamp(2, 8);
    let mut idx: Vec<usize> = (0..slots).map(|s| s * (n - 1) / (slots - 1)).collect();
    idx.dedup();
    let mut free_from = 0; // 이 칸부터 비어 있음
    for (j, &i) in idx.iter().enumerate() {
        let long = j == 0
            || (!minute && cs[i].ts.get(0..4) != cs[idx[j - 1]].ts.get(0..4))
            || (minute && cs[i].ts.get(0..10) != cs[idx[j - 1]].ts.get(0..10));
        let text: Vec<char> = time_label(&cs[i].ts, minute, long).chars().collect();
        let x = xs[i].min(pw.saturating_sub(1));
        let start = x.min(pw.saturating_sub(text.len()));
        if start < free_from || start + text.len() > pw {
            continue;
        }
        line[start..start + text.len()].copy_from_slice(&text);
        free_from = start + text.len() + 2;
    }
    line.into_iter().collect::<String>().trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(ts: &str, o: f64, h: f64, l: f64, cl: f64, v: f64) -> Candle {
        Candle { ts: ts.into(), o, h, l, c: cl, v }
    }

    fn sample(n: usize) -> Vec<Candle> {
        (0..n)
            .map(|i| {
                let base = 100.0 + (i as f64 * 0.7).sin() * 10.0;
                c(
                    &format!("2026-{:02}-{:02}T00:00:00+09:00", 1 + i / 28 % 12, 1 + i % 28),
                    base,
                    base + 3.0,
                    base - 3.0,
                    base + if i % 2 == 0 { 1.5 } else { -1.5 },
                    1000.0 + i as f64,
                )
            })
            .collect()
    }

    #[test]
    fn merge_keeps_newest_group_full() {
        let cs = sample(10);
        let (m, k) = merge(&cs, 4);
        assert_eq!(k, 3);
        assert_eq!(m.len(), 4); // 1 + 3 + 3 + 3
        assert_eq!(m[0], cs[0]);
        let g = &cs[7..10];
        assert_eq!(m[3].o, g[0].o);
        assert_eq!(m[3].c, g[2].c);
        assert_eq!(m[3].ts, g[2].ts);
        assert_eq!(m[3].v, g.iter().map(|c| c.v).sum::<f64>());
        assert_eq!(m[3].h, g.iter().map(|c| c.h).fold(f64::MIN, f64::max));
        let (same, k1) = merge(&cs, 10);
        assert_eq!((same.len(), k1), (10, 1));
    }

    #[test]
    fn glyphs_cover_half_cells() {
        assert_eq!(glyph(Part::Body, Part::Body), '┃');
        assert_eq!(glyph(Part::Wick, Part::Body), '╽');
        assert_eq!(glyph(Part::None, Part::Wick), '╷');
        assert_eq!(glyph(Part::None, Part::None), ' ');
    }

    #[test]
    fn single_candle_draws_wick_and_body() {
        // 저가 0, 시가 25, 종가 75, 고가 100, 높이 4줄(반칸 8단계)
        let cs = vec![c("2026-12-10T00:00:00+09:00", 25.0, 100.0, 0.0, 75.0, 0.0)];
        let (g, xs, _, _) = candle_grid(&cs, 10, 4, false);
        assert_eq!(xs, [0]);
        let col: String = g.cells.iter().map(|r| r[0].0).collect();
        assert_eq!(col, "│┃┃│"); // 위 꼬리, 몸통 2줄, 아래 꼬리
    }

    #[test]
    fn render_fits_width_and_height_without_color() {
        for line in [false, true] {
            let v = View { width: 80, height: 12, line, volume: true, color: false, minute: false, krw: true };
            let s = render("삼성전자 005930 · 일봉", &sample(300), &v);
            let lines: Vec<&str> = s.lines().collect();
            // 머리글 2 + 빈 줄 + 차트 12 + 거래량 3 + 축 2 + 묶음 안내 1
            assert_eq!(lines.len(), 21, "{s}");
            assert!(!s.contains('\x1b'));
            for l in &lines[3..15] {
                assert!(l.chars().count() <= 80, "너무 긺: {l}");
            }
            assert!(s.contains("씩 한 칸으로 묶었습니다"));
        }
    }

    #[test]
    fn render_handles_flat_and_empty() {
        let v = View { width: 60, height: 6, line: false, volume: false, color: true, minute: true, krw: false };
        let flat = vec![c("2026-12-10T09:01:00+09:00", 5.0, 5.0, 5.0, 5.0, 0.0); 3];
        let s = render("X", &flat, &v);
        assert!(s.contains("5.00"));
        assert!(render("X", &[], &v).contains("받은 봉이 없습니다"));
    }

    #[test]
    fn time_axis_labels_do_not_overlap() {
        let cs = sample(50);
        let xs: Vec<usize> = (0..50).collect();
        let axis = time_axis(&cs, &xs, 50, false);
        assert!(axis.starts_with("2026-01-01"), "{axis}");
        assert!(axis.chars().count() <= 50);
    }
}

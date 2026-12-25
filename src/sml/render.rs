//! SML 그래프와 표 렌더링.

use std::collections::HashMap;

use crate::{is_kr, quotes, symbol::fmt_price};

use super::{Point, Sml};

// ───────────────────────── 그리기 ─────────────────────────

const RED: &str = "\x1b[31m"; // 한국식: 위(초과 성과) 빨강
const BLUE: &str = "\x1b[34m"; // 아래 파랑
const YELLOW: &str = "\x1b[33m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RST: &str = "\x1b[0m";
const SEL_TRAIL: &str = "\x1b[1;33m"; // 선택한 종목 궤적: 굵은 노랑
/// 증권시장선: 빨강. 이 값으로 시장선 칸을 알아보므로 종목 기호의 RED와 문자열이 달라야 한다 (보이는 색은 같음)
const SML_LINE: &str = "\x1b[0;31m";
const SEL_RED: &str = "\x1b[1;31m"; // 선택한 종목 기호와 머리의 SML 식
const SEL_BLUE: &str = "\x1b[1;34m";

/// 알파가 이보다 큰 종목(과 궤적의 과거 위치)은 그래프에 그리지 않는다 (소수, 1.0 = +100%). 표에는 남긴다
pub(super) const MAX_PLOT_ALPHA: f64 = 1.0;

fn plotted(s: &Sml, p: &Point) -> bool {
    s.alpha(p) <= MAX_PLOT_ALPHA
}

/// 점 기호: 1~9, 그다음 A~Z(시장 표시 M 제외), a~z
pub fn marker(i: usize) -> char {
    const S: &[u8] = b"123456789ABCDEFGHIJKLNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    S.get(i).map(|&b| b as char).unwrap_or('+')
}

/// 선택한 종목 기호 둘레에 그리는 원 (글자 크기는 그대로, 5칸×3줄 둥근 테두리)
const RING: [(isize, isize, char); 12] = [
    (-2, -1, '╭'),
    (-1, -1, '─'),
    (0, -1, '─'),
    (1, -1, '─'),
    (2, -1, '╮'),
    (-2, 0, '│'),
    (2, 0, '│'),
    (-2, 1, '╰'),
    (-1, 1, '─'),
    (0, 1, '─'),
    (1, 1, '─'),
    (2, 1, '╯'),
];

/// 기호 키 → 종목 번호 (marker의 역)
pub fn marker_index(c: char) -> Option<usize> {
    (0..62).find(|&i| marker(i) == c)
}

pub fn pctf(x: f64) -> String {
    format!("{:+.1}%", x * 100.0)
}

/// 눈금 간격: range를 ticks개쯤으로 나누는 1·2·2.5·5×10ⁿ
pub fn nice_step(range: f64, ticks: usize) -> f64 {
    let raw = (range / ticks.max(1) as f64).max(1e-9);
    let mag = 10f64.powf(raw.log10().floor());
    let n = raw / mag;
    let f = if n <= 1.0 {
        1.0
    } else if n <= 2.0 {
        2.0
    } else if n <= 2.5 {
        2.5
    } else if n <= 5.0 {
        5.0
    } else {
        10.0
    };
    f * mag
}

/// 표시 폭 (한글·CJK만 두 칸. β·² 같은 기호는 한 칸)
pub(super) fn disp_w(s: &str) -> usize {
    quotes::vis_w(s)
}

/// 왼쪽 정렬, 표시 폭 w까지 공백
pub fn padr(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(disp_w(s))))
}

/// 오른쪽 정렬, 표시 폭 w까지 공백
pub fn padl(s: &str, w: usize) -> String {
    format!("{}{s}", " ".repeat(w.saturating_sub(disp_w(s))))
}

/// 두 칸 사이를 잇는 칸들 (브레젠험, 양 끝 포함)
pub fn line_cells(a: (usize, usize), b: (usize, usize)) -> Vec<(usize, usize)> {
    let (mut x, mut y) = (a.0 as isize, a.1 as isize);
    let (x1, y1) = (b.0 as isize, b.1 as isize);
    let (dx, dy) = ((x1 - x).abs(), -(y1 - y).abs());
    let (sx, sy) = (if x < x1 { 1 } else { -1 }, if y < y1 { 1 } else { -1 });
    let mut err = dx + dy;
    let mut out = vec![(x as usize, y as usize)];
    while (x, y) != (x1, y1) {
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
        out.push((x as usize, y as usize));
    }
    out
}

/// 진행 방향 화살표 (dy는 화면 아래가 +)
pub(super) fn arrow(dx: isize, dy: isize) -> char {
    match (dx.signum(), dy.signum()) {
        (1, 0) => '→',
        (-1, 0) => '←',
        (0, -1) => '↑',
        (0, 1) => '↓',
        (1, -1) => '↗',
        (1, 1) => '↘',
        (-1, -1) => '↖',
        (-1, 1) => '↙',
        _ => '∘',
    }
}

/// 실선(증권시장선·선택한 종목 궤적) 칸이 이어지는 방향 (비트로 합침)
const UP: u8 = 1;
const DOWN: u8 = 2;
const LEFT: u8 = 4;
const RIGHT: u8 = 8;

/// 이어지는 방향 → 실선 글자. 한쪽만 이어진 끝 칸도 온전한 가로/세로 선으로
pub fn line_char(links: u8) -> char {
    match links {
        l if l & (LEFT | RIGHT) == 0 => '│',
        l if l & (UP | DOWN) == 0 => '─',
        l if l == DOWN | RIGHT => '╭',
        l if l == DOWN | LEFT => '╮',
        l if l == UP | RIGHT => '╰',
        l if l == UP | LEFT => '╯',
        l if l == UP | DOWN | RIGHT => '├',
        l if l == UP | DOWN | LEFT => '┤',
        l if l == DOWN | LEFT | RIGHT => '┬',
        l if l == UP | LEFT | RIGHT => '┴',
        _ => '┼',
    }
}

/// 경로의 칸마다 이어지는 방향. 대각선 걸음은 가로→세로로 꺾어 선이 끊기지 않게 한다
pub fn solid_links(path: &[(usize, usize)]) -> HashMap<(usize, usize), u8> {
    let mut links: HashMap<(usize, usize), u8> = HashMap::new();
    for w in path.windows(2) {
        let ((x0, y0), (x1, y1)) = (w[0], w[1]);
        if x0 != x1 {
            let (out, back) = if x1 > x0 { (RIGHT, LEFT) } else { (LEFT, RIGHT) };
            *links.entry((x0, y0)).or_default() |= out;
            *links.entry((x1, y0)).or_default() |= back;
        }
        if y0 != y1 {
            let (out, back) = if y1 > y0 { (DOWN, UP) } else { (UP, DOWN) };
            *links.entry((x1, y0)).or_default() |= out;
            *links.entry((x1, y1)).or_default() |= back;
        }
    }
    links
}

/// SML 그래프 + 표. width·height는 그래프 영역(축 라벨 포함) 크기
#[cfg(test)]
pub fn render(s: &Sml, width: usize, height: usize, color: bool) -> String {
    let (graph, table) = render_parts(s, width, height, color, None);
    graph + &table
}

/// (그래프·범례, 종목 표). 표는 머리줄 1줄 + 종목마다 1줄 + 제외 종목마다 1줄 + 각주.
/// `sel`은 강조할 종목 번호: 궤적을 굵은 노란 실선으로 그리고, 기호 둘레에 원을 그린다 (표는 그 행을 굵게)
pub fn render_parts(s: &Sml, width: usize, height: usize, color: bool, sel: Option<usize>) -> (String, String) {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let col = |c: &'static str| if color { c } else { "" };
    let mut out = String::new();

    out +=
        &format!("{b}{}{r}  {d}{} ~ {} · {}거래일 · 시장 {}{r}\n", s.title, s.period.0, s.period.1, s.days, s.market);
    out += &format!(
        "{}SML: E(R) = {:.2}% + β × ({:.2}% − {:.2}%){r}   {d}rf 무위험수익률, Rm 시장수익률{}{r}\n\n",
        col(SEL_RED),
        s.rf * 100.0,
        s.rm * 100.0,
        s.rf * 100.0,
        if s.rm_given { " (직접 지정)" } else { " (기간 실현, 연율화)" },
    );

    // 범위
    // 알파가 너무 큰 종목은 축 범위에서도 빼서 나머지가 눌리지 않게
    let trail = |p: &Point| p.trail.iter().copied().filter(|&(_, a)| a <= MAX_PLOT_ALPHA).collect::<Vec<_>>();
    let shown = || s.points.iter().enumerate().filter(|(_, p)| plotted(s, p));
    let betas = || shown().flat_map(|(_, p)| std::iter::once(p.beta).chain(trail(p).into_iter().map(|t| t.0)));
    let bmax = betas().fold(1.5_f64, f64::max) * 1.08;
    let bmin = betas().fold(0.0_f64, f64::min);
    let bmin = if bmin < 0.0 { bmin * 1.08 } else { 0.0 };
    // 짧은 종목은 기간 알파로 놓으므로 극단값이 거의 없지만, 그래도 전체 기간 종목이 있으면 그 범위로 축을 잡고
    // 벗어난 점은 위/아래 끝에 붙여 그린다 (표에는 실제 값)
    let full = shown().any(|(_, p)| !p.short);
    let mut ys: Vec<f64> = shown()
        .map(|(_, p)| p)
        .filter(|p| !full || !p.short)
        .flat_map(|p| std::iter::once(s.plot_y(p)).chain(trail(p).into_iter().map(|(b, a)| s.expected(b) + a)))
        .collect();
    ys.extend([s.rf, s.rm, s.expected(bmin), s.expected(bmax), 0.0]);
    let (mut ylo, mut yhi) = ys.iter().fold((f64::MAX, f64::MIN), |(a, z), &y| (a.min(y), z.max(y)));
    let pad = ((yhi - ylo) * 0.06).max(0.01);
    ylo -= pad;
    yhi += pad;

    let ystep = nice_step(yhi - ylo, (height / 3).max(2));
    let ylabels: Vec<f64> = {
        let mut v = Vec::new();
        let mut t = (ylo / ystep).ceil() * ystep;
        while t <= yhi + 1e-12 {
            v.push(t);
            t += ystep;
        }
        v
    };
    let lw = ylabels.iter().map(|y| format!("{:.0}%", y * 100.0 + 0.0).chars().count()).max().unwrap_or(4).max(4);
    let pw = width.saturating_sub(lw + 2).max(20);
    let ph = height.max(8);

    let xcol = |bv: f64| (((bv - bmin) / (bmax - bmin)) * (pw - 1) as f64).round().clamp(0.0, (pw - 1) as f64) as usize;
    let yrow = |y: f64| (((yhi - y) / (yhi - ylo)) * (ph - 1) as f64).round().clamp(0.0, (ph - 1) as f64) as usize;

    let mut grid: Vec<Vec<(char, &'static str)>> = vec![vec![(' ', ""); pw]; ph];

    // 0% 선, β=0·β=1 세로 보조선
    let zr = yrow(0.0);
    for c in grid[zr].iter_mut() {
        *c = ('┈', DIM);
    }
    for bv in [0.0, 1.0] {
        if bv >= bmin && bv <= bmax {
            let x = xcol(bv);
            for row in grid.iter_mut() {
                if row[x].0 == ' ' {
                    row[x] = ('┊', DIM);
                }
            }
        }
    }

    // SML: 열마다 기대수익률 위치를 이은 빨간 실선
    let sml: Vec<(usize, usize)> =
        (0..pw).map(|x| (x, yrow(s.expected(bmin + (bmax - bmin) * x as f64 / (pw - 1) as f64)))).collect();
    let mut path = vec![sml[0]];
    for w in sml.windows(2) {
        path.extend(line_cells(w[0], w[1]).into_iter().skip(1));
    }
    for ((x, y), links) in solid_links(&path) {
        grid[y][x] = (line_char(links), SML_LINE);
    }
    // rf(β=0), 시장(β=1)
    if bmin <= 0.0 {
        grid[yrow(s.rf)][xcol(0.0)] = ('◆', YELLOW);
    }
    grid[yrow(s.rm)][xcol(1.0)] = ('M', YELLOW);

    // 궤적: 과거 위치를 흐린 점선으로 잇고, 지금 위치 바로 앞 칸에 진행 방향 화살표.
    // 선택한 종목은 굵은 노란 실선으로, 마지막에 그려 다른 궤적 위에 보이게
    let mut order: Vec<(usize, &Point)> = shown().collect();
    order.sort_by_key(|(i, _)| Some(*i) == sel);
    for (i, p) in order {
        let past = trail(p);
        if past.is_empty() {
            continue;
        }
        let picked = Some(i) == sel;
        let style = if picked { SEL_TRAIL } else { DIM };
        // 선택한 궤적은 다른 종목 궤적 칸도 덮어씀
        let other_trail = |ch: char| picked && matches!(ch, '⋅' | '∘' | '→' | '←' | '↑' | '↓' | '↗' | '↘' | '↖' | '↙');
        let mut cells: Vec<(usize, usize)> = past.iter().map(|&(b, a)| (xcol(b), yrow(s.expected(b) + a))).collect();
        cells.push((xcol(p.beta), yrow(s.plot_y(p))));
        let free = |ch: char| matches!(ch, ' ' | '┈' | '┊');
        let mut path: Vec<(usize, usize)> = Vec::new();
        for w in cells.windows(2) {
            for c in line_cells(w[0], w[1]) {
                if path.last() != Some(&c) {
                    path.push(c);
                }
            }
        }
        let cur = *cells.last().expect("지금 위치");
        let head = path.iter().rposition(|&c| c != cur); // 화살표 자리
        if picked {
            // 실선은 화살표 칸까지만
            for ((x, y), links) in solid_links(&path[..head.map_or(0, |h| h + 1)]) {
                let (ch, st) = grid[y][x];
                if (x, y) != cur && (free(ch) || other_trail(ch) || st == SML_LINE) {
                    grid[y][x] = (line_char(links), style);
                }
            }
        } else {
            for &(x, y) in &path {
                if (x, y) != cur && (free(grid[y][x].0) || other_trail(grid[y][x].0)) {
                    grid[y][x] = ('⋅', style);
                }
            }
            for &(x, y) in &cells[..cells.len() - 1] {
                if (x, y) != cur && (free(grid[y][x].0) || grid[y][x].0 == '⋅' || other_trail(grid[y][x].0)) {
                    grid[y][x] = ('∘', style);
                }
            }
        }
        // 화살표: 경로에서 지금 위치 바로 앞 칸. 방향은 직전 위치 → 지금 (칸 하나 차이보다 덜 들쭉날쭉)
        let prev = cells.iter().rev().find(|&&c| c != cur).copied();
        if let (Some(&(ax, ay)), Some(pv)) = (head.map(|h| &path[h]), prev) {
            let (dx, dy) = (cur.0 as isize - pv.0 as isize, cur.1 as isize - pv.1 as isize);
            // 거의 수평/수직이면 대각선 대신 곧은 화살표
            let (dx, dy) = if dy.abs() * 3 < dx.abs() {
                (dx, 0)
            } else if dx.abs() * 3 < dy.abs() {
                (0, dy)
            } else {
                (dx, dy)
            };
            let ch = grid[ay][ax].0;
            let line = matches!(grid[ay][ax].1, SML_LINE | SEL_TRAIL);
            if free(ch) || matches!(ch, '⋅' | '∘') || other_trail(ch) || line {
                grid[ay][ax] = (arrow(dx, dy), style);
            }
        }
    }

    // 종목 점 (겹치면 옆 칸으로)
    let mut picked_at: Option<(usize, usize)> = None;
    for (i, p) in shown() {
        let (mut x, y) = (xcol(p.beta), yrow(s.plot_y(p)));
        let above = s.alpha(p) >= 0.0;
        for dx in [0isize, 1, -1, 2, -2] {
            let xx = x as isize + dx;
            if xx >= 0 && (xx as usize) < pw {
                let ch = grid[y][xx as usize].0;
                if !ch.is_ascii_alphanumeric() && ch != '◆' {
                    x = xx as usize;
                    break;
                }
            }
        }
        grid[y][x] = if Some(i) == sel {
            picked_at = Some((x, y));
            (marker(i), if above { SEL_RED } else { SEL_BLUE })
        } else {
            (marker(i), if above { RED } else { BLUE })
        };
    }
    // 선택한 종목: 기호는 그대로 두고 둘레에 굵은 노란 원. 다른 종목 기호·rf·시장 표시와 선택한 궤적은 덮지 않음
    if let Some((x, y)) = picked_at {
        for (dx, dy, ch) in RING {
            let (xx, yy) = (x as isize + dx, y as isize + dy);
            if xx < 0 || yy < 0 || xx as usize >= pw || yy as usize >= ph {
                continue;
            }
            let cell = &mut grid[yy as usize][xx as usize];
            let bg = matches!(cell.0, ' ' | '┈' | '┊' | '⋅' | '∘' | '→' | '←' | '↑' | '↓' | '↗' | '↘' | '↖' | '↙');
            if (bg || cell.1 == SML_LINE) && cell.1 != SEL_TRAIL {
                *cell = (ch, SEL_TRAIL);
            }
        }
    }

    // 출력: y축 라벨은 눈금에 가장 가까운 행에
    let mut label_rows: HashMap<usize, String> = HashMap::new();
    for y in &ylabels {
        label_rows.entry(yrow(*y)).or_insert_with(|| format!("{:.0}%", (y * 100.0).round() + 0.0));
    }
    for (ri, row) in grid.iter().enumerate() {
        let lab = label_rows.get(&ri).cloned().unwrap_or_default();
        out += &format!("{d}{}{r} {d}┤{r}", padl(&lab, lw));
        for &(ch, c) in row {
            if color && !c.is_empty() && ch != ' ' {
                out.push_str(c);
                out.push(ch);
                out.push_str(RST);
            } else {
                out.push(ch);
            }
        }
        out = out.trim_end().to_string();
        out.push('\n');
    }
    // x축
    out += &format!("{} {d}└{}{r}\n", " ".repeat(lw), "─".repeat(pw));
    let xstep = nice_step(bmax - bmin, (pw / 10).max(2));
    let xprec = if (xstep * 10.0 - (xstep * 10.0).round()).abs() > 1e-9 { 2 } else { 1 };
    let mut axis = vec![' '; pw + 8];
    let mut t = (bmin / xstep).ceil() * xstep;
    while t <= bmax + 1e-12 {
        let lab = format!("{:.*}", xprec, t + 0.0);
        let x = xcol(t);
        let start = x.saturating_sub(lab.len() / 2);
        if axis[start..(start + lab.len()).min(axis.len())].iter().all(|c| *c == ' ') {
            for (k, ch) in lab.chars().enumerate() {
                if start + k < axis.len() {
                    axis[start + k] = ch;
                }
            }
        }
        t += xstep;
    }
    out += &format!("{}  {d}{}{r}\n", " ".repeat(lw), axis.into_iter().collect::<String>().trim_end());
    out += &format!("{}  {d}{}β (베타){r}\n", " ".repeat(lw), " ".repeat(pw.saturating_sub(8)));
    out += &format!(
        "{d}{}─{r} SML   {}◆{r} rf   {}M{r} 시장   {}●{r} 선 위(알파 +)   {}●{r} 선 아래(알파 −){}\n\n",
        col(SML_LINE),
        col(YELLOW),
        col(YELLOW),
        col(RED),
        col(BLUE),
        if shown().any(|(_, p)| !trail(p).is_empty()) {
            format!("   {d}∘⋅⋅↗ 궤적 (과거 위치 → 지금){r}")
        } else {
            String::new()
        },
    );

    // 표
    let graph = std::mem::take(&mut out);
    out += &format!(
        "{b}{}{}{}{}{}{}{}{}{}{}{r}\n",
        padr("", 3),
        padr("종목", 16),
        padr("종목코드", 10),
        padl("β", 7),
        padl("R²", 6),
        padl("실현(연)", 10),
        padl("SML기대", 10),
        padl("현재가", 12),
        padl("등락률", 9),
        padl("알파", 10)
    );
    for (i, p) in s.points.iter().enumerate() {
        let exp = s.expected_for(p);
        let alpha = s.alpha(p);
        let py = s.plot_y(p);
        let picked = Some(i) == sel;
        let c = match (alpha >= 0.0, picked) {
            (true, false) => col(RED),
            (false, false) => col(BLUE),
            (true, true) => col(SEL_RED),
            (false, true) => col(SEL_BLUE),
        };
        let name: String = p.name.chars().take(7).collect();
        let name_cell = padr(&name, 16);
        let code_cell = padr(&p.code, 10);
        let krw = is_kr(&p.code);
        let price = if p.price > 0.0 {
            let v = fmt_price(p.price, krw);
            if krw {
                v
            } else {
                format!("${v}")
            }
        } else {
            "-".to_string()
        };
        let (chg, cc) = match p.chg {
            Some(x) => (
                format!("{:+.2}%", x * 100.0),
                if x > 0.0 {
                    col(RED)
                } else if x < 0.0 {
                    col(BLUE)
                } else {
                    ""
                },
            ),
            None => ("-".to_string(), ""),
        };
        out += &format!(
            "{c}{:<3}{r}{name_cell}{code_cell}{:>7.2}{:>6.2}{:>10}{:>10}{:>12}{cc}{:>9}{r}{c}{:>10}{r}{}\n",
            marker(i),
            p.beta,
            p.r2,
            pctf(p.ret),
            pctf(exp),
            price,
            chg,
            pctf(alpha),
            if !plotted(s, p) {
                String::new()
            } else if p.short && py > yhi {
                format!(" {d}그래프 위쪽 밖{r}")
            } else if p.short && py < ylo {
                format!(" {d}그래프 아래쪽 밖{r}")
            } else {
                String::new()
            },
        );
    }
    for (code, why) in &s.skipped {
        out += &format!("{d}   {code:<10}제외: {why}{r}\n");
    }
    (graph, out)
}

#[cfg(test)]
mod tests {
    use super::super::testdata::{pt, sml_with};
    use super::*;

    #[test]
    fn renders_line_points_and_table() {
        let s = Sml {
            title: "증권시장선 · 국내".into(),
            market: "KODEX 200 069500".into(),
            rf: 0.036,
            rm: 0.12,
            rm_given: false,
            period: ("2025-12-10".into(), "2026-12-10".into()),
            days: 250,
            points: vec![
                Point {
                    code: "005930".into(),
                    name: "삼성전자".into(),
                    beta: 1.2,
                    r2: 0.6,
                    ret: 0.30,
                    mret: 0.12,
                    days: 250,
                    short: false,
                    periodic: false,
                    trail: vec![],
                    price: 55300.0,
                    chg: Some(0.0123),
                },
                Point {
                    code: "035420".into(),
                    name: "NAVER".into(),
                    beta: 0.8,
                    r2: 0.4,
                    ret: -0.05,
                    mret: 0.12,
                    days: 250,
                    short: false,
                    periodic: false,
                    trail: vec![],
                    price: 0.0,
                    chg: None,
                },
            ],
            skipped: vec![("123456".into(), "겹치는 거래일 부족".into())],
        };
        let out = render(&s, 80, 14, false);
        assert!(out.contains("SML: E(R) = 3.60% + β × (12.00% − 3.60%)"));
        assert!(out.contains('M') && out.contains('◆') && out.contains("─ SML"));
        assert!(out.contains('1') && out.contains('2'));
        // 삼성: 기대 3.6 + 1.2×8.4 = 13.68% → 알파 +16.3%
        assert!(out.contains("+13.7%") && out.contains("+16.3%"));
        // NAVER: 기대 10.32% → 알파 −15.3%
        assert!(out.contains("-15.3%"));
        // 현재가·등락률은 SML기대와 알파 사이
        let row = out.lines().find(|l| l.contains("005930")).unwrap();
        let (e, pr, ch, al) = (
            row.find("+13.7%").unwrap(),
            row.find("55,300").unwrap(),
            row.find("+1.23%").unwrap(),
            row.find("+16.3%").unwrap(),
        );
        assert!(e < pr && pr < ch && ch < al);
        let head = out.lines().find(|l| l.contains("SML기대")).unwrap();
        assert!(head.find("SML기대") < head.find("현재가") && head.find("등락률") < head.find("알파"));
        // 제목과 값의 오른쪽 끝이 맞음 (숫자 열)
        let end = |l: &str, k: &str| disp_w(&l[..l.find(k).unwrap() + k.len()]);
        for (h, v) in [
            ("β", "1.20"),
            ("R²", "0.60"),
            ("실현(연)", "+30.0%"),
            ("SML기대", "+13.7%"),
            ("현재가", "55,300"),
            ("등락률", "+1.23%"),
            ("알파", "+16.3%"),
        ] {
            assert_eq!(end(head, h), end(row, v), "{h} 열 어긋남\n{head}\n{row}");
        }
        // 종목·종목코드는 따로 열 (제목과 값의 왼쪽 끝이 맞음)
        let start = |l: &str, k: &str| disp_w(&l[..l.find(k).unwrap()]);
        assert_eq!(start(head, "종목"), start(row, "삼성전자"));
        assert_eq!(start(head, "종목코드"), start(row, "005930"));
        assert!(start(head, "종목") < start(head, "종목코드"));
        assert!(!out.contains("(005930)") && !out.contains("(035420)"));
        assert!(out.contains("제외: 겹치는 거래일 부족"));
        assert!(!out.contains('\x1b'));
        assert_eq!(marker(0), '1');
        assert_eq!(marker(9), 'A');
    }

    #[test]
    fn short_listing_uses_period_alpha_not_annualized() {
        // 16거래일 +30%, 같은 기간 시장 +2% (연율화했다면 +6,000%대)
        let ant = pt("ANT", 1.4, 0.30, 0.02, 16);
        let s = sml_with(vec![pt("NVDA", 1.9, 0.55, 0.14, 250), ant.clone()]);
        let rf_p = 1.043f64.powf(16.0 / 252.0) - 1.0;
        let exp = rf_p + 1.4 * (0.02 - rf_p);
        assert!((s.expected_for(&ant) - exp).abs() < 1e-12);
        assert!((s.alpha(&ant) - (0.30 - exp)).abs() < 1e-12); // ≈ +27.3%
                                                               // 전체 기간 종목은 기존 연율 SML 그대로
        let nv = &s.points[0];
        assert!((s.alpha(nv) - (0.55 - s.expected(1.9))).abs() < 1e-12);
        assert!((s.plot_y(nv) - 0.55).abs() < 1e-12);

        let out = render(&s, 80, 14, false);
        assert!(out.contains("+30.0%") && out.contains("+27.3%"));
        assert!(!out.contains("6000") && !out.contains("6,0"));
        assert!(!out.contains("16거래일") && !out.contains("기간(연율화 안 함)"));
        let row = out.lines().find(|l| l.contains("+30.0%")).unwrap();
        assert!(!row.trim_end().ends_with('*'), "{row}");
        assert!(!out.contains("시장보다 짧은 기간"));
        assert!(!out.contains("연율화하지 않고"));
    }

    #[test]
    fn alpha_over_100_hidden_from_graph_but_kept_in_table_without_note() {
        // 알파 +100% 넘는 종목은 그래프에 점을 그리지 않고 축 범위에서도 빠진다
        let s = sml_with(vec![pt("NVDA", 1.9, 0.55, 0.14, 250), pt("MOON", 1.2, 5.0, 0.14, 250)]);
        assert!(s.alpha(&s.points[1]) > 1.0);
        let (graph, table) = render_parts(&s, 80, 16, false, None);
        let plot: String = graph
            .lines()
            .filter(|l| l.contains('┤'))
            .map(|l| l.split('┤').nth(1).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(plot.contains('1') && !plot.contains('2'), "{plot}");
        assert!(!graph.contains("500%") && !graph.contains("400%"), "{graph}");
        let row = table.lines().find(|l| l.contains("MOON")).unwrap();
        assert!(row.contains("+500.0%") && !row.contains("숨김") && !row.contains("밖"), "{row}");
    }

    #[test]
    fn draws_dim_trail_with_arrow_into_point() {
        let mut p = pt("NVDA", 1.9, 0.55, 0.14, 250);
        p.trail = vec![(1.0, -0.10), (1.3, 0.0), (1.6, 0.15)];
        let s = sml_with(vec![p]);
        let out = render(&s, 80, 16, false);
        assert!(out.contains('∘') && out.contains('⋅'));
        assert!(out.contains('↗'), "{out}");
        assert!(out.contains("궤적 (과거 위치 → 지금)"));
        // 궤적이 없으면 범례도 없음
        let out = render(&sml_with(vec![pt("NVDA", 1.9, 0.55, 0.14, 250)]), 80, 16, false);
        assert!(!out.contains('∘') && !out.contains("궤적"));
    }

    #[test]
    fn security_market_line_is_unbroken_red() {
        // 점·궤적이 없는 열에는 모두 빨간 실선이 한 칸 이상 있다
        let s = sml_with(vec![pt("NVDA", 1.9, 0.55, 0.14, 250)]);
        let (graph, _) = render_parts(&s, 80, 16, true, None);
        // 머리의 식은 빨간 볼드, 뒤의 설명은 흐리게
        assert!(graph.contains("\x1b[1;31mSML: E(R) = 4.30% + β × (14.00% − 4.30%)\x1b[0m   \x1b[2mrf"), "{graph}");
        let mut cols = std::collections::BTreeSet::new();
        for row in graph.lines().filter_map(|l| l.split_once('┤').map(|x| x.1)) {
            let (mut x, mut red) = (0, false);
            let mut it = row.strip_prefix("\x1b[0m").unwrap().chars();
            while let Some(ch) = it.next() {
                if ch == '\x1b' {
                    let code: String = it.by_ref().take_while(|c| *c != 'm').collect();
                    red = code == "[0;31";
                    continue;
                }
                if red {
                    assert!("─│╭╮╰╯".contains(ch), "{graph}");
                    cols.insert(x);
                }
                x += 1;
            }
        }
        // 폭 전체에서 ◆(rf)와 M(시장) 두 칸만 빠진다
        let (first, last) = (*cols.first().unwrap(), *cols.last().unwrap());
        assert!(first <= 1 && last - first >= 70, "{graph}");
        assert!((first..=last).filter(|x| !cols.contains(x)).count() <= 1, "{graph}");
    }

    #[test]
    fn selected_stock_has_ring_and_bold_yellow_trail() {
        let mut a = pt("NVDA", 1.9, 0.55, 0.14, 250);
        a.trail = vec![(1.0, -0.10), (1.3, 0.0), (1.6, 0.15)];
        let mut b = pt("AAPL", 0.8, 0.05, 0.14, 250);
        b.trail = vec![(0.5, 0.05), (0.6, 0.0)];
        let s = sml_with(vec![a, b]);
        let (graph, table) = render_parts(&s, 80, 16, true, Some(0));
        // 기호는 원문자가 아닌 원래 글자(굵게), 둘레에 둥근 테두리
        assert!(graph.contains("\x1b[1;31m1") || graph.contains("\x1b[1;34m1"), "{graph}");
        assert!(!graph.contains('①') && graph.contains('2'));
        let (plain, _) = render_parts(&s, 80, 16, false, Some(0));
        let rows: Vec<&str> = plain.lines().collect();
        let r = rows.iter().position(|l| l.contains('╭')).unwrap() + 1;
        assert!(rows[r - 1].contains("╭───╮"), "{plain}");
        assert!(rows[r].contains('1') && rows[r].matches('│').count() >= 2, "{plain}");
        assert!(rows[r + 1].contains("╭─╯──╯"), "{plain}"); // 궤적이 들어오는 모서리는 궤적이 보임
        let lines = graph.split("β (베타)").next().unwrap(); // 범례 제외
        assert!(lines.contains("\x1b[1;33m╯") && lines.contains("\x1b[1;33m↗"), "선택한 궤적은 굵은 노란 실선");
        assert!(!lines.contains("\x1b[1;33m∘") && !lines.contains("\x1b[1;33m⋅"));
        assert!(lines.contains("\x1b[2m∘") && lines.contains("\x1b[2m⋅"), "다른 종목 궤적은 흐린 점선 그대로");
        assert!(table
            .lines()
            .any(|l| l.contains("NVDA") && (l.starts_with("\x1b[1;31m1") || l.starts_with("\x1b[1;34m1"))));
        // 선택 없으면 원·굵은 노랑 없음
        let (graph, _) = render_parts(&s, 80, 16, true, None);
        assert!(!graph.contains("\x1b[1;33m"));
    }
}

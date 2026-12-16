//! SML 그래프와 표 렌더링.

use std::collections::HashMap;

use crate::{chart::fmt_price, quotes};
use toss_ticker::is_kr;

use super::{Sml, MIN_ANNUALIZE_DAYS};

// ───────────────────────── 그리기 ─────────────────────────

const RED: &str = "\x1b[31m"; // 한국식: 위(초과 성과) 빨강
const BLUE: &str = "\x1b[34m"; // 아래 파랑
const YELLOW: &str = "\x1b[33m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RST: &str = "\x1b[0m";

/// 점 기호: 1~9, 그다음 A~Z(시장 표시 M 제외), a~z
pub fn marker(i: usize) -> char {
    const S: &[u8] = b"123456789ABCDEFGHIJKLNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    S.get(i).map(|&b| b as char).unwrap_or('+')
}

fn pctf(x: f64) -> String {
    format!("{:+.1}%", x * 100.0)
}

fn nice_step(range: f64, ticks: usize) -> f64 {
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
fn padr(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(disp_w(s))))
}

/// 오른쪽 정렬, 표시 폭 w까지 공백
fn padl(s: &str, w: usize) -> String {
    format!("{}{s}", " ".repeat(w.saturating_sub(disp_w(s))))
}

/// 두 칸 사이를 잇는 칸들 (브레젠험, 양 끝 포함)
pub(super) fn line_cells(a: (usize, usize), b: (usize, usize)) -> Vec<(usize, usize)> {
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

/// SML 그래프 + 표. width·height는 그래프 영역(축 라벨 포함) 크기
#[cfg(test)]
pub fn render(s: &Sml, width: usize, height: usize, color: bool) -> String {
    let (graph, table, _) = render_parts(s, width, height, color);
    graph + &table
}

/// (그래프·범례, 종목 표, 그래프 x축(β축) 오른쪽 끝의 표시 폭).
/// 표는 머리줄 1줄 + 종목마다 1줄 + 제외 종목마다 1줄 + 각주
pub fn render_parts(s: &Sml, width: usize, height: usize, color: bool) -> (String, String, usize) {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let col = |c: &'static str| if color { c } else { "" };
    let mut out = String::new();

    out +=
        &format!("{b}{}{r}  {d}{} ~ {} · {}거래일 · 시장 {}{r}\n", s.title, s.period.0, s.period.1, s.days, s.market);
    out += &format!(
        "SML: E(R) = {:.2}% + β × ({:.2}% − {:.2}%)   {d}rf 무위험수익률, Rm 시장수익률{}{r}\n\n",
        s.rf * 100.0,
        s.rm * 100.0,
        s.rf * 100.0,
        if s.rm_given { " (직접 지정)" } else { " (기간 실현, 연율화)" },
    );

    // 범위
    let betas = || s.points.iter().flat_map(|p| std::iter::once(p.beta).chain(p.trail.iter().map(|t| t.0)));
    let bmax = betas().fold(1.5_f64, f64::max) * 1.08;
    let bmin = betas().fold(0.0_f64, f64::min);
    let bmin = if bmin < 0.0 { bmin * 1.08 } else { 0.0 };
    // 짧은 종목은 기간 알파로 놓으므로 극단값이 거의 없지만, 그래도 전체 기간 종목이 있으면 그 범위로 축을 잡고
    // 벗어난 점은 위/아래 끝에 붙여 그린다 (표에는 실제 값)
    let full = s.points.iter().any(|p| !p.short);
    let mut ys: Vec<f64> = s
        .points
        .iter()
        .filter(|p| !full || !p.short)
        .flat_map(|p| std::iter::once(s.plot_y(p)).chain(p.trail.iter().map(|&(b, a)| s.expected(b) + a)))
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

    // SML: 열마다 기대수익률 위치에 점선
    #[allow(clippy::needless_range_loop)] // x는 열 위치 계산에도 쓰여서 인덱스 루프가 더 읽기 쉬움
    for x in 0..pw {
        let bv = bmin + (bmax - bmin) * x as f64 / (pw - 1) as f64;
        let y = s.expected(bv);
        if y >= ylo && y <= yhi {
            grid[yrow(y)][x] = ('·', YELLOW);
        }
    }
    // rf(β=0), 시장(β=1)
    if bmin <= 0.0 {
        grid[yrow(s.rf)][xcol(0.0)] = ('◆', YELLOW);
    }
    grid[yrow(s.rm)][xcol(1.0)] = ('M', YELLOW);

    // 궤적: 과거 위치를 흐린 점선으로 잇고, 지금 위치 바로 앞 칸에 진행 방향 화살표
    for p in &s.points {
        if p.trail.is_empty() {
            continue;
        }
        let mut cells: Vec<(usize, usize)> = p.trail.iter().map(|&(b, a)| (xcol(b), yrow(s.expected(b) + a))).collect();
        cells.push((xcol(p.beta), yrow(s.plot_y(p))));
        let free = |ch: char| matches!(ch, ' ' | '┈' | '┊' | '·');
        let mut path: Vec<(usize, usize)> = Vec::new();
        for w in cells.windows(2) {
            for c in line_cells(w[0], w[1]) {
                if path.last() != Some(&c) {
                    path.push(c);
                }
            }
        }
        let cur = *cells.last().expect("지금 위치");
        for &(x, y) in &path {
            if (x, y) != cur && free(grid[y][x].0) && grid[y][x].1 != YELLOW {
                grid[y][x] = ('⋅', DIM);
            }
        }
        for &(x, y) in &cells[..cells.len() - 1] {
            if (x, y) != cur && (free(grid[y][x].0) || grid[y][x].0 == '⋅') {
                grid[y][x] = ('∘', DIM);
            }
        }
        // 화살표: 경로에서 지금 위치 바로 앞 칸. 방향은 직전 위치 → 지금 (칸 하나 차이보다 덜 들쭉날쭉)
        let prev = cells.iter().rev().find(|&&c| c != cur).copied();
        if let (Some(&(ax, ay)), Some(pv)) = (path.iter().rev().find(|&&c| c != cur), prev) {
            let (dx, dy) = (cur.0 as isize - pv.0 as isize, cur.1 as isize - pv.1 as isize);
            // 거의 수평/수직이면 대각선 대신 곧은 화살표
            let (dx, dy) = if dy.abs() * 3 < dx.abs() {
                (dx, 0)
            } else if dx.abs() * 3 < dy.abs() {
                (0, dy)
            } else {
                (dx, dy)
            };
            if free(grid[ay][ax].0) || grid[ay][ax].0 == '⋅' || grid[ay][ax].0 == '∘' {
                grid[ay][ax] = (arrow(dx, dy), DIM);
            }
        }
    }

    // 종목 점 (겹치면 옆 칸으로)
    for (i, p) in s.points.iter().enumerate() {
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
        grid[y][x] = (marker(i), if above { RED } else { BLUE });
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
        "{d}{}·{r} SML   {}◆{r} rf   {}M{r} 시장   {}●{r} 선 위(알파 +)   {}●{r} 선 아래(알파 −){}\n\n",
        col(YELLOW),
        col(YELLOW),
        col(YELLOW),
        col(RED),
        col(BLUE),
        if s.points.iter().any(|p| !p.trail.is_empty()) {
            format!("   {d}∘⋅⋅↗ 궤적 (과거 위치 → 지금){r}")
        } else {
            String::new()
        },
    );

    // 표
    let graph = std::mem::take(&mut out);
    out += &format!(
        "{b}{}{}{}{}{}{}{}{}{}{r}\n",
        padr("", 3),
        padr("종목 (종목코드)", 24),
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
        let c = if alpha >= 0.0 { col(RED) } else { col(BLUE) };
        let name: String = p.name.chars().take(7).collect();
        let name_cell = padr(&if name.is_empty() { p.code.clone() } else { format!("{name} ({})", p.code) }, 24);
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
            "{c}{:<3}{r}{name_cell}{:>7.2}{:>6.2}{:>10}{:>10}{:>12}{cc}{:>9}{r}{c}{:>10}{r}{}\n",
            marker(i),
            p.beta,
            p.r2,
            pctf(p.ret),
            pctf(exp),
            price,
            chg,
            pctf(alpha),
            if p.short {
                let unit = if p.periodic { " 기간(연율화 안 함)" } else { "" };
                let off = if py > yhi {
                    " · 그래프 위쪽 밖"
                } else if py < ylo {
                    " · 그래프 아래쪽 밖"
                } else {
                    ""
                };
                format!(" {d}*{}거래일{unit}{off}{r}", p.days)
            } else {
                String::new()
            },
        );
    }
    for (code, why) in &s.skipped {
        out += &format!("{d}   {code:<10}제외: {why}{r}\n");
    }
    if s.points.iter().any(|p| p.short) {
        out += &format!(
            "{d}* 시장보다 짧은 기간(상장 후 등): SML기대·알파는 그 종목의 기간에 맞춘 시장수익률로 계산. β는 표본이 적어 불안정{r}\n"
        );
    }
    if s.points.iter().any(|p| p.periodic) {
        out += &format!(
            "{d}  {MIN_ANNUALIZE_DAYS}거래일 미만은 연율화하지 않고 그 기간의 수익률·알파를 그대로 표시 (그래프에선 SML에서 기간 알파만큼 떨어진 곳){r}\n"
        );
    }
    (graph, out, lw + 2 + pw)
}

//! `toss-ticker frontier <종목...>`: 효율적 투자선(efficient frontier) 그래프와 비중 표
//!
//! `cov`와 같은 일간 수익률(공통 거래일)에서 평균과 공분산을 구해 연율화(×252)하고, 공매도 없이(비중 0 이상, 합 100%)
//! 같은 위험에서 수익률이 가장 높은 조합들을 잇는다. 임계선 알고리즘(critical line algorithm)으로 꺾이는 점을
//! 모두 구하므로 무작위 표본이나 격자 탐색과 달리 선이 정확하다. 수익률·변동성의 단위는 모두 연 %.

use std::collections::HashMap;

use toss_ticker::book_box;
use toss_ticker::sml::render::{line_cells, marker, nice_step, padl, padr};

use crate::covcorl::{clip, covariance};

pub const USAGE: &str = "\
사용법: toss-ticker frontier [기간] <종목1> <종목2> [종목...]
        toss-ticker frontier [--kr|--us] [기간] --top N   시가총액 상위 N종목으로

  효율적 투자선(efficient frontier)을 그립니다. 가로축은 변동성(위험), 세로축은 수익률입니다.
    ─  효율적 투자선: 종목 비중을 바꿔 만들 수 있는 조합 중 같은 위험에서 수익률이 가장 높은 것들
    ▲  최소위험 조합 (변동성이 가장 작은 비중)
    ★  최대샤프 조합 (위험 1만큼 늘릴 때 얻는 초과수익이 가장 큰 비중)
    ◇  동일비중 조합 (모든 종목을 똑같이 나눠 담음)
    ◆  무위험수익률 rf. ★까지 이은 점선이 자본시장선
  아래 표에 종목별 수익률·변동성·샤프와 최소위험·최대샤프 조합의 비중이 나옵니다.

  옵션:
    기간, -n N     최근 N거래일 (10~1000, 기본 250). 여러 개 적으면 기간마다 하나씩 그립니다
    --top N        시가총액 상위 N종목 (2~100, 네이버 증권 순위). --kr 국내(기본), --us 미국
    --rf PCT       무위험수익률 (연 %, 기본 국내 3.6 국고채 3년, 해외 종목만이면 4.3 미 국채 3개월)
    -H, --height N 그래프 높이(줄) (기본: 터미널 높이에 맞춤)

  계산:
    수익률 = 일간 수익률 평균 × 252, 변동성 = 일간 표준편차 × √252, 샤프 = (수익률 − rf) ÷ 변동성
    공매도·대출은 없습니다 (비중 0% 이상, 합계 100%). 매매 비용·세금·배당·환율은 넣지 않습니다.
    모두 지난 기간의 실적이라, 그 기간에 많이 오른 종목에 비중이 쏠립니다. 앞으로의 수익률 예측이 아닙니다.

  예: toss-ticker frontier 005930, 000660, 035420
      toss-ticker frontier NVDA AAPL KO JNJ -n 500
      toss-ticker frontier --us --top 20
      toss-ticker frontier --kr 120 --top 20";

/// 이보다 짧은 기간은 연율화한 수익률이 크게 부풀려질 수 있어 표 아래에 알린다 (약 3개월, `sml`과 같은 기준)
const SHORT_DAYS: usize = 60;
const TRADING_DAYS: f64 = 252.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Params {
    /// 무위험수익률 (연 %). None이면 종목의 시장에 맞춘 기본값
    pub rf: Option<f64>,
    pub height: Option<usize>,
}

// ───────────────────────── 계산 ─────────────────────────

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// 비중과 그 조합의 연 수익률·변동성(%)
#[derive(Clone, Debug)]
struct Port {
    w: Vec<f64>,
    ret: f64,
    vol: f64,
}

impl Port {
    fn new(w: Vec<f64>, mu: &[f64], cov: &[Vec<f64>]) -> Port {
        let var: f64 = w.iter().zip(cov).map(|(x, row)| x * dot(row, &w)).sum();
        Port { ret: dot(&w, mu), vol: var.max(0.0).sqrt(), w }
    }

    fn sharpe(&self, rf: f64) -> f64 {
        sharpe(self.ret, self.vol, rf)
    }
}

fn sharpe(ret: f64, vol: f64, rf: f64) -> f64 {
    if vol > 0.0 {
        (ret - rf) / vol
    } else {
        0.0
    }
}

/// 연립방정식 a·x = b를 여러 우변에 대해 푼다 (부분 피벗 가우스 소거). 특이행렬이면 None
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<[f64; 2]>) -> Option<Vec<[f64; 2]>> {
    let n = a.len();
    for k in 0..n {
        let p = (k..n).max_by(|&i, &j| a[i][k].abs().total_cmp(&a[j][k].abs()))?;
        if a[p][k].abs() < 1e-12 {
            return None;
        }
        a.swap(k, p);
        b.swap(k, p);
        let (top, rest) = a.split_at_mut(k + 1);
        let (pivot, bk) = (&top[k], b[k]);
        for (i, row) in rest.iter_mut().enumerate() {
            let f = row[k] / pivot[k];
            if f != 0.0 {
                row[k..].iter_mut().zip(&pivot[k..]).for_each(|(x, y)| *x -= f * y);
                let bi = &mut b[k + 1 + i];
                *bi = [bi[0] - f * bk[0], bi[1] - f * bk[1]];
            }
        }
    }
    for k in (0..n).rev() {
        let mut x = b[k];
        for j in k + 1..n {
            x = [x[0] - a[k][j] * b[j][0], x[1] - a[k][j] * b[j][1]];
        }
        b[k] = x.map(|v| v / a[k][k]);
    }
    Some(b)
}

/// 효율적 투자선의 꺾이는 점들 (수익률이 가장 높은 조합 → 최소위험 조합). 점 사이의 비중은 직선으로 변한다.
///
/// ½wᵀΣw − λμᵀw 를 합 1, w ≥ 0에서 최소화하는 해를 λ = ∞ → 0으로 따라간다. 비중이 있는 종목(free)이 정해지면
/// w와 나머지 종목의 기울기가 λ의 일차식이라, 비중이 0이 되거나 기울기가 0이 되는 다음 λ를 바로 구할 수 있다.
fn corners(mu: &[f64], cov: &[Vec<f64>]) -> Vec<Port> {
    let n = mu.len();
    // 종목이 기간보다 많거나 똑같이 움직이는 종목이 있어도 풀리도록 대각선을 아주 조금 키운다
    let ridge = 1e-7 * (0..n).map(|i| cov[i][i]).sum::<f64>() / n as f64 + 1e-9;
    let sig = |i: usize, j: usize| cov[i][j] + if i == j { ridge } else { 0.0 };
    let Some(first) = (0..n).max_by(|&i, &j| mu[i].total_cmp(&mu[j]).then(cov[j][j].total_cmp(&cov[i][i]))) else {
        return Vec::new();
    };
    let mut free = vec![first];
    let mut lambda = f64::INFINITY;
    let unit = (0..n).map(|i| if i == first { 1.0 } else { 0.0 }).collect();
    let mut out = vec![Port::new(unit, mu, cov)];
    // 정상이면 몇십 번 안에 끝난다. 반올림 오차로 같은 자리를 맴돌 때를 위한 한도
    for _ in 0..20 * n + 20 {
        // Σ_F w − ν = λ μ_F, Σw = 1  →  w = a + λb, ν = νa + λνb
        let m = free.len();
        let mut a: Vec<Vec<f64>> =
            free.iter().map(|&i| free.iter().map(|&j| sig(i, j)).chain(std::iter::once(-1.0)).collect()).collect();
        a.push((0..=m).map(|k| if k < m { 1.0 } else { 0.0 }).collect());
        let rhs = free.iter().map(|&i| [0.0, mu[i]]).chain(std::iter::once([1.0, 0.0])).collect();
        let Some(x) = solve(a, rhs) else { break };
        let nu = x[m];
        // 다음 사건: λ를 줄일 때 값이 줄어드는 것(λ 계수 > 0)만 0에 닿는다
        let mut next: Option<(f64, usize)> = None;
        let mut event = |c: [f64; 2], i: usize| {
            if c[1] > 1e-12 {
                let at = (-c[0] / c[1]).min(lambda);
                if at > 0.0 && next.is_none_or(|(l, _)| at > l) {
                    next = Some((at, i));
                }
            }
        };
        for (i, &mu_i) in mu.iter().enumerate() {
            if let Some(k) = free.iter().position(|&f| f == i) {
                if m > 1 {
                    event(x[k], i);
                }
            } else {
                let g = |c: usize| free.iter().zip(&x).map(|(&j, w)| sig(i, j) * w[c]).sum::<f64>() - nu[c];
                event([g(0), g(1) - mu_i], i);
            }
        }
        let at = next.map_or(0.0, |(l, _)| l);
        let mut w = vec![0.0; n];
        for (&i, c) in free.iter().zip(&x) {
            w[i] = (c[0] + at * c[1]).max(0.0);
        }
        let sum: f64 = w.iter().sum();
        w.iter_mut().for_each(|v| *v /= sum);
        out.push(Port::new(w, mu, cov));
        let Some((l, i)) = next else { break };
        lambda = l;
        match free.iter().position(|&f| f == i) {
            Some(k) => {
                free.remove(k);
            }
            None => free.push(i),
        }
    }
    out
}

/// 꺾이는 점 p, q 사이를 t만큼 (0 = p, 1 = q)
fn between(p: &Port, q: &Port, t: f64, mu: &[f64], cov: &[Vec<f64>]) -> Port {
    Port::new(p.w.iter().zip(&q.w).map(|(a, b)| a + t * (b - a)).collect(), mu, cov)
}

/// 샤프가 가장 큰 조합. 어떤 조합도 rf보다 나은 수익률을 내지 못했으면 None
fn max_sharpe(cs: &[Port], rf: f64, mu: &[f64], cov: &[Vec<f64>]) -> Option<Port> {
    if cs.first()?.ret <= rf {
        return None;
    }
    // 샤프는 투자선을 따라 한 번만 올랐다 내려가므로, 가장 큰 꺾이는 점의 양옆 구간만 좁혀 가면 된다
    let k = (0..cs.len()).max_by(|&i, &j| cs[i].sharpe(rf).total_cmp(&cs[j].sharpe(rf)))?;
    let mut best = cs[k].clone();
    for s in k.saturating_sub(1)..(k + 1).min(cs.len() - 1) {
        let at = |t: f64| between(&cs[s], &cs[s + 1], t, mu, cov);
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..60 {
            let (a, b) = (lo + (hi - lo) / 3.0, hi - (hi - lo) / 3.0);
            if at(a).sharpe(rf) < at(b).sharpe(rf) {
                lo = a;
            } else {
                hi = b;
            }
        }
        let p = at((lo + hi) / 2.0);
        if p.sharpe(rf) > best.sharpe(rf) {
            best = p;
        }
    }
    Some(best)
}

// ───────────────────────── 그리기 ─────────────────────────

const RED: &str = "\x1b[31m";
const BLUE: &str = "\x1b[34m";
const GREEN: &str = "\x1b[1;32m";
const YELLOW: &str = "\x1b[1;33m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RST: &str = "\x1b[0m";

/// 점자 문자의 점 비트 [세로 0~3][가로 0~1]
const DOT: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

const NAME_W: usize = 19;
const CODE_W: usize = 8;
const NUM_W: usize = 10;

/// 종목별 일간 수익률(%) → 그래프와 표
pub fn render(
    codes: &[&str],
    names: &HashMap<String, String>,
    series: &[Vec<f64>],
    rf: f64,
    width: usize,
    height: Option<usize>,
    color: bool,
) -> String {
    let n = codes.len();
    let mu: Vec<f64> = series.iter().map(|r| r.iter().sum::<f64>() / r.len() as f64 * TRADING_DAYS).collect();
    let cov: Vec<Vec<f64>> =
        covariance(series).into_iter().map(|r| r.into_iter().map(|v| v * TRADING_DAYS).collect()).collect();
    let vol: Vec<f64> = (0..n).map(|i| cov[i][i].sqrt()).collect();
    let cs = corners(&mu, &cov);
    let min = cs.last().expect("종목이 하나 이상").clone();
    let best = max_sharpe(&cs, rf, &mu, &cov);
    let equal = Port::new(vec![1.0 / n as f64; n], &mu, &cov);

    let col = |c: &'static str| if color { c } else { "" };
    let (b, d, r) = (col(BOLD), col(DIM), col(RST));

    // 축: 가로는 0부터(rf가 0에 놓임), 세로는 모든 종목이 들어가게
    let xmax = vol.iter().copied().fold(0.0_f64, f64::max).max(1.0) * 1.05;
    let (lo, hi) = mu.iter().fold((rf.min(0.0), rf.max(0.0)), |(a, z), &y| (a.min(y), z.max(y)));
    let pad = ((hi - lo) * 0.05).max(1.0);
    let (ylo, yhi) = (lo - pad, hi + pad);
    // 그래프 밖의 줄: 제목, 축 3줄, 범례, 빈 줄, 표 머리, 종목들, 조합 3줄, 각주
    let ph = height.unwrap_or_else(|| book_box::term_size().1.saturating_sub(n + 12).clamp(16, 32));
    let step = nice_step(yhi - ylo, (ph / 3).max(2));
    let ticks = |from: f64, to: f64, step: f64| {
        let first = (from / step).ceil() as i64;
        (first..).map(move |k| k as f64 * step).take_while(move |t| *t <= to)
    };
    let label = |v: f64, step: f64| format!("{v:.*}%", if step < 1.0 { 1 } else { 0 });
    let lw = ticks(ylo, yhi, step).map(|y| label(y, step).len()).max().unwrap_or(4);
    let pw = width.min(120).saturating_sub(lw + 2).max(30);
    let scale = |t: f64, cells: usize| (t * (cells - 1) as f64).round().clamp(0.0, (cells - 1) as f64) as usize;
    let at = |vol: f64, ret: f64| (scale(vol / xmax, pw), scale((yhi - ret) / (yhi - ylo), ph));

    let mut grid: Vec<Vec<(char, &'static str)>> = vec![vec![(' ', ""); pw]; ph];
    grid[at(0.0, 0.0).1].fill(('┈', DIM));
    // 자본시장선: rf → 최대샤프 조합
    if let Some(p) = &best {
        for (i, (x, y)) in line_cells(at(0.0, rf), at(p.vol, p.ret)).into_iter().enumerate() {
            if i % 2 == 0 {
                grid[y][x] = ('·', YELLOW);
            }
        }
    }
    // 투자선: 꺾이는 점 사이도 (변동성, 수익률) 평면에서는 곡선이라 잘게 나눠 잇는다.
    // 글자 칸 단위로는 계단이 지므로 한 칸을 가로 2 × 세로 4로 나누는 점자 문자로 그린다
    let fine = |p: &Port| {
        // 칸 가운데를 기준으로 맞춰야 표시(★ ▲)와 종목 기호를 지난다
        let sub = |t: f64, cells: usize, k: usize| (t * (cells - 1) as f64 + 0.5) * k as f64;
        // 세로는 두 점 두께의 윗점 (두 점의 가운데가 값에 오게)
        let y = (sub((yhi - p.ret) / (yhi - ylo), ph, 4).round() as usize).clamp(1, ph * 4 - 1) - 1;
        ((sub(p.vol / xmax, pw, 2) as usize).min(pw * 2 - 1), y)
    };
    let mut path = vec![fine(&cs[0])];
    for w in cs.windows(2) {
        for k in 1..=40 {
            let from = path[path.len() - 1];
            path.extend(line_cells(from, fine(&between(&w[0], &w[1], k as f64 / 40.0, &mu, &cov))).into_iter().skip(1));
        }
    }
    let mut dots: HashMap<(usize, usize), u8> = HashMap::new();
    for (x, y) in path {
        // 두 점 두께로 그려 점선이 아니라 실선으로 보이게
        for y in [y, y + 1] {
            *dots.entry((x / 2, y / 4)).or_default() |= DOT[y % 4][x % 2];
        }
    }
    for ((x, y), bits) in dots {
        grid[y][x] = (char::from_u32(0x2800 + bits as u32).unwrap_or(' '), GREEN);
    }
    // 조합 표시를 먼저 놓고, 종목 기호는 겹치면 옆 칸으로 비킨다
    let mut taken: Vec<(usize, usize)> = Vec::new();
    let marks = [Some((0.0, rf, '◆')), Some((equal.vol, equal.ret, '◇')), Some((min.vol, min.ret, '▲'))];
    for (v, y, ch) in marks.into_iter().chain([best.as_ref().map(|p| (p.vol, p.ret, '★'))]).flatten() {
        let c = at(v, y);
        grid[c.1][c.0] = (ch, YELLOW);
        taken.push(c);
    }
    for i in 0..n {
        let (x, y) = at(vol[i], mu[i]);
        let free = [0isize, 1, -1, 2, -2, 3, -3]
            .iter()
            .filter_map(|dx| x.checked_add_signed(*dx))
            .find(|&x| x < pw && !taken.contains(&(x, y)));
        let x = free.unwrap_or(x);
        grid[y][x] = (marker(i), if mu[i] < 0.0 { BLUE } else { RED });
        taken.push((x, y));
    }

    let mut out = String::new();
    let ylabels: HashMap<usize, String> = ticks(ylo, yhi, step).map(|y| (at(0.0, y).1, label(y, step))).collect();
    out += &format!("{d}연 수익률{r}\n");
    for (y, row) in grid.iter().enumerate() {
        let mut line = format!("{d}{} ┤{r}", padl(ylabels.get(&y).map_or("", |s| s), lw));
        for &(ch, c) in row {
            if color && !c.is_empty() {
                line += &format!("{c}{ch}{RST}");
            } else {
                line.push(ch);
            }
        }
        out += line.trim_end();
        out.push('\n');
    }
    out += &format!("{d}{} └{}{r}\n", " ".repeat(lw), "─".repeat(pw));
    let xstep = nice_step(xmax, (pw / 10).max(2));
    let mut axis = String::new();
    for x in ticks(0.0, xmax, xstep) {
        let lab = label(x, xstep);
        let start = at(x, 0.0).0.saturating_sub(lab.len() / 2);
        if axis.is_empty() || start > axis.len() {
            axis = format!("{axis:<start$}{lab}");
        }
    }
    out += &format!("{d}{}  {axis}{r}\n{d}{}{r}\n", " ".repeat(lw), padl("연 변동성(위험)", lw + 2 + pw));
    let (g, y) = (col(GREEN), col(YELLOW));
    out += &format!(
        "{g}─{r} 효율적 투자선   {y}★{r} 최대샤프   {y}▲{r} 최소위험   {y}◇{r} 동일비중   {y}◆{r} rf {rf:.1}%   {y}·{r} 자본시장선   {}●{r}/{}●{r} 종목 (수익률 +/−)\n\n",
        col(RED),
        col(BLUE),
    );

    // 표
    let head: String = ["수익률", "변동성", "샤프", "★ 비중", "▲ 비중"].iter().map(|h| padl(h, NUM_W)).collect();
    out += &format!("{b}   {}{}{head}{r}\n", padr("종목", NAME_W), padr("코드", CODE_W));
    // 한국식: 0 이상 빨강, 음수 파랑
    let signed = |text: String, v: f64| format!("{}{}{r}", col(if v < 0.0 { BLUE } else { RED }), padl(&text, NUM_W));
    let nums = |ret: f64, vol: f64| {
        let s = sharpe(ret, vol, rf);
        signed(format!("{ret:+.1}%"), ret) + &padl(&format!("{vol:.1}%"), NUM_W) + &signed(format!("{s:.2}"), s)
    };
    let weight = |p: Option<&Port>, i: usize| match p.map(|p| p.w[i] * 100.0) {
        Some(w) if w >= 0.05 => padl(&format!("{w:.1}%"), NUM_W),
        _ => format!("{d}{}{r}", padl("-", NUM_W)),
    };
    for (i, code) in codes.iter().enumerate() {
        let name = clip(names.get(*code).map_or("", |s| s.trim()), NAME_W - 1);
        out += &format!(
            "{}  {}{}{}{}{}\n",
            marker(i),
            padr(&name, NAME_W),
            padr(code, CODE_W),
            nums(mu[i], vol[i]),
            weight(best.as_ref(), i),
            weight(Some(&min), i),
        );
    }
    for (ch, name, p) in [
        ('★', "최대샤프 조합", best.as_ref()),
        ('▲', "최소위험 조합", Some(&min)),
        ('◇', "동일비중 조합", Some(&equal)),
    ] {
        if let Some(p) = p {
            out += &format!("{y}{ch}{r}  {b}{}{r}{}\n", padr(name, NAME_W + CODE_W), nums(p.ret, p.vol));
        }
    }
    if best.is_none() {
        out += &format!("{d}rf {rf:.1}%보다 수익률이 높은 종목이 없어 최대샤프 조합은 그리지 않습니다{r}\n");
    }
    let days = series[0].len();
    if days < SHORT_DAYS {
        out += &format!(
            "{d}{days}거래일의 움직임을 1년치로 늘린 값이라 수익률·샤프가 실제보다 크게 보일 수 있습니다. 비중도 기간에 따라 크게 바뀝니다{r}\n"
        );
    }
    out += &format!(
        "{d}지난 기간 실적으로 계산한 값이며 앞으로의 수익률 예측이 아닙니다. 공매도 없음, 비용·배당·환율 미포함{r}\n"
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tol: f64) {
        assert!((a - b).abs() < tol, "{a} != {b}");
    }

    /// 상관 없는 두 종목: 최소위험 비중은 분산에 반비례, 최대샤프 비중은 초과수익÷분산에 비례
    #[test]
    fn two_uncorrelated_assets() {
        let (mu, cov) = ([10.0, 20.0], vec![vec![100.0, 0.0], vec![0.0, 400.0]]);
        let cs = corners(&mu, &cov);
        close(cs[0].w[1], 1.0, 1e-9);
        let min = cs.last().unwrap();
        close(min.w[0], 0.8, 1e-5);
        close(min.vol, 80f64.sqrt(), 1e-5);
        // (10−2)/100 : (20−2)/400 = 0.08 : 0.045
        close(max_sharpe(&cs, 2.0, &mu, &cov).unwrap().w[0], 0.08 / 0.125, 1e-4);
        assert!(max_sharpe(&cs, 25.0, &mu, &cov).is_none());
    }

    /// 수익률이 낮고 다른 종목과 함께 크게 움직이는 종목은 비중 0에서 멈춘다 (공매도 없음)
    #[test]
    fn weights_stay_non_negative() {
        let (mu, cov) = ([5.0, 10.0], vec![vec![900.0, 270.0], vec![270.0, 100.0]]);
        let cs = corners(&mu, &cov);
        assert!(cs.iter().all(|p| p.w[0].abs() < 1e-9 && (p.w[1] - 1.0).abs() < 1e-9));
    }

    /// 재현되는 의사 난수 수익률 (선형 합동)
    fn noise(n: usize, days: usize) -> Vec<Vec<f64>> {
        let mut x = 12345u64;
        let mut next = || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as f64 / (1u64 << 31) as f64 - 0.5
        };
        let market: Vec<f64> = (0..days).map(|_| next() * 2.0).collect();
        (0..n).map(|i| market.iter().map(|m| m + next() * (2.0 + i as f64 * 0.3) + i as f64 * 0.01).collect()).collect()
    }

    /// 투자선의 모든 꺾이는 점이 최적 조건(KKT)을 만족하고, 수익률·위험이 함께 줄어든다
    #[test]
    fn corners_are_optimal() {
        // 뒤의 경우는 종목이 기간보다 많아 공분산 행렬이 특이행렬
        for (n, days) in [(12, 250), (40, 30)] {
            let series = noise(n, days);
            let mu: Vec<f64> = series.iter().map(|r| r.iter().sum::<f64>() / days as f64 * 252.0).collect();
            let cov: Vec<Vec<f64>> =
                covariance(&series).iter().map(|r| r.iter().map(|v| v * 252.0).collect()).collect();
            let cs = corners(&mu, &cov);
            assert!(cs.len() > 3 && cs.len() < 20 * n, "{}", cs.len());
            for w in cs.windows(2) {
                assert!(w[1].ret <= w[0].ret + 1e-6 && w[1].vol <= w[0].vol + 1e-6);
            }
            for p in &cs {
                close(p.w.iter().sum::<f64>(), 1.0, 1e-9);
                assert!(p.w.iter().all(|&v| v >= 0.0));
            }
            // 최소위험 조합: 어느 종목으로 조금 옮겨도 분산이 줄지 않는다 (Σw)_i ≥ wᵀΣw
            let min = cs.last().unwrap();
            for row in &cov {
                assert!(dot(row, &min.w) >= min.vol * min.vol - 0.05);
            }
            // 최대샤프 조합: 초과수익 ≤ 베타 × 조합의 초과수익
            let best = max_sharpe(&cs, 1.0, &mu, &cov).unwrap();
            for (row, m) in cov.iter().zip(&mu) {
                let beta = dot(row, &best.w) / (best.vol * best.vol);
                assert!(m - 1.0 <= beta * (best.ret - 1.0) + 0.05 * best.ret.abs().max(1.0));
            }
        }
    }

    #[test]
    fn renders_chart_and_weights() {
        let codes = ["AAA", "BBB", "CCC"];
        let names = HashMap::from([("AAA".to_string(), "가나다".to_string())]);
        let s = render(&codes, &names, &noise(3, 60), 3.6, 80, Some(16), false);
        for want in ["★", "▲", "◇", "◆", "연 변동성", "가나다", "최대샤프 조합"] {
            assert!(s.contains(want), "{want}\n{s}");
        }
        assert!(!s.contains('\x1b'));
        // 투자선은 계단 모양 선 문자가 아니라 점자 문자로 그린다
        assert!(s.chars().filter(|c| ('\u{2801}'..='\u{28ff}').contains(c)).count() > 5 && !s.contains('╭'), "{s}");
        assert!(s.lines().take(20).all(|l| l.chars().count() <= 80), "{s}");
        assert!(render(&codes, &names, &noise(3, 60), 3.6, 80, None, true).contains(GREEN));
        // 샤프 색은 수익률이 아니라 샤프의 부호를 따른다: 하루 평균 +0.01%(연 +2.5%)도 rf보다 낮으면 파랑
        let up = [[0.51, -0.49].repeat(30), [1.5, -0.5].repeat(30)];
        let s = render(&codes[..2], &names, &up, 3.6, 80, Some(16), true);
        let row = |code: &str| s.lines().find(|l| l.contains(code)).unwrap().to_string();
        assert!(row("AAA").contains(&format!("{RED}{}", padl("+2.5%", NUM_W))), "{s}");
        assert!(row("AAA").contains(&format!("{BLUE}{}", padl("-0.13", NUM_W))), "{s}");
        assert_eq!((row("BBB").matches(RED).count(), row("BBB").matches(BLUE).count()), (2, 0), "{s}");
        // 짧은 기간은 연율화 주의를 붙인다
        assert!(!s.contains("1년치로 늘린"));
        assert!(render(&codes, &names, &noise(3, 20), 3.6, 80, Some(16), false)
            .contains("20거래일의 움직임을 1년치로 늘린"));
        // 무위험수익률이 더 높으면 최대샤프 조합 없이 그린다
        assert!(render(&codes, &names, &noise(3, 60), 9999.0, 80, Some(16), false).contains("그리지 않습니다"));
    }
}

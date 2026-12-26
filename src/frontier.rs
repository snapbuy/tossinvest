//! `toss-ticker frontier <종목...>`: 효율적 투자선(efficient frontier) 그래프와 비중 표
//!
//! `cov`와 같은 일간 수익률(공통 거래일)에서 평균과 공분산을 구해 연율화(×252)하고, 공매도 없이(비중 0 이상, 합 100%)
//! 같은 위험에서 수익률이 가장 높은 조합들을 잇는다. 임계선 알고리즘(critical line algorithm)으로 꺾이는 점을
//! 모두 구하므로 무작위 표본이나 격자 탐색과 달리 선이 정확하다. 수익률·변동성의 단위는 모두 연 %.

use std::collections::HashMap;

use toss_ticker::book_box;
use toss_ticker::sml::render::{line_cells, line_char, marker, nice_step, solid_links};
use toss_ticker::text::{clip, pad, rpad};

use tossinvest_analytics::frontier::{between, corners, max_sharpe, sharpe, Port};
use tossinvest_analytics::returns::covariance;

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

// ───────────────────────── 그리기 ─────────────────────────

const RED: &str = "\x1b[31m";
const BLUE: &str = "\x1b[34m";
const GREEN: &str = "\x1b[1;32m";
const YELLOW: &str = "\x1b[1;33m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RST: &str = "\x1b[0m";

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
    let margin = ((hi - lo) * 0.05).max(1.0);
    let (ylo, yhi) = (lo - margin, hi + margin);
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
    // 투자선: 꺾이는 점 사이도 (변동성, 수익률) 평면에서는 곡선이라 잘게 나눠 잇는다
    let mut path = vec![at(cs[0].vol, cs[0].ret)];
    for w in cs.windows(2) {
        for k in 1..=40 {
            let p = between(&w[0], &w[1], k as f64 / 40.0, &mu, &cov);
            let (from, to) = (path[path.len() - 1], at(p.vol, p.ret));
            path.extend(line_cells(from, to).into_iter().skip(1));
        }
    }
    for ((x, y), links) in solid_links(&path) {
        grid[y][x] = (line_char(links), GREEN);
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
        let mut line = format!("{d}{} ┤{r}", rpad(ylabels.get(&y).map_or("", |s| s), lw));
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
    out += &format!("{d}{}  {axis}{r}\n{d}{}{r}\n", " ".repeat(lw), rpad("연 변동성(위험)", lw + 2 + pw));
    let (g, y) = (col(GREEN), col(YELLOW));
    out += &format!(
        "{g}─{r} 효율적 투자선   {y}★{r} 최대샤프   {y}▲{r} 최소위험   {y}◇{r} 동일비중   {y}◆{r} rf {rf:.1}%   {y}·{r} 자본시장선   {}●{r}/{}●{r} 종목 (수익률 +/−)\n\n",
        col(RED),
        col(BLUE),
    );

    // 표
    let head: String = ["수익률", "변동성", "샤프", "★ 비중", "▲ 비중"].iter().map(|h| rpad(h, NUM_W)).collect();
    out += &format!("{b}   {}{}{head}{r}\n", pad("종목", NAME_W), pad("코드", CODE_W));
    // 한국식: 0 이상 빨강, 음수 파랑
    let signed = |text: String, v: f64| format!("{}{}{r}", col(if v < 0.0 { BLUE } else { RED }), rpad(&text, NUM_W));
    let nums = |ret: f64, vol: f64| {
        let s = sharpe(ret, vol, rf);
        signed(format!("{ret:+.1}%"), ret) + &rpad(&format!("{vol:.1}%"), NUM_W) + &signed(format!("{s:.2}"), s)
    };
    let weight = |p: Option<&Port>, i: usize| match p.map(|p| p.w[i] * 100.0) {
        Some(w) if w >= 0.05 => rpad(&format!("{w:.1}%"), NUM_W),
        _ => format!("{d}{}{r}", rpad("-", NUM_W)),
    };
    for (i, code) in codes.iter().enumerate() {
        let name = clip(names.get(*code).map_or("", |s| s.trim()), NAME_W - 1);
        out += &format!(
            "{}  {}{}{}{}{}\n",
            marker(i),
            pad(&name, NAME_W),
            pad(code, CODE_W),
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
            out += &format!("{y}{ch}{r}  {b}{}{r}{}\n", pad(name, NAME_W + CODE_W), nums(p.ret, p.vol));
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

    #[test]
    fn renders_chart_and_weights() {
        let codes = ["AAA", "BBB", "CCC"];
        let names = HashMap::from([("AAA".to_string(), "가나다".to_string())]);
        let s = render(&codes, &names, &noise(3, 60), 3.6, 80, Some(16), false);
        for want in ["★", "▲", "◇", "◆", "연 변동성", "가나다", "최대샤프 조합"] {
            assert!(s.contains(want), "{want}\n{s}");
        }
        assert!(!s.contains('\x1b'));
        assert!(s.lines().take(20).all(|l| l.chars().count() <= 80), "{s}");
        assert!(render(&codes, &names, &noise(3, 60), 3.6, 80, None, true).contains(GREEN));
        // 샤프 색은 수익률이 아니라 샤프의 부호를 따른다: 하루 평균 +0.01%(연 +2.5%)도 rf보다 낮으면 파랑
        let up = [[0.51, -0.49].repeat(30), [1.5, -0.5].repeat(30)];
        let s = render(&codes[..2], &names, &up, 3.6, 80, Some(16), true);
        let row = |code: &str| s.lines().find(|l| l.contains(code)).unwrap().to_string();
        assert!(row("AAA").contains(&format!("{RED}{}", rpad("+2.5%", NUM_W))), "{s}");
        assert!(row("AAA").contains(&format!("{BLUE}{}", rpad("-0.13", NUM_W))), "{s}");
        assert_eq!((row("BBB").matches(RED).count(), row("BBB").matches(BLUE).count()), (2, 0), "{s}");
        // 짧은 기간은 연율화 주의를 붙인다
        assert!(!s.contains("1년치로 늘린"));
        assert!(render(&codes, &names, &noise(3, 20), 3.6, 80, Some(16), false)
            .contains("20거래일의 움직임을 1년치로 늘린"));
        // 무위험수익률이 더 높으면 최대샤프 조합 없이 그린다
        assert!(render(&codes, &names, &noise(3, 60), 9999.0, 80, Some(16), false).contains("그리지 않습니다"));
    }
}

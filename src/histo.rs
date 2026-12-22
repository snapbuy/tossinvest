//! `toss-ticker histo`: 최근 N거래일 동안 전일 대비 종가 수익률의 분포(히스토그램)와 요약 통계
//!
//! 일봉 N+1개(수정주가)를 받아 하루 수익률 N개를 만들고, 0%를 경계로 같은 폭의 구간에 나눠 세로 막대로 그린다.
//! 같은 평균·표준편차의 정규분포라면 구간마다 몇 번이 기대되는지를 `─`로 겹쳐 그려 꼬리가 두꺼운지 보이게 한다.

use std::{io::IsTerminal, time::Duration};

use anyhow::{anyhow, bail, Result};
use toss_ticker::{candles::Candle, is_kr, normalize_code, prob::norm_cdf, with_commas, TokenCache};

use crate::{chart, watch};

const DEFAULT_DAYS: usize = 250;
const FETCH_CONCURRENCY: usize = 8;
const MAX_DAYS: usize = 2000;
const MAX_BINS: usize = 200;
const TRADING_DAYS_PER_YEAR: f64 = 252.0;
const Y_AXIS_W: usize = 6; // y축 숫자 칸 + 공백
const MAX_COL_W: usize = 6; // 구간 하나의 최대 칸 수 (막대 5 + 간격 1)
const DEFAULT_HEIGHT: usize = 16;

pub const USAGE: &str = "\
사용법: toss-ticker histo [기간] <종목...> [옵션]

  기간      최근 N거래일 (2~2000, 기본 250). histo 150 NVDA = 최근 150거래일. -n 150과 같음
  종목      국내 6자리 코드(005930) 또는 해외 티커(NVDA). 여러 개면 차례로 그림

  옵션:
    -n, --days N     최근 N거래일의 전일 대비 종가 수익률 (기본 250, 최대 2000)
    -w, --bin PCT    구간 폭(%p, 예: 0.5). 기본은 데이터에 맞춰 자동 (0.1·0.2·0.25·0.5·1·2·2.5·5…)
    -H, --height N   막대 높이(줄) (기본: 터미널 높이에 맞춤, 최대 16줄)
    --no-normal      정규분포 기대 횟수 표시(─) 숨김

  세로 막대: x축은 수익률 구간, y축은 횟수. 상승 구간 빨강, 하락 구간 파랑
        (NO_COLOR 환경변수나 파이프 출력이면 색 없음)
        ─ 는 같은 평균·표준편차의 정규분포에서 기대되는 횟수, ▲ 는 가장 최근 거래일이 속한 구간
  수정주가 기준이라 액면분할·배당락이 수익률로 잡히지 않습니다. 장중에 실행하면 오늘 봉의 현재가를 종가로 보고 계산합니다.

  예: toss-ticker histo 005930
      toss-ticker histo 150 NVDA
      toss-ticker histo NVDA -n 500 -w 1
      toss-ticker histo 005930 000660 AAPL";

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub symbols: Vec<String>,
    pub days: usize,
    pub bin: Option<f64>,
    pub normal: bool,
    pub height: Option<usize>,
}

/// 기간 인자: 5자리 이하 숫자 (6자리 숫자는 국내 종목코드)
fn as_days(a: &str) -> Option<usize> {
    (!a.is_empty() && a.len() < 6 && a.bytes().all(|b| b.is_ascii_digit())).then(|| a.parse().ok()).flatten()
}

pub fn parse_args(args: &[String]) -> Result<Opts> {
    let mut o = Opts { symbols: Vec::new(), days: DEFAULT_DAYS, bin: None, normal: true, height: None };
    let mut days: Option<usize> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-n" | "--days" => {
                let n: usize = value(a)?.parse().map_err(|_| anyhow!("--days는 숫자"))?;
                if n < 2 {
                    bail!("--days는 2 이상");
                }
                if days.replace(n.min(MAX_DAYS)).is_some() {
                    bail!("기간(거래일)은 하나만 적어 주세요: {n}\n\n{USAGE}");
                }
            }
            "-w" | "--bin" => {
                let s = value(a)?;
                let w: f64 = s.trim_end_matches('%').parse().map_err(|_| anyhow!("--bin은 숫자(%p): {s}"))?;
                if !(w.is_finite() && w > 0.0) {
                    bail!("--bin은 0보다 큰 숫자(%p): {s}");
                }
                o.bin = Some(w);
            }
            "-H" | "--height" => {
                let h: usize = value(a)?.parse().map_err(|_| anyhow!("--height는 숫자(줄)"))?;
                o.height = Some(h.clamp(4, 100));
            }
            "--no-normal" => o.normal = false,
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            s => {
                for c in watch::split_codes(s) {
                    if let Some(n) = as_days(&c) {
                        if !(2..=MAX_DAYS).contains(&n) {
                            bail!("기간은 2~{MAX_DAYS}거래일입니다: {c}\n\n{USAGE}");
                        }
                        if days.replace(n).is_some() {
                            bail!("기간(거래일)은 하나만 적어 주세요: {c}\n\n{USAGE}");
                        }
                        continue;
                    }
                    let c = normalize_code(&c);
                    if !o.symbols.contains(&c) {
                        o.symbols.push(c);
                    }
                }
            }
        }
    }
    if o.symbols.is_empty() {
        bail!("종목이 필요합니다\n\n{USAGE}");
    }
    o.days = days.unwrap_or(DEFAULT_DAYS);
    Ok(o)
}

// ───────────────────────── 계산 ─────────────────────────

/// 하루 수익률(%)과 그날 날짜("2026-12-15")
#[derive(Clone, Debug, PartialEq)]
pub struct Ret {
    pub date: String,
    pub pct: f64,
    pub prev: f64,  // 전일 종가
    pub close: f64, // 그날 종가
}

/// 오래된 봉이 먼저인 일봉 → 전일 대비 종가 수익률(%). 전일 종가가 0 이하인 날은 건너뜀
pub fn daily_returns(cs: &[Candle]) -> Vec<Ret> {
    cs.windows(2)
        .filter(|w| w[0].c > 0.0)
        .map(|w| Ret {
            date: w[1].ts.get(..10).unwrap_or(&w[1].ts).to_string(),
            pct: (w[1].c / w[0].c - 1.0) * 100.0,
            prev: w[0].c,
            close: w[1].c,
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    pub n: usize,
    pub mean: f64,
    pub std: f64, // 표본 표준편차
    pub median: f64,
    pub p5: f64,
    pub p95: f64,
    pub min: Ret,
    pub max: Ret,
    pub skew: f64,
    pub kurt: f64, // 초과 첨도 (정규분포 0)
    pub up: usize,
    pub down: usize,
    pub flat: usize,
    pub total: f64, // 기간 누적 수익률(%)
}

/// 정렬된 값의 분위수 (선형 보간)
fn quantile(sorted: &[f64], q: f64) -> f64 {
    let pos = q * (sorted.len() - 1) as f64;
    let (i, f) = (pos.floor() as usize, pos.fract());
    match sorted.get(i + 1) {
        Some(next) => sorted[i] + (next - sorted[i]) * f,
        None => sorted[i],
    }
}

pub fn stats(rs: &[Ret]) -> Option<Stats> {
    if rs.len() < 2 {
        return None;
    }
    let n = rs.len() as f64;
    let mean = rs.iter().map(|r| r.pct).sum::<f64>() / n;
    let m = |k: i32| rs.iter().map(|r| (r.pct - mean).powi(k)).sum::<f64>() / n;
    let (m2, m3, m4) = (m(2), m(3), m(4));
    let std = (m2 * n / (n - 1.0)).sqrt();
    let (skew, kurt) = if m2 > 0.0 { (m3 / m2.powf(1.5), m4 / (m2 * m2) - 3.0) } else { (0.0, 0.0) };
    let mut sorted: Vec<f64> = rs.iter().map(|r| r.pct).collect();
    sorted.sort_by(f64::total_cmp);
    let by = |a: &&Ret, b: &&Ret| a.pct.total_cmp(&b.pct);
    Some(Stats {
        n: rs.len(),
        mean,
        std,
        median: quantile(&sorted, 0.5),
        p5: quantile(&sorted, 0.05),
        p95: quantile(&sorted, 0.95),
        min: rs.iter().min_by(by)?.clone(),
        max: rs.iter().max_by(by)?.clone(),
        skew,
        kurt,
        up: rs.iter().filter(|r| r.pct > 0.0).count(),
        down: rs.iter().filter(|r| r.pct < 0.0).count(),
        flat: rs.iter().filter(|r| r.pct == 0.0).count(),
        total: (rs.iter().map(|r| 1.0 + r.pct / 100.0).product::<f64>() - 1.0) * 100.0,
    })
}

/// 보기 좋은 구간 폭 (%p): 1·2·2.5·5 × 10^k
fn nice(x: f64) -> f64 {
    let x = x.max(1e-6);
    let p = 10f64.powf(x.log10().floor());
    let f = x / p;
    let s = if f <= 1.0 {
        1.0
    } else if f <= 2.0 {
        2.0
    } else if f <= 2.5 {
        2.5
    } else if f <= 5.0 {
        5.0
    } else {
        10.0
    };
    s * p
}

/// 자동 구간 폭: Freedman–Diaconis(2·IQR/n^⅓)를 보기 좋은 값으로 올리고, 구간이 40개를 넘지 않게
pub fn auto_bin(rs: &[Ret]) -> f64 {
    let mut v: Vec<f64> = rs.iter().map(|r| r.pct).collect();
    v.sort_by(f64::total_cmp);
    let (lo, hi) = (v[0], v[v.len() - 1]);
    let iqr = quantile(&v, 0.75) - quantile(&v, 0.25);
    let fd = 2.0 * iqr / (v.len() as f64).cbrt();
    let mut w = nice(if fd > 0.0 { fd } else { ((hi - lo) / 10.0).max(0.1) });
    while (hi / w).floor() - (lo / w).floor() + 1.0 > 40.0 {
        w = nice(w * 1.01);
    }
    w
}

/// 0%를 경계로 하는 폭 w의 구간: (구간 번호 k → [k·w, (k+1)·w)), 최소 번호와 횟수
pub fn histogram(rs: &[Ret], w: f64) -> (i64, Vec<usize>) {
    let k = |p: f64| (p / w).floor() as i64;
    let lo = rs.iter().map(|r| k(r.pct)).min().unwrap_or(0);
    let hi = rs.iter().map(|r| k(r.pct)).max().unwrap_or(0);
    let mut counts = vec![0usize; (hi - lo + 1) as usize];
    for r in rs {
        counts[(k(r.pct) - lo) as usize] += 1;
    }
    (lo, counts)
}

// ───────────────────────── 화면 ─────────────────────────

pub struct View {
    pub width: usize,
    pub krw: bool,     // 가격을 원화(정수, 천 단위 쉼표)로 표기
    pub height: usize, // 막대 영역 줄 수
    pub color: bool,
    pub normal: bool,
}

/// 구간 경계 표기: 폭이 0.1 단위면 소수 한 자리, 0.25처럼 더 잘면 두 자리
fn edge(x: f64, w: f64) -> String {
    let d = if (w * 10.0 - (w * 10.0).round()).abs() < 1e-9 { 1 } else { 2 };
    if x.abs() < 1e-12 {
        format!("{:.d$}", 0.0)
    } else {
        format!("{x:+.d$}")
    }
}

/// 가격 표기: 원화는 반올림한 정수에 천 단위 쉼표, 외화는 소수 둘째 자리
fn price_text(x: f64, krw: bool) -> String {
    if krw {
        let r = format!("{:.0}", x);
        with_commas(&r).unwrap_or(r)
    } else {
        let r = format!("{x:.2}");
        with_commas(&r).map_or(r, |c| format!("${c}"))
    }
}

fn signed(x: f64, d: usize) -> String {
    format!("{x:+.d$}%")
}

pub fn render(title: &str, rs: &[Ret], bin: Option<f64>, v: &View) -> String {
    let Some(s) = stats(rs) else {
        return format!("{title}\n수익률을 계산할 일봉이 부족합니다 (상장 직후이거나 거래가 없음)\n");
    };
    let (red, blue, dim, bold, rst) =
        if v.color { ("\x1b[31m", "\x1b[34m", "\x1b[2m", "\x1b[1m", "\x1b[0m") } else { ("", "", "", "", "") };
    let mut w = bin.unwrap_or_else(|| auto_bin(rs));
    // 세로 막대: 왼쪽 y축(횟수) 칸을 빼고 구간 하나가 최소 2칸(막대 1 + 간격 1)이 되게
    let plot_w = v.width.saturating_sub(Y_AXIS_W + 1).max(20);
    let max_bins = (plot_w / 2).min(MAX_BINS);
    let span = |w: f64| (s.max.pct / w).floor() - (s.min.pct / w).floor() + 1.0;
    let mut widened = false;
    while span(w) > max_bins as f64 {
        w = nice(w * 1.01);
        widened = true;
    }
    let (lo, counts) = histogram(rs, w);
    let nb = counts.len();
    let last = rs.last().expect("stats가 있으면 2개 이상");
    let last_i = ((last.pct / w).floor() as i64 - lo) as usize;

    let max_c = counts.iter().copied().max().unwrap_or(1).max(1);
    let expected: Vec<f64> = (0..nb)
        .map(|i| {
            let k = (lo + i as i64) as f64;
            if s.std > 0.0 {
                let z = |x: f64| (x - s.mean) / s.std;
                s.n as f64 * (norm_cdf(z((k + 1.0) * w)) - norm_cdf(z(k * w)))
            } else {
                0.0
            }
        })
        .collect();
    let top = if v.normal { expected.iter().copied().fold(max_c as f64, f64::max) } else { max_c as f64 };
    let h = v.height.max(4);
    let cw = (plot_w / nb).clamp(2, MAX_COL_W); // 구간 하나의 칸 수
    let bw = cw - 1; // 막대 폭 (오른쪽 1칸은 간격)
                     // 막대 높이를 1/8칸 단위로
    let eighths: Vec<usize> = counts
        .iter()
        .map(|&c| {
            let e = (c as f64 / top * (h * 8) as f64).round() as usize;
            if c > 0 {
                e.max(1)
            } else {
                0
            }
        })
        .collect();
    // 정규분포 기대 횟수가 닿는 줄 (0이 맨 아래)
    let exp_row: Vec<Option<usize>> = expected
        .iter()
        .map(|&e| {
            let r = (e / top * h as f64).round() as usize;
            (v.normal && r > 0).then(|| r.min(h) - 1)
        })
        .collect();
    const BLOCKS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

    let mut out = format!("{bold}{title}{rst}\n");
    out += &format!(
        "{dim}{} ~ {} · 전일 대비 종가 수익률 {}개 · 구간 폭 {w}%p{}{rst}\n\n",
        rs[0].date,
        last.date,
        s.n,
        if widened { " (화면에 맞춰 구간을 넓힘)" } else { "" }
    );
    let tick_every = (h / 4).max(1);
    for row in (0..h).rev() {
        // y축: 맨 위와 tick_every줄마다 횟수
        let label = if row == h - 1 || (row + 1) % tick_every == 0 {
            format!("{:.0}", (row + 1) as f64 / h as f64 * top)
        } else {
            String::new()
        };
        out += &format!("{dim}{label:>w$} ┤{rst}", w = Y_AXIS_W - 1);
        let mut line = String::new();
        for i in 0..nb {
            let col = if lo + i as i64 >= 0 { red } else { blue };
            let fill = eighths[i].saturating_sub(row * 8).min(8);
            let cell = if exp_row[i] == Some(row) && fill < 8 {
                format!("{dim}{}{rst}", "─".repeat(bw))
            } else if exp_row[i] == Some(row) {
                format!("{rst}{}", "━".repeat(bw))
            } else if fill > 0 {
                format!("{col}{}{rst}", BLOCKS[fill].to_string().repeat(bw))
            } else {
                " ".repeat(bw)
            };
            line += &cell;
            line.push(' ');
        }
        out += line.trim_end();
        out.push('\n');
    }
    // x축과 구간 경계 라벨 (겹치지 않는 것만)
    out += &format!("{dim}{:>w$} └{}{rst}\n", 0, "─".repeat(nb * cw), w = Y_AXIS_W - 1);
    let mut xl = vec![' '; Y_AXIS_W + 1 + nb * cw + 8];
    let mut used = vec![false; xl.len()];
    // 0% 경계를 먼저 놓고, 나머지는 겹치지 않는 것만 (양옆 1칸 여백)
    let zero = (0..=nb).filter(|&i| lo + i as i64 == 0);
    for i in zero.chain(0..=nb) {
        let t: Vec<char> = edge((lo + i as i64) as f64 * w, w).chars().collect();
        let at = (Y_AXIS_W + 1 + i * cw).saturating_sub(t.len() / 2);
        let (a, b) = (at.saturating_sub(1), (at + t.len() + 1).min(xl.len()));
        if at + t.len() <= xl.len() && !used[a..b].iter().any(|&u| u) {
            xl[at..at + t.len()].copy_from_slice(&t);
            used[at..at + t.len()].iter_mut().for_each(|u| *u = true);
        }
    }
    out += &format!("{dim}{}{rst}\n", xl.into_iter().collect::<String>().trim_end());
    let pad = " ".repeat(Y_AXIS_W + 1 + last_i * cw + bw / 2);
    out += &format!("{pad}{bold}▲ 최근 {} ({}){rst}\n", signed(last.pct, 2), last.date);
    out += &format!(
        "{dim}x: 전일 대비 수익률(%), y: 횟수{}{rst}\n",
        if v.normal { ", ─ 같은 평균·표준편차의 정규분포 기대 횟수" } else { "" }
    );

    let colored = |x: f64, txt: String| {
        let c = if x > 0.0 {
            red
        } else if x < 0.0 {
            blue
        } else {
            ""
        };
        format!("{c}{txt}{rst}")
    };
    let per = |x: usize| x as f64 / s.n as f64 * 100.0;
    out += "\n";
    out += &format!(
        "평균 {}  중앙값 {}  표준편차 {:.2}%  (연율 변동성 {:.1}%)\n",
        colored(s.mean, signed(s.mean, 3)),
        colored(s.median, signed(s.median, 2)),
        s.std,
        s.std * TRADING_DAYS_PER_YEAR.sqrt()
    );
    let price = |x: f64| price_text(x, v.krw);
    for (label, r) in [("최저", &s.min), ("최고", &s.max)] {
        out += &format!(
            "{label} {} ({}, 전일 종가 {} → 종가 {})\n",
            colored(r.pct, signed(r.pct, 2)),
            r.date,
            price(r.prev),
            price(r.close),
        );
    }
    out += &format!("하위 5% {}  상위 5% {}\n", colored(s.p5, signed(s.p5, 2)), colored(s.p95, signed(s.p95, 2)));
    out += &format!(
        "상승 {}일 ({:.1}%)  하락 {}일 ({:.1}%)  보합 {}일  왜도 {:+.2}  초과첨도 {:+.2}  기간 누적 {}\n",
        s.up,
        per(s.up),
        s.down,
        per(s.down),
        s.flat,
        s.skew,
        s.kurt,
        colored(s.total, signed(s.total, 1)),
    );
    out
}

// ───────────────────────── 실행 ─────────────────────────

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let tty = std::io::stdout().is_terminal();
    let (cols, rows) = chart::term_size();
    // 제목 3줄 + x축·라벨·최근·범례 4줄 + 통계 6줄 + 프롬프트 1줄을 뺀 높이
    let height = o.height.unwrap_or_else(|| rows.saturating_sub(14).clamp(6, DEFAULT_HEIGHT));
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    // 이름은 한 번에, 일봉은 종목별로, 둘은 서로 기다리지 않게 동시에 받는다
    let _ = auth.get().await;
    let mut auth_names = auth.fork();
    let (names, daily) = tokio::join!(
        toss_ticker::fetch_names(&http, &mut auth_names, &o.symbols),
        toss_ticker::candles::fetch_daily_many(&http, &mut auth, &o.symbols, o.days + 1, FETCH_CONCURRENCY),
    );
    for (i, (sym, result)) in daily.into_iter().enumerate() {
        let view = View { width: cols, krw: is_kr(&sym), height, color, normal: o.normal };
        let name = names.get(&sym);
        let cs = result.map_err(|e| anyhow!("{sym} 일봉 조회 실패: {e}"))?;
        let rs = daily_returns(&cs);
        let title = format!(
            "{}{sym} · 최근 {}거래일 전일 대비 종가 수익률 분포",
            name.map(|n| format!("{n} ")).unwrap_or_default(),
            rs.len(),
        );
        if i > 0 {
            println!();
        }
        print!("{}", render(&title, &rs, o.bin, &view));
    }
    Ok(())
}

// ───────────────────────── 테스트 ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn candle(ts: &str, c: f64) -> Candle {
        Candle { ts: ts.into(), o: c, h: c, l: c, c, v: 0.0 }
    }

    fn rets(v: &[f64]) -> Vec<Ret> {
        v.iter()
            .enumerate()
            .map(|(i, &p)| Ret { date: format!("d{i}"), pct: p, prev: 100.0, close: 100.0 + p })
            .collect()
    }

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn parse_symbols_and_options() {
        let o = parse_args(&args("005930 nvda -n 500 -w 0.5% --no-normal")).unwrap();
        assert_eq!(o.symbols, vec!["005930", "NVDA"]);
        assert_eq!(o.days, 500);
        assert_eq!(o.bin, Some(0.5));
        assert!(!o.normal);
        let o = parse_args(&args("005930")).unwrap();
        assert_eq!(o.days, 250);
        assert!(parse_args(&args("-n 100")).is_err(), "종목 없으면 에러");
        assert!(parse_args(&args("005930 -w 0")).is_err());
        assert!(parse_args(&args("005930 -n 1")).is_err());
        assert!(parse_args(&args("005930 --foo")).is_err());
    }

    #[test]
    fn parse_positional_days() {
        let ok = |s: &str| parse_args(&args(s)).map(|o| (o.days, o.symbols)).unwrap();
        assert_eq!(ok("150 nvda"), (150, args("NVDA")));
        assert_eq!(ok("005930 150"), (150, args("005930")));
        assert_eq!(ok("150,005930,AAPL"), (150, args("005930 AAPL")));
        // 6자리 숫자는 종목코드, 옵션 값은 기간이 아님
        assert_eq!(ok("005930 000660"), (250, args("005930 000660")));
        assert_eq!(ok("150 NVDA -w 1 -H 10"), (150, args("NVDA")));
        for s in ["150", "1 NVDA", "2001 NVDA", "150 300 NVDA", "150 NVDA -n 300", "NVDA -n 300 150"] {
            assert!(parse_args(&args(s)).is_err(), "{s}");
        }
    }

    #[test]
    fn returns_from_closes() {
        let cs = vec![
            candle("2026-12-11T00:00:00+09:00", 100.0),
            candle("2026-12-14T00:00:00+09:00", 110.0),
            candle("2026-12-15T00:00:00+09:00", 99.0),
        ];
        let rs = daily_returns(&cs);
        assert_eq!(rs.len(), 2);
        assert_eq!(rs[0].date, "2026-12-14");
        assert!((rs[0].pct - 10.0).abs() < 1e-9);
        assert!((rs[1].pct + 10.0).abs() < 1e-9);
        assert_eq!((rs[1].prev, rs[1].close), (110.0, 99.0));
    }

    #[test]
    fn price_formats() {
        assert_eq!(price_text(172000.0, true), "172,000");
        assert_eq!(price_text(62619.6, true), "62,620");
        assert_eq!(price_text(1234.5, false), "$1,234.50");
    }

    #[test]
    fn summary_stats() {
        let s = stats(&rets(&[-2.0, -1.0, 0.0, 1.0, 2.0])).unwrap();
        assert!(s.mean.abs() < 1e-12);
        assert!((s.median).abs() < 1e-12);
        assert!((s.std - 2.5f64.sqrt()).abs() < 1e-12);
        assert!(s.skew.abs() < 1e-12);
        assert_eq!((s.up, s.down, s.flat), (2, 2, 1));
        assert_eq!(s.min.date, "d0");
        assert_eq!(s.max.date, "d4");
        assert!((s.p5 - -1.8).abs() < 1e-12);
        assert!(stats(&rets(&[1.0])).is_none());
    }

    #[test]
    fn bins_split_at_zero() {
        let (lo, counts) = histogram(&rets(&[-0.1, 0.0, 0.4, 0.6, -1.2]), 0.5);
        assert_eq!(lo, -3); // -1.2 → [-1.5, -1.0)
        assert_eq!(counts, vec![1, 0, 1, 2, 1]); // [-1.5,-1) [-1,-0.5) [-0.5,0) [0,0.5) [0.5,1)
    }

    #[test]
    fn nice_widths() {
        assert_eq!(nice(0.3), 0.5);
        assert_eq!(nice(0.7), 1.0);
        assert_eq!(nice(2.2), 2.5);
        assert_eq!(nice(0.11), 0.2);
        let rs = rets(&(0..250).map(|i| ((i * 37 % 101) as f64 - 50.0) / 10.0).collect::<Vec<_>>());
        let w = auto_bin(&rs);
        let (_, counts) = histogram(&rs, w);
        assert!(counts.len() <= 40 && counts.len() >= 5, "w={w} bins={}", counts.len());
    }

    #[test]
    fn normal_cdf_values() {
        assert!((norm_cdf(0.0) - 0.5).abs() < 1e-7);
        assert!((norm_cdf(1.96) - 0.975).abs() < 1e-4);
        assert!((norm_cdf(-1.0) - 0.158_655).abs() < 1e-5);
    }

    #[test]
    fn render_plain() {
        let rs = rets(&[-1.2, -0.3, 0.2, 0.4, 0.7, 1.5, -0.2, 0.1]);
        let out =
            render("테스트", &rs, Some(0.5), &View { width: 100, krw: true, height: 8, color: false, normal: true });
        assert!(!out.contains('\x1b'));
        assert!(out.contains("-0.5") && out.contains(" 0.0 ") && out.contains("+0.5"), "{out}");
        assert!(out.contains("▲ 최근 +0.10% (d7)"), "{out}");
        assert!(out.contains(" └"), "{out}");
        assert!(out.contains("상승 5일"), "{out}");
        assert!(out.contains("최저 -1.20% (d0, 전일 종가 100 → 종가 99)"), "{out}");
        assert!(out.contains("최고 +1.50% (d5, 전일 종가 100 → 종가 102)"), "{out}");
        assert!(render(
            "x",
            &rets(&[1.0]),
            None,
            &View { width: 80, krw: false, height: 8, color: false, normal: false }
        )
        .contains("부족"));
    }
}

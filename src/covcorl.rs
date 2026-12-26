//! `toss-ticker cov <종목...>` / `toss-ticker corl <종목...>`: 종목들 간 일간 수익률의 공분산·상관계수 행렬
//! (`toss-ticker frontier`도 종목 입력과 일봉 준비를 함께 쓰고, 그래프는 [`frontier`]가 그린다)
//!
//! 수정주가 일봉에서 모든 종목이 함께 거래한 날짜만 골라 종가 수익률을 만들고, 모든 칸을 같은 기간으로 계산한다.
//! 표본 공분산(n−1)이라 대각선(분산)의 제곱근은 `toss-ticker sd`·`histo`의 표준편차와 같은 정의다.

use std::{collections::HashMap, io::IsTerminal};

use anyhow::{anyhow, bail, Result};
use toss_ticker::candles::{fetch_daily_many, Candle};
use toss_ticker::sml::render::{padl, padr};
use toss_ticker::sml::{DEFAULT_RF_KR, DEFAULT_RF_US};
use toss_ticker::watchlist::Market;
use toss_ticker::{book_box, is_kr, normalize_code, TokenCache};

use crate::{cluster, frontier, marketcap, watch};

const DEFAULT_DAYS: usize = 250;
const MIN_DAYS: usize = 10;
const MAX_DAYS: usize = 1000;
/// 일봉을 동시에 받는 종목 수
pub const FETCH_CONCURRENCY: usize = 8;
/// 행 제목(종목명 + 코드)의 표시 폭
const NAME_W: usize = 17;
const CODE_W: usize = 8;

pub const USAGE: &str = "\
사용법: toss-ticker cov  [기간] <종목1> <종목2> [종목...]    공분산 표
        toss-ticker corl [기간] <종목1> <종목2> [종목...]    상관계수 표
        toss-ticker cov|corl [--kr|--us] [기간] --top N   시가총액 상위 N종목끼리

  전일 대비 종가 수익률로 종목들 간의 공분산(cov)·상관계수(corl)를 계산합니다.
    cov   단위는 %² (수익률을 %로 계산. 소수 수익률 기준 값은 ÷10,000). 대각선은 그 종목의 분산(σ²)
    corl  -1~+1. +1에 가까울수록 같이 움직이고, 0이면 무관, -면 반대로 움직입니다
          3종목 이상이면 같이 움직이는 종목끼리 묶어, 표를 묶음 순서로 놓고 아래에 묶음 목록을 적습니다
          (묶음 사이 상관계수 평균이 0.5 이상이면 합치는 계층적 군집화. 지난 기간의 관계일 뿐 업종 분류가 아닙니다)
    기간  최근 N거래일 (10~1000, 기본 250). corl 20 005930 000660 = 최근 20거래일 (20일, -n 20도 같음)
          여러 개 적으면 기간마다 표를 하나씩 보여 줍니다 (corl 10 20 60 …)
    종목  국내 6자리 코드(005930) 또는 해외 티커(NVDA) 2개 이상. 쉼표나 공백으로 구분

  옵션:
    -n, --days N   최근 N거래일 (여러 개는 10,20,60)
    --top N        시가총액 상위 N종목 (2~100, 네이버 증권 순위). --kr 국내(기본), --us 미국
                   국내는 우선주·ETF, 미국은 해외 기업을 빼고 한 회사는 한 종목만 넣습니다.
                   상장한 지 얼마 안 돼 기간을 못 채우는 종목은 표에서 빼고 아래에 적습니다.
                   종목을 함께 적으면 그 종목도 표에 더합니다

  모든 종목이 함께 거래한 날짜만 씁니다. 상장한 지 얼마 안 된 종목이 있으면 전체 기간이 그만큼 짧아집니다.
  국내와 해외를 섞으면 같은 날짜끼리 비교합니다. 국내 장이 먼저 끝나 미국 장의 움직임은 다음 날 반영되므로
  상관계수가 실제보다 낮게 나올 수 있습니다.
  수정주가 기준이고, 장중에 실행하면 오늘 봉의 현재가를 종가로 보고 계산합니다. + 빨강, - 파랑.

  예: toss-ticker cov 005930, 000660
      toss-ticker corl NVDA, AAPL, TSLA
      toss-ticker corl 20 005930 000660 NVDA
      toss-ticker corl 10일 20일 60일 005930 000660
      toss-ticker corl --kr --top 20
      toss-ticker cov --us 60 --top 30";

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Cov,
    Corl,
    Frontier(frontier::Params),
}

impl Kind {
    pub fn of(cmd: &str) -> Option<Self> {
        match cmd {
            "cov" | "--cov" => Some(Kind::Cov),
            "corl" | "--corl" => Some(Kind::Corl),
            "frontier" | "--frontier" => Some(Kind::Frontier(Default::default())),
            _ => None,
        }
    }

    pub fn usage(self) -> &'static str {
        match self {
            Kind::Frontier(_) => frontier::USAGE,
            _ => USAGE,
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub kind: Kind,
    pub symbols: Vec<String>,
    /// 시가총액 상위 몇 종목을 더할지
    pub top: Option<(Market, usize)>,
    /// 기간(거래일). 적은 순서대로 표를 하나씩
    pub days: Vec<usize>,
}

/// 기간 인자: 5자리 이하 숫자, 뒤에 "일"을 붙여도 됨 (6자리 숫자는 국내 종목코드)
pub fn as_days(a: &str) -> Option<usize> {
    let n = a.trim().trim_end_matches('일');
    (!n.is_empty() && n.len() < 6 && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.parse().ok()).flatten()
}

/// args[0]은 "cov", "corl" 또는 "frontier". 도움말이면 Ok(None)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let mut kind = args.first().and_then(|a| Kind::of(a)).ok_or_else(|| anyhow!("{USAGE}"))?;
    let usage = kind.usage();
    let mut symbols: Vec<String> = Vec::new();
    let mut days: Vec<usize> = Vec::new();
    let mut add_days = |s: &str| -> Result<()> {
        let n = as_days(s).filter(|n| (MIN_DAYS..=MAX_DAYS).contains(n));
        let n = n.ok_or_else(|| anyhow!("기간은 {MIN_DAYS}~{MAX_DAYS}거래일입니다: {s}\n\n{usage}"))?;
        if !days.contains(&n) {
            days.push(n);
        }
        Ok(())
    };
    // 다른 명령처럼 `us --top 20`으로 써도 받되, --top이 없으면 티커로 본다 (KR은 크로거)
    let has_top = args.iter().any(|a| a == "--top");
    let mut top: Option<usize> = None;
    let mut market: Option<Market> = None;
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "-n" | "--days" => {
                let v = it.next().ok_or_else(|| anyhow!("{a} 값이 필요합니다\n\n{usage}"))?;
                v.split(',').try_for_each(&mut add_days)?;
            }
            "--rf" | "-H" | "--height" if matches!(kind, Kind::Frontier(_)) => {
                let v = it.next().ok_or_else(|| anyhow!("{a} 값이 필요합니다\n\n{usage}"))?;
                let Kind::Frontier(p) = &mut kind else { unreachable!("위에서 확인") };
                if a == "--rf" {
                    let rf = v.trim_end_matches('%').parse().ok().filter(|r: &f64| r.abs() <= 100.0);
                    p.rf = Some(rf.ok_or_else(|| anyhow!("--rf는 연 % 숫자입니다 (예: 3.5): {v}"))?);
                } else {
                    let h: usize = v.parse().map_err(|_| anyhow!("--height는 숫자입니다: {v}"))?;
                    p.height = Some(h.clamp(10, 80));
                }
            }
            "--top" => {
                let v = it.next().ok_or_else(|| anyhow!("--top 값이 필요합니다\n\n{usage}"))?;
                let n = v.trim_end_matches('개').parse().ok().filter(|n| (2..=marketcap::MAX_TOP).contains(n));
                top = Some(n.ok_or_else(|| anyhow!("--top은 2~{}종목입니다: {v}\n\n{usage}", marketcap::MAX_TOP))?);
            }
            s if matches!(s, "--kr" | "--us") || (has_top && matches!(s.to_lowercase().as_str(), "kr" | "us")) => {
                if !has_top {
                    bail!("{s}는 --top과 함께 씁니다 (예: {s} --top 20)\n\n{usage}");
                }
                let m = if s.to_lowercase().ends_with("us") { Market::Us } else { Market::Kr };
                if market.replace(m).is_some_and(|old| old != m) {
                    bail!("--kr과 --us 중 하나만 고를 수 있습니다\n\n{usage}");
                }
            }
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{usage}"),
            s => {
                for c in watch::split_codes(s) {
                    if as_days(&c).is_some() {
                        add_days(&c)?;
                        continue;
                    }
                    let c = normalize_code(&c);
                    if !watch::valid_code(&c) {
                        bail!("알 수 없는 종목코드: {c}\n\n{usage}");
                    }
                    if !symbols.contains(&c) {
                        symbols.push(c);
                    }
                }
            }
        }
    }
    if top.is_none() && symbols.len() < 2 {
        bail!("서로 다른 종목이 2개 이상 필요합니다\n\n{usage}");
    }
    if days.is_empty() {
        days.push(DEFAULT_DAYS);
    }
    Ok(Some(Opts { kind, symbols, top: top.map(|n| (market.unwrap_or_default(), n)), days }))
}

// ───────────────────────── 계산 ─────────────────────────

fn day(ts: &str) -> &str {
    ts.get(..10).unwrap_or(ts)
}

/// 모든 종목이 함께 거래한 날짜로 맞춘 일간 수익률(%)
#[derive(Debug, PartialEq)]
pub struct Returns {
    /// 종목별 수익률 (길이가 모두 같음)
    pub series: Vec<Vec<f64>>,
    /// 첫·마지막 수익률의 날짜
    pub from: String,
    pub to: String,
}

/// 종목별 일봉(오래된 봉이 먼저) → 공통 날짜의 최근 days개 수익률. 공통 수익률이 2개 미만이면 None
pub fn common_returns(candles: &[&[Candle]], days: usize) -> Option<Returns> {
    let maps: Vec<HashMap<&str, f64>> =
        candles.iter().map(|cs| cs.iter().filter(|c| c.c > 0.0).map(|c| (day(&c.ts), c.c)).collect()).collect();
    let mut dates: Vec<&str> =
        maps.first()?.keys().copied().filter(|d| maps.iter().all(|m| m.contains_key(d))).collect();
    dates.sort_unstable();
    let dates = &dates[dates.len().saturating_sub(days + 1)..];
    if dates.len() < 3 {
        return None;
    }
    let series = maps.iter().map(|m| dates.windows(2).map(|w| (m[w[1]] / m[w[0]] - 1.0) * 100.0).collect()).collect();
    Some(Returns { series, from: dates[1].to_string(), to: dates[dates.len() - 1].to_string() })
}

/// 표본 공분산 행렬 (수익률 %끼리라 단위는 %²)
pub fn covariance(series: &[Vec<f64>]) -> Vec<Vec<f64>> {
    let dev: Vec<Vec<f64>> = series
        .iter()
        .map(|r| {
            let mean = r.iter().sum::<f64>() / r.len() as f64;
            r.iter().map(|x| x - mean).collect()
        })
        .collect();
    let cov = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>() / (a.len() as f64 - 1.0);
    dev.iter().map(|a| dev.iter().map(|b| cov(a, b)).collect()).collect()
}

/// 공분산 행렬 → 상관계수 행렬. 변동이 없는 종목과의 상관계수는 정의되지 않아 None
fn correlation(cov: &[Vec<f64>]) -> Vec<Vec<Option<f64>>> {
    let n = cov.len();
    let corr = |i: usize, j: usize| {
        let d = (cov[i][i] * cov[j][j]).sqrt();
        (d > 0.0).then(|| (cov[i][j] / d).clamp(-1.0, 1.0))
    };
    (0..n).map(|i| (0..n).map(|j| corr(i, j)).collect()).collect()
}

// ───────────────────────── 실행·출력 ─────────────────────────

pub async fn run(mut o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = toss_ticker::http::client(toss_ticker::http::READ_TIMEOUT)?;
    if let Some((market, n)) = o.top {
        let mut list = marketcap::top(&http, market, n).await?;
        list.extend(o.symbols.into_iter().filter(|s| !list.contains(s)).collect::<Vec<_>>());
        o.symbols = list;
    }
    // 휴장일이 다른 국내·해외를 섞으면 공통 거래일이 줄어드므로 여유 있게 받는다
    let mixed = o.symbols.iter().any(|s| is_kr(s)) && o.symbols.iter().any(|s| !is_kr(s));
    let max = o.days.iter().copied().max().unwrap_or(DEFAULT_DAYS);
    let count = max + 1 + if mixed { max / 10 + 10 } else { 0 };
    // 이름과 일봉은 서로 기다리지 않게 동시에 받는다 (토큰을 먼저 받아 두면 갈래마다 다시 발급하지 않음)
    let _ = auth.get().await;
    let mut auth_names = auth.fork();
    let (names, daily) = tokio::join!(
        toss_ticker::fetch_names(&http, &mut auth_names, &o.symbols),
        fetch_daily_many(&http, &mut auth, &o.symbols, count, FETCH_CONCURRENCY),
    );
    let mut ok: Vec<Stock> = Vec::new();
    let mut skipped: Vec<(String, String)> = Vec::new();
    for (code, r) in daily {
        match r {
            // 상위 목록에 갓 상장한 종목이 끼어도 기간별로 거르므로(report) 여기서는 남긴다
            Ok(cs) if cs.len() > MIN_DAYS || o.top.is_some() => ok.push((code, cs)),
            Ok(cs) => skipped.push((code, format!("일봉이 {}개뿐입니다", cs.len()))),
            Err(e) => skipped.push((code, format!("일봉 조회 실패: {e:#}"))),
        }
    }
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let width = if tty { book_box::term_size().0 } else { usize::MAX };
    let tables = o.days.iter().map(|&n| {
        let (stocks, short) = if o.top.is_some() { drop_short(&ok, n) } else { (ok.clone(), vec![]) };
        report(o.kind, n, &stocks, &names, &[skipped.as_slice(), &short].concat(), width, color)
    });
    let tables: Vec<String> = tables.collect::<Result<_>>()?;
    print!("{}", tables.join("\n"));
    Ok(())
}

pub type Stock = (String, Vec<Candle>);

/// 수익률 days개를 못 만드는(상장한 지 얼마 안 된) 종목을 이유와 함께 떼어 낸다.
/// 상위 목록에 한 종목만 끼어도 표 전체의 기간이 짧아지기 때문
pub fn drop_short(stocks: &[Stock], days: usize) -> (Vec<Stock>, Vec<(String, String)>) {
    let (ok, short): (Vec<Stock>, Vec<Stock>) = stocks.iter().cloned().partition(|(_, cs)| cs.len() > days);
    let why = |(c, cs): Stock| (c, format!("일봉이 {}개뿐이라 {days}거래일을 채우지 못합니다", cs.len()));
    (ok, short.into_iter().map(why).collect())
}

/// 받은 일봉 → 화면에 보일 표 전체
fn report(
    kind: Kind,
    days: usize,
    stocks: &[Stock],
    names: &HashMap<String, String>,
    skipped: &[(String, String)],
    width: usize,
    color: bool,
) -> Result<String> {
    let why: String = skipped.iter().map(|(c, w)| format!("  {c} 제외: {w}\n")).collect();
    if stocks.len() < 2 {
        bail!("계산할 수 있는 종목이 2개보다 적습니다\n{why}");
    }
    let candles: Vec<&[Candle]> = stocks.iter().map(|(_, cs)| cs.as_slice()).collect();
    let rets = common_returns(&candles, days)
        .filter(|r| r.series[0].len() >= MIN_DAYS)
        .ok_or_else(|| anyhow!("모든 종목이 함께 거래한 날이 {MIN_DAYS}거래일보다 적습니다\n{why}"))?;
    let col = |c: &'static str| if color { c } else { "" };
    let (b, d, r) = (col("\x1b[1m"), col("\x1b[2m"), col("\x1b[0m"));
    let n = rets.series[0].len();
    let codes: Vec<&str> = stocks.iter().map(|(c, _)| c.as_str()).collect();
    let head =
        |title: &str, unit: &str| format!("{b}{title}{r}  {d}{} ~ {} ({n}거래일){unit}{r}\n", rets.from, rets.to);
    let mut out = match kind {
        Kind::Cov => {
            let text = |v: &f64| Some((format!("{v:.3}"), *v));
            let m: Vec<Vec<_>> = covariance(&rets.series).iter().map(|r| r.iter().map(text).collect()).collect();
            head("일간 수익률 공분산", " · 단위 %², 대각선은 분산") + &matrix(&codes, names, &m, width, color)
        }
        Kind::Corl => {
            let text = |v: &Option<f64>| v.map(|v| (format!("{v:.3}"), v));
            let corr = correlation(&covariance(&rets.series));
            // 같이 움직이는 종목이 표에서 붙어 있게 묶음 순서로 늘어놓는다. 2종목이면 묶을 것이 없다
            let groups = if codes.len() > 2 { cluster::groups(&corr) } else { vec![vec![0, 1]] };
            let order = groups.concat();
            let sorted: Vec<&str> = order.iter().map(|&i| codes[i]).collect();
            let m: Vec<Vec<_>> = order.iter().map(|&i| order.iter().map(|&j| text(&corr[i][j])).collect()).collect();
            let table = head("일간 수익률 상관계수", "") + &matrix(&sorted, names, &m, width, color);
            if codes.len() > 2 {
                table + &cluster::render(&groups, &corr, &codes, names, width, color)
            } else {
                table
            }
        }
        Kind::Frontier(p) => {
            let default = if codes.iter().any(|c| is_kr(c)) { DEFAULT_RF_KR } else { DEFAULT_RF_US };
            let rf = p.rf.unwrap_or(default);
            head("효율적 투자선 (efficient frontier)", "")
                + &frontier::render(&codes, names, &rets.series, rf, width, p.height, color)
        }
    };
    if n < days {
        let short = stocks.iter().min_by_key(|(_, cs)| cs.len()).map_or("", |(c, _)| c.as_str());
        out += &format!("{d}함께 거래한 날이 {n}거래일뿐이라 요청한 {days}거래일보다 짧습니다 (일봉이 가장 적은 종목: {short}){r}\n");
    }
    if codes.iter().any(|c| is_kr(c)) && codes.iter().any(|c| !is_kr(c)) {
        out += &format!(
            "{d}국내·해외는 장 시간이 달라 같은 날짜로 비교한 값이 실제 관계보다 약하게 나올 수 있습니다{r}\n"
        );
    }
    out += &skipped.iter().map(|(c, w)| format!("{d}{c} 제외: {w}{r}\n")).collect::<String>();
    Ok(out)
}

/// 표시 폭 w 안에 들어가게 뒤를 자른다
pub fn clip(s: &str, w: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        out.push(c);
        if !padr(&out, w + 1).ends_with(' ') {
            out.pop();
            break;
        }
    }
    out
}

/// 정사각 표. 터미널 폭(`width`)을 넘으면 열을 나눠 아래에 이어 그린다
fn matrix(
    codes: &[&str],
    names: &HashMap<String, String>,
    cells: &[Vec<Option<(String, f64)>>],
    width: usize,
    color: bool,
) -> String {
    let col = |c: &'static str| if color { c } else { "" };
    let (b, r) = (col("\x1b[1m"), col("\x1b[0m"));
    // 값과 코드 중 가장 긴 것 + 간격 2칸
    let texts = cells.iter().flatten().flatten().map(|(t, _)| t.len());
    let cell_w = texts.chain(codes.iter().map(|c| c.len())).max().unwrap_or(0) + 2;
    let per = (width.saturating_sub(NAME_W + CODE_W) / cell_w).max(1);
    let idx: Vec<usize> = (0..codes.len()).collect();
    let blocks: Vec<String> = idx
        .chunks(per)
        .map(|js| {
            let head: String = js.iter().map(|&j| padl(codes[j], cell_w)).collect();
            let mut out = format!("{b}{}{}{head}{r}\n", padr("종목", NAME_W), padr("코드", CODE_W));
            for (i, code) in codes.iter().enumerate() {
                let name = clip(names.get(*code).map_or("", |s| s.trim()), NAME_W - 1);
                out += &format!("{}{}", padr(&name, NAME_W), padr(code, CODE_W));
                for &j in js {
                    let (text, c) = match &cells[i][j] {
                        Some((t, _)) if i == j => (t.as_str(), col("\x1b[2m")),
                        Some((t, v)) => (t.as_str(), col(if *v < 0.0 { "\x1b[34m" } else { "\x1b[31m" })),
                        None => ("-", ""),
                    };
                    out += &format!("{c}{}{}", padl(text, cell_w), if c.is_empty() { "" } else { r });
                }
                out.push('\n');
            }
            out
        })
        .collect();
    blocks.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn cs(v: &[(u32, f64)]) -> Vec<Candle> {
        v.iter()
            .map(|&(d, c)| Candle { ts: format!("2026-12-{d:02}T00:00:00+09:00"), o: c, h: c, l: c, c, v: 0.0 })
            .collect()
    }

    /// 수익률(%)로 만든 일봉 (1일부터)
    fn path(rets: &[f64]) -> Vec<Candle> {
        let mut p = 100.0;
        let mut v = vec![(1, p)];
        for (i, r) in rets.iter().enumerate() {
            p *= 1.0 + r / 100.0;
            v.push((i as u32 + 2, p));
        }
        cs(&v)
    }

    const R: [f64; 12] = [1.0, -2.0, 0.5, 3.0, -1.0, 0.0, 2.0, -0.5, 1.5, -3.0, 0.7, 1.1];

    #[test]
    fn parses() {
        let o = parse_args(&a("cov 005930, nvda")).unwrap().unwrap();
        assert_eq!(o, Opts { kind: Kind::Cov, symbols: a("005930 NVDA"), top: None, days: vec![250] });
        let o = parse_args(&a("corl 60 005930,000660 , NVDA")).unwrap().unwrap();
        assert_eq!(o, Opts { kind: Kind::Corl, symbols: a("005930 000660 NVDA"), top: None, days: vec![60] });
        assert_eq!(parse_args(&a("corl AAPL NVDA -n 120")).unwrap().unwrap().days, [120]);
        // 기간은 "일"을 붙이거나 여러 개도 됨
        for s in [
            "corl 10일 20일 AAPL NVDA",
            "corl 10, 20, AAPL, NVDA",
            "corl AAPL NVDA -n 10,20",
            "corl 10 20 10 AAPL NVDA",
        ] {
            let o = parse_args(&a(s)).unwrap().unwrap();
            assert_eq!((o.days, o.symbols), (vec![10, 20], a("AAPL NVDA")), "{s}");
        }
        assert!(parse_args(&a("cov --help")).unwrap().is_none());
        for bad in [
            "cov",
            "cov NVDA",
            "cov NVDA nvda",
            "cov 5 NVDA AAPL",
            "cov 5일 NVDA AAPL",
            "cov NVDA AAPL -n x",
            "cov NVDA AAPL -n",
            "corl -x A B",
        ] {
            assert!(parse_args(&a(bad)).is_err(), "{bad}");
        }
        let o = parse_args(&a("frontier --us --top 20 --rf 4% -H 24")).unwrap().unwrap();
        let p = frontier::Params { rf: Some(4.0), height: Some(24) };
        assert_eq!((o.kind, o.top, o.days), (Kind::Frontier(p), Some((Market::Us, 20)), vec![250]));
        let o = parse_args(&a("frontier 20 --us --top 20")).unwrap().unwrap();
        assert_eq!((o.top, o.days), (Some((Market::Us, 20)), vec![20]));
        for bad in ["frontier NVDA", "frontier 9 NVDA AAPL", "frontier NVDA AAPL --rf x", "corl NVDA AAPL --rf 3"] {
            assert!(parse_args(&a(bad)).is_err(), "{bad}");
        }
        // 시가총액 상위
        let top = |s: &str| parse_args(&a(s)).unwrap().unwrap();
        assert_eq!(top("cov --top 20").top, Some((Market::Kr, 20)));
        for s in ["corl --us --top 40", "corl --top 40 --us", "corl us --top 40개"] {
            assert_eq!(top(s).top, Some((Market::Us, 40)), "{s}");
        }
        assert_eq!(top("cov --kr --top 20").top, Some((Market::Kr, 20)));
        let o = top("corl --top 30 60 kr 069500");
        assert_eq!((o.top, o.days, o.symbols), (Some((Market::Kr, 30)), vec![60], a("069500")));
        assert_eq!(top("corl KR WMT").symbols, a("KR WMT")); // --top이 없으면 크로거
        for bad in
            ["cov --top", "cov --top 1", "cov --top 101", "cov --top x", "cov --kr --us --top 20", "cov --us NVDA AAPL"]
        {
            assert!(parse_args(&a(bad)).is_err(), "{bad}");
        }
        // 대문자는 티커로 남긴다
        assert_eq!(Kind::of("COV"), None);
    }

    #[test]
    fn known_covariance_and_correlation() {
        // 편차 (-1,0,1), (-2,0,2), (1,0,-1): 분산 1·4·1, 공분산 2·-1·-2
        let cov = covariance(&[vec![1.0, 2.0, 3.0], vec![0.0, 2.0, 4.0], vec![3.0, 2.0, 1.0]]);
        assert_eq!(cov, vec![vec![1.0, 2.0, -1.0], vec![2.0, 4.0, -2.0], vec![-1.0, -2.0, 1.0]]);
        let c = correlation(&cov);
        assert_eq!((c[0][0], c[0][1], c[0][2]), (Some(1.0), Some(1.0), Some(-1.0)));
        // 변동이 없는 종목은 상관계수 없음
        let c = correlation(&covariance(&[vec![1.0, 2.0, 4.0], vec![0.0; 3]]));
        assert_eq!((c[0][1], c[1][1]), (None, None));
    }

    #[test]
    fn uses_only_common_dates_and_recent_days() {
        let x = cs(&[(1, 100.0), (2, 110.0), (3, 121.0), (4, 133.1), (5, 146.41)]);
        let y = cs(&[(1, 50.0), (2, 55.0), (4, 66.0), (5, 60.0)]); // 3일 휴장
        let r = common_returns(&[&x, &y], 250).unwrap();
        assert_eq!((r.from.as_str(), r.to.as_str()), ("2026-12-02", "2026-12-05"));
        // x의 4일 수익률은 2일 종가 대비 +21%
        assert!((r.series[0][1] - 21.0).abs() < 1e-9 && (r.series[1][1] - 20.0).abs() < 1e-9);
        let r = common_returns(&[&x, &y], 2).unwrap();
        assert_eq!((r.series[0].len(), r.from.as_str()), (2, "2026-12-04"));
        assert!(common_returns(&[&x, &cs(&[(8, 1.0), (9, 2.0)])], 250).is_none());
    }

    #[test]
    fn report_shows_table_notes_and_errors() {
        let half: Vec<f64> = R.iter().map(|r| -r / 2.0).collect();
        let stocks = vec![("005930".to_string(), path(&R)), ("NVDA".to_string(), path(&half))];
        let names = HashMap::from([("005930".to_string(), "삼성전자".to_string())]);
        let skipped = [("ZZZ".to_string(), "없음".to_string())];
        let t = report(Kind::Corl, 250, &stocks, &names, &skipped, 200, false).unwrap();
        assert!(t.contains("삼성전자") && t.contains("-1.000") && t.contains("(12거래일)"), "{t}");
        assert!(t.contains("250거래일보다 짧습니다") && t.contains("국내·해외") && t.contains("ZZZ 제외: 없음"), "{t}");
        assert!(!t.contains('\x1b'));
        assert!(report(Kind::Cov, 12, &stocks, &names, &[], 200, true).unwrap().contains("\x1b[34m"));
        assert!(report(Kind::Cov, 12, &stocks[..1], &names, &skipped, 200, false).is_err());
    }

    #[test]
    fn corl_puts_groups_together() {
        let up: Vec<f64> = R.iter().map(|r| r * 1.5).collect();
        let other = [0.3, 0.2, -1.0, 0.4, 0.1, 1.0, -0.6, 0.8, -0.2, 0.5, -0.9, 0.3];
        let stocks: Vec<Stock> =
            [("AAA", &R[..]), ("ZZZ", &other), ("BBB", &up)].map(|(c, r)| (c.to_string(), path(r))).to_vec();
        let t = report(Kind::Corl, 12, &stocks, &HashMap::new(), &[], 200, false).unwrap();
        let row = |c: &str| t.lines().position(|l| l.trim_start().starts_with(c)).unwrap();
        assert!(row("AAA") < row("BBB") && row("BBB") < row("ZZZ"), "{t}");
        assert!(t.contains("1. (1.00) AAA, BBB") && t.contains("묶이지 않음: ZZZ"), "{t}");
        // 열도 같은 순서라 대각선은 늘 1
        assert!(t.lines().nth(row("BBB")).unwrap().split_whitespace().nth(2) == Some("1.000"), "{t}");
        // 공분산 표는 입력 순서 그대로, 2종목이면 묶음 목록이 없다
        let cov = report(Kind::Cov, 12, &stocks, &HashMap::new(), &[], 200, false).unwrap();
        assert!(
            cov.find("\n                 ZZZ") < cov.find("\n                 BBB") && !cov.contains("묶음"),
            "{cov}"
        );
        assert!(!report(Kind::Corl, 12, &stocks[..2], &HashMap::new(), &[], 200, false).unwrap().contains("묶음"));
    }

    #[test]
    fn newly_listed_stock_is_dropped_from_top_table() {
        let stocks = vec![("AAA".to_string(), path(&R)), ("NEW".to_string(), path(&R[..5]))];
        let (ok, short) = drop_short(&stocks, 12);
        assert_eq!((ok.len(), ok[0].0.as_str(), short.len(), short[0].0.as_str()), (1, "AAA", 1, "NEW"));
        assert_eq!(drop_short(&stocks, 5).0.len(), 2);
    }

    #[test]
    fn wide_matrix_wraps_columns() {
        const CELL_W: usize = 7; // "0.500" + 간격
        let codes = ["AAA", "BBB", "CCC"];
        let cells = vec![vec![Some(("0.500".to_string(), 0.5)); 3]; 3];
        let wrapped = matrix(&codes, &HashMap::new(), &cells, NAME_W + CODE_W + 2 * CELL_W, false);
        assert_eq!(wrapped.lines().filter(|l| l.starts_with("종목")).count(), 2);
        assert!(wrapped.lines().all(|l| l.chars().count() <= NAME_W + CODE_W + 2 * CELL_W));
        assert_eq!(matrix(&codes, &HashMap::new(), &cells, usize::MAX, false).lines().count(), 4);
        assert_eq!((clip("삼성전자우", 7), clip("ABC", 7)), ("삼성전".to_string(), "ABC".to_string()));
    }
}

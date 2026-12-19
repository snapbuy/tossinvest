//! `toss-ticker watch`: 관심종목 워치리스트를 저장해 두고 시세를 한 번에 조회
//!
//! 목록은 텍스트 파일 한 줄에 한 종목 ($TOSS_WATCHLIST_FILE, 없으면 ~/.config/toss/watchlist).
//! 현재가는 REST GET /api/v1/prices 한 번(최대 200종목)으로 받고, 응답에 전일 대비가 없어서
//! 종목별 일봉 2개(GET /api/v1/candles)로 직전 종가를 구해 등락을 계산한다(10분마다 다시 받음).
//! 휴장·장 마감 등으로 현재가가 안 오면 최근 일봉 종가로 대신 표시한다.
//! 터미널에서는 웹소켓 체결(trade)을 구독해 현재가를 실시간으로 고치고, REST로 주기적으로 다시 맞춘다.
//! 종목명은 GET /api/v1/stocks로 한 번만 조회.
//! EPS는 토스 API에 없어서 네이버 증권에서 받고(1시간마다 다시 받음), PER은 현재가 ÷ EPS로 계산한다.
//! RSI14(Wilder)와 200일 이동평균은 같은 일봉 200개로 계산하고, 오늘 봉 종가 자리에 현재가를 넣어 체결마다 다시 계산한다.

use std::{
    collections::HashMap,
    io::{IsTerminal, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use tokio::time::interval;
use toss_ticker::live::{Background, Event, Live};
use toss_ticker::{is_kr, normalize_code, trade_declaration, TokenCache, MAX_SUBS_PER_CONN};

use crate::chart::{fmt_price, term_size};
use crate::fundamentals;
use crate::quotes::fit_screen;
use toss_ticker::{api_get, api_get_token, fetch_all};

const MAX_PRICE_SYMBOLS: usize = 200; // GET /api/v1/prices 다건 조회 한도
const MAX_WATCH: usize = 200;
const DEFAULT_EVERY_SECS: u64 = 60;
const MIN_EVERY_SECS: u64 = 5;
const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만
const BASE_REFRESH_SECS: u64 = 600;
const CANDLE_FETCH_CONCURRENCY: usize = 8;
const EPS_REFRESH_SECS: u64 = 3600; // EPS는 분기마다 바뀌므로 자주 받을 필요 없음
pub const RSI_PERIOD: usize = 14;
/// 표에 함께 보이는 단기 이동평균 기간 (MA(5)·MA(20))
pub const SHORT_MAS: [usize; 2] = [5, 20];
pub const MA_PERIOD: usize = 200;
/// 일봉 요청 개수: 200일선에 필요한 만큼 (한 페이지 한도와 같음)
const DAILY_COUNT: usize = MA_PERIOD;

pub const USAGE: &str = "\
사용법: toss-ticker watch [kr|us] [명령] [옵션]

  목록:
    kr (기본)                국내 시가총액 상위 30종목 (add/rm 하면 저장한 목록을 씀)
    us                       미국 시가총액 상위 30종목 (add/rm 하면 따로 저장됨)

  명령:
    (없음), show [종목...]   저장된 관심종목(또는 지정한 종목)의 시세를 한 번에 표시
    add <종목...>            관심종목에 추가 (이미 있으면 건너뜀)
    rm <종목...>             관심종목에서 삭제 (remove, del 도 가능)
    list                     저장된 종목만 출력 (시세 조회 안 함)
    clear                    목록 비우기
    reset                    저장한 목록을 지우고 기본 시가총액 상위 30으로 되돌림

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.

  옵션 (시세 표시):
    -s, --sort K     정렬: rate(등락률 높은 순) | code | name. 기본은 저장한 순서
    -e, --every S    REST로 전체를 다시 맞추는 주기(초, 기본 60, 최소 5)
    --once           한 번만 표시하고 끝냄 (파이프 출력이면 자동으로 한 번만)

  EPS·PER: EPS는 네이버 증권에서 받은 최근 결산 기준, PER은 현재가 ÷ EPS (적자면 -)
  RSI(14): 일봉 종가 14일 RSI (Wilder), 오늘 종가 자리에 현재가를 넣어 실시간 계산.
           현재가가 200일 이동평균보다 위면 빨간색, 아래면 파란색 (일봉이 200개 미만이면 색 없음)
  MA(5)·MA(20): 5일·20일 종가 이동평균 (오늘 종가 자리에 현재가). 현재가가 선 위면 빨강, 아래면 파랑

  실시간: 터미널에서 실행하면 웹소켓 체결을 받아 현재가·등락을 바로 고칩니다(최대 100종목).
          장 마감·휴장이면 체결이 오지 않으므로 최근 종가를 보여 줍니다.

  목록 파일: $TOSS_WATCHLIST_FILE 또는 ~/.config/toss/watchlist (한 줄에 한 종목, # 주석)
  호가까지 보려면 종목 없이 `toss-ticker`를 실행하세요 (관심종목의 체결·호가를 구독).

  예: toss-ticker watch add 005930 000660 AAPL NVDA
      toss-ticker watch -s rate
      toss-ticker watch show TSLA 035420 --once
      toss-ticker watch us -s rate";

/// 미국 시가총액 상위 30 (2026-12-18 네이버 증권 기준, 큰 순서). API에 시가총액 순위가 없어 고정 목록으로 둠.
/// 미국 기업만 (TSM·ASML 같은 해외 기업 ADR 제외), 한 회사는 한 종목만 (GOOG·BRK.A 제외).
/// `toss-ticker watch us add/rm`으로 고치면 그 뒤로는 파일(watchlist-us)을 씀.
pub const US_TOP30: &[&str] = &[
    "AAPL", "MSFT", "NVDA", "AMZN", "SPCX", "ANT", "GOOGL", "AVGO", "META", "TSLA", //
    "LLY", "MU", "WMT", "AMD", "JPM", "BRK.B", "V", "XOM", "JNJ", "MA", //
    "CSCO", "ABBV", "PLTR", "COST", "PG", "PANW", "KO", "CVX", "ORCL", "GE",
];

/// 국내 시가총액 상위 30 (2026-12-18 네이버 증권 기준, 코스피·코스닥 합산, 큰 순서). 우선주·ETF 제외.
/// kr 목록 파일(watchlist)이 없을 때 기본값. `toss-ticker watch kr reset`으로 이 목록으로 되돌림.
pub const KR_TOP30: &[&str] = &[
    "005930", "000660", "402340", "373220", "009150", "207940", "005380", "032830", "105560", "068270", //
    "028260", "034730", "055550", "000270", "012330", "006400", "034020", "012450", "086790", "329180", //
    "066570", "000810", "035420", "010120", "018260", "005490", "316140", "011200", "138040", "298040",
];

/// 어느 목록을 쓸지: kr은 기존 관심종목 파일, us는 미국 시가총액 상위
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Market {
    #[default]
    Kr,
    Us,
}

impl Market {
    pub fn title(self) -> &'static str {
        match self {
            Market::Kr => "관심종목",
            Market::Us => "미국 시가총액 상위",
        }
    }
}

/// `watch` 뒤 첫 인자가 kr/us면 목록 이름으로 떼어 냄
pub fn split_market(args: &[String]) -> (Market, &[String]) {
    match args.first().map(|a| a.to_lowercase()).as_deref() {
        Some("kr") => (Market::Kr, &args[1..]),
        Some("us") => (Market::Us, &args[1..]),
        _ => (Market::Kr, args),
    }
}

// ───────────────────────── 목록 파일 ─────────────────────────

pub fn watchlist_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TOSS_WATCHLIST_FILE") {
        if !p.is_empty() {
            return Some(p.into());
        }
    }
    std::env::var("HOME").ok().map(|h| std::path::Path::new(&h).join(".config/toss/watchlist"))
}

/// 목록별 파일: kr은 기본 파일, us는 같은 자리의 "<파일>-us"
fn market_path(m: Market) -> Option<PathBuf> {
    let p = watchlist_path()?;
    Some(match m {
        Market::Kr => p,
        Market::Us => {
            let mut s = p.into_os_string();
            s.push("-us");
            s.into()
        }
    })
}

/// 파일 내용 → 종목 목록 (빈 줄·# 주석 무시, 정규화, 중복 제거, 순서 유지)
pub fn parse_list(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("");
        for c in split_codes(line) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

/// "005930,aapl  NVDA" → ["005930", "AAPL", "NVDA"]
pub fn split_codes(s: &str) -> Vec<String> {
    s.split(|c: char| c == ',' || c.is_whitespace()).filter(|c| !c.is_empty()).map(normalize_code).collect()
}

pub fn valid_code(c: &str) -> bool {
    !c.is_empty() && c.len() <= 20 && c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '-')
}

/// 저장된 관심종목 (파일이 없으면 국내 시가총액 상위 30)
pub fn load() -> Result<Vec<String>> {
    load_market(Market::Kr)
}

/// 목록 읽기. 파일이 아직 없으면 기본 시가총액 상위 30 (kr은 국내, us는 미국)
pub fn load_market(m: Market) -> Result<Vec<String>> {
    let fallback = || match m {
        Market::Kr => KR_TOP30.iter().map(|s| s.to_string()).collect(),
        Market::Us => US_TOP30.iter().map(|s| s.to_string()).collect(),
    };
    let Some(path) = market_path(m) else { return Ok(fallback()) };
    match std::fs::read_to_string(&path) {
        Ok(t) => Ok(parse_list(&t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(fallback()),
        Err(e) => Err(e).with_context(|| format!("{} 읽기 실패", path.display())),
    }
}

fn save(m: Market, codes: &[String]) -> Result<PathBuf> {
    let path = market_path(m).context("HOME을 알 수 없어 관심종목 파일 경로를 정할 수 없습니다")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("{} 만들기 실패", dir.display()))?;
    }
    let mut text = format!("# toss-ticker {} (한 줄에 한 종목)\n", m.title());
    for c in codes {
        text.push_str(c);
        text.push('\n');
    }
    // 임시 파일에 쓰고 rename → 저장 도중 중단돼도 기존 목록이 반쯤 잘린 채 남지 않음
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).with_context(|| format!("{} 저장 실패", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("{} 저장 실패", path.display()))?;
    Ok(path)
}

/// 추가: (새 목록, 실제로 추가된 종목)
pub fn add_codes(list: &[String], new: &[String]) -> (Vec<String>, Vec<String>) {
    let mut out = list.to_vec();
    let mut added = Vec::new();
    for c in new {
        if !out.contains(c) {
            out.push(c.clone());
            added.push(c.clone());
        }
    }
    (out, added)
}

/// 삭제: (새 목록, 실제로 삭제된 종목)
pub fn remove_codes(list: &[String], del: &[String]) -> (Vec<String>, Vec<String>) {
    let removed: Vec<String> = list.iter().filter(|c| del.contains(c)).cloned().collect();
    let out = list.iter().filter(|c| !del.contains(c)).cloned().collect();
    (out, removed)
}

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug, PartialEq)]
pub enum Sort {
    Saved,
    Rate,
    Code,
    Name,
}

#[derive(Debug, PartialEq)]
pub enum Cmd {
    Show { codes: Vec<String>, sort: Sort, every: u64, once: bool },
    Add(Vec<String>),
    Remove(Vec<String>),
    List,
    Clear,
    Reset,
}

pub fn parse_args(args: &[String]) -> Result<Cmd> {
    let (sub, rest) = match args.first().map(String::as_str) {
        Some(s @ ("show" | "add" | "rm" | "remove" | "del" | "delete" | "list" | "ls" | "clear" | "reset")) => {
            (s, &args[1..])
        }
        _ => ("show", args),
    };
    let mut sort = Sort::Saved;
    let mut every = DEFAULT_EVERY_SECS;
    let mut once = false;
    let mut codes: Vec<String> = Vec::new();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-s" | "--sort" => {
                sort = match value(a)?.to_lowercase().as_str() {
                    "rate" | "change" | "등락률" => Sort::Rate,
                    "code" | "symbol" | "종목" => Sort::Code,
                    "name" | "종목명" => Sort::Name,
                    "saved" | "none" => Sort::Saved,
                    s => bail!("--sort는 rate, code, name 중 하나: {s}"),
                }
            }
            "-e" | "--every" => {
                let s: u64 = value(a)?.parse().map_err(|_| anyhow!("--every는 숫자(초)"))?;
                every = s.max(MIN_EVERY_SECS);
            }
            "--once" => once = true,
            s if s.starts_with('-') && s.len() > 1 => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            s => codes.extend(split_codes(s)),
        }
    }
    if let Some(bad) = codes.iter().find(|c| !valid_code(c)) {
        bail!("종목코드 형식이 아닙니다: {bad}");
    }
    let mut uniq: Vec<String> = Vec::new();
    for c in codes {
        if !uniq.contains(&c) {
            uniq.push(c);
        }
    }
    let codes = uniq;
    let needs_codes = |cmd: &str| -> Result<()> {
        if codes.is_empty() {
            bail!("{cmd}할 종목을 지정하세요\n\n{USAGE}");
        }
        Ok(())
    };
    let no_extra = || -> Result<()> {
        if let Some(c) = codes.first() {
            bail!("{sub}에는 종목을 쓰지 않습니다: {c}");
        }
        Ok(())
    };
    Ok(match sub {
        "show" => Cmd::Show { codes, sort, every, once },
        "add" => {
            needs_codes("추가")?;
            Cmd::Add(codes)
        }
        "list" | "ls" => {
            no_extra()?;
            Cmd::List
        }
        "clear" => {
            no_extra()?;
            Cmd::Clear
        }
        "reset" => {
            no_extra()?;
            Cmd::Reset
        }
        _ => {
            needs_codes("삭제")?;
            Cmd::Remove(codes)
        }
    })
}

// ───────────────────────── 시세 ─────────────────────────

#[derive(Debug, Clone, Default)]
pub struct Row {
    pub code: String,
    pub name: String,
    pub price: Option<f64>,
    pub base: Option<f64>,
    pub currency: String,
    pub ts: String,
    /// 현재가 API에 없어서 최근 일봉 종가로 대신 표시함
    pub from_close: bool,
    /// 주당순이익 (네이버 증권, 최근 결산)
    pub eps: Option<f64>,
    /// 최근 봉(오늘)을 뺀 일봉으로 계산해 둔 RSI·이동평균 상태. 현재가를 넣어 마무리한다
    pub tech: Option<Tech>,
}

/// 마지막 봉 직전까지의 Wilder RSI 상태와 200일선용 합계.
/// 마지막 봉 종가 자리에 현재가를 넣어 RSI14·200일선을 바로 구할 수 있게 한다.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tech {
    /// RSI 기간 (watch는 RSI_PERIOD)
    pub period: usize,
    /// 직전 거래일 종가
    pub prev_close: f64,
    /// 직전 거래일까지의 평균 상승폭·하락폭 (Wilder 평활). 종가가 RSI_PERIOD개 이하면 None
    pub avg: Option<(f64, f64)>,
    /// 직전 거래일까지 최근 MA_PERIOD-1개 종가 합. 모자라면 None
    pub ma_sum: Option<f64>,
    /// 직전 거래일까지 최근 (SHORT_MAS[i]-1)개 종가 합. 모자라면 None
    pub short_sums: [Option<f64>; 2],
}

impl Tech {
    /// 종가(오래된 것이 먼저)에서 마지막 하나를 뺀 상태. 마지막 종가는 현재가로 대신한다
    pub fn from_closes(closes: &[f64]) -> Option<Tech> {
        Self::with_period(closes, RSI_PERIOD)
    }

    /// RSI 기간을 지정. period가 0이면 None
    pub fn with_period(closes: &[f64], period: usize) -> Option<Tech> {
        if period == 0 {
            return None;
        }
        let hist = &closes[..closes.len().checked_sub(1)?];
        let prev_close = *hist.last()?;
        let avg = if hist.len() > period {
            let diffs: Vec<f64> = hist.windows(2).map(|w| w[1] - w[0]).collect();
            let n = period as f64;
            let (mut g, mut l) =
                diffs[..period].iter().fold((0.0, 0.0), |(g, l), d| (g + d.max(0.0), l + (-d).max(0.0)));
            g /= n;
            l /= n;
            for d in &diffs[period..] {
                g = (g * (n - 1.0) + d.max(0.0)) / n;
                l = (l * (n - 1.0) + (-d).max(0.0)) / n;
            }
            Some((g, l))
        } else {
            None
        };
        let ma_sum = (hist.len() >= MA_PERIOD - 1).then(|| hist[hist.len() - (MA_PERIOD - 1)..].iter().sum());
        let short_sums = SHORT_MAS.map(|n| (hist.len() >= n - 1).then(|| hist[hist.len() - (n - 1)..].iter().sum()));
        Some(Tech { period, prev_close, avg, ma_sum, short_sums })
    }

    /// 현재가를 오늘 종가로 본 RSI (0~100)
    pub fn rsi(&self, price: f64) -> Option<f64> {
        let (g, l) = self.avg?;
        let n = self.period as f64;
        let d = price - self.prev_close;
        let g = (g * (n - 1.0) + d.max(0.0)) / n;
        let l = (l * (n - 1.0) + (-d).max(0.0)) / n;
        Some(if l == 0.0 {
            if g == 0.0 {
                50.0
            } else {
                100.0
            }
        } else {
            100.0 - 100.0 / (1.0 + g / l)
        })
    }

    /// 현재가를 오늘 종가로 본 200일 이동평균
    pub fn ma(&self, price: f64) -> Option<f64> {
        Some((self.ma_sum? + price) / MA_PERIOD as f64)
    }

    /// 현재가를 오늘 종가로 본 SHORT_MAS[i]일 이동평균
    pub fn short_ma(&self, i: usize, price: f64) -> Option<f64> {
        Some((self.short_sums[i]? + price) / SHORT_MAS[i] as f64)
    }
}

impl Row {
    pub fn krw(&self) -> bool {
        if self.currency.is_empty() {
            is_kr(&self.code)
        } else {
            self.currency == "KRW"
        }
    }
    pub fn change(&self) -> Option<(f64, f64)> {
        let (p, b) = (self.price?, self.base?);
        if b == 0.0 {
            return None;
        }
        Some((p - b, (p - b) / b))
    }
    pub fn per(&self) -> Option<f64> {
        fundamentals::per(self.price, self.eps)
    }
    pub fn rsi(&self) -> Option<f64> {
        self.tech?.rsi(self.price?)
    }
    /// 현재가를 오늘 종가로 본 SHORT_MAS[i]일 이동평균
    pub fn short_ma(&self, i: usize) -> Option<f64> {
        self.tech?.short_ma(i, self.price?)
    }
    /// 현재가가 200일선 위면 1, 아래면 -1, 같으면 0. 일봉이 모자라면 None
    pub fn vs_ma(&self) -> Option<i8> {
        let p = self.price?;
        let ma = self.tech?.ma(p)?;
        Some(if p > ma {
            1
        } else if p < ma {
            -1
        } else {
            0
        })
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64())
}

/// 일봉(최신이 먼저)에서 얻는 값: 최근 종가·시각, 그 직전 거래일 종가, RSI·200일선 상태
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Daily {
    pub last: Option<(f64, String)>,
    pub prev: Option<f64>,
    pub tech: Option<Tech>,
}

pub fn parse_daily(candles_result: &Value) -> Daily {
    let c = &candles_result["candles"];
    // 응답은 최신이 먼저. 종가가 빠진 봉이 끼면 그 앞(과거)까지만 쓴다
    let mut closes: Vec<f64> = c.as_array().into_iter().flatten().map_while(|x| num(&x["closePrice"])).collect();
    closes.reverse();
    Daily {
        last: num(&c[0]["closePrice"]).map(|p| (p, c[0]["timestamp"].as_str().unwrap_or("").to_string())),
        prev: num(&c[1]["closePrice"]),
        tech: Tech::from_closes(&closes),
    }
}

pub fn sort_rows(rows: &mut [Row], sort: &Sort) {
    match sort {
        Sort::Saved => {}
        Sort::Code => rows.sort_by(|a, b| a.code.cmp(&b.code)),
        Sort::Name => rows.sort_by(|a, b| {
            let k = |r: &Row| if r.name.is_empty() { r.code.clone() } else { r.name.clone() };
            k(a).cmp(&k(b))
        }),
        Sort::Rate => rows.sort_by(|a, b| {
            let r = |x: &Row| x.change().map(|c| c.1).unwrap_or(f64::NEG_INFINITY);
            r(b).partial_cmp(&r(a)).unwrap_or(std::cmp::Ordering::Equal)
        }),
    }
}

/// 한글은 터미널에서 2칸
pub(crate) fn width(s: &str) -> usize {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}
pub(crate) fn right(s: &str, n: usize) -> String {
    format!("{}{s}", " ".repeat(n.saturating_sub(width(s))))
}
pub(crate) fn left(s: &str, n: usize) -> String {
    format!("{s}{}", " ".repeat(n.saturating_sub(width(s))))
}
/// 폭을 넘는 이름은 자름
pub(crate) fn clip(s: &str, n: usize) -> String {
    if width(s) <= n {
        return s.to_string();
    }
    let mut out = String::new();
    for c in s.chars() {
        if width(&out) + width(&c.to_string()) > n.saturating_sub(1) {
            break;
        }
        out.push(c);
    }
    out + "…"
}

/// 표 본문 (제목줄 제외). color=false면 ANSI 코드 없음
pub fn render_table(rows: &[Row], color: bool) -> String {
    let (red, blue, rst) = if color { ("\x1b[31m", "\x1b[34m", "\x1b[0m") } else { ("", "", "") };
    let mut out = format!(
        "{} {} {} {} {} {} {} {} {} {} {}\n",
        right("", 3),
        left("종목", 8),
        left("종목명", 20),
        right("현재가", 12),
        right("전일대비", 12),
        right("등락률", 9),
        right("EPS", 10),
        right("PER", 7),
        right("RSI(14)", 7),
        right(&format!("MA({})", SHORT_MAS[0]), 11),
        right(&format!("MA({})", SHORT_MAS[1]), 11)
    );
    out += &"-".repeat(120);
    out += "\n";
    for (i, r) in rows.iter().enumerate() {
        let krw = r.krw();
        let price = r.price.map(|p| fmt_price(p, krw)).unwrap_or_else(|| "-".into());
        let (chg, rate, c) = match r.change() {
            Some((d, rt)) => {
                let c = if d > 0.0 {
                    red
                } else if d < 0.0 {
                    blue
                } else {
                    ""
                };
                let arrow = if d > 0.0 {
                    "▲"
                } else if d < 0.0 {
                    "▼"
                } else {
                    " "
                };
                (format!("{arrow}{}", fmt_price(d.abs(), krw)), format!("{:+.2}%", rt * 100.0), c)
            }
            None => ("-".into(), "-".into(), ""),
        };
        let price = if !krw && r.price.is_some() { format!("${price}") } else { price };
        let eps = match r.eps {
            Some(e) if krw => fmt_price(e, true),
            Some(e) => format!("{}${}", if e < 0.0 { "-" } else { "" }, fmt_price(e.abs(), false)),
            None => "-".into(),
        };
        let per = r.per().map(|p| format!("{p:.2}")).unwrap_or_else(|| "-".into());
        let rsi = r.rsi().map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into());
        // 200일선 위 빨강, 아래 파랑
        let (rc, rr) = match r.vs_ma() {
            Some(1) if color => (red, rst),
            Some(-1) if color => (blue, rst),
            _ => ("", ""),
        };
        // 단기 이동평균: 현재가가 선 위면 빨강, 아래면 파랑
        let mas: Vec<String> = (0..SHORT_MAS.len())
            .map(|i| {
                let Some(m) = r.short_ma(i) else { return right("-", 11) };
                let v = if krw { fmt_price(m, true) } else { format!("${}", fmt_price(m, false)) };
                let p = r.price.unwrap_or(m);
                let c = if !color || p == m {
                    ""
                } else if p > m {
                    red
                } else {
                    blue
                };
                if c.is_empty() {
                    right(&v, 11)
                } else {
                    format!("{c}{}{rst}", right(&v, 11))
                }
            })
            .collect();
        // 현재가가 없어 최근 일봉 종가로 대신한 종목은 가격 뒤에 *
        let price = if r.from_close && r.price.is_some() { format!("{price}*") } else { price };
        out += &format!(
            "{} {} {} {c}{} {} {}{rst} {} {} {rc}{}{rr} {} {}\n",
            right(&(i + 1).to_string(), 3),
            left(&r.code, 8),
            left(&clip(&r.name, 20), 20),
            right(&price, 12),
            right(&chg, 12),
            right(&rate, 9),
            right(&eps, 10),
            right(&per, 7),
            right(&rsi, 7),
            mas[0],
            mas[1],
        );
    }
    out
}

struct Fetcher {
    http: reqwest::Client,
    auth: TokenCache,
    names: HashMap<String, String>,
    /// 종목별 일봉 요약과 받은 시각
    bases: HashMap<String, (Daily, Instant)>,
    /// 네이버 증권용 (토스 API 토큰을 쓰지 않음)
    naver: reqwest::Client,
    eps: HashMap<String, Option<f64>>,
    eps_at: Option<Instant>,
}

impl Fetcher {
    async fn fill_names(&mut self, codes: &[String]) {
        let missing: Vec<&str> = codes.iter().filter(|c| !self.names.contains_key(*c)).map(String::as_str).collect();
        if missing.is_empty() {
            return;
        }
        for chunk in missing.chunks(MAX_PRICE_SYMBOLS) {
            let joined = chunk.join(",");
            // 응답을 받았을 때만 없는 종목을 빈 이름으로 기록 (일시적 실패면 다음 갱신 때 다시 조회)
            if let Ok(list) = api_get(&self.http, &mut self.auth, "/api/v1/stocks", &[("symbols", &joined)]).await {
                for s in list.as_array().into_iter().flatten() {
                    if let (Some(sym), Some(name)) = (s["symbol"].as_str(), s["name"].as_str()) {
                        self.names.insert(normalize_code(sym), name.to_string());
                    }
                }
                for m in chunk {
                    self.names.entry(m.to_string()).or_default();
                }
            }
        }
    }

    /// 최근·직전 종가와 RSI·200일선용 일봉 200개.
    /// 일봉은 새 거래일이 시작될 때만 바뀌므로(오늘 봉 종가 자리는 현재가로 대신함) 받아 둔 일봉의 마지막 날짜보다
    /// 현재가 시각이 뒤인 종목만, 그것도 [`BASE_REFRESH_SECS`]가 지난 뒤에 다시 받는다.
    /// 다시 받다가 실패하면 이전 값을 그대로 둔다 (등락·RSI가 잠깐 비지 않게).
    async fn fill_bases(&mut self, codes: &[String], prices: &HashMap<String, Value>) {
        let refresh = Duration::from_secs(BASE_REFRESH_SECS);
        let due: Vec<String> = codes
            .iter()
            .filter(|c| match self.bases.get(*c) {
                None => true,
                Some((d, at)) => at.elapsed() >= refresh && new_session(d, prices.get(*c)),
            })
            .cloned()
            .collect();
        if due.is_empty() {
            return;
        }
        let http = &self.http;
        let results = fetch_all(&mut self.auth, due, CANDLE_FETCH_CONCURRENCY, |code, token| async move {
            let n = DAILY_COUNT.to_string();
            let q = [("symbol", code.as_str()), ("interval", "1d"), ("count", n.as_str()), ("adjusted", "true")];
            api_get_token(http, &token, "/api/v1/candles", &q).await
        })
        .await;
        let now = Instant::now();
        for (code, result) in results {
            if let Ok(r) = result {
                let d = parse_daily(&r);
                if d.last.is_some() {
                    self.bases.insert(code, (d, now));
                }
            }
        }
    }

    /// 다시 받을 EPS 목록. 1시간마다 전부, 그 사이에는 아직 못 받은 종목만.
    /// 다시 받다가 실패한 종목은 이전 값을 그대로 둔다
    fn eps_due(&mut self, codes: &[String]) -> Vec<String> {
        let all = self.eps_at.is_none_or(|t| t.elapsed() > Duration::from_secs(EPS_REFRESH_SECS));
        if all {
            self.eps_at = Some(Instant::now());
        }
        codes.iter().filter(|c| all || !self.eps.contains_key(*c)).cloned().collect()
    }

    /// 토스 API 쪽: 현재가 → 이름 → 일봉. (현재가 응답, 현재가 조회 에러)
    async fn fetch_toss(&mut self, codes: &[String]) -> (HashMap<String, Value>, Option<String>) {
        let mut prices: HashMap<String, Value> = HashMap::new();
        let mut price_err = None;
        for chunk in codes.chunks(MAX_PRICE_SYMBOLS) {
            let joined = chunk.join(",");
            match api_get(&self.http, &mut self.auth, "/api/v1/prices", &[("symbols", &joined)]).await {
                Ok(result) => {
                    for item in result.as_array().into_iter().flatten() {
                        if let Some(sym) = item["symbol"].as_str() {
                            prices.insert(normalize_code(sym), item.clone());
                        }
                    }
                }
                Err(e) => price_err = Some(format!("{e:#}")),
            }
        }
        self.fill_names(codes).await;
        self.fill_bases(codes, &prices).await;
        (prices, price_err)
    }

    /// (행, 현재가 조회 에러). 현재가가 없거나 조회가 실패한 종목은 최근 일봉 종가로 대신 채운다.
    async fn rows(&mut self, codes: &[String]) -> Result<(Vec<Row>, Option<String>)> {
        // EPS(네이버)는 토스 토큰과 상관없으므로 토스 조회와 동시에
        let eps_due = self.eps_due(codes);
        let naver = self.naver.clone();
        let eps_fut = async move {
            if eps_due.is_empty() {
                Vec::new()
            } else {
                fundamentals::fetch_many(&naver, &eps_due).await
            }
        };
        let (eps, (prices, price_err)) = tokio::join!(eps_fut, self.fetch_toss(codes));
        self.eps.extend(eps);
        let rows: Vec<Row> = codes
            .iter()
            .map(|c| {
                let mut r = build_row(c, self.names.get(c), prices.get(c), self.bases.get(c).map(|(d, _)| d));
                r.eps = self.eps.get(c).copied().flatten();
                r
            })
            .collect();
        if rows.iter().all(|r| r.price.is_none()) {
            if let Some(e) = price_err {
                bail!("{e}");
            }
        }
        Ok((rows, price_err))
    }
}

/// 받아 둔 일봉 뒤로 새 거래일이 시작됐는지: 현재가 시각의 날짜가 마지막 봉 날짜보다 뒤.
/// 현재가가 없으면(휴장·조회 실패) 바뀔 일봉도 없다. 날짜를 비교할 수 없으면 다시 받는 쪽으로
pub fn new_session(d: &Daily, price: Option<&Value>) -> bool {
    let Some(ts) = price.and_then(|p| p["timestamp"].as_str()) else { return false };
    let day = |s: &str| s.get(..10).map(str::to_string);
    match (day(ts), d.last.as_ref().and_then(|(_, t)| day(t))) {
        (Some(now), Some(last)) => now > last,
        _ => true,
    }
}

/// 현재가 응답 항목 + 일봉 → 한 줄. 현재가가 없으면(휴장·조회 실패) 최근 종가로 대신 채움
pub fn build_row(code: &str, name: Option<&String>, price: Option<&Value>, daily: Option<&Daily>) -> Row {
    let mut r = Row {
        code: code.to_string(),
        name: name.cloned().unwrap_or_default(),
        price: price.and_then(|p| num(&p["lastPrice"])),
        currency: price.and_then(|p| p["currency"].as_str()).unwrap_or("").to_string(),
        ts: price.and_then(|p| p["timestamp"].as_str()).unwrap_or("").to_string(),
        ..Default::default()
    };
    if let Some(d) = daily {
        r.base = d.prev;
        r.tech = d.tech;
        if r.price.is_none() {
            if let Some((p, ts)) = &d.last {
                r.price = Some(*p);
                r.ts = ts.clone();
                r.from_close = true;
            }
        }
    }
    r
}

// ───────────────────────── 실행 ─────────────────────────

/// 시세 조회가 필요 없는 명령(add/rm/list/clear)을 처리. 처리했으면 true
pub fn run_local(cmd: &Cmd, m: Market) -> Result<bool> {
    match cmd {
        Cmd::Show { codes, .. } => {
            if codes.is_empty() && load_market(m)?.is_empty() {
                bail!("관심종목이 비어 있습니다. `toss-ticker watch add 005930 AAPL`로 추가하세요.");
            }
            return Ok(false);
        }
        Cmd::Add(codes) => {
            let list = load_market(m)?;
            if list.len() + codes.len() > MAX_WATCH {
                let (after, _) = add_codes(&list, codes);
                if after.len() > MAX_WATCH {
                    bail!("관심종목은 최대 {MAX_WATCH}개까지 저장할 수 있습니다");
                }
            }
            let (list, added) = add_codes(&list, codes);
            let path = save(m, &list)?;
            if added.is_empty() {
                println!("이미 모두 관심종목에 있습니다.");
            } else {
                println!("추가: {}", added.join(", "));
            }
            println!("관심종목 {}개 ({})", list.len(), path.display());
        }
        Cmd::Remove(codes) => {
            let list = load_market(m)?;
            let (list, removed) = remove_codes(&list, codes);
            if removed.is_empty() {
                println!("관심종목에 없는 종목입니다: {}", codes.join(", "));
                return Ok(true);
            }
            let path = save(m, &list)?;
            println!("삭제: {}", removed.join(", "));
            println!("관심종목 {}개 ({})", list.len(), path.display());
        }
        Cmd::List => {
            let list = load_market(m)?;
            if list.is_empty() {
                println!("관심종목이 비어 있습니다. `toss-ticker watch add 005930 AAPL`로 추가하세요.");
            } else {
                for c in &list {
                    println!("{c}");
                }
            }
        }
        Cmd::Clear => {
            let path = save(m, &[])?;
            println!("관심종목을 비웠습니다 ({})", path.display());
        }
        Cmd::Reset => {
            let path = market_path(m).context("HOME을 알 수 없어 관심종목 파일 경로를 정할 수 없습니다")?;
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("{} 삭제 실패", path.display())),
            }
            println!(
                "기본 목록(시가총액 상위 {}종목)으로 되돌렸습니다 ({} 삭제)",
                load_market(m)?.len(),
                path.display()
            );
        }
    }
    Ok(true)
}

/// 표 아래 안내: 종가로 대신한 종목, 시세를 못 받은 종목, 현재가 조회 에러
pub fn footnote(rows: &[Row], price_err: Option<&str>) -> String {
    let mut out = String::new();
    if rows.iter().any(|r| r.from_close) {
        out += "\n* 현재가 뒤에 *가 붙은 종목은 현재가가 없어 최근 일봉 종가로 표시 (휴장·장 마감)";
    }
    let missing: Vec<&str> = rows.iter().filter(|r| r.price.is_none()).map(|r| r.code.as_str()).collect();
    if !missing.is_empty() {
        out += &format!("\n* 시세를 받지 못한 종목: {} (종목코드 확인)", missing.join(", "));
    }
    if let Some(e) = price_err {
        out += &format!("\n* 현재가 조회 실패: {e}");
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

pub async fn run(cmd: Cmd, m: Market, auth: TokenCache) -> Result<()> {
    let Cmd::Show { codes, sort, every, once } = cmd else { return Ok(()) };
    let codes = if codes.is_empty() { load_market(m)? } else { codes };
    let title = m.title();
    if codes.is_empty() {
        bail!("관심종목이 비어 있습니다. `toss-ticker watch add 005930 AAPL`로 추가하세요.");
    }
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let once = once || !tty;
    let mut f = Fetcher {
        http: reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?,
        auth,
        names: HashMap::new(),
        bases: HashMap::new(),
        naver: crate::quotes::client()?,
        eps: HashMap::new(),
        eps_at: None,
    };
    let (dim, bold, rst) = if color { ("\x1b[2m", "\x1b[1m", "\x1b[0m") } else { ("", "", "") };
    if once {
        let (mut rows, warn) = f.rows(&codes).await?;
        sort_rows(&mut rows, &sort);
        println!("{bold}{title} {}개{rst}\n", rows.len());
        print!("{}", render_table(&rows, color));
        print!("{}", footnote(&rows, warn.as_deref()));
        return Ok(());
    }

    // ── 실시간: REST로 시작값(장 마감이면 종가)을 채우고 웹소켓 체결로 바로 갱신 ──
    // 체결만 구독하므로 연결당 100종목까지. 나머지 종목과 등락 기준은 REST 재동기화로 갱신.
    let live_codes: Vec<String> = codes.iter().take(MAX_SUBS_PER_CONN).cloned().collect();
    let mut rows: Vec<Row> = Vec::new();
    let mut note = String::new();
    let mut rest_status = String::new();
    let mut sub_status = String::new();
    let mut last_trade: Option<String> = None;
    let mut live = Live::new(trade_declaration("watch-1", &live_codes))
        .waiting_text("실시간 연결됨 · 체결 대기 중 (장 시간이 아니면 체결이 오지 않음)")
        .fallback(format!(" (REST {every}초 갱신은 계속)"));
    let mut dirty = true;
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut resync = interval(Duration::from_secs(every)); // 첫 tick 즉시 → 시작값 조회
    let mut rest = Background::new(f);
    let mut size = term_size(); // SIGWINCH 때만 다시 읽으므로 프레임마다 물어도 됨
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    loop {
        // REST 조회가 토큰 캐시를 빌려 간 동안에는 재연결을 미룬다 (조회가 끝나면 곧바로)
        if let Some(f) = rest.state() {
            if live.ensure(&mut f.auth).await.is_some() {
                dirty = true;
            }
        }

        tokio::select! {
            _ = frame.tick() => {
                if dirty {
                    let mut shown = rows.clone();
                    sort_rows(&mut shown, &sort);
                    let status = live.status();
                    let live_s = match &last_trade {
                        Some(t) => format!("● 실시간 · 마지막 체결 {}", t.get(11..19).unwrap_or(t)),
                        None => format!("○ {status}"),
                    };
                    let mut screen = format!(
                        "{bold}토스증권 {title} {}개{rst}   {dim}{live_s} · REST 재동기화 {every}초 · Ctrl+C 종료{rst}\n",
                        codes.len()
                    );
                    if last_trade.is_some() && !status.starts_with("실시간") {
                        screen += &format!("{dim}{status}{rst}\n");
                    }
                    for s in [&sub_status, &rest_status] {
                        if !s.is_empty() {
                            screen += &format!("{dim}{s}{rst}\n");
                        }
                    }
                    if codes.len() > live_codes.len() {
                        screen += &format!(
                            "{dim}앞의 {}종목만 실시간, 나머지는 REST {every}초 갱신 (연결당 구독 한도){rst}\n",
                            live_codes.len()
                        );
                    }
                    screen += "\n";
                    screen += &render_table(&shown, color);
                    screen += &note;
                    // 덮어쓰기로 다시 그리되, 터미널보다 넓거나 긴 줄은 잘라 자동 줄바꿈·스크롤이 없게 한다
                    // (줄바꿈·스크롤이 생기면 \x1b[H가 맨 위가 아니게 되어 화면이 겹겹이 쌓인다)
                    let new_size = term_size();
                    if new_size != size {
                        size = new_size;
                        print!("\x1b[2J");
                    }
                    let screen = fit_height(&screen, size.1, dim, rst);
                    let body = fit_screen(&screen, size.0, size.1);
                    let mut out = std::io::stdout().lock();
                    let _ = write!(out, "\x1b[?2026h\x1b[H{body}\x1b[J\x1b[?2026l");
                    let _ = out.flush();
                    dirty = false;
                }
            }
            _ = resync.tick() => {
                // 몇 초 걸릴 수 있으므로 별도 태스크에서 (그동안 체결 반영·화면 갱신은 계속). 이전 조회가 아직이면 건너뜀
                let codes = codes.clone();
                rest.start(move |mut f| async move {
                    let r = f.rows(&codes).await;
                    (f, r)
                });
            }
            r = rest.done() => {
                match r {
                    Ok((fresh, warn)) => {
                        rows = merge_rest(&rows, fresh);
                        note = footnote(&rows, warn.as_deref());
                        rest_status.clear();
                    }
                    Err(e) => rest_status = format!("REST 갱신 실패: {e:#}"),
                }
                dirty = true;
            }
            ev = live.next() => {
                match ev {
                    Event::Message { topic, data } => {
                        if let Some(ts) = apply_trade(&mut rows, &topic, &data) {
                            last_trade = Some(ts);
                            note = footnote(&rows, None);
                        }
                    }
                    Event::Rejected(rej) => {
                        sub_status = format!("일부 실시간 구독 거부: {} — 해당 종목은 REST로만 갱신", Value::Array(rej));
                    }
                    Event::Idle => continue,
                    _ => {}
                }
                dirty = true;
            }
        }
    }
}

/// 화면이 터미널 높이(rows)보다 길면 마지막 줄을 "… N줄 더" 안내로 바꿔 rows줄에 맞춘다
pub fn fit_height(screen: &str, rows: usize, dim: &str, rst: &str) -> String {
    let lines: Vec<&str> = screen.trim_end_matches('\n').split('\n').collect();
    let rows = rows.max(2);
    if lines.len() <= rows {
        return screen.to_string();
    }
    let keep = rows - 1;
    let mut out = lines[..keep].join("\n");
    out += &format!("\n{dim}… {}줄 더 (창을 키우면 모두 보임){rst}", lines.len() - keep);
    out
}

// ───────────────────────── 실시간 ─────────────────────────

/// 체결 메시지("trade:kr:005930")를 해당 행에 반영. 반영했으면 체결 시각
pub fn apply_trade(rows: &mut [Row], topic: &str, data: &Value) -> Option<String> {
    let mut parts = topic.splitn(3, ':');
    if parts.next()? != "trade" {
        return None;
    }
    let code = normalize_code(parts.nth(1)?);
    let row = rows.iter_mut().find(|r| r.code == code)?;
    let price = num(&data["price"])?;
    let ts = data["timestamp"].as_str().unwrap_or("").to_string();
    row.price = Some(price);
    row.ts = ts.clone();
    row.from_close = false;
    if let Some(c) = data["currency"].as_str().filter(|c| !c.is_empty()) {
        row.currency = c.to_string();
    }
    Some(ts)
}

/// REST 재동기화 결과를 반영하되, 실시간 체결이 REST 값보다 최신이면 체결 가격을 유지
pub fn merge_rest(old: &[Row], fresh: Vec<Row>) -> Vec<Row> {
    fresh
        .into_iter()
        .map(|mut r| {
            if let Some(o) = old.iter().find(|o| o.code == r.code) {
                let newer = !o.from_close && o.price.is_some() && (r.from_close || r.price.is_none() || o.ts > r.ts);
                if newer {
                    r.price = o.price;
                    r.ts = o.ts.clone();
                    r.from_close = false;
                }
            }
            r
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }
    fn args(a: &str) -> Result<Cmd> {
        parse_args(&a.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn list_file_parses_comments_case_and_dups() {
        let t = "# 관심종목\n005930\naapl  # 애플\n\nNVDA, 000660\nAAPL\n";
        assert_eq!(parse_list(t), s(&["005930", "AAPL", "NVDA", "000660"]));
    }

    #[test]
    fn market_prefix_selects_list() {
        let a = s(&["US", "-s", "rate"]);
        assert_eq!(split_market(&a), (Market::Us, &a[1..]));
        let a = s(&["kr", "list"]);
        assert_eq!(split_market(&a), (Market::Kr, &a[1..]));
        let a = s(&["AAPL"]);
        assert_eq!(split_market(&a), (Market::Kr, &a[..]));
        assert_eq!(US_TOP30.len(), 30);
        assert_eq!(KR_TOP30.len(), 30);
        for list in [US_TOP30, KR_TOP30] {
            for (i, c) in list.iter().enumerate() {
                assert!(valid_code(c), "{c}");
                assert!(!list[..i].contains(c), "중복 {c}");
            }
        }
    }

    #[test]
    fn add_and_remove_keep_order() {
        let l = s(&["005930", "AAPL"]);
        let (l, added) = add_codes(&l, &s(&["AAPL", "TSLA"]));
        assert_eq!(l, s(&["005930", "AAPL", "TSLA"]));
        assert_eq!(added, s(&["TSLA"]));
        let (l, removed) = remove_codes(&l, &s(&["AAPL", "MSFT"]));
        assert_eq!(l, s(&["005930", "TSLA"]));
        assert_eq!(removed, s(&["AAPL"]));
    }

    #[test]
    fn args_default_to_show_and_split_commas() {
        assert_eq!(args("").unwrap(), Cmd::Show { codes: vec![], sort: Sort::Saved, every: 60, once: false });
        assert_eq!(
            args("show aapl,005930 -s rate -e 1 --once").unwrap(),
            Cmd::Show { codes: s(&["AAPL", "005930"]), sort: Sort::Rate, every: 5, once: true }
        );
        assert_eq!(args("add tsla 005930 TSLA").unwrap(), Cmd::Add(s(&["TSLA", "005930"])));
        assert_eq!(args("rm nvda").unwrap(), Cmd::Remove(s(&["NVDA"])));
        assert_eq!(args("list").unwrap(), Cmd::List);
        assert!(args("add").is_err());
        assert!(args("clear AAPL").is_err());
        assert!(args("add AA$PL").is_err());
        assert!(args("-s bogus").is_err());
    }

    #[test]
    fn daily_has_last_and_prev_close() {
        let v = serde_json::json!({"candles": [
            {"closePrice": "56500", "timestamp": "2026-12-11T00:00:00+09:00"}, {"closePrice": "55800"}
        ]});
        let d = parse_daily(&v);
        assert_eq!(d.last, Some((56500.0, "2026-12-11T00:00:00+09:00".to_string())));
        assert_eq!(d.prev, Some(55800.0));
        assert_eq!(parse_daily(&serde_json::json!({"candles": [{"closePrice": "1"}]})).prev, None);
    }

    #[test]
    fn closed_market_falls_back_to_last_close() {
        let d = Daily {
            last: Some((56500.0, "2026-12-11T00:00:00+09:00".into())),
            prev: Some(55800.0),
            ..Default::default()
        };
        let r = build_row("005930", None, None, Some(&d));
        assert_eq!(r.price, Some(56500.0));
        assert!(r.from_close);
        assert!(r.krw());
        let t = render_table(std::slice::from_ref(&r), false);
        assert!(t.contains("56,500*"), "{t}");
        assert!(t.contains("+1.25%"), "{t}");
        assert!(footnote(&[r], None).contains("종가"));
        // 현재가가 오면 그걸 쓰고 종가 표시는 안 함
        let p = serde_json::json!({"lastPrice": "57000", "currency": "KRW", "timestamp": "2026-12-14T09:00:01+09:00"});
        let r = build_row("005930", None, Some(&p), Some(&d));
        assert_eq!(r.price, Some(57000.0));
        assert!(!r.from_close);
        // 아무것도 없으면 빈 줄 + 안내
        let r = build_row("ZZZZ", None, None, None);
        assert!(footnote(&[r], Some("HTTP 500")).contains("ZZZZ"));
    }

    fn row(code: &str, price: f64, base: Option<f64>) -> Row {
        Row { code: code.into(), price: Some(price), base, ..Default::default() }
    }

    #[test]
    fn fit_height_cuts_long_screen_with_hint() {
        let s = "a\nb\nc\nd\ne\n";
        assert_eq!(fit_height(s, 10, "", ""), s);
        assert_eq!(fit_height(s, 3, "", ""), "a\nb\n… 3줄 더 (창을 키우면 모두 보임)");
    }

    #[test]
    fn rate_sort_puts_unknown_last() {
        let mut rows = vec![row("A", 100.0, Some(100.0)), row("B", 90.0, None), row("C", 110.0, Some(100.0))];
        sort_rows(&mut rows, &Sort::Rate);
        let order: Vec<&str> = rows.iter().map(|r| r.code.as_str()).collect();
        assert_eq!(order, ["C", "A", "B"]);
    }

    #[test]
    fn table_formats_krw_and_usd() {
        let mut kr = row("005930", 56500.0, Some(55800.0));
        kr.name = "삼성전자".into();
        kr.currency = "KRW".into();
        kr.ts = "2026-12-12T15:30:00+09:00".into();
        let mut us = row("AAPL", 190.5, Some(195.0));
        us.currency = "USD".into();
        let t = render_table(&[kr, us, Row { code: "XYZ".into(), ..Default::default() }], false);
        assert!(t.contains("56,500"), "{t}");
        assert!(t.contains("▲700"), "{t}");
        assert!(t.contains("+1.25%"), "{t}");
        assert!(!t.contains("15:30:00") && !t.contains("시각"), "{t}");
        assert!(t.contains("$190.50"), "{t}");
        assert!(t.contains("▼4.50"), "{t}");
        assert!(t.contains("-2.31%"), "{t}");
        assert!(!t.contains('\x1b'));
        // 행번호: 표시 순서대로 1부터
        let nums: Vec<&str> = t.lines().skip(2).map(|l| l.split_whitespace().next().unwrap_or("")).collect();
        assert_eq!(nums, ["1", "2", "3"], "{t}");
        // 한글 이름이 있어도 열이 맞는지: 각 데이터 줄에서 현재가 끝 위치가 같다
        let ends: Vec<usize> = t
            .lines()
            .skip(2)
            .take(2)
            .map(|l| {
                let before = &l[..l.find(if l[4..].starts_with("AAPL") { "$190.50" } else { "56,500" }).unwrap()];
                width(before)
            })
            .collect();
        assert_eq!(ends[0] + "56,500".len(), ends[1] + "$190.50".len());
    }

    #[test]
    fn table_shows_eps_and_per() {
        let mut kr = row("005930", 174800.0, Some(171700.0));
        kr.currency = "KRW".into();
        kr.eps = Some(31809.0);
        let mut us = row("AAPL", 326.97, Some(327.68));
        us.currency = "USD".into();
        us.eps = Some(8.97);
        let mut loss = row("LOSS", 10.0, None);
        loss.eps = Some(-1.5);
        let t = render_table(&[kr, us, loss, row("XYZ", 1.0, None)], false);
        assert!(t.contains("EPS") && t.contains("PER"), "{t}");
        assert!(t.contains("31,809") && t.contains("5.50"), "{t}");
        assert!(t.contains("$8.97") && t.contains("36.45"), "{t}");
        assert!(t.contains("-$1.50"), "{t}");
        // 적자·EPS 없음이면 PER은 "-"
        let loss_line = t.lines().find(|l| l[4..].starts_with("LOSS")).unwrap();
        assert!(loss_line.split_whitespace().nth(6) == Some("-"), "{loss_line}");
    }

    /// 교과서식 Wilder RSI: 전체 종가로 한 번에 계산
    fn rsi_full(closes: &[f64]) -> f64 {
        let d: Vec<f64> = closes.windows(2).map(|w| w[1] - w[0]).collect();
        let n = RSI_PERIOD as f64;
        let mut g = d[..RSI_PERIOD].iter().map(|x| x.max(0.0)).sum::<f64>() / n;
        let mut l = d[..RSI_PERIOD].iter().map(|x| (-x).max(0.0)).sum::<f64>() / n;
        for x in &d[RSI_PERIOD..] {
            g = (g * (n - 1.0) + x.max(0.0)) / n;
            l = (l * (n - 1.0) + (-x).max(0.0)) / n;
        }
        100.0 - 100.0 / (1.0 + g / l)
    }

    fn wave(n: usize) -> Vec<f64> {
        (0..n).map(|i| 100.0 + (i as f64 * 0.7).sin() * 5.0 + i as f64 * 0.1).collect()
    }

    #[test]
    fn rsi_with_live_price_matches_full_series() {
        let closes = wave(200);
        let t = Tech::from_closes(&closes).unwrap();
        let last = *closes.last().unwrap();
        assert!((t.rsi(last).unwrap() - rsi_full(&closes)).abs() < 1e-9);
        // 현재가가 바뀌면 오늘 종가만 바꾼 것과 같다
        let mut moved = closes.clone();
        *moved.last_mut().unwrap() = last + 3.0;
        assert!((t.rsi(last + 3.0).unwrap() - rsi_full(&moved)).abs() < 1e-9);
        let ma = closes.iter().sum::<f64>() / 200.0;
        assert!((t.ma(last).unwrap() - ma).abs() < 1e-9);
    }

    #[test]
    fn rsi_known_value_and_edges() {
        // 계속 오르기만 하면 100, 그대로면 50
        let up: Vec<f64> = (0..20).map(|i| 100.0 + i as f64).collect();
        assert_eq!(Tech::from_closes(&up).unwrap().rsi(120.0), Some(100.0));
        assert_eq!(Tech::from_closes(&[5.0; 20]).unwrap().rsi(5.0), Some(50.0));
        // 종가 15개(변화 14개 + 오늘)부터 RSI, 200개부터 200일선
        assert!(Tech::from_closes(&wave(15)).unwrap().rsi(100.0).is_none());
        assert!(Tech::from_closes(&wave(16)).unwrap().rsi(100.0).is_some());
        assert!(Tech::from_closes(&wave(199)).unwrap().ma(100.0).is_none());
        assert!(Tech::from_closes(&[1.0, 2.0]).unwrap().rsi(1.0).is_none());
        assert!(Tech::from_closes(&[1.0]).is_none());
    }

    #[test]
    fn parse_daily_builds_tech_from_newest_first() {
        let closes = wave(200);
        let candles: Vec<Value> = closes
            .iter()
            .rev()
            .map(|c| json!({"timestamp": "2026-12-11T00:00:00+09:00", "closePrice": c.to_string()}))
            .collect();
        let d = parse_daily(&json!({ "candles": candles }));
        assert_eq!(d.prev, Some(closes[198]));
        assert_eq!(d.tech, Tech::from_closes(&closes));
        let r = build_row("NVDA", None, Some(&json!({"lastPrice": "120"})), Some(&d));
        assert!(r.rsi().is_some() && r.vs_ma().is_some());
    }

    #[test]
    fn rsi_colored_by_200_day_line() {
        let tech = Tech::from_closes(&wave(200));
        let ma = tech.unwrap().ma(0.0).unwrap() * 200.0 / 199.0; // 현재가 = 나머지 평균이면 선 위·아래 경계 근처
        let mut above = row("UP", ma * 1.2, None);
        above.tech = tech;
        let mut below = row("DN", ma * 0.8, None);
        below.tech = tech;
        assert_eq!(above.vs_ma(), Some(1));
        assert_eq!(below.vs_ma(), Some(-1));
        let t = render_table(&[above.clone(), below.clone(), row("NA", 1.0, None)], true);
        let line = |c: &str| t.lines().find(|l| l.get(4..).is_some_and(|x| x.starts_with(c))).unwrap().to_string();
        let rsi_up = format!("{:.1}", above.rsi().unwrap());
        let rsi_dn = format!("{:.1}", below.rsi().unwrap());
        assert!(line("UP").contains(&format!("\x1b[31m{}{rsi_up}\x1b[0m", " ".repeat(7 - rsi_up.len()))), "{t}");
        assert!(line("DN").contains(&format!("\x1b[34m{}{rsi_dn}\x1b[0m", " ".repeat(7 - rsi_dn.len()))), "{t}");
        assert!(!line("NA").contains("\x1b[31m") && !line("NA").contains("\x1b[34m"), "{t}");
        assert!(render_table(&[above], false).contains("RSI(14)"));
    }

    #[test]
    fn table_shows_ma5_ma20_colored_by_price() {
        let closes: Vec<f64> = (1..=30).map(|i| i as f64).collect();
        let tech = Tech::from_closes(&closes);
        // 5일선 = (26+27+28+29+p)/5, 20일선 = (11..=29 합 + p)/20
        let t = tech.unwrap();
        assert_eq!(t.short_ma(0, 30.0), Some(28.0));
        assert_eq!(t.short_ma(1, 30.0), Some(20.5));
        assert!(Tech::from_closes(&closes[..4]).unwrap().short_ma(0, 1.0).is_none());
        assert!(Tech::from_closes(&closes[..5]).unwrap().short_ma(0, 1.0).is_some());
        let mut mid = row("MID", 25.0, None); // 5일선(27) 아래, 20일선(20.25) 위
        mid.currency = "USD".into();
        mid.tech = tech;
        let tb = render_table(&[mid, row("NA", 1.0, None)], true);
        assert!(tb.contains("MA(5)") && tb.contains("MA(20)"), "{tb}");
        let line = tb.lines().find(|l| l.get(4..).is_some_and(|x| x.starts_with("MID"))).unwrap();
        assert!(line.contains("\x1b[34m     $27.00\x1b[0m"), "{line}");
        assert!(line.contains("\x1b[31m     $20.25\x1b[0m"), "{line}");
        let plain = render_table(&[row("NA", 1.0, None)], false);
        assert_eq!(plain.lines().next().map(width), plain.lines().nth(1).map(width), "{plain}");
    }

    #[test]
    fn trades_update_price_and_clear_close_mark() {
        let d = Daily {
            last: Some((56500.0, "2026-12-11T00:00:00+09:00".into())),
            prev: Some(55800.0),
            ..Default::default()
        };
        let mut rows = vec![build_row("005930", None, None, Some(&d)), row("AAPL", 190.0, Some(195.0))];
        let data = serde_json::json!({"price": "57000", "timestamp": "2026-12-14T09:00:01+09:00", "currency": "KRW"});
        assert_eq!(apply_trade(&mut rows, "trade:kr:005930", &data).as_deref(), Some("2026-12-14T09:00:01+09:00"));
        assert_eq!(rows[0].price, Some(57000.0));
        assert!(!rows[0].from_close);
        assert_eq!(rows[0].base, Some(55800.0)); // 등락 기준은 그대로
        assert!(apply_trade(&mut rows, "orderbook:kr:005930", &data).is_none());
        assert!(apply_trade(&mut rows, "trade:us:MSFT", &data).is_none());
        assert!(apply_trade(&mut rows, "trade:us:aapl", &serde_json::json!({"price": "191.2"})).is_some());
        assert_eq!(rows[1].price, Some(191.2));
    }

    #[test]
    fn rest_resync_keeps_newer_trade() {
        let mut live = row("005930", 57100.0, Some(55800.0));
        live.ts = "2026-12-14T09:00:05+09:00".into();
        let mut rest = row("005930", 57000.0, Some(55800.0));
        rest.ts = "2026-12-14T09:00:01+09:00".into();
        let merged = merge_rest(&[live.clone()], vec![rest.clone()]);
        assert_eq!(merged[0].price, Some(57100.0));
        rest.ts = "2026-12-14T09:01:00+09:00".into();
        rest.price = Some(57200.0);
        assert_eq!(merge_rest(&[live], vec![rest])[0].price, Some(57200.0));
    }

    #[test]
    fn trade_declaration_has_only_trades() {
        let d = trade_declaration("watch-1", &s(&["005930", "AAPL"]));
        assert!(d.contains("trade:kr") && d.contains("trade:us"));
        assert!(!d.contains("orderbook"));
    }

    #[test]
    fn daily_bars_are_refetched_only_after_a_new_session_starts() {
        let d = Daily { last: Some((100.0, "2026-12-18T00:00:00+09:00".into())), prev: Some(99.0), tech: None };
        let p = |ts: &str| json!({"lastPrice": "101", "timestamp": ts});
        assert!(!new_session(&d, Some(&p("2026-12-18T14:30:00+09:00"))), "같은 거래일");
        assert!(new_session(&d, Some(&p("2026-12-21T09:00:01+09:00"))), "다음 거래일 장 시작");
        assert!(!new_session(&d, None), "현재가 없음(휴장·조회 실패)");
        assert!(new_session(&d, Some(&p("?"))), "날짜를 모르면 다시 받음");
    }

    #[test]
    fn long_names_are_clipped() {
        let c = clip("아주아주아주긴종목이름입니다요", 20);
        assert!(width(&c) <= 20, "{c}");
        assert!(c.ends_with('…'));
    }
}

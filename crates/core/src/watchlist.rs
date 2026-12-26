//! 관심종목 목록: 기본 시가총액 상위 목록과 저장 파일 읽기 (toss-ticker watch·sml, kiwoom-ticker sml 공용)
//!
//! 고치기(add/rm/reset)는 `toss-ticker watch`가 한다.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::symbol::normalize_code;

/// 시가총액 상위 목록(`--top N`)의 최대 종목 수
pub const MAX_TOP: usize = 100;

/// 국내·미국 관심종목을 합친 최대 종목 수. 실시간 구독 한도(연결당 100건)에 여유를 둔 값
pub const MAX_TOTAL: usize = 90;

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
    pub fn other(self) -> Self {
        match self {
            Market::Kr => Market::Us,
            Market::Us => Market::Kr,
        }
    }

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

pub fn watchlist_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TOSS_WATCHLIST_FILE") {
        if !p.is_empty() {
            return Some(p.into());
        }
    }
    std::env::var("HOME").ok().map(|h| std::path::Path::new(&h).join(".config/toss/watchlist"))
}

/// 목록별 파일: kr은 기본 파일, us는 같은 자리의 "<파일>-us"
pub fn market_path(m: Market) -> Option<PathBuf> {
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

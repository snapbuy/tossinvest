//! `toss-ticker sml`: 증권시장선(Security Market Line, CAPM)을 터미널에 그린다
//!
//! 종목마다 일봉으로 시장 대비 베타(β)를 구하고, 무위험수익률 rf와 시장수익률 Rm으로
//! SML  E(R) = rf + β·(Rm − rf)  을 그은 뒤, 같은 기간 종목의 실현수익률을 점으로 찍는다.
//! 선보다 위면 위험(β) 대비 초과 성과(젠센 알파 > 0), 아래면 미달.
//!
//! 시장 지수: 토스증권 Open API는 KOSPI·S&P 500 같은 지수 시세를 주지 않아서, 지수를 따라가는
//! ETF 일봉을 시장 대용(proxy)으로 쓴다. 국내 KODEX 200(069500, KOSPI200 추종), 해외 SPY(S&P 500 추종).
//! 국내·해외 종목은 시장·무위험수익률·통화가 달라 SML을 따로 그린다.
//!
//! 실시간: 웹소켓 체결(trade)로 종목·시장 ETF의 오늘 가격을 마지막 종가에 반영해
//! 실현수익률·시장수익률·알파를 다시 그린다. β는 일봉 기준.

use std::{
    collections::HashMap,
    io::{IsTerminal, Write},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::interval;
use toss_ticker::candles::fetch_daily_cached;
use toss_ticker::kiwoom;
use toss_ticker::live::{Background, Event, Live};
use toss_ticker::{api_get, fetch_all, is_kr, normalize_code, trade_declaration, TokenCache, MAX_SUBS_PER_CONN};

use crate::{
    chart::{term_size, Candle},
    quotes, watch,
};

const FETCH_CONCURRENCY: usize = 8;
const MAX_DAYS: usize = 1000;
const MIN_DAYS: usize = 30;
/// 이보다 짧은 기간은 연율화하지 않는다. 16거래일 +30%를 연율화하면 +6,000%가 넘는 식으로
/// 복리 외삽이 터무니없이 커지므로, 짧은 종목은 그 기간 그대로의 수익률·알파로 본다 (약 3개월)
pub const MIN_ANNUALIZE_DAYS: usize = 60;
const MIN_PAIRS: usize = 10; // 수익률 쌍이 이보다 적으면 베타를 믿기 어려워 제외 (갓 상장한 종목도 2주쯤이면 표시)
const TRADING_DAYS: f64 = 252.0;
const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만
const DEFAULT_EVERY_SECS: u64 = 300;
const MIN_EVERY_SECS: u64 = 30;

pub const DEFAULT_DAYS: usize = 250; // 약 1년
pub const DEFAULT_TRAIL: usize = 4; // 궤적 점 개수 (과거 위치)
pub const DEFAULT_TRAIL_STEP: usize = 20; // 궤적 간격(거래일, 약 한 달)
const MAX_TRAIL: usize = 12;
pub const DEFAULT_RF_KR: f64 = 3.6; // 국고채 3년 (2026-12-10 3.63%, 한국은행 ECOS)
pub const DEFAULT_RF_US: f64 = 4.3; // 미 국채 3개월 (2026-11-30 4.32%)
pub const DEFAULT_MARKET_KR: &str = "069500"; // KODEX 200
pub const DEFAULT_MARKET_US: &str = "SPY"; // SPDR S&P 500 ETF

pub const USAGE: &str = "\
사용법: toss-ticker sml [kr|us] [종목...] [옵션]

  증권시장선(SML, CAPM)을 그립니다.
    선:  E(R) = rf + β × (Rm − rf)
    점:  각 종목의 (베타, 같은 기간 실현수익률). 선보다 위면 알파 +, 아래면 알파 −
  종목을 생략하면 관심종목(toss-ticker watch)을 씁니다. 국내·해외가 섞이면 시장별로 따로 그립니다.
    kr   국내 SML만 (관심종목의 국내 종목). 종목 표 옆에 코스피·코스피200 지수·
         코스피200 선물·코스닥 지수 시세 상자를 붙입니다
    us   해외 SML만 (toss-ticker watch us 목록, 기본 미국 시가총액 상위 30). 종목 표 옆에 나스닥100 선물·
         나스닥 종합·S&P 500 지수 시세 상자를 붙입니다
         us는 맨 아래에 토스 원/달러 환율 상자(매매기준율·매수 환율, 1분마다 갱신)도 붙입니다

  옵션:
    -n, --days N       분석 기간(거래일, 기본 250 ≈ 1년, 30~1000)
    --rf PCT           무위험수익률(연 %, 국내·해외 공통으로 지정)
    --rf-kr PCT        국내 무위험수익률 (기본 3.6 — 국고채 3년)
    --rf-us PCT        해외 무위험수익률 (기본 4.3 — 미 국채 3개월)
    --rm PCT           시장수익률(연 %)을 직접 지정 (기본: 같은 기간 시장 ETF 실현수익률)
    --market-kr CODE   국내 시장 대용 종목 (기본 069500 KODEX 200)
    --market-us CODE   해외 시장 대용 종목 (기본 SPY)
    -H, --height N     그래프 높이(줄) (기본: 터미널 높이에 맞춤)
    -t, --trail N      종목마다 과거 위치 N개를 이은 노란 실선 궤적으로 표시 (기본 4, 0이면 끔, 최대 12)
    --trail-step D     궤적 간격(거래일, 기본 20 ≈ 한 달)
    --no-trail         궤적 끄기
    --once             한 번만 그리고 끝냄 (기본은 실시간 갱신)
    -e, --every S      실시간 모드에서 일봉 전체를 다시 받는 주기(초, 기본 300, 최소 30)

  실시간: 터미널에서 실행하면 웹소켓 체결을 받아 오늘 가격으로 각 종목과 시장의 마지막 종가를 고치고
          실현수익률·시장수익률(→ SML 기울기)·알파를 바로 다시 그립니다. β는 일봉 기준이라
          체결마다 크게 변하지 않습니다. 장이 닫혀 있으면 체결이 없어 마지막 종가 기준으로 보입니다.
          파이프로 출력하거나 --once면 한 번만 그림.

  궤적: 같은 길이(-n)의 분석 기간을 D거래일씩 과거로 옮겨 가며 β와 알파를 다시 계산하고,
        그 위치들을 노란 실선으로 이어 지금 위치를 가리키는 화살표로 그립니다.
        점의 높이는 '지금 SML + 그때의 알파'라서, 선에서 멀어지는지 다가오는지(알파 변화)와
        좌우 이동(β 변화)이 보입니다. 실시간 모드에선 화살표 끝(지금 위치)이 체결마다 움직입니다.

  강조: 실시간 화면에서 종목 앞 기호(1~9, A~Z — 소문자로 눌러도 됨)를 누르면 그 종목의 궤적을 굵은 노란색으로,
        기호 둘레에 둥근 테두리(원)를 그립니다 (기호 글자 크기는 그대로). 같은 키를 다시 누르거나 Esc를 누르면 해제.
        국내·해외를 함께 그리면 두 시장에서 같은 기호의 종목이 함께 강조됩니다.

  계산:
    β = Cov(종목 일간수익률, 시장 일간수익률) / Var(시장 일간수익률)  (같은 날짜끼리 맞춤)
    수익률은 기간 수익률을 연율화: (끝/처음)^(252/거래일수) − 1  (수정주가, 배당 미포함)
    단, 60거래일 미만(상장 직후 등)은 연율화하지 않고 그 기간의 수익률·알파를 그대로 표시
    토스 Open API에 지수 시세가 없어 지수 추종 ETF를 시장으로 씁니다.

  시세 상자: 토스 Open API에 지수·선물 시세가 없어 네이버 금융 공개 시세를 10초마다 받습니다.
            선물은 거래소 규정상 지연 시세(코스피200 보통 20분, CME 나스닥100 10분)이며
            체결 시각(한국 시각)을 함께 표시합니다.

  예: toss-ticker sml
      toss-ticker sml kr
      toss-ticker sml us
      toss-ticker sml 005930 000660 035420 -n 500
      toss-ticker sml NVDA AAPL TSLA --rf-us 4.0";

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug)]
pub struct Opts {
    list: Option<watch::Market>, // sml kr / sml us
    symbols: Vec<String>,
    days: usize,
    rf_kr: f64,
    rf_us: f64,
    rm: Option<f64>,
    market_kr: String,
    market_us: String,
    height: Option<usize>,
    once: bool,
    every: u64,
    trail: usize,
    trail_step: usize,
}

/// 분석 기간과 궤적 설정
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub days: usize,       // 분석 기간(거래일)
    pub trail: usize,      // 궤적 점 개수 (0이면 없음)
    pub trail_step: usize, // 궤적 간격(거래일)
}

impl Window {
    /// 받을 일봉 개수: 분석 기간 + 궤적만큼 더 과거
    pub fn fetch_count(&self) -> usize {
        self.days + 1 + self.trail * self.trail_step
    }
}

impl Opts {
    fn window(&self) -> Window {
        Window { days: self.days, trail: self.trail, trail_step: self.trail_step }
    }
}

fn pct(name: &str, s: &str) -> Result<f64> {
    let v: f64 = s.trim_end_matches('%').parse().map_err(|_| anyhow!("{name}는 연 % 숫자입니다 (예: 3.5): {s}"))?;
    if !v.is_finite() || v.abs() > 100.0 {
        bail!("{name} 값이 이상합니다: {s}");
    }
    Ok(v)
}

pub fn parse_args(args: &[String]) -> Result<Opts> {
    let mut o = Opts {
        list: None,
        symbols: Vec::new(),
        days: DEFAULT_DAYS,
        rf_kr: DEFAULT_RF_KR,
        rf_us: DEFAULT_RF_US,
        rm: None,
        market_kr: DEFAULT_MARKET_KR.into(),
        market_us: DEFAULT_MARKET_US.into(),
        height: None,
        once: false,
        every: DEFAULT_EVERY_SECS,
        trail: DEFAULT_TRAIL,
        trail_step: DEFAULT_TRAIL_STEP,
    };
    let args = match args.first().map(|a| a.to_lowercase()).as_deref() {
        Some("kr") => {
            o.list = Some(watch::Market::Kr);
            &args[1..]
        }
        Some("us") => {
            o.list = Some(watch::Market::Us);
            &args[1..]
        }
        _ => args,
    };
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
                o.days = n.clamp(MIN_DAYS, MAX_DAYS);
            }
            "--rf" => {
                let v = pct(a, &value(a)?)?;
                o.rf_kr = v;
                o.rf_us = v;
            }
            "--rf-kr" => o.rf_kr = pct(a, &value(a)?)?,
            "--rf-us" => o.rf_us = pct(a, &value(a)?)?,
            "--rm" => o.rm = Some(pct(a, &value(a)?)?),
            "--market-kr" => o.market_kr = normalize_code(&value(a)?),
            "--market-us" => o.market_us = normalize_code(&value(a)?),
            "-H" | "--height" => {
                let h: usize = value(a)?.parse().map_err(|_| anyhow!("--height는 숫자"))?;
                o.height = Some(h.clamp(8, 80));
            }
            "--once" => o.once = true,
            "--no-trail" => o.trail = 0,
            "-t" | "--trail" => {
                let n: usize = value(a)?.parse().map_err(|_| anyhow!("--trail은 숫자"))?;
                o.trail = n.min(MAX_TRAIL);
            }
            "--trail-step" => {
                let n: usize = value(a)?.parse().map_err(|_| anyhow!("--trail-step은 숫자(거래일)"))?;
                o.trail_step = n.clamp(1, 120);
            }
            "-e" | "--every" => {
                let v: u64 = value(a)?.parse().map_err(|_| anyhow!("--every는 숫자(초)"))?;
                o.every = v.max(MIN_EVERY_SECS);
            }
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            s => {
                for c in watch::split_codes(s) {
                    let c = normalize_code(&c);
                    if !o.symbols.contains(&c) {
                        o.symbols.push(c);
                    }
                }
            }
        }
    }
    if !is_kr(&o.market_kr) {
        bail!("--market-kr는 국내 종목코드여야 합니다: {}", o.market_kr);
    }
    if is_kr(&o.market_us) {
        bail!("--market-us는 해외 티커여야 합니다: {}", o.market_us);
    }
    Ok(o)
}

// ───────────────────────── 계산 ─────────────────────────

/// 날짜 키 (타임스탬프 앞 10자리)
fn day(ts: &str) -> &str {
    ts.get(..10).unwrap_or(ts)
}

/// 두 종목 모두 거래한 날짜만 남겨 (종목 종가, 시장 종가) 쌍을 오래된 순으로. 입력은 오래된 봉이 먼저.
pub fn align(stock: &[Candle], market: &[Candle]) -> Vec<(f64, f64)> {
    let s: HashMap<&str, f64> = stock.iter().map(|c| (day(&c.ts), c.c)).collect();
    market.iter().filter_map(|m| s.get(day(&m.ts)).map(|&p| (p, m.c))).filter(|(p, m)| *p > 0.0 && *m > 0.0).collect()
}

/// 종가 쌍 → 일간 수익률 쌍
pub fn returns(closes: &[(f64, f64)]) -> Vec<(f64, f64)> {
    closes.windows(2).map(|w| (w[1].0 / w[0].0 - 1.0, w[1].1 / w[0].1 - 1.0)).collect()
}

/// (β, R²). 시장 분산이 0이면 None
pub fn beta(rets: &[(f64, f64)]) -> Option<(f64, f64)> {
    let n = rets.len() as f64;
    if rets.len() < 2 {
        return None;
    }
    let (mx, my) = rets.iter().fold((0.0, 0.0), |(a, b), (s, m)| (a + m, b + s));
    let (mm, ms) = (mx / n, my / n);
    let (mut cov, mut vm, mut vs) = (0.0, 0.0, 0.0);
    for (s, m) in rets {
        cov += (s - ms) * (m - mm);
        vm += (m - mm) * (m - mm);
        vs += (s - ms) * (s - ms);
    }
    if vm <= 0.0 {
        return None;
    }
    let b = cov / vm;
    let r2 = if vs > 0.0 { cov * cov / (vm * vs) } else { 0.0 };
    Some((b, r2))
}

/// 처음→끝 가격의 기간 수익률을 연율화 (n = 일간 수익률 개수)
pub fn annualize(first: f64, last: f64, n: usize) -> f64 {
    if first <= 0.0 || n == 0 {
        return 0.0;
    }
    (last / first).powf(TRADING_DAYS / n as f64) - 1.0
}

#[derive(Clone, Debug)]
pub struct Point {
    pub code: String,
    pub name: String,
    pub beta: f64,
    pub r2: f64,
    pub ret: f64,               // 실현수익률 (소수). periodic이면 기간 수익률, 아니면 연율화
    pub mret: f64,              // 같은 기간 시장수익률 (ret과 같은 단위)
    pub days: usize,            // 쓰인 일간 수익률 개수
    pub short: bool,            // 시장보다 짧은 기간 (상장 후 기간 등)
    pub periodic: bool,         // 기간이 짧아(MIN_ANNUALIZE_DAYS 미만) 연율화하지 않음
    pub trail: Vec<(f64, f64)>, // 과거 (β, 알파), 오래된 것이 먼저. 지금 위치는 포함하지 않음
    pub price: f64,             // 현재가 (종목 마지막 봉 종가, 실시간 체결 반영)
    pub chg: Option<f64>,       // 전일 종가 대비 등락률 (소수). 봉이 하나뿐이면 None
}

/// 시장 하나의 SML
pub struct Sml {
    pub title: String,
    pub market: String,
    pub rf: f64, // 소수
    pub rm: f64, // 소수
    pub rm_given: bool,
    pub period: (String, String),
    pub days: usize,
    pub points: Vec<Point>,
    pub skipped: Vec<(String, String)>, // (종목, 이유)
}

impl Sml {
    pub fn expected(&self, beta: f64) -> f64 {
        self.rf + beta * (self.rm - self.rf)
    }

    /// 종목 자신의 기간으로 본 SML 기대수익률 (p.ret과 같은 단위).
    /// 기간이 짧은 종목은 시장수익률도 같은 기간 값으로 맞추고, 연율화하지 않는 종목은 rf도 그 기간 몫으로 줄인다
    pub fn expected_for(&self, p: &Point) -> f64 {
        let to_period = |annual: f64| (1.0 + annual).powf(p.days as f64 / TRADING_DAYS) - 1.0;
        let rf = if p.periodic { to_period(self.rf) } else { self.rf };
        let rm = match (self.rm_given, p.short, p.periodic) {
            (true, _, true) => to_period(self.rm),
            (true, _, false) | (false, false, _) => self.rm,
            (false, true, _) => p.mret,
        };
        rf + p.beta * (rm - rf)
    }

    /// 젠센 알파 (p.ret과 같은 단위)
    pub fn alpha(&self, p: &Point) -> f64 {
        p.ret - self.expected_for(p)
    }

    /// 그래프 위치: 연율 SML 위에서 알파만큼 위/아래. 전체 기간 종목은 실현수익률과 같고,
    /// 짧은 종목은 선과의 거리가 자기 기간 알파가 되도록 놓는다
    pub fn plot_y(&self, p: &Point) -> f64 {
        self.expected(p.beta) + self.alpha(p)
    }
}

/// 종목 하나의 점. 데이터가 부족하면 Err(이유)
pub fn point(code: &str, name: &str, stock: &[Candle], market: &[Candle]) -> std::result::Result<Point, String> {
    let closes = align(stock, market);
    let rets = returns(&closes);
    if rets.len() < MIN_PAIRS {
        return Err(format!("겹치는 거래일 부족 ({}일, 최소 {MIN_PAIRS}일)", rets.len()));
    }
    let (b, r2) = beta(&rets).ok_or_else(|| "시장 수익률 분산이 0".to_string())?;
    let n = rets.len();
    let (first, last) = (closes[0], closes[closes.len() - 1]);
    let periodic = n < MIN_ANNUALIZE_DAYS;
    let (ret, mret) = if periodic {
        (last.0 / first.0 - 1.0, last.1 / first.1 - 1.0)
    } else {
        (annualize(first.0, last.0, n), annualize(first.1, last.1, n))
    };
    // 현재가·등락률은 분석 기간과 상관없이 종목 자신의 마지막 두 봉으로
    let price = stock.last().map(|c| c.c).unwrap_or(0.0);
    let chg = match stock {
        [.., prev, last] if prev.c > 0.0 => Some(last.c / prev.c - 1.0),
        _ => None,
    };
    Ok(Point {
        code: code.to_string(),
        name: name.to_string(),
        beta: b,
        r2,
        ret,
        mret,
        days: n,
        short: n + 5 < market.len().saturating_sub(1),
        periodic,
        trail: Vec::new(),
        price,
        chg,
    })
}

pub mod alpha;
mod render;
#[cfg(test)]
use render::{arrow, disp_w, line_cells, marker, render};
use render::{marker_index, render_parts};

// ───────────────────────── 키 입력 ─────────────────────────

/// 그래프에서 누른 키
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Pick(usize), // 종목 기호(1~9, A~Z. 소문자로 눌러도 같음) → 종목 번호
    Clear,       // Esc
}

/// 한 번에 읽은 바이트 → 키. Esc 하나만 오면 해제, 화살표 같은 이스케이프 열은 무시
pub fn parse_keys(buf: &[u8]) -> Option<Key> {
    match buf {
        [] => None,
        [0x1b] => Some(Key::Clear),
        [0x1b, ..] => None,
        // 대소문자 구분 없이 대문자 기호(A~Z)로: Shift 없이 소문자로 눌러도 됨 (m은 시장 표시라 없음)
        _ => buf.iter().rev().find_map(|&b| marker_index((b as char).to_ascii_uppercase())).map(Key::Pick),
    }
}

/// 선택 상태 갱신: 같은 기호를 다시 누르면 해제
pub fn apply_key(sel: Option<usize>, k: Key) -> Option<usize> {
    match k {
        Key::Pick(i) if sel == Some(i) => None,
        Key::Pick(i) => Some(i),
        Key::Clear => None,
    }
}

/// 터미널을 한 글자씩·에코 없이 읽게 바꾸고, 끝날 때(Ctrl+C 포함) 원래 설정으로 돌린다
struct TtyKeys {
    saved: String,
}

impl TtyKeys {
    fn stty(args: &[&str]) -> Option<String> {
        let tty = std::fs::File::open("/dev/tty").ok()?;
        let out = std::process::Command::new("stty").args(args).stdin(tty).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// 키 수신 채널. 터미널이 없거나 stty가 실패하면 None (키 없이 동작)
    fn start() -> Option<(TtyKeys, tokio::sync::mpsc::UnboundedReceiver<Key>)> {
        use std::io::Read;
        let saved = Self::stty(&["-g"])?;
        Self::stty(&["-icanon", "-echo", "min", "1"])?;
        let guard = TtyKeys { saved };
        let mut tty = std::fs::File::open("/dev/tty").ok()?;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 32];
            while let Ok(n) = tty.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if let Some(k) = parse_keys(&buf[..n]) {
                    if tx.send(k).is_err() {
                        break;
                    }
                }
            }
        });
        Some((guard, rx))
    }
}

impl Drop for TtyKeys {
    fn drop(&mut self) {
        let _ = Self::stty(&[&self.saved]);
    }
}

// ───────────────────────── 데이터 ─────────────────────────

/// 토스 원/달러 환율 (시세 상자용)
async fn fetch_fx(http: &reqwest::Client, auth: &mut TokenCache) -> Result<quotes::Fx> {
    let v = api_get(http, auth, quotes::FX_PATH, quotes::FX_QUERY).await?;
    quotes::parse_fx(&v).ok_or_else(|| anyhow!("토스 환율 응답 형식이 바뀜"))
}

/// 시장 하나(국내/해외)의 원자료. 실시간 체결은 이 봉들의 마지막 종가를 고친다
#[derive(Clone)]
pub struct Group {
    pub label: &'static str,
    pub mcode: String,
    pub rf: f64, // 소수
    pub market: Vec<Candle>,
    pub stocks: Vec<(String, Vec<Candle>)>,
    pub errors: Vec<(String, String)>, // 조회 실패
    pub window: Window,
}

impl Group {
    fn codes(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.mcode).chain(self.stocks.iter().map(|(c, _)| c))
    }
}

/// 체결 1건을 일봉에 반영. 같은 날이면 마지막 봉의 종가·고저를 고치고, 국내 종목에서 날짜가 바뀌었으면
/// 오늘 봉을 새로 붙인다(가장 오래된 봉은 버려 기간 유지). 해외는 일봉 날짜 경계가 KST와 달라
/// 마지막 봉만 고치고 새 봉은 REST 재동기화 때 붙인다. 반영했으면 true
pub fn apply_live(cs: &mut Vec<Candle>, price: f64, ts: &str, kr: bool) -> bool {
    if price <= 0.0 || ts.len() < 10 {
        return false;
    }
    let Some(last) = cs.last() else { return false };
    let (today, last_day) = (day(ts), day(&last.ts).to_string());
    if kr && today > last_day.as_str() {
        cs.push(Candle { ts: ts.to_string(), o: price, h: price, l: price, c: price, v: 0.0 });
        cs.remove(0);
        return true;
    }
    if kr && today < last_day.as_str() {
        return false; // 늦게 온 이전 날 체결
    }
    let c = cs.last_mut().expect("비어 있지 않음");
    c.c = price;
    c.h = c.h.max(price);
    c.l = c.l.min(price);
    true
}

impl Group {
    /// 체결 메시지를 해당 종목(또는 시장 ETF) 봉에 반영
    fn apply(&mut self, code: &str, price: f64, ts: &str) -> bool {
        let kr = is_kr(code);
        let mut hit = false;
        if self.mcode == code {
            hit |= apply_live(&mut self.market, price, ts, kr);
        }
        for (c, cs) in self.stocks.iter_mut() {
            if c == code {
                hit |= apply_live(cs, price, ts, kr);
            }
        }
        hit
    }
}

/// 원자료 → 그릴 SML (마지막 분석 기간) + 종목별 궤적
pub fn build(g: &Group, names: &HashMap<String, String>, rm: Option<f64>) -> Sml {
    let len = g.market.len();
    let mut s = build_at(g, names, rm, len);
    let w = g.window;
    for k in (1..=w.trail).rev() {
        let Some(end) = len.checked_sub(k * w.trail_step) else { continue };
        if end < MIN_PAIRS + 1 {
            continue;
        }
        let past = build_at(g, names, rm, end);
        for p in s.points.iter_mut() {
            if let Some(q) = past.points.iter().find(|q| q.code == p.code) {
                p.trail.push((q.beta, past.alpha(q)));
            }
        }
    }
    s
}

/// 시장 봉 end개째까지에서 분석 기간(days+1개)만 잘라 계산한 SML
pub fn build_at(g: &Group, names: &HashMap<String, String>, rm: Option<f64>, end: usize) -> Sml {
    let end = end.min(g.market.len());
    let start = end.saturating_sub(g.window.days + 1);
    let m = &g.market[start..end];
    let n = m.len().saturating_sub(1);
    let mret = if n > 0 { annualize(m[0].c, m[n].c, n) } else { 0.0 };
    let mut s = Sml {
        title: format!("증권시장선 · {}", g.label),
        market: format!("{} {}", names.get(&g.mcode).cloned().unwrap_or_default(), g.mcode).trim().to_string(),
        rf: g.rf,
        rm: rm.map(|v| v / 100.0).unwrap_or(mret),
        rm_given: rm.is_some(),
        period: (
            m.first().map(|c| day(&c.ts).to_string()).unwrap_or_default(),
            m.last().map(|c| day(&c.ts).to_string()).unwrap_or_default(),
        ),
        days: n,
        points: Vec::new(),
        skipped: Vec::new(),
    };
    // 분석 기간 끝 이후의 종목 봉은 쓰지 않는다 (align은 시장 날짜만 보므로 자동으로 빠짐)
    for (code, cs) in &g.stocks {
        if *code == g.mcode {
            s.skipped.push((code.clone(), "시장 대용 종목 자체 (β=1)".into()));
            continue;
        }
        let name = names.get(code).cloned().unwrap_or_default();
        match point(code, &name, cs, m) {
            Ok(p) => s.points.push(p),
            Err(why) => s.skipped.push((code.clone(), why)),
        }
    }
    s.skipped.extend(g.errors.iter().cloned());
    s
}

async fn load_group(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    spec: &Spec,
    w: Window,
    prev: Option<&Group>,
) -> Result<(Group, Vec<String>)> {
    let (label, mcode, rf_pct, codes) = spec;
    let count = w.fetch_count();
    let token = auth.get().await?;
    let market = match fetch_daily_cached(http, &token, mcode, count).await {
        Err(e) if toss_ticker::is_unauthorized(&e) => {
            auth.invalidate();
            let token = auth.get().await?;
            fetch_daily_cached(http, &token, mcode, count).await?
        }
        r => r?,
    };
    if market.len() < MIN_PAIRS + 1 {
        bail!("시장 대용 {mcode}의 일봉이 부족합니다 ({}개)", market.len());
    }
    let mut g = Group {
        label,
        mcode: mcode.to_string(),
        rf: rf_pct / 100.0,
        market,
        stocks: Vec::new(),
        errors: Vec::new(),
        window: w,
    };
    let results = fetch_all(auth, codes.to_vec(), FETCH_CONCURRENCY, |code, token| async move {
        fetch_daily_cached(http, &token, &code, count).await
    })
    .await;
    let stale = collect_results(&mut g, results, prev);
    Ok((g, stale))
}

/// 종목별 조회 결과를 그룹에 담는다. 실패한 종목은 이전 화면(`prev`)에 일봉이 있으면 그것을 그대로
/// 써서 가끔 나는 404 등으로 점이 사라졌다 나타나지 않게 한다. 이전 값을 쓴 종목 목록을 돌려준다.
fn collect_results(g: &mut Group, results: Vec<(String, Result<Vec<Candle>>)>, prev: Option<&Group>) -> Vec<String> {
    let mut stale = Vec::new();
    for (code, result) in results {
        match result {
            Ok(cs) => g.stocks.push((code, cs)),
            Err(e) => match prev.and_then(|p| p.stocks.iter().find(|(c, _)| *c == code)) {
                Some((_, cs)) => {
                    g.stocks.push((code.clone(), cs.clone()));
                    stale.push(code);
                }
                None => g.errors.push((code, format!("일봉 조회 실패: {e:#}"))),
            },
        }
    }
    stale
}

/// 표와 시세 상자 사이 칸 수: 표의 열 간격(숫자 열 사이 약 4칸)의 2배
const BOX_GAP: usize = 8;

/// 전체 화면 (그룹별 그래프 + 표). `board`가 있으면 그 시장(kr/us) 표 옆에 시세 상자
#[allow(clippy::too_many_arguments)] // 화면 하나를 그리는 데 필요한 값들이라 묶어도 읽기만 어려워짐
fn screen(
    groups: &[Group],
    names: &HashMap<String, String>,
    o: &Opts,
    color: bool,
    board: Option<(watch::Market, &quotes::Board)>,
    size: (usize, usize),
    top: usize,
    sel: Option<usize>,
) -> String {
    let (tw, th) = size;
    let n = groups.len().max(1);
    // 그룹 사이 빈 줄과 위쪽 상태줄(top)을 빼고 그룹마다 나눠 가짐
    let avail = th.saturating_sub(top + n - 1) / n;
    let mut out = String::new();
    for (i, g) in groups.iter().enumerate() {
        let s = build(g, names, o.rm);
        // 그래프 높이 외의 줄: 그래프 머리 3 + 축·라벨·β·범례·빈 줄 5 + 표 머리 1 + 종목·제외 종목
        let reserve = 9 + s.points.len() + s.skipped.len();
        let mut h = o.height.unwrap_or_else(|| avail.saturating_sub(reserve).clamp(8, 30));
        let w = tw.min(140);
        let bx = board.filter(|(m, _)| (*m == watch::Market::Kr) == is_kr(&g.mcode)).map(|(_, b)| b.render(color));
        let (mut graph, mut table) = render_parts(&s, w, h, color, sel);
        if let Some(bx) = bx {
            let pair = 1 + s.points.len() + s.skipped.len();
            let mut joined = quotes::beside(&table, pair, &bx, tw, BOX_GAP);
            // 상자 때문에 늘어난 줄만큼 그래프를 줄여 한 화면에 맞춤
            let extra = joined.lines().count().saturating_sub(table.lines().count());
            if extra > 0 && o.height.is_none() && h > 8 {
                h = h.saturating_sub(extra).max(8);
                (graph, table) = render_parts(&s, w, h, color, sel);
                joined = quotes::beside(&table, pair, &bx, tw, BOX_GAP);
            }
            table = joined;
        }
        out += &graph;
        out += &table;
        if i + 1 < groups.len() {
            out.push('\n');
        }
    }
    out
}

type Spec = (&'static str, String, f64, Vec<String>);

async fn load_all(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    specs: &[Spec],
    w: Window,
    progress: bool,
) -> Result<Vec<Group>> {
    // 시장(국내·해외)과 시장 대용 ETF를 따로 차례로 받지 않고, 모든 종목을 한 번에 동시에 받는다
    let mut codes: Vec<String> = Vec::new();
    for (_, mcode, _, stocks) in specs {
        for c in std::iter::once(mcode).chain(stocks) {
            if !codes.contains(c) {
                codes.push(c.clone());
            }
        }
    }
    if progress {
        eprint!("일봉 받는 중… ({}종목)\x1b[K\r", codes.len());
    }
    let count = w.fetch_count();
    let results = fetch_all(auth, codes, FETCH_CONCURRENCY, |code, token| async move {
        fetch_daily_cached(http, &token, &code, count).await
    })
    .await;
    if progress {
        eprint!("\x1b[K");
    }
    let by: HashMap<String, std::result::Result<Vec<Candle>, String>> =
        results.into_iter().map(|(c, r)| (c, r.map_err(|e| format!("{e:#}")))).collect();
    let get = |c: &str| by.get(c).cloned().unwrap_or_else(|| Err("결과 없음".into()));
    let mut groups = Vec::new();
    for (label, mcode, rf_pct, stocks) in specs {
        let market = get(mcode).map_err(|e| anyhow!("시장 대용 {mcode} 일봉 조회 실패: {e}"))?;
        if market.len() < MIN_PAIRS + 1 {
            bail!("시장 대용 {mcode}의 일봉이 부족합니다 ({}개)", market.len());
        }
        let mut g = Group {
            label,
            mcode: mcode.clone(),
            rf: rf_pct / 100.0,
            market,
            stocks: Vec::new(),
            errors: Vec::new(),
            window: w,
        };
        let rs = stocks.iter().map(|c| (c.clone(), get(c).map_err(|e| anyhow!(e)))).collect();
        collect_results(&mut g, rs, None);
        groups.push(g);
    }
    Ok(groups)
}

/// 주기적 재동기화. 시장 하나가 통째로 실패하면 그 시장은 이전 화면을 그대로 두고, 종목 하나가 실패하면
/// 그 종목만 이전 일봉을 쓴다. (새 그룹들, 상태줄에 보일 문구 — 문제가 없으면 빈 문자열)
async fn resync_groups(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    specs: &[Spec],
    w: Window,
    prev: &[Group],
) -> (Vec<Group>, String) {
    let mut groups = Vec::new();
    let mut notes = Vec::new();
    for (i, spec) in specs.iter().enumerate() {
        let old = prev.get(i);
        match load_group(http, auth, spec, w, old).await {
            Ok((g, stale)) => {
                if !stale.is_empty() {
                    notes.push(format!("{} 조회 실패로 이전 일봉 유지", stale.join(", ")));
                }
                groups.push(g);
            }
            Err(e) => {
                notes.push(format!("{} 일봉 재동기화 실패: {e:#} — 이전 화면 유지", spec.0));
                if let Some(g) = old {
                    groups.push(g.clone());
                }
            }
        }
    }
    (groups, notes.join(" · "))
}

/// 그릴 종목: 인자로 준 종목, 없으면 목록(kr/us, 기본 관심종목). kr·us면 그 시장 종목만 남긴다
fn pick_symbols(o: &Opts, load: impl Fn(watch::Market) -> Vec<String>) -> Result<Vec<String>> {
    let mut symbols = o.symbols.clone();
    if symbols.is_empty() {
        symbols = load(o.list.unwrap_or_default());
    }
    match o.list {
        Some(watch::Market::Kr) => symbols.retain(|c| is_kr(c)),
        Some(watch::Market::Us) => symbols.retain(|c| !is_kr(c)),
        None => {}
    }
    if symbols.is_empty() {
        let which = match o.list {
            Some(watch::Market::Kr) => "국내 ",
            Some(watch::Market::Us) => "해외 ",
            None => "",
        };
        bail!("{which}종목이 없습니다. `toss-ticker sml 005930 000660`처럼 주거나 `toss-ticker watch add ...`로 관심종목을 추가하세요\n\n{USAGE}");
    }
    Ok(symbols)
}

/// 키움 실시간 업종지수 작업이 보내는 일
enum KwEv {
    /// 연결 상태 문구 (헤더에 표시). `off`면 지수 상자를 네이버로 되돌림
    Status {
        text: String,
        off: bool,
    },
    Real(kiwoom::RealData),
}

/// 키움 키가 있으면 업종지수(`0J`) 실시간을 백그라운드에서 받는다. 키가 없거나
/// `TOSS_KIWOOM_INDEX=off`면 None (네이버만).
///
/// 키움은 앱키당 웹소켓 하나라, 같은 키로 두 번 접속하면 먼저 붙은 쪽이 끊긴다. 그래서
///   - kiwoom-ticker가 실행 중이면([`kiwoom::ticker_running`]) 접속하지 않고 네이버를 쓴다.
///   - 지수를 키움으로 받는 sml 창은 하나만 ([`kiwoom::try_index_lock`]). 나머지 창은 네이버.
///   - 접속해 있는 동안 kiwoom-ticker가 뜨면 서버가 이쪽을 닫는다(Replaced). 다시 붙지 않고 네이버로
///     돌아갔다가, kiwoom-ticker가 끝나면 [`KIWOOM_RETRY`]마다 확인해서 다시 붙는다.
fn spawn_kiwoom_index(codes: Vec<&'static str>) -> Option<mpsc::UnboundedReceiver<KwEv>> {
    if codes.is_empty() || std::env::var("TOSS_KIWOOM_INDEX").is_ok_and(|v| matches!(v.trim(), "off" | "0" | "false")) {
        return None;
    }
    let cfg = kiwoom::Config::from_env().ok()?;
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let status = |text: &str, off: bool| KwEv::Status { text: text.to_string(), off };
        let mut tokens: Option<kiwoom::TokenManager> = None;
        let mut _index_lock: Option<std::fs::File> = None;
        let mut first = true;
        loop {
            if !first {
                tokio::time::sleep(KIWOOM_RETRY).await;
                if tx.is_closed() {
                    return;
                }
            }
            first = false;
            if _index_lock.is_none() {
                _index_lock = kiwoom::try_index_lock();
                if _index_lock.is_none() {
                    let _ = tx.send(status("키움 지수는 다른 sml 창이 받는 중 · 이 창은 네이버", true));
                    continue;
                }
            }
            if kiwoom::ticker_running() {
                let _ =
                    tx.send(status("kiwoom-ticker 실행 중이라 키움 지수 쉼 (같은 키 연결 하나) · 네이버 사용", true));
                continue;
            }
            if tokens.is_none() {
                match kiwoom::TokenManager::start(cfg.clone()).await {
                    Ok(t) => tokens = Some(t),
                    Err(e) => {
                        let _ = tx.send(status(&format!("키움 지수 꺼짐 ({e:#}) · 네이버 사용"), true));
                        return;
                    }
                }
            }
            let t = tokens.clone().expect("위에서 받음");
            let (rt, mut ev) = kiwoom::Realtime::spawn(t.clone(), t.config().ws_url());
            rt.register("9", &codes, &[quotes::KIWOOM_INDEX_TYPE]);
            while let Some(e) = ev.recv().await {
                let msg = match e {
                    kiwoom::Event::Connected => status("키움 지수 실시간", false),
                    kiwoom::Event::Disconnected(r) => {
                        status(&format!("키움 지수 끊김, 다시 접속 중 ({r}) · 네이버 사용"), true)
                    }
                    kiwoom::Event::Notice(n) => status(&format!("키움 지수: {n}"), false),
                    kiwoom::Event::Replaced(_) => {
                        let _ =
                            tx.send(status("다른 프로그램이 같은 키움 키로 접속해 키움 지수 쉼 · 네이버 사용", true));
                        break;
                    }
                    kiwoom::Event::Real(r) => KwEv::Real(r),
                };
                if tx.send(msg).is_err() {
                    rt.shutdown();
                    return;
                }
            }
            rt.shutdown();
        }
    });
    Some(rx)
}

/// 키움 지수를 쉬는 동안(kiwoom-ticker 실행 중 등) 다시 확인하는 간격
const KIWOOM_RETRY: Duration = Duration::from_secs(60);

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let symbols = pick_symbols(&o, |m| watch::load_market(m).unwrap_or_default())?;
    let http = reqwest::Client::builder().timeout(Duration::from_secs(15)).build()?;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let once = o.once || !tty;

    let specs: Vec<Spec> = [
        ("국내", o.market_kr.clone(), o.rf_kr, symbols.iter().filter(|c| is_kr(c)).cloned().collect::<Vec<_>>()),
        ("해외", o.market_us.clone(), o.rf_us, symbols.iter().filter(|c| !is_kr(c)).cloned().collect()),
    ]
    .into_iter()
    .filter(|g| !g.3.is_empty())
    .collect();

    let mut all: Vec<String> = symbols.clone();
    all.extend(specs.iter().map(|g| g.1.clone()));
    let names = toss_ticker::fetch_names(&http, &mut auth, &all).await;

    // sml kr|us: 표 옆 지수·선물 시세 상자 (네이버 공개 시세, 토스 API에는 지수·선물이 없음)
    let mut board = o.list.map(|m| {
        let board = match m {
            watch::Market::Kr => quotes::Board::new(quotes::KR),
            watch::Market::Us => quotes::Board::new(quotes::US).with_fx(), // 환율 상자는 해외만
        };
        (m, board)
    });
    let quote_http = if board.is_some() { Some(quotes::client()?) } else { None };
    let mut fx_at = Instant::now();
    if let (Some(h), Some((_, b))) = (&quote_http, board.as_mut()) {
        b.refresh(h).await;
        if b.fx.is_some() {
            b.set_fx(fetch_fx(&http, &mut auth).await);
        }
    }

    let mut groups = load_all(&http, &mut auth, &specs, o.window(), tty).await?;
    if once {
        print!("{}", screen(&groups, &names, &o, color, board.as_ref().map(|(m, b)| (*m, b)), term_size(), 1, None));
        return Ok(());
    }
    // 국내 지수는 키움 키가 있으면 키움 실시간 업종지수로 (선물·미국 지수는 키움에 없음)
    let mut kw_rx = board.as_ref().and_then(|(_, b)| spawn_kiwoom_index(b.kiwoom_codes()));
    let mut kw_status = String::new();
    let mut quote_tick = interval(Duration::from_secs(quotes::POLL_SECS));
    quote_tick.tick().await; // 방금 받았으므로 첫 tick 소비

    // ── 실시간: 베타는 일봉으로 두고, 오늘 체결가로 마지막 종가를 고쳐 실현수익률·시장수익률·알파를 다시 그림 ──
    // 장이 닫혀 있으면 체결이 오지 않으므로 마지막 종가 그대로. 주기적으로 일봉 전체를 다시 받아 새 날 봉을 붙임.
    let mut live: Vec<String> = Vec::new();
    for g in &groups {
        for c in g.codes() {
            if !live.contains(c) {
                live.push(c.clone());
            }
        }
    }
    live.truncate(MAX_SUBS_PER_CONN);
    let (dim, rst) = if color { ("\x1b[2m", "\x1b[0m") } else { ("", "") };
    let mut rest_status = String::new();
    let mut last_trade: Option<String> = None;
    let mut rest = Background::new(auth);
    let mut live = Live::new(trade_declaration("sml-1", &live))
        .waiting_text("실시간 연결됨 · 체결 대기 중 (장이 닫혀 있으면 마지막 종가 기준)");
    let mut dirty = true;
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut resync = interval(Duration::from_secs(o.every));
    resync.tick().await; // 방금 받았으므로 첫 tick 소비

    // 터미널 크기는 stty를 띄워 읽으므로 매 프레임이 아니라 1초마다 확인. 바뀌면 지우고 다시 그림
    let mut size = term_size();
    let mut size_checked = Instant::now();
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    // 종목 기호 키로 강조할 종목 고르기 (_keys가 사라질 때 터미널 설정 복구)
    let (_keys, mut key_rx) = match TtyKeys::start() {
        Some((k, rx)) => (Some(k), Some(rx)),
        None => (None, None),
    };
    let mut sel: Option<usize> = None;

    loop {
        // REST 재동기화가 토큰 캐시를 빌려 간 동안에는 재연결을 미룬다 (조회가 끝나면 곧바로)
        if let Some(auth) = rest.state() {
            if live.ensure(auth).await.is_some() {
                dirty = true;
            }
        }

        tokio::select! {
            _ = frame.tick() => {
                if size_checked.elapsed() >= Duration::from_secs(1) {
                    let new = term_size();
                    if new != size {
                        size = new;
                        print!("\x1b[2J");
                        dirty = true;
                    }
                    size_checked = Instant::now();
                }
                if dirty {
                    let status = live.status();
                    let live_s = match &last_trade {
                        Some(t) if status == "실시간" => format!("● 실시간 · 마지막 체결 {}", t.get(11..19).unwrap_or(t)),
                        Some(t) => format!("○ {status} · 마지막 체결 {}", t.get(11..19).unwrap_or(t)),
                        None => format!("○ {status}"),
                    };
                    let mut scr = format!(
                        "{dim}{live_s} · 일봉 재동기화 {}초 · β는 일봉 기준, 오늘 체결가로 수익률·알파 갱신 · 기호 키로 종목 강조(Esc 해제) · Ctrl+C 종료{rst}\n",
                        o.every
                    );
                    if !rest_status.is_empty() {
                        scr += &format!("{dim}{rest_status}{rst}\n");
                    }
                    if !kw_status.is_empty() {
                        scr += &format!("{dim}{kw_status}{rst}\n");
                    }
                    let top = scr.lines().count();
                    scr += &screen(&groups, &names, &o, color, board.as_ref().map(|(m, b)| (*m, b)), size, top, sel);
                    // 덮어쓰기로 다시 그리되, 터미널보다 넓거나 긴 줄은 잘라 스크롤·자동 줄바꿈이 없게 한다.
                    // 동기화 출력(?2026)을 지원하는 터미널은 한 프레임을 다 받은 뒤 한 번에 그림 (모르면 무시)
                    let body = quotes::fit_screen(&scr, size.0, size.1);
                    let mut out = std::io::stdout().lock();
                    let _ = write!(out, "\x1b[?2026h\x1b[H{body}\x1b[J\x1b[?2026l");
                    let _ = out.flush();
                    dirty = false;
                }
            }
            Some(k) = async { key_rx.as_mut()?.recv().await }, if key_rx.is_some() => {
                sel = apply_key(sel, k);
                dirty = true;
            }
            _ = resync.tick() => {
                // 일봉 전체를 다시 받는 데 몇 초 걸리므로 별도 태스크에서 (그동안 체결 반영·화면 갱신은 계속)
                let (http, specs, w, prev) = (http.clone(), specs.clone(), o.window(), groups.clone());
                rest.start(move |mut auth| async move {
                    let r = resync_groups(&http, &mut auth, &specs, w, &prev).await;
                    (auth, r)
                });
            }
            (fresh, note) = rest.done() => {
                groups = fresh;
                rest_status = note;
                dirty = true;
            }
            e = async { kw_rx.as_mut()?.recv().await }, if kw_rx.is_some() => {
                match e {
                    Some(KwEv::Real(r)) => {
                        if let Some((_, b)) = board.as_mut() {
                            dirty |= b.apply_kiwoom(&r.kind, &r.item, &r.values);
                        }
                    }
                    Some(KwEv::Status { text, off }) => {
                        if off {
                            if let Some((_, b)) = board.as_mut() {
                                b.kiwoom_off();
                            }
                        }
                        kw_status = text;
                        dirty = true;
                    }
                    None => kw_rx = None, // 작업 끝남 (멈춤 등)
                }
            }
            _ = quote_tick.tick(), if quote_http.is_some() => {
                if let (Some(h), Some((_, b))) = (&quote_http, board.as_mut()) {
                    dirty |= b.refresh(h).await;
                    if b.fx.is_some() && fx_at.elapsed() >= Duration::from_secs(quotes::FX_POLL_SECS) {
                        // 재동기화가 토큰 캐시를 빌려 갔으면 다음 차례에
                        if let Some(auth) = rest.state() {
                            fx_at = Instant::now();
                            dirty |= b.set_fx(fetch_fx(&http, auth).await);
                        }
                    }
                }
            }
            ev = live.next() => {
                match ev {
                    Event::Message { topic, data } => {
                        if let Some((code, price, ts)) = parse_trade(&topic, &data) {
                            let mut hit = false;
                            for g in groups.iter_mut() {
                                hit |= g.apply(&code, price, &ts);
                            }
                            if hit {
                                last_trade = Some(ts);
                            }
                        }
                    }
                    Event::Rejected(rej) => {
                        rest_status = format!("일부 실시간 구독 거부: {} — 해당 종목은 재동기화 때만 갱신", Value::Array(rej));
                    }
                    Event::Idle => continue,
                    _ => {}
                }
                dirty = true;
            }
        }
    }
}

/// "trade:kr:005930" 체결 → (종목, 가격, 체결 시각)
pub fn parse_trade(topic: &str, data: &Value) -> Option<(String, f64, String)> {
    let mut parts = topic.splitn(3, ':');
    if parts.next()? != "trade" {
        return None;
    }
    let code = normalize_code(parts.nth(1)?);
    let price = data["price"].as_str().and_then(|s| s.parse().ok()).or_else(|| data["price"].as_f64())?;
    let ts = data["timestamp"].as_str()?.to_string();
    Some((code, price, ts))
}

// ───────────────────────── 테스트 ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn cs(prices: &[f64], start_day: usize) -> Vec<Candle> {
        prices
            .iter()
            .enumerate()
            .map(|(i, &p)| Candle {
                ts: format!("2026-{:02}-{:02}T00:00:00+09:00", 1 + (start_day + i) / 28, 1 + (start_day + i) % 28),
                o: p,
                h: p,
                l: p,
                c: p,
                v: 0.0,
            })
            .collect()
    }

    fn args(s: &str) -> Result<Opts> {
        parse_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    /// 시장 가격 경로 (오르내림이 있어야 분산이 생김)
    fn market_path(n: usize) -> Vec<f64> {
        let mut p = 100.0;
        (0..n)
            .map(|i| {
                p *= 1.0 + 0.01 * ((i as f64) * 1.3).sin();
                p
            })
            .collect()
    }

    /// 일간 수익률이 시장의 k배인 종목
    fn levered(m: &[f64], k: f64) -> Vec<f64> {
        let mut p = 50.0;
        let mut out = vec![p];
        for w in m.windows(2) {
            p *= 1.0 + k * (w[1] / w[0] - 1.0);
            out.push(p);
        }
        out
    }

    #[test]
    fn beta_of_levered_stock() {
        let m = market_path(120);
        for k in [0.5, 1.0, 2.0, -0.7] {
            let p = point("X", "", &cs(&levered(&m, k), 0), &cs(&m, 0)).unwrap();
            assert!((p.beta - k).abs() < 1e-9, "k={k} beta={}", p.beta);
            assert!((p.r2 - 1.0).abs() < 1e-9);
            assert!(!p.short);
        }
    }

    #[test]
    fn aligns_by_date_and_flags_short_history() {
        let m = market_path(120);
        let s = levered(&m[60..], 1.5);
        let p = point("NEW", "", &cs(&s, 60), &cs(&m, 0)).unwrap();
        assert!((p.beta - 1.5).abs() < 1e-9);
        assert_eq!(p.days, 59);
        assert!(p.short);
        // 겹치는 날이 너무 적으면 제외
        assert!(point("NEW", "", &cs(&m[110..], 110), &cs(&m, 0)).is_err());
    }

    #[test]
    fn annualizes() {
        assert!((annualize(100.0, 110.0, 252) - 0.10).abs() < 1e-12);
        assert!((annualize(100.0, 121.0, 504) - 0.10).abs() < 1e-12);
        assert_eq!(annualize(0.0, 1.0, 10), 0.0);
    }

    #[test]
    fn zero_market_variance_is_none() {
        assert!(beta(&[(0.01, 0.0), (0.02, 0.0), (-0.01, 0.0)]).is_none());
    }

    #[test]
    fn parses_options() {
        let o = args("005930 aapl,nvda --rf 3 -n 500 --rm 8%").unwrap();
        assert_eq!(o.symbols, vec!["005930", "AAPL", "NVDA"]);
        assert_eq!((o.rf_kr, o.rf_us, o.days, o.rm), (3.0, 3.0, 500, Some(8.0)));
        let o = args("--rf-us 4 -n 5 --once -e 1").unwrap();
        assert_eq!((o.rf_kr, o.rf_us, o.days, o.once, o.every), (DEFAULT_RF_KR, 4.0, MIN_DAYS, true, MIN_EVERY_SECS));
        assert!(args("--rf abc").is_err());
        assert!(args("--market-kr SPY").is_err());
        assert!(args("--market-us 069500").is_err());
        assert!(args("--bogus").is_err());
    }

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
        assert!(out.contains('M') && out.contains('◆') && out.contains('·'));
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
    fn live_trade_updates_last_close_or_appends_today() {
        let mut k = cs(&[100.0, 101.0, 102.0], 0); // 2026-01-01..03
                                                   // 같은 날: 종가·고가만 고침
        assert!(apply_live(&mut k, 105.0, "2026-01-03T10:00:00+09:00", true));
        assert_eq!((k.len(), k[2].c, k[2].h), (3, 105.0, 105.0));
        // 국내, 새 날: 오늘 봉을 붙이고 가장 오래된 봉을 버려 기간 유지
        assert!(apply_live(&mut k, 99.0, "2026-01-04T09:00:01+09:00", true));
        assert_eq!((k.len(), k[0].c, day(&k[2].ts)), (3, 101.0, "2026-01-04"));
        // 늦게 온 이전 날 체결은 무시
        assert!(!apply_live(&mut k, 1.0, "2026-01-03T15:00:00+09:00", true));
        // 해외: 날짜 경계가 달라 마지막 봉만 고침
        let mut u = cs(&[10.0, 11.0], 0);
        assert!(apply_live(&mut u, 12.0, "2026-01-03T23:40:00+09:00", false));
        assert_eq!((u.len(), u[1].c), (2, 12.0));
        assert!(!apply_live(&mut u, 0.0, "2026-01-03T23:40:00+09:00", false));
    }

    #[test]
    fn live_prices_move_return_alpha_and_market_line() {
        let m = market_path(60);
        let mut g = Group {
            label: "국내",
            mcode: "069500".into(),
            rf: 0.03,
            market: cs(&m, 0),
            stocks: vec![("005930".into(), cs(&levered(&m, 1.5), 0))],
            errors: vec![],
            window: Window { days: 59, trail: 0, trail_step: 20 },
        };
        let names = HashMap::new();
        let before = build(&g, &names, None);
        let last_ts = g.market.last().unwrap().ts.clone();
        let p0 = g.stocks[0].1.last().unwrap().c;
        assert!(g.apply("005930", p0 * 1.10, &last_ts));
        assert!(g.apply("069500", g.market.last().unwrap().c * 1.02, &last_ts));
        assert!(!g.apply("000660", 1.0, &last_ts));
        let after = build(&g, &names, None);
        assert!(after.points[0].ret > before.points[0].ret);
        assert!(after.rm > before.rm);
        assert_eq!(after.days, before.days);
    }

    #[test]
    fn parses_trade_messages() {
        let d = serde_json::json!({"price": "71200", "timestamp": "2026-12-11T10:00:00+09:00"});
        assert_eq!(
            parse_trade("trade:kr:005930", &d),
            Some(("005930".into(), 71200.0, "2026-12-11T10:00:00+09:00".into()))
        );
        assert_eq!(parse_trade("orderbook:kr:005930", &d), None);
        assert_eq!(parse_trade("trade:us:aapl", &d).map(|t| t.0), Some("AAPL".into()));
    }

    fn sml_with(points: Vec<Point>) -> Sml {
        Sml {
            title: "증권시장선 · 해외".into(),
            market: "SPY".into(),
            rf: 0.043,
            rm: 0.14,
            rm_given: false,
            period: ("2025-12-10".into(), "2026-12-12".into()),
            days: 250,
            points,
            skipped: vec![],
        }
    }

    fn pt(c: &str, b: f64, ret: f64, mret: f64, days: usize) -> Point {
        Point {
            code: c.into(),
            name: String::new(),
            beta: b,
            r2: 0.5,
            ret,
            mret,
            days,
            short: days < 245,
            periodic: days < MIN_ANNUALIZE_DAYS,
            trail: vec![],
            price: 0.0,
            chg: None,
        }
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
    fn short_but_long_enough_compares_with_own_window_market() {
        // 120거래일: 연율화는 하되 시장수익률은 같은 120일 값(연 30%)을 써서 기대수익률 계산
        let p = pt("NEW", 1.0, 0.30, 0.30, 120);
        let s = sml_with(vec![p.clone()]);
        assert!(!p.periodic && p.short);
        assert!(s.alpha(&p).abs() < 1e-12);
        // 시장수익률을 직접 지정하면 그 값 사용
        let mut s2 = sml_with(vec![p.clone()]);
        s2.rm_given = true;
        assert!((s2.expected_for(&p) - s2.expected(1.0)).abs() < 1e-12);
    }

    #[test]
    fn point_marks_period_returns_for_new_listings() {
        let m = market_path(120);
        let st = levered(&m[100..], 1.0);
        let p = point("ANT", "", &cs(&st, 100), &cs(&m, 0)).unwrap();
        assert!(p.periodic && p.short);
        assert!((p.ret - (st[st.len() - 1] / st[0] - 1.0)).abs() < 1e-12);
        assert!((p.mret - (m[119] / m[100] - 1.0)).abs() < 1e-12);
        let full = point("X", "", &cs(&levered(&m, 1.0), 0), &cs(&m, 0)).unwrap();
        assert!(!full.periodic);
    }

    #[test]
    fn ten_overlapping_days_is_enough() {
        let m = market_path(120);
        let p = point("ANT", "", &cs(&levered(&m[109..], 1.2), 109), &cs(&m, 0)).unwrap();
        assert_eq!(p.days, 10);
        assert!(p.short);
    }

    #[test]
    fn live_screen_fits_terminal_height() {
        // 그래프 높이를 줄여 상태줄 + 두 시장 화면이 터미널 높이 안에 들어가야 함 (넘치면 매 프레임 스크롤 → 깜박임)
        let m = market_path(60);
        let g = |label, mcode: &str, n: usize| Group {
            label,
            mcode: mcode.into(),
            rf: 0.04,
            market: cs(&m, 0),
            stocks: (0..n).map(|i| (format!("S{i}"), cs(&levered(&m, 0.5 + i as f64 * 0.2), 0))).collect(),
            errors: vec![],
            window: Window { days: 59, trail: 0, trail_step: 20 },
        };
        let groups = vec![g("국내", "KOSPI", 4), g("해외", "SPY", 3)];
        let o = args("").unwrap();
        for (rows, top) in [(50, 1), (60, 2), (51, 2)] {
            let out = screen(&groups, &HashMap::new(), &o, false, None, (120, rows), top, None);
            assert!(out.lines().count() + top <= rows, "{} + {top} > {rows}", out.lines().count());
            assert!(out.lines().count() + top + 2 >= rows, "남는 줄이 너무 많음: {}", out.lines().count());
        }
    }

    #[test]
    fn failed_symbol_keeps_previous_candles_in_order() {
        let m = market_path(30);
        let empty = |stocks| Group {
            label: "해외",
            mcode: "SPY".into(),
            rf: 0.04,
            market: cs(&m, 0),
            stocks,
            errors: vec![],
            window: Window { days: 29, trail: 0, trail_step: 20 },
        };
        let prev = empty(vec![("AAPL".into(), cs(&m, 0)), ("ANT".into(), cs(&m[20..], 20))]);
        let not_found = || -> anyhow::Error {
            toss_ticker::ApiError { status: 404, path: "/api/v1/candles".into(), body: "{}".into() }.into()
        };
        let results = vec![
            ("AAPL".to_string(), Ok(cs(&m, 0))),
            ("ANT".to_string(), Err(not_found())),
            ("NVDA".to_string(), Err(not_found())),
        ];
        let mut g = empty(vec![]);
        let stale = collect_results(&mut g, results, Some(&prev));
        assert_eq!(stale, vec!["ANT"]);
        let codes: Vec<&str> = g.stocks.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(codes, vec!["AAPL", "ANT"]);
        assert_eq!(g.stocks[1].1, prev.stocks[1].1);
        // 이전 값도 없으면 그 종목만 실패로 표시
        assert_eq!(g.errors.len(), 1);
        assert_eq!(g.errors[0].0, "NVDA");
        assert!(g.errors[0].1.contains("404"));
    }

    #[test]
    fn trail_uses_same_length_windows_shifted_back() {
        // 기간 60 + 궤적 3 × 20일 → 121개 봉. 앞 절반은 β 0.5, 뒤 절반은 β 2.0
        let m = market_path(121);
        let mut st = vec![50.0];
        for (i, w) in m.windows(2).enumerate() {
            let k = if i < 60 { 0.5 } else { 2.0 };
            let last = *st.last().unwrap();
            st.push(last * (1.0 + k * (w[1] / w[0] - 1.0)));
        }
        let g = Group {
            label: "국내",
            mcode: "069500".into(),
            rf: 0.03,
            market: cs(&m, 0),
            stocks: vec![("X".into(), cs(&st, 0))],
            errors: vec![],
            window: Window { days: 60, trail: 3, trail_step: 20 },
        };
        let s = build(&g, &HashMap::new(), None);
        assert_eq!(s.days, 60);
        let p = &s.points[0];
        assert!((p.beta - 2.0).abs() < 1e-9);
        assert_eq!(p.trail.len(), 3);
        // 가장 오래된 궤적(60일 전 끝)은 β 0.5 구간 전체, 이후로 β가 커지며 지금 2.0
        assert!((p.trail[0].0 - 0.5).abs() < 1e-9);
        assert!(p.trail[0].0 < p.trail[1].0 && p.trail[1].0 < p.trail[2].0 && p.trail[2].0 < p.beta);
        assert_eq!(Window { days: 60, trail: 3, trail_step: 20 }.fetch_count(), 121);
    }

    #[test]
    fn draws_solid_yellow_trail_with_dim_arrow_into_point() {
        let mut p = pt("NVDA", 1.9, 0.55, 0.14, 250);
        p.trail = vec![(1.0, -0.10), (1.3, 0.0), (1.6, 0.15)];
        let s = sml_with(vec![p]);
        let out = render(&s, 80, 16, false);
        assert!(!out.contains('∘') && !out.contains('⋅'), "{out}");
        assert!(out.contains('╯') && out.contains('╭') && out.contains('↗'), "{out}");
        let graph = render_parts(&s, 80, 16, true, None).0;
        let graph = graph.split("β (베타)").next().unwrap(); // 범례 제외
        assert!(graph.contains("\x1b[33m╯") && graph.contains("\x1b[33m─"), "실선은 노랑");
        assert!(graph.contains("\x1b[2m↗"), "화살표는 흐린 그대로");
        assert!(out.contains("궤적 (과거 위치 → 지금)"));
        // 궤적이 없으면 범례도 없음
        let out = render(&sml_with(vec![pt("NVDA", 1.9, 0.55, 0.14, 250)]), 80, 16, false);
        assert!(!out.contains('╯') && !out.contains("궤적"));
    }

    #[test]
    fn symbol_keys_pick_and_clear() {
        assert_eq!(parse_keys(b"1"), Some(Key::Pick(0)));
        assert_eq!(parse_keys(b"A"), Some(Key::Pick(9)));
        assert_eq!(parse_keys(b"a"), Some(Key::Pick(9))); // 소문자도 같은 글자 대문자 기호
        assert_eq!(parse_keys(b"z"), parse_keys(b"Z"));
        assert_eq!(parse_keys(b"M"), None); // 시장 표시라 종목 기호가 아님
        assert_eq!(parse_keys(b"m"), None);
        assert_eq!(parse_keys(b"\x1b"), Some(Key::Clear));
        assert_eq!(parse_keys(b"\x1b[A"), None); // 화살표 키는 무시 (A를 고르지 않음)
        assert_eq!(apply_key(None, Key::Pick(2)), Some(2));
        assert_eq!(apply_key(Some(2), Key::Pick(2)), None); // 같은 키 다시 → 해제
        assert_eq!(apply_key(Some(2), Key::Pick(0)), Some(0));
        assert_eq!(apply_key(Some(2), Key::Clear), None);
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
        assert!(graph.contains("\x1b[1;33m↗"));
        let lines = graph.split("β (베타)").next().unwrap();
        assert!(lines.contains("\x1b[33m╮") || lines.contains("\x1b[33m│"), "다른 종목 궤적은 보통 노랑");
        assert!(table
            .lines()
            .any(|l| l.contains("NVDA") && (l.starts_with("\x1b[1;31m1") || l.starts_with("\x1b[1;34m1"))));
        // 선택 없으면 원·굵은 노랑 없음
        let (graph, _) = render_parts(&s, 80, 16, true, None);
        assert!(!graph.contains("\x1b[1;33m"));
    }

    #[test]
    fn kr_us_list_argument() {
        let lists = |m: watch::Market| match m {
            watch::Market::Kr => vec!["005930".to_string(), "AAPL".into(), "000660".into()],
            watch::Market::Us => vec!["NVDA".to_string(), "AAPL".into()],
        };
        let o = args("kr --once").unwrap();
        assert_eq!(o.list, Some(watch::Market::Kr));
        assert_eq!(pick_symbols(&o, lists).unwrap(), vec!["005930", "000660"]);
        let o = args("US").unwrap();
        assert_eq!(pick_symbols(&o, lists).unwrap(), vec!["NVDA", "AAPL"]);
        // 목록 이름 없이: 관심종목 그대로 (국내·해외 섞임)
        let o = args("").unwrap();
        assert_eq!((o.list, pick_symbols(&o, lists).unwrap().len()), (None, 3));
        // kr + 종목 지정: 국내만
        let o = args("kr 035420 NVDA").unwrap();
        assert_eq!(pick_symbols(&o, lists).unwrap(), vec!["035420"]);
        assert!(pick_symbols(&args("kr NVDA").unwrap(), lists).is_err());
    }

    #[test]
    fn trail_options() {
        let o = args("NVDA -t 6 --trail-step 10").unwrap();
        assert_eq!(o.window(), Window { days: DEFAULT_DAYS, trail: 6, trail_step: 10 });
        let o = args("NVDA --no-trail").unwrap();
        assert_eq!(o.window().trail, 0);
        assert_eq!(args("NVDA -t 99").unwrap().trail, MAX_TRAIL);
        assert_eq!(line_cells((0, 0), (3, 2)).last(), Some(&(3, 2)));
        assert_eq!(arrow(1, -1), '↗');
    }
}

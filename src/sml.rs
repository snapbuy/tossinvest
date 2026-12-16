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
    collections::{HashMap, HashSet},
    io::{IsTerminal, Write},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use futures_util::SinkExt;
use serde_json::Value;
use tokio::time::interval;
use tokio_tungstenite::tungstenite::Message;
use toss_ticker::{
    api_get, api_get_token, fetch_all, is_kr, is_not_found, is_unauthorized, normalize_code, ws_error_is_auth,
    ws_error_is_benign, TokenCache, MAX_SUBS_PER_CONN,
};

use crate::{
    chart::{fmt_price, parse_candles, term_size, Candle},
    quotes, watch,
};

const PAGE: usize = 200;
const FETCH_CONCURRENCY: usize = 8;
const MAX_DAYS: usize = 1000;
const MIN_DAYS: usize = 30;
/// 이보다 짧은 기간은 연율화하지 않는다. 16거래일 +30%를 연율화하면 +6,000%가 넘는 식으로
/// 복리 외삽이 터무니없이 커지므로, 짧은 종목은 그 기간 그대로의 수익률·알파로 본다 (약 3개월)
pub const MIN_ANNUALIZE_DAYS: usize = 60;
const MIN_PAIRS: usize = 10; // 수익률 쌍이 이보다 적으면 베타를 믿기 어려워 제외 (갓 상장한 종목도 2주쯤이면 표시)
const TRADING_DAYS: f64 = 252.0;
const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만
const PING_SECS: u64 = 60;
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
    kr   국내 SML만 (관심종목의 국내 종목). 종목 표 옆에 코스피200 지수 선물 시세 상자를 붙입니다
    us   해외 SML만 (toss-ticker watch us 목록, 기본 미국 시가총액 상위 20). 종목 표 옆에 나스닥100 선물·
         나스닥 종합·S&P 500 지수 시세 상자를 붙입니다

  옵션:
    -n, --days N       분석 기간(거래일, 기본 250 ≈ 1년, 30~1000)
    --rf PCT           무위험수익률(연 %, 국내·해외 공통으로 지정)
    --rf-kr PCT        국내 무위험수익률 (기본 3.6 — 국고채 3년)
    --rf-us PCT        해외 무위험수익률 (기본 4.3 — 미 국채 3개월)
    --rm PCT           시장수익률(연 %)을 직접 지정 (기본: 같은 기간 시장 ETF 실현수익률)
    --market-kr CODE   국내 시장 대용 종목 (기본 069500 KODEX 200)
    --market-us CODE   해외 시장 대용 종목 (기본 SPY)
    -H, --height N     그래프 높이(줄) (기본: 터미널 높이에 맞춤)
    -t, --trail N      종목마다 과거 위치 N개를 흐린 화살표 궤적으로 표시 (기본 4, 0이면 끔, 최대 12)
    --trail-step D     궤적 간격(거래일, 기본 20 ≈ 한 달)
    --no-trail         궤적 끄기
    --once             한 번만 그리고 끝냄 (기본은 실시간 갱신)
    -e, --every S      실시간 모드에서 일봉 전체를 다시 받는 주기(초, 기본 300, 최소 30)

  실시간: 터미널에서 실행하면 웹소켓 체결을 받아 오늘 가격으로 각 종목과 시장의 마지막 종가를 고치고
          실현수익률·시장수익률(→ SML 기울기)·알파를 바로 다시 그립니다. β는 일봉 기준이라
          체결마다 크게 변하지 않습니다. 장이 닫혀 있으면 체결이 없어 마지막 종가 기준으로 보입니다.
          파이프로 출력하거나 --once면 한 번만 그림.

  궤적: 같은 길이(-n)의 분석 기간을 D거래일씩 과거로 옮겨 가며 β와 알파를 다시 계산하고,
        그 위치들을 흐린 점선으로 이어 지금 위치를 가리키는 화살표로 그립니다.
        점의 높이는 '지금 SML + 그때의 알파'라서, 선에서 멀어지는지 다가오는지(알파 변화)와
        좌우 이동(β 변화)이 보입니다. 실시간 모드에선 화살표 끝(지금 위치)이 체결마다 움직입니다.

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
fn disp_w(s: &str) -> usize {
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
fn line_cells(a: (usize, usize), b: (usize, usize)) -> Vec<(usize, usize)> {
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
fn arrow(dx: isize, dy: isize) -> char {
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
    let (graph, table) = render_parts(s, width, height, color);
    graph + &table
}

/// (그래프·범례, 종목 표). 표는 머리줄 1줄 + 종목마다 1줄 + 제외 종목마다 1줄 + 각주
pub fn render_parts(s: &Sml, width: usize, height: usize, color: bool) -> (String, String) {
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
        "{b}{}{}{}{}{}{}{}{}{}{}{r}\n",
        padr("", 3),
        padr("종목", 10),
        padr("이름", 16),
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
        let name_cell = padr(&name, 16);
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
            "{c}{:<3}{r}{:<10}{name_cell}{:>7.2}{:>6.2}{:>10}{:>10}{:>12}{cc}{:>9}{r}{c}{:>10}{r}{}\n",
            marker(i),
            p.code,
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
    (graph, out)
}

// ───────────────────────── 데이터 ─────────────────────────

/// 일봉 count개 (오래된 봉이 먼저). 401이면 토큰을 새로 받아 한 번 더.
async fn fetch_daily(http: &reqwest::Client, auth: &mut TokenCache, symbol: &str, count: usize) -> Result<Vec<Candle>> {
    let token = auth.get().await?;
    match fetch_daily_token(http, &token, symbol, count).await {
        Err(e) if is_unauthorized(&e) => {
            auth.invalidate();
            let token = auth.get().await?;
            fetch_daily_token(http, &token, symbol, count).await
        }
        r => r,
    }
}

async fn fetch_names(http: &reqwest::Client, auth: &mut TokenCache, codes: &[String]) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for chunk in codes.chunks(50) {
        let joined = chunk.join(",");
        if let Ok(list) = api_get(http, auth, "/api/v1/stocks", &[("symbols", &joined)]).await {
            for s in list.as_array().into_iter().flatten() {
                if let (Some(sym), Some(name)) = (s["symbol"].as_str(), s["name"].as_str()) {
                    m.insert(normalize_code(sym), name.to_string());
                }
            }
        }
    }
    m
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
    let market = fetch_daily(http, auth, mcode, count).await?;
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
        fetch_daily_token(http, &token, &code, count).await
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

/// 일봉 count개를 주어진 토큰으로 페이지를 넘기며 받는다 (오래된 봉이 먼저)
async fn fetch_daily_token(http: &reqwest::Client, token: &str, symbol: &str, count: usize) -> Result<Vec<Candle>> {
    let mut before: Option<String> = None;
    let mut out: Vec<Candle> = Vec::new();
    let mut seen = HashSet::new();
    while out.len() < count {
        let n = (count - out.len()).min(PAGE).to_string();
        let mut q = vec![("symbol", symbol), ("interval", "1d"), ("count", n.as_str()), ("adjusted", "true")];
        if let Some(b) = &before {
            q.push(("before", b.as_str()));
        }
        let result = match api_get_token(http, token, "/api/v1/candles", &q).await {
            Ok(r) => r,
            // 갓 상장한 종목은 상장일 이전 페이지를 404로 답하기도 한다: 받은 데까지가 전체 이력
            Err(e) if before.is_some() && !out.is_empty() && is_not_found(&e) => break,
            Err(e) => return Err(e),
        };
        let before_len = out.len();
        for c in parse_candles(&result) {
            if seen.insert(c.ts.clone()) {
                out.push(c);
            }
        }
        before = result["nextBefore"].as_str().map(String::from);
        if before.is_none() || out.len() == before_len {
            break;
        }
    }
    out.truncate(count);
    out.reverse();
    Ok(out)
}

/// 전체 화면 (그룹별 그래프 + 표). `board`가 있으면 그 시장(kr/us) 표 옆에 시세 상자
fn screen(
    groups: &[Group],
    names: &HashMap<String, String>,
    o: &Opts,
    color: bool,
    board: Option<(watch::Market, &quotes::Board)>,
) -> String {
    let (tw, th) = term_size();
    let n = groups.len().max(1);
    let mut out = String::new();
    for (i, g) in groups.iter().enumerate() {
        let s = build(g, names, o.rm);
        let reserve = 10 + s.points.len() + s.skipped.len();
        let mut h = o.height.unwrap_or_else(|| (th.saturating_sub(2) / n).saturating_sub(reserve).clamp(8, 30));
        let w = tw.min(140);
        let bx = board.filter(|(m, _)| (*m == watch::Market::Kr) == is_kr(&g.mcode)).map(|(_, b)| b.render(color));
        let (mut graph, mut table) = render_parts(&s, w, h, color);
        if let Some(bx) = bx {
            let pair = 1 + s.points.len() + s.skipped.len();
            let mut joined = quotes::beside(&table, pair, &bx, tw);
            // 상자 때문에 늘어난 줄만큼 그래프를 줄여 한 화면에 맞춤
            let extra = joined.lines().count().saturating_sub(table.lines().count());
            if extra > 0 && o.height.is_none() && h > 8 {
                h = h.saturating_sub(extra).max(8);
                (graph, table) = render_parts(&s, w, h, color);
                joined = quotes::beside(&table, pair, &bx, tw);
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
    let mut groups = Vec::new();
    for spec in specs {
        if progress {
            eprint!("{} 일봉 받는 중… ({}종목 + 시장 {})\x1b[K\r", spec.0, spec.3.len(), spec.1);
        }
        groups.push(load_group(http, auth, spec, w, None).await?.0);
    }
    if progress {
        eprint!("\x1b[K");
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
    let names = fetch_names(&http, &mut auth, &all).await;

    // sml kr|us: 표 옆 지수·선물 시세 상자 (네이버 공개 시세, 토스 API에는 지수·선물이 없음)
    let mut board = o.list.map(|m| {
        let items = match m {
            watch::Market::Kr => quotes::KR,
            watch::Market::Us => quotes::US,
        };
        (m, quotes::Board::new(items))
    });
    let quote_http = if board.is_some() { Some(quotes::client()?) } else { None };
    if let (Some(h), Some((_, b))) = (&quote_http, board.as_mut()) {
        b.refresh(h).await;
    }

    let mut groups = load_all(&http, &mut auth, &specs, o.window(), tty).await?;
    if once {
        print!("{}", screen(&groups, &names, &o, color, board.as_ref().map(|(m, b)| (*m, b))));
        return Ok(());
    }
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
    let mut status = String::from("웹소켓 연결 중");
    let mut rest_status = String::new();
    let mut last_trade: Option<String> = None;
    let mut ws: Option<watch::Ws> = None;
    let mut backoff = 1u64;
    let mut retry_at = Instant::now();
    let mut dirty = true;
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut resync = interval(Duration::from_secs(o.every));
    resync.tick().await; // 방금 받았으므로 첫 tick 소비
    let mut ping = interval(Duration::from_secs(PING_SECS));
    ping.tick().await;
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    loop {
        if ws.is_none() && Instant::now() >= retry_at {
            match watch::connect_ws(&mut auth, &live).await {
                Ok(sock) => {
                    ws = Some(sock);
                    status = "실시간 연결됨 · 체결 대기 중 (장이 닫혀 있으면 마지막 종가 기준)".into();
                    backoff = 1;
                }
                Err(e) => {
                    status = format!("웹소켓 연결 실패: {e:#} — {backoff}초 후 재시도");
                    retry_at = Instant::now() + Duration::from_secs(backoff);
                    backoff = (backoff * 2).min(60);
                }
            }
            dirty = true;
        }

        tokio::select! {
            _ = frame.tick() => {
                if dirty {
                    let live_s = match &last_trade {
                        Some(t) => format!("● 실시간 · 마지막 체결 {}", t.get(11..19).unwrap_or(t)),
                        None => format!("○ {status}"),
                    };
                    let mut scr = format!(
                        "{dim}{live_s} · 일봉 재동기화 {}초 · β는 일봉 기준, 오늘 체결가로 수익률·알파 갱신 · Ctrl+C 종료{rst}\n",
                        o.every
                    );
                    if !rest_status.is_empty() {
                        scr += &format!("{dim}{rest_status}{rst}\n");
                    }
                    scr += &screen(&groups, &names, &o, color, board.as_ref().map(|(m, b)| (*m, b)));
                    let body = scr.replace('\n', "\x1b[K\n");
                    let mut out = std::io::stdout().lock();
                    let _ = write!(out, "\x1b[H{body}\x1b[K\x1b[J");
                    let _ = out.flush();
                    dirty = false;
                }
            }
            _ = resync.tick() => {
                let (fresh, note) = resync_groups(&http, &mut auth, &specs, o.window(), &groups).await;
                groups = fresh;
                rest_status = note;
                dirty = true;
            }
            _ = quote_tick.tick(), if quote_http.is_some() => {
                if let (Some(h), Some((_, b))) = (&quote_http, board.as_mut()) {
                    dirty |= b.refresh(h).await;
                }
            }
            _ = ping.tick(), if ws.is_some() => {
                if let Some(sock) = ws.as_mut() {
                    if sock.send(Message::Text("PING".into())).await.is_err() {
                        ws = None;
                    }
                }
            }
            msg = watch::next_msg(&mut ws) => {
                let text = match msg {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(_))) | None => {
                        ws = None;
                        status = "웹소켓이 닫힘 — 재연결".into();
                        dirty = true;
                        continue;
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => {
                        ws = None;
                        status = format!("웹소켓 끊김: {e} — 재연결");
                        retry_at = Instant::now() + Duration::from_secs(backoff);
                        dirty = true;
                        continue;
                    }
                };
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                match v["type"].as_str().unwrap_or("") {
                    "message" => {
                        if let Some((code, price, ts)) = parse_trade(v["topic"].as_str().unwrap_or(""), &v["data"]) {
                            let mut hit = false;
                            for g in groups.iter_mut() {
                                hit |= g.apply(&code, price, &ts);
                            }
                            if hit {
                                last_trade = Some(ts);
                                dirty = true;
                            }
                        }
                    }
                    "subscriptions" => {
                        if let Some(rej) = v["rejected"].as_array().filter(|a| !a.is_empty()) {
                            rest_status = format!("일부 실시간 구독 거부: {} — 해당 종목은 재동기화 때만 갱신", Value::Array(rej.clone()));
                            dirty = true;
                        }
                    }
                    "error" if ws_error_is_benign(&v["error"]) => {
                        // 없는 종목(404) 등 종목 단위 오류: 연결은 그대로 두고 나머지 종목 체결을 계속 받음
                        status = format!("웹소켓 오류(연결 유지): {}", v["error"]);
                        dirty = true;
                    }
                    "error" if ws_error_is_auth(&v["error"]) => {
                        // 다른 프로그램이 토큰을 새로 받아 이 토큰이 끊김 → 공유 토큰 파일을 다시 읽어 곧바로 재연결
                        auth.invalidate();
                        ws = None;
                        status = "토큰이 무효가 됨 (다른 프로그램이 재발급) — 공유 토큰으로 재연결".to_string();
                        retry_at = Instant::now() + Duration::from_secs(1);
                        dirty = true;
                    }
                    "error" => {
                        ws = None;
                        status = format!("웹소켓 오류: {} — 재연결", v["error"]);
                        retry_at = Instant::now() + Duration::from_secs(backoff);
                        backoff = (backoff * 2).min(60);
                        dirty = true;
                    }
                    _ => {} // pong 등
                }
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
        assert!(out.contains("*16거래일 기간(연율화 안 함)"));
        assert!(out.contains("연율화하지 않고"));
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

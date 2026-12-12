//! `toss-ticker sml`: 증권시장선(Security Market Line, CAPM)을 터미널에 그린다
//!
//! 종목마다 일봉으로 시장 대비 베타(β)를 구하고, 무위험수익률 rf와 시장수익률 Rm으로
//! SML  E(R) = rf + β·(Rm − rf)  을 그은 뒤, 같은 기간 종목의 실현수익률을 점으로 찍는다.
//! 선보다 위면 위험(β) 대비 초과 성과(젠센 알파 > 0), 아래면 미달.
//!
//! 시장 지수: 토스증권 Open API는 KOSPI·S&P 500 같은 지수 시세를 주지 않아서, 지수를 따라가는
//! ETF 일봉을 시장 대용(proxy)으로 쓴다. 국내 KODEX 200(069500, KOSPI200 추종), 해외 SPY(S&P 500 추종).
//! 국내·해외 종목은 시장·무위험수익률·통화가 달라 SML을 따로 그린다.

use std::{
    collections::{HashMap, HashSet},
    io::IsTerminal,
    time::Duration,
};

use anyhow::{anyhow, bail, Result};
use toss_ticker::{is_kr, normalize_code, TokenCache};

use crate::{
    chart::{parse_candles, term_size, Candle},
    rank::api_get,
    watch,
};

const PAGE: usize = 200;
const MAX_DAYS: usize = 1000;
const MIN_DAYS: usize = 30;
const MIN_PAIRS: usize = 20; // 수익률 쌍이 이보다 적으면 베타를 믿기 어려워 제외
const TRADING_DAYS: f64 = 252.0;

pub const DEFAULT_DAYS: usize = 250; // 약 1년
pub const DEFAULT_RF_KR: f64 = 3.6; // 국고채 3년 (2026-12-10 3.63%, 한국은행 ECOS)
pub const DEFAULT_RF_US: f64 = 4.3; // 미 국채 3개월 (2026-11-30 4.32%)
pub const DEFAULT_MARKET_KR: &str = "069500"; // KODEX 200
pub const DEFAULT_MARKET_US: &str = "SPY"; // SPDR S&P 500 ETF

pub const USAGE: &str = "\
사용법: toss-ticker sml [종목...] [옵션]

  증권시장선(SML, CAPM)을 그립니다.
    선:  E(R) = rf + β × (Rm − rf)
    점:  각 종목의 (베타, 같은 기간 실현수익률). 선보다 위면 알파 +, 아래면 알파 −
  종목을 생략하면 관심종목(toss-ticker watch)을 씁니다. 국내·해외가 섞이면 시장별로 따로 그립니다.

  옵션:
    -n, --days N       분석 기간(거래일, 기본 250 ≈ 1년, 30~1000)
    --rf PCT           무위험수익률(연 %, 국내·해외 공통으로 지정)
    --rf-kr PCT        국내 무위험수익률 (기본 3.6 — 국고채 3년)
    --rf-us PCT        해외 무위험수익률 (기본 4.3 — 미 국채 3개월)
    --rm PCT           시장수익률(연 %)을 직접 지정 (기본: 같은 기간 시장 ETF 실현수익률)
    --market-kr CODE   국내 시장 대용 종목 (기본 069500 KODEX 200)
    --market-us CODE   해외 시장 대용 종목 (기본 SPY)
    -H, --height N     그래프 높이(줄) (기본: 터미널 높이에 맞춤)

  계산:
    β = Cov(종목 일간수익률, 시장 일간수익률) / Var(시장 일간수익률)  (같은 날짜끼리 맞춤)
    수익률은 기간 수익률을 연율화: (끝/처음)^(252/거래일수) − 1  (수정주가, 배당 미포함)
    토스 Open API에 지수 시세가 없어 지수 추종 ETF를 시장으로 씁니다.

  예: toss-ticker sml
      toss-ticker sml 005930 000660 035420 -n 500
      toss-ticker sml NVDA AAPL TSLA --rf-us 4.0";

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug)]
pub struct Opts {
    symbols: Vec<String>,
    days: usize,
    rf_kr: f64,
    rf_us: f64,
    rm: Option<f64>,
    market_kr: String,
    market_us: String,
    height: Option<usize>,
}

fn pct(name: &str, s: &str) -> Result<f64> {
    let v: f64 = s
        .trim_end_matches('%')
        .parse()
        .map_err(|_| anyhow!("{name}는 연 % 숫자입니다 (예: 3.5): {s}"))?;
    if !v.is_finite() || v.abs() > 100.0 {
        bail!("{name} 값이 이상합니다: {s}");
    }
    Ok(v)
}

pub fn parse_args(args: &[String]) -> Result<Opts> {
    let mut o = Opts {
        symbols: Vec::new(),
        days: DEFAULT_DAYS,
        rf_kr: DEFAULT_RF_KR,
        rf_us: DEFAULT_RF_US,
        rm: None,
        market_kr: DEFAULT_MARKET_KR.into(),
        market_us: DEFAULT_MARKET_US.into(),
        height: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"))
        };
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
    market
        .iter()
        .filter_map(|m| s.get(day(&m.ts)).map(|&p| (p, m.c)))
        .filter(|(p, m)| *p > 0.0 && *m > 0.0)
        .collect()
}

/// 종가 쌍 → 일간 수익률 쌍
pub fn returns(closes: &[(f64, f64)]) -> Vec<(f64, f64)> {
    closes
        .windows(2)
        .map(|w| (w[1].0 / w[0].0 - 1.0, w[1].1 / w[0].1 - 1.0))
        .collect()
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
    pub ret: f64,      // 연율화 실현수익률 (소수)
    pub days: usize,   // 쓰인 일간 수익률 개수
    pub short: bool,   // 시장보다 짧은 기간 (상장 후 기간 등)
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
}

/// 종목 하나의 점. 데이터가 부족하면 Err(이유)
pub fn point(code: &str, name: &str, stock: &[Candle], market: &[Candle]) -> std::result::Result<Point, String> {
    let closes = align(stock, market);
    let rets = returns(&closes);
    if rets.len() < MIN_PAIRS {
        return Err(format!("겹치는 거래일 부족 ({}일, 최소 {MIN_PAIRS}일)", rets.len()));
    }
    let (b, r2) = beta(&rets).ok_or_else(|| "시장 수익률 분산이 0".to_string())?;
    let ret = annualize(closes[0].0, closes[closes.len() - 1].0, rets.len());
    Ok(Point {
        code: code.to_string(),
        name: name.to_string(),
        beta: b,
        r2,
        ret,
        days: rets.len(),
        short: rets.len() + 5 < market.len().saturating_sub(1),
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

/// 표시 폭 (한글 등 ASCII 밖 문자는 두 칸으로 셈)
fn disp_w(s: &str) -> usize {
    s.chars().map(|ch| if ch.is_ascii() { 1 } else { 2 }).sum()
}

/// 왼쪽 정렬, 표시 폭 w까지 공백
fn padr(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(disp_w(s))))
}

/// 오른쪽 정렬, 표시 폭 w까지 공백
fn padl(s: &str, w: usize) -> String {
    format!("{}{s}", " ".repeat(w.saturating_sub(disp_w(s))))
}

/// SML 그래프 + 표. width·height는 그래프 영역(축 라벨 포함) 크기
pub fn render(s: &Sml, width: usize, height: usize, color: bool) -> String {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let col = |c: &'static str| if color { c } else { "" };
    let mut out = String::new();

    out += &format!(
        "{b}{}{r}  {d}{} ~ {} · {}거래일 · 시장 {}{r}\n",
        s.title, s.period.0, s.period.1, s.days, s.market
    );
    out += &format!(
        "SML: E(R) = {:.2}% + β × ({:.2}% − {:.2}%)   {d}rf 무위험수익률, Rm 시장수익률{}{r}\n\n",
        s.rf * 100.0,
        s.rm * 100.0,
        s.rf * 100.0,
        if s.rm_given { " (직접 지정)" } else { " (기간 실현, 연율화)" },
    );

    // 범위
    let bmax = s.points.iter().map(|p| p.beta).fold(1.5_f64, f64::max) * 1.08;
    let bmin = s.points.iter().map(|p| p.beta).fold(0.0_f64, f64::min);
    let bmin = if bmin < 0.0 { bmin * 1.08 } else { 0.0 };
    let mut ys: Vec<f64> = s.points.iter().map(|p| p.ret).collect();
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
    let lw = ylabels
        .iter()
        .map(|y| format!("{:.0}%", y * 100.0 + 0.0).chars().count())
        .max()
        .unwrap_or(4)
        .max(4);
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

    // 종목 점 (겹치면 옆 칸으로)
    for (i, p) in s.points.iter().enumerate() {
        let (mut x, y) = (xcol(p.beta), yrow(p.ret));
        let above = p.ret >= s.expected(p.beta);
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
    out += &format!(
        "{}  {d}{}{r}\n",
        " ".repeat(lw),
        axis.into_iter().collect::<String>().trim_end()
    );
    out += &format!("{}  {d}{}β (베타){r}\n", " ".repeat(lw), " ".repeat(pw.saturating_sub(8)));
    out += &format!(
        "{d}{}·{r} SML   {}◆{r} rf   {}M{r} 시장   {}●{r} 선 위(알파 +)   {}●{r} 선 아래(알파 −)\n\n",
        col(YELLOW),
        col(YELLOW),
        col(YELLOW),
        col(RED),
        col(BLUE)
    );

    // 표
    out += &format!(
        "{b}{}{}{}{}{}{}{}{}{r}\n",
        padr("", 3),
        padr("종목", 10),
        padr("이름", 16),
        padl("β", 7),
        padl("R²", 6),
        padl("실현(연)", 10),
        padl("SML기대", 10),
        padl("알파", 10)
    );
    for (i, p) in s.points.iter().enumerate() {
        let exp = s.expected(p.beta);
        let alpha = p.ret - exp;
        let c = if alpha >= 0.0 { col(RED) } else { col(BLUE) };
        let name: String = p.name.chars().take(7).collect();
        let name_cell = padr(&name, 16);
        out += &format!(
            "{c}{:<3}{r}{:<10}{name_cell}{:>7.2}{:>6.2}{:>10}{:>10}{c}{:>10}{r}{}\n",
            marker(i),
            p.code,
            p.beta,
            p.r2,
            pctf(p.ret),
            pctf(exp),
            pctf(alpha),
            if p.short { format!(" {d}*{}거래일{r}", p.days) } else { String::new() },
        );
    }
    for (code, why) in &s.skipped {
        out += &format!("{d}   {code:<10}제외: {why}{r}\n");
    }
    if s.points.iter().any(|p| p.short) {
        out += &format!("{d}* 시장보다 짧은 기간(상장 후 등)으로 계산 — 같은 SML과 비교 시 주의{r}\n");
    }
    out
}

// ───────────────────────── 데이터 ─────────────────────────

/// 일봉 count개 (오래된 봉이 먼저)
async fn fetch_daily(http: &reqwest::Client, auth: &mut TokenCache, symbol: &str, count: usize) -> Result<Vec<Candle>> {
    let mut before: Option<String> = None;
    let mut out: Vec<Candle> = Vec::new();
    let mut seen = HashSet::new();
    while out.len() < count {
        let n = (count - out.len()).min(PAGE).to_string();
        let mut q = vec![("symbol", symbol), ("interval", "1d"), ("count", n.as_str()), ("adjusted", "true")];
        if let Some(b) = &before {
            q.push(("before", b.as_str()));
        }
        let result = api_get(http, auth, "/api/v1/candles", &q).await?;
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

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let mut symbols = o.symbols.clone();
    if symbols.is_empty() {
        symbols = watch::load().unwrap_or_default();
        if symbols.is_empty() {
            bail!("종목이 없습니다. `toss-ticker sml 005930 000660`처럼 주거나 `toss-ticker watch add ...`로 관심종목을 추가하세요\n\n{USAGE}");
        }
    }
    let http = reqwest::Client::builder().timeout(Duration::from_secs(15)).build()?;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let (tw, th) = term_size();

    let groups: Vec<(&str, &str, f64, Vec<String>)> = [
        ("국내", o.market_kr.as_str(), o.rf_kr, symbols.iter().filter(|c| is_kr(c)).cloned().collect::<Vec<_>>()),
        ("해외", o.market_us.as_str(), o.rf_us, symbols.iter().filter(|c| !is_kr(c)).cloned().collect()),
    ]
    .into_iter()
    .filter(|g| !g.3.is_empty())
    .collect();

    let mut all: Vec<String> = symbols.clone();
    for g in &groups {
        all.push(g.1.to_string());
    }
    let names = fetch_names(&http, &mut auth, &all).await;

    let n_groups = groups.len();
    for (gi, (label, mcode, rf_pct, codes)) in groups.into_iter().enumerate() {
        eprint!("{label} 일봉 받는 중… ({}종목 + 시장 {mcode})\r", codes.len());
        let market = fetch_daily(&http, &mut auth, mcode, o.days + 1).await?;
        if market.len() < MIN_PAIRS + 1 {
            bail!("시장 대용 {mcode}의 일봉이 부족합니다 ({}개)", market.len());
        }
        let mret = annualize(market[0].c, market[market.len() - 1].c, market.len() - 1);
        let mut s = Sml {
            title: format!("증권시장선 · {label}"),
            market: format!("{} {mcode}", names.get(mcode).cloned().unwrap_or_default()).trim().to_string(),
            rf: rf_pct / 100.0,
            rm: o.rm.map(|v| v / 100.0).unwrap_or(mret),
            rm_given: o.rm.is_some(),
            period: (day(&market[0].ts).to_string(), day(&market[market.len() - 1].ts).to_string()),
            days: market.len() - 1,
            points: Vec::new(),
            skipped: Vec::new(),
        };
        for code in &codes {
            if code == mcode {
                s.skipped.push((code.clone(), "시장 대용 종목 자체 (β=1)".into()));
                continue;
            }
            let name = names.get(code).cloned().unwrap_or_default();
            match fetch_daily(&http, &mut auth, code, o.days + 1).await {
                Ok(cs) => match point(code, &name, &cs, &market) {
                    Ok(p) => s.points.push(p),
                    Err(why) => s.skipped.push((code.clone(), why)),
                },
                Err(e) => s.skipped.push((code.clone(), format!("일봉 조회 실패: {e:#}"))),
            }
        }
        eprint!("{}\r", " ".repeat(60));
        // 그룹이 둘이면 화면 높이를 나눠 씀 (표 몫을 뺌)
        let reserve = 9 + s.points.len() + s.skipped.len();
        let h = o
            .height
            .unwrap_or_else(|| (th / n_groups).saturating_sub(reserve).clamp(10, 30));
        print!("{}", render(&s, tw.min(140), h, color));
        if gi + 1 < n_groups {
            println!();
        }
    }
    Ok(())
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
        let o = args("--rf-us 4 -n 5").unwrap();
        assert_eq!((o.rf_kr, o.rf_us, o.days), (DEFAULT_RF_KR, 4.0, MIN_DAYS));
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
                Point { code: "005930".into(), name: "삼성전자".into(), beta: 1.2, r2: 0.6, ret: 0.30, days: 250, short: false },
                Point { code: "035420".into(), name: "NAVER".into(), beta: 0.8, r2: 0.4, ret: -0.05, days: 250, short: false },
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
        assert!(out.contains("제외: 겹치는 거래일 부족"));
        assert!(!out.contains('\x1b'));
        assert_eq!(marker(0), '1');
        assert_eq!(marker(9), 'A');
    }
}

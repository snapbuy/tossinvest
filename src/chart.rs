//! `toss-ticker chart`: 캔들(OHLCV)을 받아 터미널에 캔들차트·선차트로 그린다
//!
//! 데이터는 REST GET /api/v1/candles (일봉 1d, 분봉 1m — 분봉은 국내만). 한 번에 최대 200개라
//! 더 많이 요청하면 응답의 nextBefore로 이어서 받는다. 화면보다 봉이 많으면 여러 봉을 한 칸으로 묶는다.

use std::{
    collections::HashSet,
    io::{IsTerminal, Write},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{net::TcpStream, time::interval};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http::HeaderValue, Error as WsError, Message},
    MaybeTlsStream, WebSocketStream,
};
use toss_ticker::{is_kr, normalize_code, with_commas, ws_error_is_auth, ws_error_is_benign, TokenCache, WS_URL};

use toss_ticker::api_get;

const MAX_COUNT: usize = 1000;
const PAGE: usize = 200;
const VOL_ROWS: usize = 3;
const MIN_EVERY_SECS: u64 = 5;
const RESYNC_SECS: u64 = 60;
const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만
const PING_SECS: u64 = 60;

pub const USAGE: &str = "\
사용법: toss-ticker chart <종목> [옵션]

  종목      국내 6자리 코드(005930) 또는 해외 티커(NVDA)

  봉 단위:
    -d, --daily      일봉 (기본)
    -m, --minute     분봉 (국내 종목만 — 토스 Open API 제한)
    -i, --interval I 1d 또는 1m 으로 지정 (종목 뒤에 1d / 1m 만 써도 됨)

  옵션:
    -n, --count N    봉 개수 (기본: 화면 폭에 맞춤, 최대 1000)
                     화면보다 많으면 여러 봉을 한 칸으로 묶어서 그림
    -l, --line       선 차트 (종가). 기본은 캔들차트
    -H, --height N   차트 높이(줄) (기본: 터미널 높이에 맞춤)
    --once           한 번만 그리고 끝냄 (기본은 실시간 갱신)
    -e, --every S    실시간 모드에서 REST로 봉 전체를 다시 맞추는 주기(초, 기본 60, 최소 5)
    --before T       이 시각 이전 봉만 (예: 2026-06-30 또는 2026-06-30T15:30:00+09:00)
    --no-volume      거래량 막대 숨김
    --raw            수정주가 미적용

  실시간: 터미널에서 실행하면 웹소켓 체결을 받아 마지막 봉(가격·고저·거래량)을 바로 고치고,
          분봉은 분이 바뀌면 새 봉을 붙입니다. 주기적으로 REST로 다시 맞춰 빠진 체결을 보정.
          파이프로 출력하거나 --once면 한 번만 그림.
  색: 상승 빨강, 하락 파랑 (NO_COLOR 환경변수나 파이프 출력이면 색 없음)

  예: toss-ticker chart NVDA
      toss-ticker chart 005930 -m
      toss-ticker chart AAPL -n 500 --line";

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug)]
pub struct Opts {
    symbol: String,
    minute: bool,
    count: Option<usize>,
    line: bool,
    height: Option<usize>,
    every: Option<u64>,
    once: bool,
    before: Option<String>,
    volume: bool,
    adjusted: bool,
}

pub fn parse_args(args: &[String]) -> Result<Opts> {
    let mut o = Opts {
        symbol: String::new(),
        minute: false,
        count: None,
        line: false,
        height: None,
        every: None,
        once: false,
        before: None,
        volume: true,
        adjusted: true,
    };
    let mut positional = Vec::new();
    let mut interval: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-n" | "--count" => {
                let n: usize = value(a)?.parse().map_err(|_| anyhow!("--count는 숫자"))?;
                o.count = Some(n.clamp(1, MAX_COUNT));
            }
            "-d" | "--daily" => interval = Some("1d".into()),
            "-m" | "--minute" => interval = Some("1m".into()),
            "-i" | "--interval" => interval = Some(value(a)?),
            "-l" | "--line" => o.line = true,
            "-H" | "--height" => {
                let h: usize = value(a)?.parse().map_err(|_| anyhow!("--height는 숫자"))?;
                o.height = Some(h.clamp(4, 100));
            }
            "-e" | "--every" => {
                let s: u64 = value(a)?.parse().map_err(|_| anyhow!("--every는 숫자(초)"))?;
                o.every = Some(s.max(MIN_EVERY_SECS));
            }
            "--before" => o.before = Some(before_arg(&value(a)?)),
            "--once" => o.once = true,
            "--no-volume" => o.volume = false,
            "--raw" => o.adjusted = false,
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            s => positional.push(s.to_string()),
        }
    }
    let mut pos = positional.into_iter();
    o.symbol = normalize_code(&pos.next().ok_or_else(|| anyhow!("종목이 필요합니다\n\n{USAGE}"))?);
    let pos_iv = pos.next();
    if let (Some(_), Some(p)) = (&interval, &pos_iv) {
        bail!("봉 단위를 두 번 지정했습니다: {p} (옵션과 함께 쓰지 마세요)");
    }
    if let Some(iv) = interval.or(pos_iv) {
        o.minute = match iv.to_lowercase().as_str() {
            "1d" | "d" | "day" | "daily" | "일" | "일봉" => false,
            "1m" | "m" | "min" | "minute" | "분" | "분봉" => true,
            _ => bail!("봉 단위는 1d(일봉) 또는 1m(분봉)입니다: {iv}"),
        };
    }
    if let Some(extra) = pos.next() {
        bail!("인자가 너무 많습니다: {extra}\n\n{USAGE}");
    }
    if o.minute && !is_kr(&o.symbol) {
        bail!("분봉(1m)은 국내 종목(KOSPI·KOSDAQ)만 지원합니다 (토스 Open API 제한). 해외 종목은 1d로 보세요.");
    }
    Ok(o)
}

/// "2026-06-30" → 그날 장 마감까지 포함되도록 "2026-06-30T23:59:59+09:00"
fn before_arg(s: &str) -> String {
    let b = s.as_bytes();
    if s.len() == 10 && b[4] == b'-' && b[7] == b'-' {
        format!("{s}T23:59:59+09:00")
    } else {
        s.to_string()
    }
}

// ───────────────────────── 데이터 ─────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct Candle {
    pub ts: String,
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
    pub v: f64,
}

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64())
}

/// 응답 `result.candles`(최신이 먼저) → 봉 목록 (응답 순서 그대로). 값이 빠진 봉은 건너뜀
pub fn parse_candles(result: &Value) -> Vec<Candle> {
    result["candles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some(Candle {
                ts: c["timestamp"].as_str()?.to_string(),
                o: num(&c["openPrice"])?,
                h: num(&c["highPrice"])?,
                l: num(&c["lowPrice"])?,
                c: num(&c["closePrice"])?,
                v: num(&c["volume"]).unwrap_or(0.0),
            })
        })
        .collect()
}

/// count개까지 페이지를 넘기며 받는다. 반환은 오래된 봉이 먼저. (봉, 통화)
async fn fetch(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    o: &Opts,
    count: usize,
) -> Result<(Vec<Candle>, Option<String>)> {
    let interval = if o.minute { "1m" } else { "1d" };
    let adjusted = o.adjusted.to_string();
    let mut before = o.before.clone();
    let mut out: Vec<Candle> = Vec::new();
    let mut seen = HashSet::new();
    let mut currency = None;
    while out.len() < count {
        let n = (count - out.len()).min(PAGE).to_string();
        let mut q = vec![
            ("symbol", o.symbol.as_str()),
            ("interval", interval),
            ("count", n.as_str()),
            ("adjusted", adjusted.as_str()),
        ];
        if let Some(b) = &before {
            q.push(("before", b.as_str()));
        }
        let result = api_get(http, auth, "/api/v1/candles", &q).await?;
        if currency.is_none() {
            currency = result["candles"][0]["currency"].as_str().map(String::from);
        }
        let page = parse_candles(&result);
        let before_len = out.len();
        for c in page {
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
    Ok((out, currency))
}

async fn fetch_name(http: &reqwest::Client, auth: &mut TokenCache, symbol: &str) -> Option<String> {
    let list = api_get(http, auth, "/api/v1/stocks", &[("symbols", symbol)]).await.ok()?;
    list.as_array()?
        .iter()
        .find(|s| s["symbol"].as_str() == Some(symbol))
        .and_then(|s| s["name"].as_str())
        .map(String::from)
}

/// 봉이 cols개보다 많으면 연속된 k개씩 하나로 묶는다 (가장 최근 묶음이 꽉 차도록 오래된 쪽이 짧음)
pub fn merge(cs: &[Candle], cols: usize) -> (Vec<Candle>, usize) {
    let cols = cols.max(1);
    if cs.len() <= cols {
        return (cs.to_vec(), 1);
    }
    let k = cs.len().div_ceil(cols);
    let first = match cs.len() % k {
        0 => k,
        r => r,
    };
    let mut out = Vec::new();
    let mut start = 0;
    let mut size = first;
    while start < cs.len() {
        let g = &cs[start..start + size];
        out.push(Candle {
            ts: g[g.len() - 1].ts.clone(),
            o: g[0].o,
            h: g.iter().map(|c| c.h).fold(f64::MIN, f64::max),
            l: g.iter().map(|c| c.l).fold(f64::MAX, f64::min),
            c: g[g.len() - 1].c,
            v: g.iter().map(|c| c.v).sum(),
        });
        start += size;
        size = k;
    }
    (out, k)
}

// ───────────────────────── 그리기 ─────────────────────────

const RED: &str = "\x1b[31m"; // 한국식: 상승 빨강
const BLUE: &str = "\x1b[34m"; // 하락 파랑
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RST: &str = "\x1b[0m";

pub struct View {
    pub width: usize,
    pub height: usize,
    pub line: bool,
    pub volume: bool,
    pub color: bool,
    pub minute: bool,
    pub krw: bool,
}

pub fn fmt_price(p: f64, krw: bool) -> String {
    let s = if krw {
        format!("{}", p.round() as i64)
    } else if p.abs() < 1.0 {
        format!("{p:.4}")
    } else {
        format!("{p:.2}")
    };
    with_commas(&s).unwrap_or(s)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    None,
    Wick,
    Body,
}

/// 한 칸의 위/아래 반쪽 상태 → 박스 문자 (세로 해상도 2배)
fn glyph(up: Part, down: Part) -> char {
    use Part::*;
    match (up, down) {
        (Body, Body) => '┃',
        (Body, Wick) => '╿',
        (Wick, Body) => '╽',
        (Wick, Wick) => '│',
        (Body, None) => '╹',
        (None, Body) => '╻',
        (Wick, None) => '╵',
        (None, Wick) => '╷',
        (None, None) => ' ',
    }
}

/// 날짜·시각 라벨. ts 예: 2026-12-10T09:31:00+09:00
fn time_label(ts: &str, minute: bool, long: bool) -> String {
    let date = ts.get(0..10).unwrap_or(ts);
    let mmdd = ts.get(5..10).unwrap_or(date);
    let hhmm = ts.get(11..16).unwrap_or("");
    match (minute, long) {
        (false, true) => date.to_string(),
        (false, false) => mmdd.to_string(),
        (true, true) => format!("{mmdd} {hhmm}"),
        (true, false) => hhmm.to_string(),
    }
}

struct Canvas {
    cells: Vec<Vec<(char, &'static str)>>, // [row][col] (문자, 색)
}

impl Canvas {
    fn new(rows: usize, cols: usize) -> Self {
        Self { cells: vec![vec![(' ', ""); cols]; rows] }
    }
}

fn paint(s: &mut String, ch: char, color: &str, use_color: bool) {
    if use_color && !color.is_empty() && ch != ' ' {
        s.push_str(color);
        s.push(ch);
        s.push_str(RST);
    } else {
        s.push(ch);
    }
}

/// 전체 화면 문자열. cs는 오래된 봉이 먼저.
pub fn render(title: &str, cs: &[Candle], v: &View) -> String {
    let mut out = String::new();
    let (b, d, r) = if v.color { (BOLD, DIM, RST) } else { ("", "", "") };
    if cs.is_empty() {
        return format!("{b}{title}{r}\n받은 봉이 없습니다 (장 시작 전이거나 거래가 없는 기간일 수 있음)\n");
    }

    // 머리글: 종가, 등락, 기간 고저
    let last = &cs[cs.len() - 1];
    let (base, base_label) = if v.minute || cs.len() < 2 {
        (cs[0].o, "구간 시작 대비")
    } else {
        (cs[cs.len() - 2].c, "전일 대비")
    };
    let diff = last.c - base;
    let rate = if base != 0.0 { diff / base * 100.0 } else { 0.0 };
    let (arrow, col) = if diff > 0.0 {
        ("▲", RED)
    } else if diff < 0.0 {
        ("▼", BLUE)
    } else {
        ("-", "")
    };
    let col = if v.color { col } else { "" };
    let hi = cs.iter().map(|c| c.h).fold(f64::MIN, f64::max);
    let lo = cs.iter().map(|c| c.l).fold(f64::MAX, f64::min);
    out += &format!(
        "{b}{title}{r}  {d}{} ~ {} · {}개{r}\n",
        time_label(&cs[0].ts, v.minute, true),
        time_label(&last.ts, v.minute, true),
        cs.len()
    );
    let sign = if diff > 0.0 {
        "+"
    } else if diff < 0.0 {
        "-"
    } else {
        ""
    };
    out += &format!(
        "{b}{}{r}  {col}{arrow} {sign}{} ({rate:+.2}%){}{r} {d}{base_label}{r}   {d}고가{r} {}  {d}저가{r} {}\n\n",
        fmt_price(last.c, v.krw),
        fmt_price(diff.abs(), v.krw),
        if v.color && !col.is_empty() { RST } else { "" },
        fmt_price(hi, v.krw),
        fmt_price(lo, v.krw),
    );

    // 가격 축 라벨 폭을 먼저 정하고 남은 폭이 차트
    let label_w = [hi, lo].iter().map(|p| fmt_price(*p, v.krw).chars().count()).max().unwrap_or(6);
    let pw = v.width.saturating_sub(label_w + 3).max(10);
    let h = v.height.max(4);

    let (grid, xs, cs, k) = if v.line { line_grid(cs, pw, h, v.color) } else { candle_grid(cs, pw, h, v.color) };
    let (lo, hi) = range(&cs, v.line);

    // 가격 축: 위·아래·4줄마다 라벨, 마지막 종가가 있는 줄엔 종가를 굵게
    let row_of = |p: f64| -> usize {
        let t = if hi > lo { (p - lo) / (hi - lo) } else { 0.5 };
        let from_bottom = ((t * (h as f64 - 1.0)).round() as usize).min(h - 1);
        h - 1 - from_bottom
    };
    let last_row = row_of(cs[cs.len() - 1].c);
    for (ri, row) in grid.cells.iter().enumerate() {
        for &(ch, c) in row {
            paint(&mut out, ch, c, v.color);
        }
        let center = lo + (hi - lo) * ((h - 1 - ri) as f64 / (h as f64 - 1.0).max(1.0));
        if ri == last_row {
            let p = fmt_price(cs[cs.len() - 1].c, v.krw);
            out += &format!(" {col}◀{}{b}{p}{r}", if v.color && !col.is_empty() { RST } else { "" });
        } else if ri == 0 || ri == h - 1 || ri % 4 == 0 {
            out += &format!(" {d}┤{r}{}", fmt_price(center, v.krw));
        } else {
            out += &format!(" {d}│{r}");
        }
        out.push('\n');
    }

    // 거래량
    if v.volume && cs.iter().any(|c| c.v > 0.0) {
        out += &volume_rows(&cs, &xs, pw, v);
    }

    // 시간 축
    out += d;
    out += &"─".repeat(pw);
    out += r;
    out.push('\n');
    out += &time_axis(&cs, &xs, pw, v.minute);
    out.push('\n');
    if k > 1 {
        let unit = if v.minute { "분" } else { "일" };
        out += &format!("{d}화면 폭에 맞춰 {k}{unit}씩 한 칸으로 묶었습니다 (-n을 줄이거나 창을 넓히면 1칸=1봉){r}\n");
    }
    out
}

fn range(cs: &[Candle], line: bool) -> (f64, f64) {
    let (mut lo, mut hi) = if line {
        (cs.iter().map(|c| c.c).fold(f64::MAX, f64::min), cs.iter().map(|c| c.c).fold(f64::MIN, f64::max))
    } else {
        (cs.iter().map(|c| c.l).fold(f64::MAX, f64::min), cs.iter().map(|c| c.h).fold(f64::MIN, f64::max))
    };
    if hi - lo <= f64::EPSILON * hi.abs().max(1.0) {
        let pad = if lo.abs() > 0.0 { lo.abs() * 0.01 } else { 1.0 };
        lo -= pad;
        hi += pad;
    }
    (lo, hi)
}

fn candle_color(c: &Candle, use_color: bool) -> &'static str {
    if !use_color {
        ""
    } else if c.c >= c.o {
        RED
    } else {
        BLUE
    }
}

/// 캔들차트: 한 봉 = 1칸 (여유 있으면 봉 사이 1칸 띄움). 반환: (그림, 봉별 x칸, 그린 봉, 묶음 크기)
fn candle_grid(cs: &[Candle], pw: usize, h: usize, color: bool) -> (Canvas, Vec<usize>, Vec<Candle>, usize) {
    let (cs, k) = merge(cs, pw);
    let step = if cs.len() * 2 <= pw { 2 } else { 1 };
    let xs: Vec<usize> = (0..cs.len()).map(|i| i * step).collect();
    let (lo, hi) = range(&cs, false);
    let units = 2 * h;
    let unit = |p: f64| -> usize {
        ((((p - lo) / (hi - lo)) * (units as f64 - 1.0)).round().max(0.0) as usize).min(units - 1)
    };
    let mut g = Canvas::new(h, pw);
    for (c, &x) in cs.iter().zip(&xs) {
        let (wl, wh) = (unit(c.l), unit(c.h));
        let (bl, bh) = (unit(c.o.min(c.c)), unit(c.o.max(c.c)));
        let part = |u: usize| {
            if bl <= u && u <= bh {
                Part::Body
            } else if wl <= u && u <= wh {
                Part::Wick
            } else {
                Part::None
            }
        };
        let col = candle_color(c, color);
        for (row, cells) in g.cells.iter_mut().enumerate().take(h) {
            let rb = h - 1 - row; // 아래에서 몇 번째 줄
            let ch = glyph(part(2 * rb + 1), part(2 * rb));
            cells[x] = (ch, col);
        }
    }
    (g, xs, cs, k)
}

/// 선차트: 점자(⠁) 문자로 한 칸에 가로 2 × 세로 4 점. 종가를 선으로 잇는다.
fn line_grid(cs: &[Candle], pw: usize, h: usize, color: bool) -> (Canvas, Vec<usize>, Vec<Candle>, usize) {
    let dw = pw * 2;
    let dh = h * 4;
    let (cs, k) = merge(cs, dw);
    let (lo, hi) = range(&cs, true);
    let n = cs.len();
    let x_of = |i: usize| if n <= 1 { 0 } else { i * (dw - 1) / (n - 1).max(1) };
    let x_of = |i: usize| x_of(i).min(dw - 1);
    let y_of = |p: f64| ((((p - lo) / (hi - lo)) * (dh as f64 - 1.0)).round().max(0.0) as usize).min(dh - 1);
    let mut bits = vec![vec![0u8; pw]; h];
    let mut dot = |x: usize, y: usize| {
        let top = dh - 1 - y; // 위에서부터
        const B: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
        bits[top / 4][x / 2] |= B[top % 4][x % 2];
    };
    let pts: Vec<(i64, i64)> = (0..n).map(|i| (x_of(i) as i64, y_of(cs[i].c) as i64)).collect();
    if n == 1 {
        dot(pts[0].0 as usize, pts[0].1 as usize);
    }
    for w in pts.windows(2) {
        // 브레젠험 직선
        let ((mut x0, mut y0), (x1, y1)) = (w[0], w[1]);
        let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
        let (sx, sy) = (if x0 < x1 { 1 } else { -1 }, if y0 < y1 { 1 } else { -1 });
        let mut err = dx + dy;
        loop {
            dot(x0 as usize, y0 as usize);
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }
    }
    let col = match (color, cs[n - 1].c.partial_cmp(&cs[0].c)) {
        (false, _) => "",
        (true, Some(std::cmp::Ordering::Less)) => BLUE,
        (true, _) => RED,
    };
    let mut g = Canvas::new(h, pw);
    for (row, line) in bits.iter().enumerate() {
        for (x, &b) in line.iter().enumerate() {
            if b != 0 {
                g.cells[row][x] = (char::from_u32(0x2800 + b as u32).unwrap_or(' '), col);
            }
        }
    }
    let xs = (0..n).map(|i| x_of(i) / 2).collect();
    (g, xs, cs, k)
}

/// 거래량 막대 (아래 3줄, 1/8 블록). 선차트처럼 한 칸에 여러 봉이 오면 평균.
fn volume_rows(cs: &[Candle], xs: &[usize], pw: usize, v: &View) -> String {
    const BLOCKS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let mut vol = vec![0.0f64; pw];
    let mut hits = vec![0u32; pw];
    let mut col: Vec<&'static str> = vec![""; pw];
    for (c, &x) in cs.iter().zip(xs) {
        if x < pw {
            vol[x] += c.v;
            hits[x] += 1;
            col[x] = if v.line {
                if v.color {
                    DIM
                } else {
                    ""
                }
            } else {
                candle_color(c, v.color)
            };
        }
    }
    for (v, &n) in vol.iter_mut().zip(&hits) {
        if n > 1 {
            *v /= n as f64;
        }
    }
    let max = vol.iter().cloned().fold(0.0, f64::max);
    let levels = VOL_ROWS * 8;
    let mut out = String::new();
    for row in 0..VOL_ROWS {
        let floor = (VOL_ROWS - 1 - row) * 8; // 이 줄 아래까지 채워진 단계 수
        for x in 0..pw {
            let lv = if max > 0.0 { ((vol[x] / max) * levels as f64).round() as usize } else { 0 };
            let lv = if vol[x] > 0.0 { lv.max(1) } else { lv };
            let ch = BLOCKS[lv.saturating_sub(floor).min(8)];
            paint(&mut out, ch, col[x], v.color);
        }
        if row == 0 {
            let (d, r) = if v.color { (DIM, RST) } else { ("", "") };
            out +=
                &format!(" {d}거래량 최대 {}{r}", with_commas(&format!("{}", max.round() as u64)).unwrap_or_default());
        }
        out.push('\n');
    }
    out
}

/// 시간 축: 처음·끝과 그 사이 몇 군데에 날짜/시각. 겹치면 건너뜀.
fn time_axis(cs: &[Candle], xs: &[usize], pw: usize, minute: bool) -> String {
    let mut line: Vec<char> = vec![' '; pw];
    let n = cs.len();
    let slots = (pw / 14).clamp(2, 8);
    let mut idx: Vec<usize> = (0..slots).map(|s| s * (n - 1) / (slots - 1)).collect();
    idx.dedup();
    let mut free_from = 0; // 이 칸부터 비어 있음
    for (j, &i) in idx.iter().enumerate() {
        let long = j == 0
            || (!minute && cs[i].ts.get(0..4) != cs[idx[j - 1]].ts.get(0..4))
            || (minute && cs[i].ts.get(0..10) != cs[idx[j - 1]].ts.get(0..10));
        let text: Vec<char> = time_label(&cs[i].ts, minute, long).chars().collect();
        let x = xs[i].min(pw.saturating_sub(1));
        let start = x.min(pw.saturating_sub(text.len()));
        if start < free_from || start + text.len() > pw {
            continue;
        }
        line[start..start + text.len()].copy_from_slice(&text);
        free_from = start + text.len() + 2;
    }
    line.into_iter().collect::<String>().trim_end().to_string()
}

// ───────────────────────── 실행 ─────────────────────────

/// 터미널 (열, 행). COLUMNS/LINES 환경변수 → `stty size` → 기본 100×30
pub(crate) fn term_size() -> (usize, usize) {
    let env = |k: &str| std::env::var(k).ok().and_then(|s| s.parse::<usize>().ok());
    if let (Some(c), Some(l)) = (env("COLUMNS"), env("LINES")) {
        return (c, l);
    }
    let stty = std::fs::File::open("/dev/tty").ok().and_then(|tty| {
        let out = std::process::Command::new("stty").arg("size").stdin(tty).output().ok()?;
        let s = String::from_utf8(out.stdout).ok()?;
        let mut it = s.split_whitespace().map(|x| x.parse::<usize>().ok());
        let (rows, cols) = (it.next()??, it.next()??);
        (rows > 0 && cols > 0).then_some((cols, rows))
    });
    let (c, l) = stty.unwrap_or((100, 30));
    (env("COLUMNS").unwrap_or(c), env("LINES").unwrap_or(l))
}

/// 체결 1건을 봉에 반영. 분봉은 분이 바뀌면 새 봉을 붙이고(가장 오래된 봉은 버림), 일봉은 마지막 봉만 고친다.
/// (해외 일봉은 날짜 경계가 KST와 달라 새 일봉은 REST 재동기화 때 붙인다.) 반영했으면 true.
pub fn apply_trade(cs: &mut Vec<Candle>, price: f64, vol: f64, ts: &str, minute: bool, keep: usize) -> bool {
    let key = |t: &str| t.get(0..16).map(String::from);
    if minute {
        let (Some(k), last) = (key(ts), cs.last().and_then(|c| key(&c.ts))) else { return false };
        match last {
            Some(l) if k < l => return false, // 늦게 온 이전 분 체결
            Some(l) if k == l => {}
            _ => {
                cs.push(Candle {
                    ts: format!("{k}{}", ts.get(16..19).map_or("", |_| ":00")),
                    o: price,
                    h: price,
                    l: price,
                    c: price,
                    v: 0.0,
                });
                if cs.len() > keep.max(1) {
                    cs.remove(0);
                }
            }
        }
    }
    let Some(c) = cs.last_mut() else { return false };
    c.c = price;
    c.h = c.h.max(price);
    c.l = c.l.min(price);
    c.v += vol;
    true
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn connect_ws(auth: &mut TokenCache, symbol: &str) -> Result<Ws> {
    let token = auth.get().await?;
    let mut req = WS_URL.into_client_request()?;
    req.headers_mut().insert("Authorization", HeaderValue::from_str(&format!("Bearer {token}"))?);
    let conn = tokio::time::timeout(Duration::from_secs(10), connect_async(req))
        .await
        .map_err(|_| anyhow!("연결 시간 초과"))?;
    let (mut ws, _) = match conn {
        Ok(x) => x,
        Err(WsError::Http(r)) if r.status().as_u16() == 401 => {
            auth.invalidate();
            bail!("401 (토큰 재발급 후 재시도)");
        }
        Err(WsError::Http(r)) if r.status().as_u16() == 403 => bail!("403: 허용 IP 미등록"),
        Err(e) => return Err(e.into()),
    };
    let market = if is_kr(symbol) { "kr" } else { "us" };
    let decl = json!([{"id": "chart-1"}, {"type": format!("trade:{market}"), "codes": [symbol]}]);
    ws.send(Message::Text(decl.to_string().into())).await?;
    Ok(ws)
}

async fn next_msg(ws: &mut Option<Ws>) -> Option<Result<Message, WsError>> {
    match ws {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

struct Layout {
    width: usize,
    height: usize,
    count: usize,
}

fn layout(o: &Opts) -> Layout {
    let (cols, rows) = term_size();
    let width = cols.clamp(30, 400);
    let pw_guess = width.saturating_sub(14);
    let count = o.count.unwrap_or(if o.line { (pw_guess * 2).min(400) } else { (pw_guess / 2).clamp(20, PAGE) });
    let height = o.height.unwrap_or_else(|| {
        let reserved = 9 + if o.volume { VOL_ROWS } else { 0 };
        rows.saturating_sub(reserved).clamp(6, 40)
    });
    Layout { width, height, count }
}

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let name = fetch_name(&http, &mut auth, &o.symbol).await;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let title = format!(
        "{}{} · {}{}",
        name.map(|n| format!("{n} ")).unwrap_or_default(),
        o.symbol,
        if o.minute { "분봉" } else { "일봉" },
        if o.line { " (선)" } else { "" }
    );
    let view = |lay: &Layout, krw: bool| View {
        width: lay.width,
        height: lay.height,
        line: o.line,
        volume: o.volume,
        color,
        minute: o.minute,
        krw,
    };

    let mut lay = layout(&o);
    let (mut cs, currency) = fetch(&http, &mut auth, &o, lay.count).await?;
    let krw = currency.map_or(is_kr(&o.symbol), |c| c == "KRW");
    if o.once || !tty {
        print!("{}", render(&title, &cs, &view(&lay, krw)));
        return Ok(());
    }

    // ── 실시간: 웹소켓 체결로 마지막 봉 갱신 + 주기적 REST 재동기화 ──
    let (d, r) = if color { (DIM, RST) } else { ("", "") };
    let every = o.every.unwrap_or(RESYNC_SECS);
    let mut ws: Option<Ws> = None;
    let mut status = String::from("웹소켓 연결 중");
    let mut last_trade: Option<String> = None;
    let mut backoff = 1u64;
    let mut retry_at = Instant::now();
    let mut dirty = true;
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut resync = interval(Duration::from_secs(every));
    resync.tick().await;
    let mut ping = interval(Duration::from_secs(PING_SECS));
    ping.tick().await;
    let mut size_checked = Instant::now();
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    loop {
        if ws.is_none() && Instant::now() >= retry_at {
            match connect_ws(&mut auth, &o.symbol).await {
                Ok(s) => {
                    ws = Some(s);
                    status = "실시간 연결됨 · 체결 대기 중 (장 시간이 아니면 체결이 오지 않음)".into();
                    backoff = 1;
                }
                Err(e) => {
                    status =
                        format!("웹소켓 연결 실패: {e:#} — {backoff}초 후 재시도 (차트는 {every}초마다 REST로 갱신)");
                    retry_at = Instant::now() + Duration::from_secs(backoff);
                    backoff = (backoff * 2).min(60);
                }
            }
            dirty = true;
        }

        tokio::select! {
            _ = frame.tick() => {
                if size_checked.elapsed() > Duration::from_secs(1) {
                    let new = layout(&o);
                    if (new.width, new.height) != (lay.width, lay.height) {
                        print!("\x1b[2J");
                        dirty = true;
                    }
                    lay = Layout { count: lay.count, ..new };
                    size_checked = Instant::now();
                }
                if dirty {
                    let mut screen = render(&title, &cs, &view(&lay, krw));
                    let live = match &last_trade {
                        Some(t) => format!("● 실시간 · 마지막 체결 {}", t.get(11..19).unwrap_or(t)),
                        None => format!("○ {status}"),
                    };
                    screen += &format!("{d}{live} · REST 재동기화 {every}초 · Ctrl+C 종료{r}");
                    if last_trade.is_some() && !status.starts_with("실시간") {
                        screen += &format!("\n{d}{status}{r}");
                    }
                    // 지우고 다시 그리면 깜빡이므로 덮어쓰고 줄 끝만 지운다
                    let body = screen.replace('\n', "\x1b[K\n");
                    let mut out = std::io::stdout().lock();
                    let _ = write!(out, "\x1b[H{body}\x1b[K\x1b[J");
                    let _ = out.flush();
                    dirty = false;
                }
            }
            _ = resync.tick() => {
                match fetch(&http, &mut auth, &o, lay.count).await {
                    Ok((fresh, _)) if !fresh.is_empty() => cs = fresh,
                    Ok(_) => {}
                    Err(e) => status = format!("REST 갱신 실패: {e:#}"),
                }
                dirty = true;
            }
            _ = ping.tick(), if ws.is_some() => {
                if let Some(s) = ws.as_mut() {
                    if s.send(Message::Text("PING".into())).await.is_err() {
                        ws = None;
                    }
                }
            }
            msg = next_msg(&mut ws) => {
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
                let Ok(f) = serde_json::from_str::<Value>(&text) else { continue };
                match f["type"].as_str().unwrap_or("") {
                    "message" if f["topic"].as_str().is_some_and(|t| t.starts_with("trade:")) => {
                        let data = &f["data"];
                        if let (Some(p), Some(ts)) = (num(&data["price"]), data["timestamp"].as_str()) {
                            let v = num(&data["volume"]).unwrap_or(0.0);
                            if apply_trade(&mut cs, p, v, ts, o.minute, lay.count) {
                                last_trade = Some(ts.to_string());
                                status = "실시간".into();
                                dirty = true;
                            }
                        }
                    }
                    "subscriptions" => {
                        if let Some(rej) = f["rejected"].as_array().filter(|a| !a.is_empty()) {
                            status = format!("실시간 구독 거부: {} — REST {every}초 갱신만 동작", Value::Array(rej.clone()));
                            dirty = true;
                        }
                    }
                    "error" if ws_error_is_benign(&f["error"]) => {
                        // 없는 종목(404) 등 종목 단위 오류: 연결은 그대로 두고 나머지 종목 체결을 계속 받음
                        status = format!("웹소켓 오류(연결 유지): {}", f["error"]);
                        dirty = true;
                    }
                    "error" if ws_error_is_auth(&f["error"]) => {
                        // 다른 프로그램이 토큰을 새로 받아 이 토큰이 끊김 → 공유 토큰 파일을 다시 읽어 곧바로 재연결
                        auth.invalidate();
                        ws = None;
                        status = "토큰이 무효가 됨 (다른 프로그램이 재발급) — 공유 토큰으로 재연결".to_string();
                        retry_at = Instant::now() + Duration::from_secs(1);
                        dirty = true;
                    }
                    "error" => {
                        ws = None;
                        status = format!("웹소켓 오류: {} — 재연결", f["error"]);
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

// ───────────────────────── 테스트 ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn c(ts: &str, o: f64, h: f64, l: f64, cl: f64, v: f64) -> Candle {
        Candle { ts: ts.into(), o, h, l, c: cl, v }
    }

    fn args(s: &str) -> Result<Opts> {
        parse_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    fn sample(n: usize) -> Vec<Candle> {
        (0..n)
            .map(|i| {
                let base = 100.0 + (i as f64 * 0.7).sin() * 10.0;
                c(
                    &format!("2026-{:02}-{:02}T00:00:00+09:00", 1 + i / 28 % 12, 1 + i % 28),
                    base,
                    base + 3.0,
                    base - 3.0,
                    base + if i % 2 == 0 { 1.5 } else { -1.5 },
                    1000.0 + i as f64,
                )
            })
            .collect()
    }

    #[test]
    fn parses_api_candles_in_response_order() {
        let r = json!({"candles": [
            {"timestamp": "2026-12-10T00:00:00+09:00", "openPrice": "71000", "highPrice": "72000",
             "lowPrice": "70500", "closePrice": "71800", "volume": "1234", "currency": "KRW"},
            {"timestamp": "2026-12-09T00:00:00+09:00", "openPrice": "70000", "highPrice": "71200",
             "lowPrice": "69900", "closePrice": "71000", "volume": "999", "currency": "KRW"},
            {"timestamp": "bad"}
        ], "nextBefore": null});
        let cs = parse_candles(&r);
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[0], c("2026-12-10T00:00:00+09:00", 71000.0, 72000.0, 70500.0, 71800.0, 1234.0));
    }

    #[test]
    fn merge_keeps_newest_group_full() {
        let cs = sample(10);
        let (m, k) = merge(&cs, 4);
        assert_eq!(k, 3);
        assert_eq!(m.len(), 4); // 1 + 3 + 3 + 3
        assert_eq!(m[0], cs[0]);
        let g = &cs[7..10];
        assert_eq!(m[3].o, g[0].o);
        assert_eq!(m[3].c, g[2].c);
        assert_eq!(m[3].ts, g[2].ts);
        assert_eq!(m[3].v, g.iter().map(|c| c.v).sum::<f64>());
        assert_eq!(m[3].h, g.iter().map(|c| c.h).fold(f64::MIN, f64::max));
        let (same, k1) = merge(&cs, 10);
        assert_eq!((same.len(), k1), (10, 1));
    }

    #[test]
    fn glyphs_cover_half_cells() {
        assert_eq!(glyph(Part::Body, Part::Body), '┃');
        assert_eq!(glyph(Part::Wick, Part::Body), '╽');
        assert_eq!(glyph(Part::None, Part::Wick), '╷');
        assert_eq!(glyph(Part::None, Part::None), ' ');
    }

    #[test]
    fn single_candle_draws_wick_and_body() {
        // 저가 0, 시가 25, 종가 75, 고가 100, 높이 4줄(반칸 8단계)
        let cs = vec![c("2026-12-10T00:00:00+09:00", 25.0, 100.0, 0.0, 75.0, 0.0)];
        let (g, xs, _, _) = candle_grid(&cs, 10, 4, false);
        assert_eq!(xs, [0]);
        let col: String = g.cells.iter().map(|r| r[0].0).collect();
        assert_eq!(col, "│┃┃│"); // 위 꼬리, 몸통 2줄, 아래 꼬리
    }

    #[test]
    fn render_fits_width_and_height_without_color() {
        for line in [false, true] {
            let v = View { width: 80, height: 12, line, volume: true, color: false, minute: false, krw: true };
            let s = render("삼성전자 005930 · 일봉", &sample(300), &v);
            let lines: Vec<&str> = s.lines().collect();
            // 머리글 2 + 빈 줄 + 차트 12 + 거래량 3 + 축 2 + 묶음 안내 1
            assert_eq!(lines.len(), 21, "{s}");
            assert!(!s.contains('\x1b'));
            for l in &lines[3..15] {
                assert!(l.chars().count() <= 80, "너무 긺: {l}");
            }
            assert!(s.contains("씩 한 칸으로 묶었습니다"));
        }
    }

    #[test]
    fn render_handles_flat_and_empty() {
        let v = View { width: 60, height: 6, line: false, volume: false, color: true, minute: true, krw: false };
        let flat = vec![c("2026-12-10T09:01:00+09:00", 5.0, 5.0, 5.0, 5.0, 0.0); 3];
        let s = render("X", &flat, &v);
        assert!(s.contains("5.00"));
        assert!(render("X", &[], &v).contains("받은 봉이 없습니다"));
    }

    #[test]
    fn time_axis_labels_do_not_overlap() {
        let cs = sample(50);
        let xs: Vec<usize> = (0..50).collect();
        let axis = time_axis(&cs, &xs, 50, false);
        assert!(axis.starts_with("2026-01-01"), "{axis}");
        assert!(axis.chars().count() <= 50);
    }

    #[test]
    fn trades_update_last_minute_and_roll_over() {
        let mut cs = vec![
            c("2026-12-11T09:00:00+09:00", 100.0, 101.0, 99.0, 100.0, 10.0),
            c("2026-12-11T09:01:00+09:00", 100.0, 102.0, 100.0, 101.0, 5.0),
        ];
        // 같은 분: 종가·고가·거래량만 갱신
        assert!(apply_trade(&mut cs, 103.0, 2.0, "2026-12-11T09:01:30.120+09:00", true, 2));
        assert_eq!((cs[1].c, cs[1].h, cs[1].l, cs[1].v), (103.0, 103.0, 100.0, 7.0));
        // 다음 분: 새 봉, 개수 유지 위해 가장 오래된 봉 버림
        assert!(apply_trade(&mut cs, 98.0, 1.0, "2026-12-11T09:02:05.000+09:00", true, 2));
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[0].ts, "2026-12-11T09:01:00+09:00");
        assert_eq!(cs[1], c("2026-12-11T09:02:00", 98.0, 98.0, 98.0, 98.0, 1.0));
        // 늦게 온 이전 분 체결은 무시
        assert!(!apply_trade(&mut cs, 50.0, 1.0, "2026-12-11T09:01:59.000+09:00", true, 2));
        assert_eq!(cs[1].l, 98.0);
    }

    #[test]
    fn trades_update_daily_last_bar_only() {
        let mut cs = vec![c("2026-12-10T00:00:00+09:00", 10.0, 11.0, 9.5, 10.5, 100.0)];
        assert!(apply_trade(&mut cs, 9.0, 3.0, "2026-12-11T00:30:00.000+09:00", false, 50));
        assert_eq!(cs.len(), 1);
        assert_eq!((cs[0].c, cs[0].l, cs[0].v), (9.0, 9.0, 103.0));
        assert!(!apply_trade(&mut Vec::new(), 1.0, 1.0, "2026-12-11T00:30:00+09:00", false, 5));
    }

    #[test]
    fn prices_format_by_currency() {
        assert_eq!(fmt_price(71234.4, true), "71,234");
        assert_eq!(fmt_price(1234.567, false), "1,234.57");
        assert_eq!(fmt_price(0.12345, false), "0.1235");
    }

    #[test]
    fn args_validate_interval_and_market() {
        let o = args("nvda --line -n 50").unwrap();
        assert_eq!(o.symbol, "NVDA");
        assert!(o.line && !o.minute);
        assert_eq!(o.count, Some(50));
        assert!(args("005930 1m -e 1").unwrap().every == Some(MIN_EVERY_SECS));
        assert!(args("005930 --once").unwrap().once);
        assert!(format!("{:#}", args("NVDA 1m").unwrap_err()).contains("국내"));
        assert!(args("NVDA 5m").is_err());
        assert!(args("005930 -m").unwrap().minute);
        assert!(args("005930 --interval 1m").unwrap().minute);
        assert!(!args("005930 -m --daily").unwrap().minute); // 마지막 지정이 이김
        assert!(format!("{:#}", args("NVDA --minute").unwrap_err()).contains("국내"));
        assert!(args("005930 1m -d").is_err());
        assert!(args("").is_err());
        assert_eq!(args("AAPL --before 2026-06-30").unwrap().before.as_deref(), Some("2026-06-30T23:59:59+09:00"));
    }
}

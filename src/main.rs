//! 토스증권 Open API 웹소켓 실시간 시세 터미널 뷰어
//!
//! 사용법:
//!   export TOSS_CLIENT_ID=...
//!   export TOSS_CLIENT_SECRET=...
//!   (또는 ~/.config/toss/credentials 파일에 같은 KEY=VALUE 형식으로 저장)
//!   cargo run --release -- 005930 000660 AAPL TSLA NVDA   (국내+해외 혼합 가능)
//!
//! 종목코드를 생략하면 관심종목(toss-ticker watch), 그것도 없으면 삼성전자(005930)를 구독합니다.
//!
//! 랭킹 모드: toss-ticker --rank [KR|US] [volume|amount|gainers|losers|...] [-n N] [-e 초]
//!   (자세한 옵션은 toss-ticker --rank --help)
//!
//! 차트: toss-ticker chart <종목> [-d 일봉|-m 분봉] [-n N] [--line] [--once]
//!   (자세한 옵션은 toss-ticker chart --help)
//!
//! 수익률 분포: toss-ticker histo <종목...> [-n 거래일] [-w 구간폭%p]
//!   (최근 250거래일 전일 대비 종가 수익률 히스토그램과 요약 통계. 자세한 옵션은 toss-ticker histo --help)
//!
//! 증권시장선: toss-ticker sml [kr|us] [종목...] [-n 거래일] [--rf PCT] [--rm PCT] [--once]
//!   (베타 vs 실현수익률, CAPM. 실시간 체결로 수익률·알파 갱신. kr은 코스피·코스피200·코스피200 선물·코스닥, us는 나스닥100 선물·나스닥·S&P 500 시세 상자.
//!    자세한 옵션은 toss-ticker sml --help)
//!
//! 관심종목: toss-ticker watch [kr|us] [add|rm|list|clear] [종목...] [-s rate] [--once]
//!   (자세한 옵션은 toss-ticker watch --help)
//!   종목코드 없이 실행하면 저장된 관심종목을 실시간으로 구독합니다 (비어 있으면 삼성전자).

mod chart;
mod fundamentals;
mod histo;
mod quotes;
mod rank;
mod sml;
mod watch;

use std::{
    collections::BTreeMap,
    env,
    time::{Duration, Instant},
};

use anyhow::{bail, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::time::{interval, sleep};
use tokio_tungstenite::tungstenite::Message;
use toss_ticker::hub;
use toss_ticker::{
    api_get, api_get_token, declaration, fetch_all, is_kr, is_unauthorized, load_credentials, normalize_code,
    with_commas, ws_error_is_auth, ApiError, TokenCache, MAX_SUBS_PER_CONN,
};

const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만
const CANDLE_FETCH_CONCURRENCY: usize = 8;
const PING_SECS: u64 = 60; // 서버는 클라이언트로부터 180초간 수신이 없으면 끊음 (권장 60초)

// ───────────────────────── 시세 상태 ─────────────────────────

#[derive(Default)]
struct Quote {
    price: String,
    prev: Option<f64>,
    dir: i8, // 1 상승, -1 하락, 0 보합
    volume: String,
    ts: String,
    currency: String,
    ticks: u64,
    name: String,       // 종목명 (조회 실패 시 빈 문자열 → 코드만 표시)
    ohlc: Option<Ohlc>, // 당일(최근 거래일) 시가·고가·저가·종가
    base: Option<f64>,  // 전일종가 (최근 일봉 직전 거래일 종가, 관심종목 화면과 같은 기준)
    asks: Vec<(String, String)>,
    bids: Vec<(String, String)>,
}

/// 일봉 하나의 시가·고가·저가·종가 (원문 문자열 그대로 보관해 소수 자릿수 유지)
#[derive(Clone, Debug, PartialEq)]
struct Ohlc {
    open: String,
    high: String,
    low: String,
    close: String,
}

impl Ohlc {
    fn from_candle(c: &Value) -> Option<Self> {
        let f = |k: &str| c[k].as_str().map(String::from);
        Some(Ohlc { open: f("openPrice")?, high: f("highPrice")?, low: f("lowPrice")?, close: f("closePrice")? })
    }

    /// 실시간 체결가로 종가(현재가)·고가·저가 갱신
    fn apply_trade(&mut self, price: &str) {
        let Ok(p) = price.parse::<f64>() else { return };
        if self.high.parse::<f64>().map_or(true, |h| p > h) {
            self.high = price.to_string();
        }
        if self.low.parse::<f64>().map_or(true, |l| p < l) {
            self.low = price.to_string();
        }
        self.close = price.to_string();
    }
}

fn parse_levels(v: Option<&Value>) -> Vec<(String, String)> {
    v.and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .map(|x| {
                    (x["price"].as_str().unwrap_or("-").to_string(), x["volume"].as_str().unwrap_or("-").to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

fn apply_message(quotes: &mut BTreeMap<String, Quote>, topic: &str, data: &Value) {
    // topic 예: "trade:kr:005930", "orderbook:kr:005930"
    let mut parts = topic.splitn(3, ':');
    let (Some(kind), Some(_market), Some(code)) = (parts.next(), parts.next(), parts.next()) else {
        return;
    };
    let q = quotes.entry(code.to_string()).or_default();
    match kind {
        "trade" => {
            // 숫자는 전부 문자열(decimal)로 옴
            let price = data["price"].as_str().unwrap_or("").to_string();
            let p = price.parse::<f64>().ok();
            if let (Some(p), Some(prev)) = (p, q.prev) {
                q.dir = if p > prev {
                    1
                } else if p < prev {
                    -1
                } else {
                    0
                };
            }
            q.prev = p.or(q.prev);
            if let Some(o) = q.ohlc.as_mut() {
                o.apply_trade(&price);
            }
            q.price = price;
            q.volume = data["volume"].as_str().unwrap_or("").to_string();
            q.ts = data["timestamp"].as_str().unwrap_or("").to_string();
            q.currency = data["currency"].as_str().unwrap_or("").to_string();
            q.ticks += 1;
        }
        "orderbook" => {
            q.asks = parse_levels(data.get("asks"));
            q.bids = parse_levels(data.get("bids"));
        }
        _ => {} // 모르는 타입은 무시
    }
}

// ───────────────────────── 화면 ─────────────────────────

/// 원화 가격이면 천 단위 콤마 (체결 통화가 아직 없으면 국내 종목코드로 판단)
fn won(code: &str, q: &Quote, price: &str) -> String {
    let krw = if q.currency.is_empty() { is_kr(code) } else { q.currency == "KRW" };
    match krw.then(|| with_commas(price)).flatten() {
        Some(c) => c,
        None => price.to_string(),
    }
}

/// 호가 제목: "삼성전자(005930)", 종목명을 모르면 코드만
fn orderbook_title(code: &str, q: &Quote) -> String {
    let name = q.name.trim();
    if name.is_empty() {
        code.to_string()
    } else {
        format!("{name}({code})")
    }
}

/// 시세 표의 종목 칸: 호가 제목과 같은 종목명(종목코드). 긴 종목명은 잘라서 표가 너무 넓어지지 않게
const TABLE_NAME_COLS: usize = 20;
fn table_label(code: &str, q: &Quote) -> String {
    let name = q.name.trim();
    if name.is_empty() {
        code.to_string()
    } else {
        format!("{}({code})", watch::clip(name, TABLE_NAME_COLS))
    }
}

/// 시세 표 현재가를 (정수부, 소수부) 로 나눈다. 정수부는 천 단위 쉼표, 소수부는 "."부터.
/// 원화는 소수 없음(소수부 빈 문자열), 외화는 최소 소수 둘째 자리까지 ("128" → "128" + ".00")
fn price_parts(code: &str, q: &Quote) -> (String, String) {
    price_parts_of(code, q, &q.price)
}

/// 아무 가격 문자열을 같은 규칙(원화 정수, 외화 소수 둘째 자리 이상)으로 나눈다
fn price_parts_of(code: &str, q: &Quote, p: &str) -> (String, String) {
    let p = p.trim();
    if p.is_empty() {
        return ("-".to_string(), String::new());
    }
    let krw = if q.currency.is_empty() { is_kr(code) } else { q.currency == "KRW" };
    let (int, frac) = p.split_once('.').unwrap_or((p, ""));
    let int = with_commas(int).unwrap_or_else(|| int.to_string());
    let frac = if krw && frac.trim_end_matches('0').is_empty() {
        String::new()
    } else if frac.len() < 2 && !krw {
        format!(".{frac:0<2}")
    } else {
        format!(".{frac}")
    };
    (int, frac)
}

/// 시세 표 등락률 칸: +2.00% / -1.00% / 0.00%, 전일종가를 모르면 "-"
fn rate_text(q: &Quote) -> String {
    match change_rate(q) {
        Some(r) if r > 0.0 => format!("+{r:.2}%"),
        Some(r) if r < 0.0 => format!("{r:.2}%"),
        Some(_) => "0.00%".to_string(),
        None => "-".to_string(),
    }
}

/// 체결시각 칸 폭: "12-15 01:13:23"(14) + 여백
const TS_COLS: usize = 16;

/// 체결시각을 짧게: 연도·소수 초·시간대를 빼고 T는 공백으로.
/// "2026-12-15T01:13:23.000+09:00" → "12-15 01:13:23", "2026-12-11 종가" → "12-11 종가". 그 밖의 형식은 그대로
fn short_ts(ts: &str) -> String {
    let b = ts.as_bytes();
    let has_date = b.len() >= 10 && b[4] == b'-' && b[7] == b'-';
    if has_date && b.len() >= 19 && b[10] == b'T' && b[13] == b':' && b[16] == b':' {
        format!("{} {}", &ts[5..10], &ts[11..19])
    } else if has_date && ts[..4].bytes().all(|c| c.is_ascii_digit()) {
        ts[5..].to_string()
    } else {
        ts.to_string()
    }
}

/// 시세 표 제목줄. 한글은 2칸이라 `{:>14}` 같은 문자 수 기준 정렬을 쓰면 본문과 어긋나므로
/// 본문과 같은 칸 폭(종목 name_cols, 현재가 12+1+화살표 1, 등락률 10, 체결량 10, 2칸, 체결시각 TS_COLS, 틱수 8 = name_cols + 44 + TS_COLS)을 화면 폭으로 맞춘다
fn table_header(name_cols: usize) -> String {
    format!(
        "{}{}{}{}  {}{}\n",
        watch::left("종목", name_cols),
        watch::right("현재가", 14),
        watch::right("등락률", 10),
        watch::right("체결량", 10),
        watch::left("체결시각", TS_COLS),
        watch::right("틱수", 8),
    )
}

/// 전일종가 대비 등락률(%). 현재가나 전일종가를 모르면 None
fn change_rate(q: &Quote) -> Option<f64> {
    let (p, b) = (q.price.parse::<f64>().ok()?, q.base?);
    (b != 0.0).then(|| (p - b) / b * 100.0)
}

/// 전일종가 대비 색: 상승 굵은 빨강, 하락 굵은 파랑, 보합·모름은 기본색
fn change_color(q: &Quote) -> &'static str {
    match change_rate(q) {
        Some(r) if r > 0.0 => "\x1b[1;31m",
        Some(r) if r < 0.0 => "\x1b[1;34m",
        _ => "",
    }
}

/// 호가 제목 앞부분: `[종목명(종목코드) 등락률 호가]`. 등락률은 7칸 고정이라 값이 바뀌어도 폭이 그대로.
/// (색 포함 문자열, 화면 폭)
fn orderbook_head(code: &str, q: &Quote) -> (String, usize) {
    const RST: &str = "\x1b[0m";
    let title = orderbook_title(code, q);
    let (head, plain) = match change_rate(q) {
        Some(_) => {
            let r = format!("{:>7}", rate_text(q));
            let c = change_color(q);
            let rst = if c.is_empty() { "" } else { RST };
            (format!("[{title} {c}{r}{rst} 호가]"), format!("[{title} {r} 호가]"))
        }
        None => {
            let h = format!("[{title} 호가]");
            (h.clone(), h)
        }
    };
    (head, watch::width(&plain))
}

/// 호가 제목 뒷부분 `현재가 … ▲  체결량 7`. "체결량" 글자까지는 칸 폭이 고정(HEADER_TAIL_COLS)이라 가격이 바뀌어도
/// "체결량" 위치가 그대로이고, 실제 체결 수량은 그 뒤에 붙는다(자릿수에 따라 오른쪽으로 늘어남).
/// 현재가는 체결 전이면 REST로 받은 값, 체결량은 체결 전이면 "-".
/// 색: 직전 체결보다 오르면 빨강(현재가 ▲), 내리면 파랑(▼) — 시세 표와 같은 규칙
fn orderbook_tail(code: &str, q: &Quote) -> String {
    const RST: &str = "\x1b[0m";
    let (color, arrow) = tick_style(q);
    let rst = if color.is_empty() { "" } else { RST };
    let price = if q.price.trim().is_empty() {
        "-".to_string()
    } else {
        let (int, frac) = price_parts(code, q);
        format!("{int}{frac}")
    };
    let arrow = if arrow.is_empty() { " " } else { arrow };
    let v = q.volume.trim();
    let vol = if v.is_empty() { "-".to_string() } else { with_commas(v).unwrap_or_else(|| v.to_string()) };
    format!("현재가 {color}{price:>w_p$} {arrow}{rst}  체결량 {color}{vol}{rst}", w_p = HEADER_PRICE_COLS,)
}

const HEADER_PRICE_COLS: usize = 12;
/// "현재가 "(7) + 가격 + " " + 화살표(1) + "  체결량"(8): "체결량" 글자 끝까지의 폭
const HEADER_TAIL_COLS: usize = 7 + HEADER_PRICE_COLS + 2 + 8;
/// 호가 오른쪽 OHLC 가격 칸의 오른쪽 끝: 호가 줄 + "   │ " + "시가" + " " + 가격 12
const OHLC_PRICE_COLS: usize = 12;
const OHLC_END_COL: usize = ORDERBOOK_ROW_COLS + 5 + 4 + 1 + OHLC_PRICE_COLS;

/// 호가 제목 한 줄. "체결량" 글자의 오른쪽 끝이 end_col(= OHLC 가격 칸의 오른쪽 끝)에 오도록 채운다
fn orderbook_header(code: &str, q: &Quote, end_col: usize) -> String {
    let (head, head_w) = orderbook_head(code, q);
    let gap = end_col.saturating_sub(head_w + HEADER_TAIL_COLS).max(2);
    format!("{head}{}{}", " ".repeat(gap), orderbook_tail(code, q))
}

/// 모든 종목의 호가 제목·OHLC를 맞출 오른쪽 끝 칸. 기본은 OHLC 가격 끝, 종목명이 길면 그만큼 넓힌다
fn orderbook_end_col<'a>(items: impl Iterator<Item = (&'a String, &'a Quote)>) -> usize {
    items.map(|(code, q)| orderbook_head(code, q).1 + 2 + HEADER_TAIL_COLS).max().unwrap_or(0).max(OHLC_END_COL)
}

/// 직전 체결 대비 색·화살표 (시세 표 현재가와 호가 제목 현재가가 같이 씀)
fn tick_style(q: &Quote) -> (&'static str, &'static str) {
    match q.dir {
        1 => ("\x1b[31m", "▲"),
        -1 => ("\x1b[34m", "▼"),
        _ => ("", ""),
    }
}

/// 실시간 화면을 다시 그린다. 매 프레임 화면 전체를 지우면(`ESC[2J`) 지운 순간이 보여 깜박이고, 화면이
/// 터미널보다 길면 마지막 줄 개행으로 한 줄씩 스크롤된 뒤 다시 그려져 또 깜박인다. 그래서 커서만 맨 위로
/// 옮겨 덮어쓰고(`ESC[H` … `ESC[J`), 터미널 크기에 맞춰 자르고, 한 번에 써서 동기화 출력(?2026)으로 감싼다.
fn render(quotes: &BTreeMap<String, Quote>, status: &str) {
    use std::io::Write;
    use std::sync::Mutex;
    // 터미널 크기는 stty를 띄워 읽으므로 1초마다만 확인. 바뀌면 한 번 지우고 다시 그림
    static SIZE: Mutex<Option<((usize, usize), Instant)>> = Mutex::new(None);
    let (size, resized) = {
        let mut g = SIZE.lock().unwrap_or_else(|e| e.into_inner());
        match *g {
            Some((s, t)) if t.elapsed() < Duration::from_secs(1) => (s, false),
            prev => {
                let s = chart::term_size();
                *g = Some((s, Instant::now()));
                (s, prev.is_none_or(|(p, _)| p != s))
            }
        }
    };
    let body = quotes::fit_screen(&screen(quotes, status, size), size.0, size.1);
    let clear = if resized { "\x1b[2J" } else { "" };
    let mut out = std::io::stdout().lock();
    // 커서 숨김: 덮어쓰는 동안 커서가 화면을 훑고 지나가는 것도 깜박임처럼 보임 (종료 시 main에서 복구)
    let _ = write!(out, "\x1b[?2026h\x1b[?25l{clear}\x1b[H{body}\x1b[J\x1b[?2026l");
    let _ = out.flush();
}

/// 실시간 시세 화면 한 프레임 (터미널 크기 (cols, rows)에 맞춰 호가를 여러 열로 배치)
fn screen(quotes: &BTreeMap<String, Quote>, status: &str, (cols, rows): (usize, usize)) -> String {
    const RED: &str = "\x1b[31m"; // 한국식: 상승 빨강
    const BLUE: &str = "\x1b[34m"; // 하락 파랑
    const DIM: &str = "\x1b[2m";
    const RST: &str = "\x1b[0m";

    let mut out = String::new();
    out += &format!("토스증권 실시간 시세  {DIM}[{status}]  Ctrl+C 종료{RST}\n\n");
    // 종목 칸: 종목명(종목코드). 한글은 2칸이라 화면 폭 기준으로 맞춘다
    let labels: Vec<String> = quotes.iter().map(|(code, q)| table_label(code, q)).collect();
    let name_cols = labels.iter().map(|l| watch::width(l)).max().unwrap_or(0).max(8) + 2;
    out += &table_header(name_cols);
    out += &"-".repeat(name_cols + 44 + TS_COLS);
    out += "\n";

    // 현재가: 외화는 소수점(.) 위치를 종목끼리 맞추고, 원화는 예전처럼 오른쪽 정렬
    let prices: Vec<(String, String)> = quotes.iter().map(|(code, q)| price_parts(code, q)).collect();
    let frac_cols = prices.iter().map(|(_, f)| f.len()).max().unwrap_or(0);
    for (((_, q), label), (int, frac)) in quotes.iter().zip(&labels).zip(&prices) {
        let (color, arrow) = tick_style(q);
        let arrow = if arrow.is_empty() { " " } else { arrow };
        // 원화(소수 없음)는 예전처럼 칸 끝에 오른쪽 정렬, 외화는 소수점 위치를 서로 맞춤
        let price = if frac.is_empty() {
            format!("{int:>12}")
        } else {
            format!("{int:>w$}{frac:<frac_cols$}", w = 12usize.saturating_sub(frac_cols))
        };
        // 종목명(종목코드): 전일종가 대비 상승 빨강 / 하락 파랑
        let name_color = match change_rate(q) {
            Some(r) if r > 0.0 => RED,
            Some(r) if r < 0.0 => BLUE,
            _ => "",
        };
        out += &format!(
            "{name_color}{}{RST}{color}{:>12} {arrow}{RST}{name_color}{:>10}{RST}{color}{:>10}{RST}  {}{:>8}\n",
            watch::left(label, name_cols),
            price,
            rate_text(q),
            q.volume,
            watch::left(&short_ts(&q.ts), TS_COLS), // "12-11 종가"처럼 한글이 섞여도 화면 폭으로 맞춤
            q.ticks,
        );
    }

    // 호가 (매도 5호가 → 매수 5호가). 제목 줄 체결량 끝과 OHLC 가격 끝을 같은 칸(end_col)에 맞춘다
    let shown = || quotes.iter().filter(|(_, q)| !(q.asks.is_empty() && q.bids.is_empty()));
    let end_col = orderbook_end_col(shown());
    let ohlc_pad = " ".repeat(end_col - OHLC_END_COL);
    let mut blocks: Vec<String> = Vec::new();
    for (code, q) in shown() {
        let mut out = format!("{}\n", orderbook_header(code, q, end_col));
        // 호가 오른쪽에 당일 시가·고가·저가·종가
        let side: Vec<String> = q
            .ohlc
            .iter()
            .flat_map(|o| {
                // 종가(현재가)만 전일종가 대비 색 (상승 굵은 빨강 / 하락 굵은 파랑)
                [
                    ("시가", &o.open, ""),
                    ("고가", &o.high, ""),
                    ("저가", &o.low, ""),
                    ("종가", &o.close, change_color(q)),
                ]
                .map(|(label, p, c)| {
                    format!("   {ohlc_pad}{DIM}│{RST} {label} {c}{:>w$}{RST}", won(code, q, p), w = OHLC_PRICE_COLS)
                })
            })
            .collect();
        let rows: Vec<String> = q
            .asks
            .iter()
            .take(5)
            .rev()
            .map(|(p, v)| format!("  {BLUE}매도 {:>12} {:>10}{RST}", won(code, q, p), v))
            .chain(q.bids.iter().take(5).map(|(p, v)| format!("  {RED}매수 {:>12} {:>10}{RST}", won(code, q, p), v)))
            .collect();
        out += &side_by_side(&rows, &side);
        blocks.push(out);
    }
    out += &arrange_blocks(&blocks, rows.saturating_sub(out.lines().count()), cols.saturating_sub(1));
    out
}

/// 종목별 호가 상자를 세로로 쌓되, 남은 줄 수(avail_rows)를 넘으면 폭(max_w)이 허락하는 만큼 여러 열로 나란히 놓는다.
/// 상자마다 위에 빈 줄 하나. 종목이 많아 화면이 터미널보다 길면 아래 호가가 잘리므로 가능한 한 다 보이게 한다
fn arrange_blocks(blocks: &[String], avail_rows: usize, max_w: usize) -> String {
    const GAP: usize = 4;
    if blocks.is_empty() {
        return String::new();
    }
    let block_w = blocks.iter().flat_map(|b| b.lines()).map(quotes::vis_w).max().unwrap_or(0);
    let block_h = blocks.iter().map(|b| b.lines().count()).max().unwrap_or(0) + 1; // + 위 빈 줄
    let fit_cols = ((max_w + GAP) / (block_w + GAP)).clamp(1, blocks.len());
    let mut ncol = 1;
    while ncol < fit_cols && blocks.len().div_ceil(ncol) * block_h > avail_rows {
        ncol += 1;
    }
    let mut out = String::new();
    for chunk in blocks.chunks(ncol) {
        let lines: Vec<Vec<&str>> = chunk.iter().map(|b| b.lines().collect()).collect();
        let h = lines.iter().map(Vec::len).max().unwrap_or(0);
        out += "\n";
        for i in 0..h {
            let mut row = String::new();
            for (j, l) in lines.iter().enumerate() {
                let cell = l.get(i).copied().unwrap_or("");
                row += cell;
                if j + 1 < lines.len() {
                    row += &" ".repeat(block_w - quotes::vis_w(cell) + GAP);
                }
            }
            out += row.trim_end();
            out += "\n";
        }
    }
    out
}

/// 호가 한 줄의 화면 폭 ("  매도 " + 가격 12 + " " + 잔량 10, 한글 2자는 4칸)
const ORDERBOOK_ROW_COLS: usize = 30;

/// 호가 줄 오른쪽에 OHLC 줄을 붙인다. 호가가 OHLC보다 적으면 빈칸으로 채워 OHLC를 끝까지 보여 준다
fn side_by_side(rows: &[String], side: &[String]) -> String {
    let mut out = String::new();
    for i in 0..rows.len().max(side.len()) {
        match rows.get(i) {
            Some(r) => out += r,
            None => out += &" ".repeat(ORDERBOOK_ROW_COLS),
        }
        if let Some(s) = side.get(i) {
            out += s;
        }
        out += "\n";
    }
    out
}

/// 웹소켓 체결은 장중에만 오므로, 시작할 때 REST로 마지막 가격을 채워 둔다
/// (휴장·장 마감이면 현재가 API → 그것도 없으면 최근 일봉 종가). 실패해도 실시간 수신은 계속.
async fn seed_quotes(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    codes: &[String],
    quotes: &mut BTreeMap<String, Quote>,
) {
    let joined = codes.join(",");
    // 종목명 (호가 제목용). 실패하면 코드만 표시
    if let Ok(list) = api_get(http, auth, "/api/v1/stocks", &[("symbols", &joined)]).await {
        for item in list.as_array().into_iter().flatten() {
            let (Some(sym), Some(name)) = (item["symbol"].as_str(), item["name"].as_str()) else { continue };
            quotes.entry(normalize_code(sym)).or_default().name = name.to_string();
        }
    }
    if let Ok(list) = api_get(http, auth, "/api/v1/prices", &[("symbols", &joined)]).await {
        for item in list.as_array().into_iter().flatten() {
            let (Some(sym), Some(price)) = (item["symbol"].as_str(), item["lastPrice"].as_str()) else { continue };
            let q = quotes.entry(normalize_code(sym)).or_default();
            if q.price.is_empty() {
                q.price = price.to_string();
                q.prev = price.parse().ok();
                q.currency = item["currency"].as_str().unwrap_or("").to_string();
                q.ts = item["timestamp"].as_str().unwrap_or("").to_string();
            }
        }
    }
    // 최근 일봉: 호가 옆 시가·고가·저가·종가 + 현재가가 없을 때 종가로 대체
    let results = fetch_all(auth, codes.to_vec(), CANDLE_FETCH_CONCURRENCY, |code, token| async move {
        let q = [("symbol", code.as_str()), ("interval", "1d"), ("count", "2")];
        api_get_token(http, &token, "/api/v1/candles", &q).await
    })
    .await;
    for (code, result) in results {
        if let Ok(r) = result {
            let c = &r["candles"][0];
            let q = quotes.entry(code.clone()).or_default();
            q.ohlc = Ohlc::from_candle(c);
            q.base = r["candles"][1]["closePrice"].as_str().and_then(|p| p.parse().ok());
            if !q.price.is_empty() {
                continue;
            }
            if let Some(p) = c["closePrice"].as_str() {
                q.price = p.to_string();
                q.prev = p.parse().ok();
                q.currency = c["currency"].as_str().unwrap_or("").to_string();
                q.ts = format!("{} 종가", c["timestamp"].as_str().unwrap_or("").get(..10).unwrap_or(""));
            }
        }
    }
}

// ───────────────────────── 웹소켓 세션 ─────────────────────────

async fn run_session(mut ws: hub::Ws, codes: &mut Vec<String>, quotes: &mut BTreeMap<String, Quote>) -> Result<()> {
    ws.send(Message::Text(declaration(codes).into())).await?;
    render(quotes, "연결됨");

    let mut ping = interval(Duration::from_secs(PING_SECS));
    ping.tick().await; // 첫 tick은 즉시 완료되므로 소비
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut dirty = false; // 마지막으로 그린 뒤 바뀐 게 있는지

    loop {
        tokio::select! {
            _ = frame.tick(), if dirty => {
                render(quotes, "실시간 수신 중");
                dirty = false;
            }
            _ = ping.tick() => {
                // JSON이 아니라 따옴표 없는 텍스트 PING
                ws.send(Message::Text("PING".into())).await?;
            }
            msg = ws.next() => {
                let Some(msg) = msg else { bail!("서버가 연결을 닫음"); };
                match msg? {
                    Message::Text(txt) => {
                        let Ok(f) = serde_json::from_str::<Value>(&txt) else { continue };
                        match f["type"].as_str().unwrap_or("") {
                            "message" => {
                                let topic = f["topic"].as_str().unwrap_or("");
                                apply_message(quotes, topic, &f["data"]);
                                dirty = true;
                            }
                            "subscriptions" => {
                                // 거부된 항목은 다음 선언에서도 또 거부되므로 목록에서 제거
                                if let Some(rej) = f["rejected"].as_array() {
                                    for r in rej {
                                        if let Some(target) = r["target"].as_str() {
                                            if let Some(code) = target.rsplit(':').next() {
                                                codes.retain(|c| c != code);
                                                quotes.remove(code);
                                            }
                                        }
                                    }
                                }
                            }
                            "error" => {
                                let code = f["error"]["code"].as_str().unwrap_or("unknown");
                                match code {
                                    "server-shutdown" => bail!("서버 배포로 종료 (server-shutdown)"),
                                    "rate-limit-exceeded" => {
                                        sleep(Duration::from_secs(1)).await;
                                        ws.send(Message::Text(declaration(codes).into())).await?;
                                    }
                                    _ if ws_error_is_auth(&f["error"]) => {
                                        // 다른 프로그램이 토큰을 새로 받아 이 토큰이 끊김 → 호출한 쪽이 토큰을 버리고 재연결
                                        return Err(ApiError { status: 401, path: "웹소켓".into(), body: f["error"].to_string() }.into());
                                    }
                                    _ => bail!("서버 에러: {}", f["error"]),
                                }
                            }
                            _ => {} // "pong" 등
                        }
                    }
                    Message::Close(_) => bail!("close 프레임 수신"),
                    _ => {} // 표준 ping/pong은 라이브러리가 처리
                }
            }
        }
    }
}

// ───────────────────────── main ─────────────────────────

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--rank") {
        let Some(opts) = rank::parse_args(&args[1..])? else {
            println!("{}", rank::USAGE);
            return Ok(());
        };
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = rank::run(opts, auth) => { print!("\x1b[?25h"); r }
            _ = tokio::signal::ctrl_c() => { println!("\x1b[?25h\n종료합니다."); Ok(()) }
        };
    }

    if matches!(args.first().map(String::as_str), Some("chart" | "--chart")) {
        let opts = chart::parse_args(&args[1..])?;
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = chart::run(opts, auth) => { print!("\x1b[?25h"); r }
            _ = tokio::signal::ctrl_c() => { println!("\x1b[?25h\n종료합니다."); Ok(()) }
        };
    }

    if matches!(args.first().map(String::as_str), Some("histo" | "--histo")) {
        let opts = histo::parse_args(&args[1..])?;
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = histo::run(opts, auth) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if matches!(args.first().map(String::as_str), Some("sml" | "--sml")) {
        let opts = sml::parse_args(&args[1..])?;
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = sml::run(opts, auth) => { print!("\x1b[?25h"); r }
            _ = tokio::signal::ctrl_c() => { println!("\x1b[?25h\n종료합니다."); Ok(()) }
        };
    }

    if matches!(args.first().map(String::as_str), Some("watch" | "--watch" | "watchlist")) {
        let (market, rest) = watch::split_market(&args[1..]);
        let cmd = watch::parse_args(rest)?;
        if watch::run_local(&cmd, market)? {
            return Ok(());
        }
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = watch::run(cmd, market, auth) => { print!("\x1b[?25h"); r }
            _ = tokio::signal::ctrl_c() => { println!("\x1b[?25h\n종료합니다."); Ok(()) }
        };
    }

    let (client_id, client_secret) = load_credentials()?;

    let mut codes: Vec<String> = Vec::new();
    for c in args.iter().flat_map(|a| watch::split_codes(a)) {
        if !watch::valid_code(&c) || c.starts_with('-') {
            bail!("알 수 없는 종목코드·옵션: {c}\n\n사용법: toss-ticker [종목...]  (chart, histo, sml, watch, --rank 는 각 --help 참고)");
        }
        if !codes.contains(&c) {
            codes.push(c);
        }
    }
    if codes.is_empty() {
        codes = watch::load().unwrap_or_default();
        let max = MAX_SUBS_PER_CONN / 2;
        if codes.len() > max {
            eprintln!("관심종목 {}개 중 앞의 {max}개만 실시간 구독합니다 (연결당 구독 한도)", codes.len());
            codes.truncate(max);
        }
    }
    if codes.is_empty() {
        codes.push("005930".into());
    }
    if codes.len() * 2 > MAX_SUBS_PER_CONN {
        bail!("연결당 구독 한도 {MAX_SUBS_PER_CONN}건 초과 (종목당 체결+호가 2건)");
    }

    let mut auth = TokenCache::new(client_id, client_secret);
    let mut quotes: BTreeMap<String, Quote> = BTreeMap::new();
    let mut backoff = 1u64;
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    seed_quotes(&http, &mut auth, &codes, &mut quotes).await;

    let work = async {
        loop {
            let started = Instant::now();
            // 로컬 허브를 거쳐 다른 toss 프로그램과 연결 하나를 같이 씀 (계정당 웹소켓 2개 제한)
            let result = match hub::connect(&mut auth).await {
                Ok(ws) => run_session(ws, &mut codes, &mut quotes).await,
                Err(e) => Err(e),
            };
            let Err(e) = result else { continue };

            if is_unauthorized(&e) {
                auth.invalidate(); // 공유 토큰 파일을 다시 읽고, 그것도 무효면 재발급
            }
            if e.downcast_ref::<ApiError>().is_some_and(|a| a.status == 403) {
                return Err(e); // 허용 IP 미등록: 재시도해도 소용없음
            }
            if started.elapsed() > Duration::from_secs(10) {
                backoff = 1; // 한동안 정상 동작했다면 백오프 초기화
            }
            render(&quotes, &format!("끊김: {e:#} — {backoff}초 후 재연결"));
            sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(60);
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };

    tokio::select! {
        r = work => { print!("\x1b[?25h"); r }
        _ = tokio::signal::ctrl_c() => { println!("\x1b[?25h\n종료합니다."); Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orderbook_title_uses_name_when_known() {
        let q = Quote { name: "삼성전자".into(), ..Default::default() };
        assert_eq!(orderbook_title("005930", &q), "삼성전자(005930)");
        let q = Quote { name: "Apple".into(), ..Default::default() };
        assert_eq!(orderbook_title("AAPL", &q), "Apple(AAPL)");
    }

    fn candle() -> Value {
        serde_json::json!({"openPrice": "71000", "highPrice": "72000", "lowPrice": "70500", "closePrice": "71800"})
    }

    #[test]
    fn ohlc_from_candle() {
        let o = Ohlc::from_candle(&candle()).unwrap();
        assert_eq!(
            (o.open.as_str(), o.high.as_str(), o.low.as_str(), o.close.as_str()),
            ("71000", "72000", "70500", "71800")
        );
        assert_eq!(Ohlc::from_candle(&serde_json::json!({"closePrice": "1"})), None);
    }

    #[test]
    fn trade_updates_high_low_close() {
        let mut quotes = BTreeMap::new();
        quotes.insert("005930".to_string(), Quote { ohlc: Ohlc::from_candle(&candle()), ..Default::default() });
        apply_message(&mut quotes, "trade:kr:005930", &serde_json::json!({"price": "72500"}));
        apply_message(&mut quotes, "trade:kr:005930", &serde_json::json!({"price": "70000"}));
        apply_message(&mut quotes, "trade:kr:005930", &serde_json::json!({"price": "71200"}));
        let o = quotes["005930"].ohlc.clone().unwrap();
        assert_eq!(
            (o.open.as_str(), o.high.as_str(), o.low.as_str(), o.close.as_str()),
            ("71000", "72500", "70000", "71200")
        );
    }

    #[test]
    fn ohlc_shows_all_four_even_with_few_levels() {
        let rows = vec!["  매도 a".to_string(), "  매수 b".to_string()];
        let side: Vec<String> = ["시가", "고가", "저가", "종가"].iter().map(|s| format!(" {s}")).collect();
        let lines: Vec<String> = side_by_side(&rows, &side).lines().map(String::from).collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "  매도 a 시가");
        assert_eq!(lines[3], format!("{} 종가", " ".repeat(ORDERBOOK_ROW_COLS)));
        // OHLC가 없으면 호가만
        assert_eq!(side_by_side(&rows, &[]).lines().count(), 2);
    }

    /// ANSI 색 코드를 빼고 연속 공백을 하나로 (내용만 비교)
    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// ANSI 색 코드를 뺀 화면 폭
    fn cols(s: &str) -> usize {
        let mut t = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                t.push(c);
            }
        }
        // 화살표(▲▼)·세로줄(│)은 터미널에서 1칸
        t.chars().map(|c| if c.is_ascii() || matches!(c, '▲' | '▼' | '│') { 1 } else { 2 }).sum()
    }

    #[test]
    fn header_colors_and_rate_follow_prev_close() {
        let q = |price: &str| Quote {
            name: "삼성전자".into(),
            price: price.into(),
            base: Some(70000.0),
            ..Default::default()
        };
        let up = orderbook_header("005930", &q("71400"), OHLC_END_COL);
        assert!(up.starts_with("[삼성전자(005930) \x1b[1;31m +2.00%\x1b[0m 호가]"), "{up}");
        assert_eq!(plain(&up), "[삼성전자(005930) +2.00% 호가] 현재가 71,400 체결량 -");
        let down = orderbook_header("005930", &q("69300"), OHLC_END_COL);
        assert!(down.starts_with("[삼성전자(005930) \x1b[1;34m -1.00%\x1b[0m 호가]"), "{down}");
        assert_eq!(
            plain(&orderbook_header("005930", &q("70000"), OHLC_END_COL)),
            "[삼성전자(005930) 0.00% 호가] 현재가 70,000 체결량 -"
        );
        // 전일종가를 모르면 등락률 없이
        let unknown = Quote { name: "삼성전자".into(), price: "71400".into(), ..Default::default() };
        assert_eq!(
            plain(&orderbook_header("005930", &unknown, OHLC_END_COL)),
            "[삼성전자(005930) 호가] 현재가 71,400 체결량 -"
        );
    }

    #[test]
    fn header_volume_label_ends_at_ohlc_prices() {
        // 가격·등락률 자릿수가 바뀌어도 "체결량" 글자 끝 = OHLC 가격 끝 (수량은 그 뒤로 늘어나도 됨)
        let mk = |price: &str, base: f64, vol: &str, dir: i8| Quote {
            name: "애플".into(),
            price: price.into(),
            base: Some(base),
            volume: vol.into(),
            dir,
            currency: "USD".into(),
            ..Default::default()
        };
        let end = OHLC_END_COL.max(orderbook_head("AAPL", &mk("1", 1.0, "", 0)).1 + 2 + HEADER_TAIL_COLS);
        let lines = [
            orderbook_header("AAPL", &mk("339.46", 341.0, "10", -1), end),
            orderbook_header("AAPL", &mk("1234.5", 1200.0, "123456", 1), end),
            orderbook_header("AAPL", &mk("9.1", 9.1, "", 0), end),
        ];
        let label_end = |l: &str| cols(&l[..l.find("체결량").unwrap() + "체결량".len()]);
        for l in &lines {
            assert_eq!(label_end(l), end, "{l:?}");
        }
        // 기본 폭: 짧은 이름이면 OHLC 가격 끝에 정확히 맞음
        let short = Quote { name: "A".into(), price: "1".into(), ..Default::default() };
        assert_eq!(label_end(&orderbook_header("A", &short, OHLC_END_COL)), OHLC_END_COL);
        // OHLC 줄: 호가 30칸 + "   │ 시가 " + 가격 12 = OHLC_END_COL
        assert_eq!(cols(&format!("{}   │ 시가 {:>12}", " ".repeat(ORDERBOOK_ROW_COLS), "71,000")), OHLC_END_COL);
    }

    #[test]
    fn close_color_follows_prev_close() {
        let q = |price: &str| Quote { price: price.into(), base: Some(70000.0), ..Default::default() };
        assert_eq!(change_color(&q("71400")), "\x1b[1;31m");
        assert_eq!(change_color(&q("69300")), "\x1b[1;34m");
        assert_eq!(change_color(&q("70000")), "");
        assert_eq!(change_color(&Quote { price: "1".into(), ..Default::default() }), "");
    }

    #[test]
    fn header_shows_last_trade_volume() {
        let mut quotes = BTreeMap::new();
        quotes.insert("005930".to_string(), Quote { name: "삼성전자".into(), ..Default::default() });
        let h = |q: &Quote| orderbook_header("005930", q, OHLC_END_COL);
        assert_eq!(plain(&h(&quotes["005930"])), "[삼성전자(005930) 호가] 현재가 - 체결량 -");
        apply_message(&mut quotes, "trade:kr:005930", &serde_json::json!({"price": "71400", "volume": "1234"}));
        assert_eq!(plain(&h(&quotes["005930"])), "[삼성전자(005930) 호가] 현재가 71,400 체결량 1,234");
        apply_message(&mut quotes, "trade:kr:005930", &serde_json::json!({"price": "71500", "volume": "7"}));
        let up = h(&quotes["005930"]);
        assert_eq!(plain(&up), "[삼성전자(005930) 호가] 현재가 71,500 ▲ 체결량 7");
        assert!(up.contains("\x1b[31m      71,500 ▲\x1b[0m"), "{up:?}");
        assert!(up.contains("체결량 \x1b[31m7\x1b[0m"), "{up:?}");
    }

    #[test]
    fn table_label_shows_name_and_code() {
        let q = |n: &str| Quote { name: n.into(), ..Default::default() };
        assert_eq!(table_label("005930", &q("삼성전자")), "삼성전자(005930)");
        assert_eq!(table_label("AAPL", &q("Apple")), "Apple(AAPL)");
        assert_eq!(table_label("005930", &Quote::default()), "005930");
        // 아주 긴 이름은 잘림
        let long = table_label("ABCD", &q("Very Long Company Name Holdings Inc"));
        assert!(long.ends_with("…(ABCD)"), "{long}");
        assert!(watch::width(&long) <= TABLE_NAME_COLS + 1 + "(ABCD)".len()); // …는 2칸으로 셈
    }

    #[test]
    fn table_header_matches_row_columns() {
        // 각 제목의 끝(오른쪽 정렬)·시작(왼쪽 정렬) 화면 위치가 본문 칸과 같아야 한다
        let h = table_header(18);
        let h = h.trim_end_matches('\n');
        let end_of = |label: &str| watch::width(&h[..h.find(label).unwrap() + label.len()]);
        let start_of = |label: &str| watch::width(&h[..h.find(label).unwrap()]);
        assert_eq!(end_of("현재가"), 18 + 14);
        assert_eq!(end_of("등락률"), 18 + 14 + 10);
        assert_eq!(end_of("체결량"), 18 + 14 + 10 + 10);
        assert_eq!(start_of("체결시각"), 18 + 14 + 10 + 10 + 2);
        assert_eq!(end_of("틱수"), 18 + 14 + 10 + 10 + 2 + TS_COLS + 8);
        assert_eq!(watch::width(h), 18 + 44 + TS_COLS);
    }

    #[test]
    fn price_parts_align_decimal_point() {
        let q = |p: &str, cur: &str| Quote { price: p.into(), currency: cur.into(), ..Default::default() };
        assert_eq!(price_parts("AAPL", &q("339.46", "USD")), ("339".into(), ".46".into()));
        assert_eq!(price_parts("NVDA", &q("128", "USD")), ("128".into(), ".00".into()));
        assert_eq!(price_parts("NVDA", &q("128.5", "")), ("128".into(), ".50".into()));
        assert_eq!(price_parts("BRK.A", &q("712345.12", "USD")), ("712,345".into(), ".12".into()));
        assert_eq!(price_parts("005930", &q("175200", "")), ("175,200".into(), "".into()));
        assert_eq!(price_parts("005930", &q("175200.00", "KRW")), ("175,200".into(), "".into()));
        assert_eq!(price_parts("005930", &Quote::default()), ("-".into(), "".into()));
    }

    #[test]
    fn rate_text_signs() {
        let q = |price: &str| Quote { price: price.into(), base: Some(70000.0), ..Default::default() };
        assert_eq!(rate_text(&q("71400")), "+2.00%");
        assert_eq!(rate_text(&q("69300")), "-1.00%");
        assert_eq!(rate_text(&q("70000")), "0.00%");
        assert_eq!(rate_text(&Quote { price: "1".into(), ..Default::default() }), "-");
    }

    #[test]
    fn header_shows_current_price_and_volume() {
        let mut quotes = BTreeMap::new();
        quotes.insert(
            "AAPL".to_string(),
            Quote { name: "Apple".into(), price: "339".into(), currency: "USD".into(), ..Default::default() },
        );
        let h = |q: &Quote| plain(&orderbook_header("AAPL", q, OHLC_END_COL));
        // 실시간 체결 전에는 REST로 채운 현재가, 체결량은 "-"
        assert_eq!(h(&quotes["AAPL"]), "[Apple(AAPL) 호가] 현재가 339.00 체결량 -");
        apply_message(
            &mut quotes,
            "trade:us:AAPL",
            &serde_json::json!({"price": "339.5", "volume": "3", "currency": "USD"}),
        );
        assert_eq!(h(&quotes["AAPL"]), "[Apple(AAPL) 호가] 현재가 339.50 체결량 3");
    }

    #[test]
    fn short_ts_drops_millis_and_zone() {
        assert_eq!(short_ts("2026-12-15T01:13:23.000+09:00"), "12-15 01:13:23");
        assert_eq!(short_ts("2026-12-15T01:13:23+09:00"), "12-15 01:13:23");
        assert_eq!(short_ts("2026-12-11 종가"), "12-11 종가");
        assert_eq!(short_ts(""), "");
    }

    #[test]
    fn orderbook_title_falls_back_to_code() {
        assert_eq!(orderbook_title("005930", &Quote::default()), "005930");
    }

    fn book_quote(name: &str) -> Quote {
        let lv = |i: usize| (format!("{}.{:02}", 180 + i, i), format!("{}", 100 * i));
        Quote {
            name: name.into(),
            price: "180.00".into(),
            currency: "USD".into(),
            base: Some(178.0),
            ohlc: Some(Ohlc { open: "179".into(), high: "182".into(), low: "177".into(), close: "180".into() }),
            asks: (1..=5).map(lv).collect(),
            bids: (1..=5).map(lv).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn live_screen_puts_orderbooks_side_by_side_to_fit_height() {
        // 4종목 호가를 세로로만 쌓으면 50줄이 넘어 터미널보다 길어지고, 매 프레임 스크롤되며 깜박임
        let quotes: BTreeMap<String, Quote> =
            ["NVDA", "ANT", "AAPL", "GOOGL"].iter().map(|c| (c.to_string(), book_quote(c))).collect();
        let out = screen(&quotes, "실시간 수신 중", (160, 45));
        assert!(out.lines().count() <= 45, "{}줄", out.lines().count());
        assert!(out.lines().all(|l| quotes::vis_w(l) < 160));
        for c in ["NVDA", "ANT", "AAPL", "GOOGL"] {
            assert!(out.contains(&format!("{c}({c})")), "{c} 호가가 보여야 함");
        }
        // 넓고 긴 터미널에서는 예전처럼 세로로 쌓음
        let tall = screen(&quotes, "", (160, 80));
        assert!(tall.lines().count() > 45);
        // 좁은 터미널에서는 나란히 놓을 수 없으니 세로로 (fit_screen이 아래를 자름)
        let narrow = screen(&quotes, "", (80, 45));
        assert!(narrow.lines().all(|l| quotes::vis_w(l) < 80 || !l.contains("매도")));
    }

    #[test]
    fn arrange_blocks_keeps_alignment_with_wide_chars() {
        let blocks = vec!["가나\nab\n".to_string(), "x\n".to_string(), "y\n".to_string()];
        let out = arrange_blocks(&blocks, 6, 20); // 상자 높이 3(빈 줄 포함) → 2열이면 6줄
        assert_eq!(out, "\n가나    x\nab\n\ny\n");
    }
}

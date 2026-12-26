//! 토스증권 Open API 웹소켓 실시간 호가 터미널 뷰어 (kiwoom-ticker와 같은 호가 상자 양식, src/book_box.rs)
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
//! 수익률 분포: toss-ticker histo [기간] <종목...> [-w 구간폭%p]
//!   (기본 최근 250거래일, histo 150 NVDA면 150거래일. 전일 대비 종가 수익률 히스토그램과 요약 통계. 자세한 옵션은 toss-ticker histo --help)
//!
//! 수익 확률: toss-ticker prob <종목...> [-t 목표%,...] [-d 거래일] [-f 비용%]
//!   (지금 사서 1거래일 안에 비용 빼고 +0.5~5% 수익 낼 과거 확률 표와 막대. 자세한 옵션은 toss-ticker prob --help)
//!
//! 이동평균: toss-ticker ma <N...> [종목...]
//!   (N일 종가 이동평균과 현재가 괴리. 예: ma 30 005930, ma 60. 종목 생략 시 관심종목. 자세한 옵션은 toss-ticker ma --help)
//!
//! 볼린저 밴드: toss-ticker bol [N] [종목...] [-k 배수] [-d 거래일]
//!   (N일(기본 20) 볼린저 밴드 상단·중심·하단, -d 30이면 최근 30거래일 날짜별. 종목 생략 시 관심종목. 자세한 옵션은 toss-ticker bol --help)
//!
//! 변동성(σ): toss-ticker sd [기간] <종목...> [-k 배수] [-f 비용%]
//!   (최근 250거래일 일간 수익률 표준편차와 비용 뺀 σ 익절 수익률·목표가. 주문 없음, 주문은 toss-order sd. 자세한 옵션은 toss-ticker sd --help)
//!
//! 증권시장선: toss-ticker sml [kr|us] [종목...] [-n 거래일] [--rf PCT] [--rm PCT] [--once]
//!   (베타 vs 실현수익률, CAPM. 실시간 체결로 수익률·알파 갱신. kr은 코스피·코스피200·코스피200 선물·코스닥, us는 나스닥100 선물·나스닥·S&P 500 시세 상자.
//!    자세한 옵션은 toss-ticker sml --help)
//!
//! 알파: toss-ticker alpha [kr|us] [종목...] [-n 거래일] [--rf PCT] [--rm PCT]
//!   (sml과 같은 계산의 젠센 알파를 알파 큰 순으로 표 한 번 출력. 자세한 옵션은 toss-ticker alpha --help)
//!
//! 공분산·상관계수: toss-ticker cov|corl [기간] <종목1> <종목2> [종목...] | [--kr|--us] --top N
//!   (최근 250거래일 일간 수익률의 종목 간 공분산·상관계수 표. 자세한 옵션은 toss-ticker cov --help)
//! 효율적 투자선: toss-ticker frontier [기간] <종목1> <종목2> [종목...] | [--kr|--us] --top N
//!   (변동성·수익률 그래프와 최대샤프·최소위험 비중 표. 자세한 옵션은 toss-ticker frontier --help)
//! 라쏘 회귀: toss-ticker lasso [기간] <종목> [후보...] [--kr|--us] [--top N]
//!   (그 종목의 하루 등락을 설명하는 종목만 골라 표로. 자세한 옵션은 toss-ticker lasso --help)
//! 현금흐름: toss-ticker cash <종목...> [-q]
//!   (기업의 영업·투자·재무 현금흐름과 FCF 표·막대·요약. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker cash --help)
//! 설비투자: toss-ticker cpx <종목...>
//!   (기업의 설비투자 추이와 매출·영업현금·감가상각 대비 비율. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker cpx --help)
//! 순이익: toss-ticker np <종목...>
//!   (기업의 순이익 추이와 매출·영업이익·이익률. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker np --help)
//! 매출 성장: toss-ticker rev <종목...>
//!   (기업의 매출 추이와 성장률·연평균 성장률. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker rev --help)
//! 손익계산서: toss-ticker inc <종목...>
//!   (매출에서 순이익까지 항목별 추이와 이익률. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker inc --help)
//! 대차대조표: toss-ticker bal <종목...>
//!   (자산·부채·자본 요약과 부채비율·유동비율·순현금. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker bal --help)
//! 재무 요약: toss-ticker fds <종목...>
//!   (위 재무 명령들의 핵심을 한 화면에. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker fds --help)
//!
//! 명령은 소문자, 종목은 대문자로 구분한다: fds·cash·np·eps 등은 명령, FDS·CASH·NP·EPS는 종목
//!
//! 관심종목: toss-ticker watch [kr|us] [add|rm|list|clear] [종목...] [-s rate] [--once]
//!   (자세한 옵션은 toss-ticker watch --help)
//!   종목코드 없이 실행하면 저장된 관심종목을 실시간으로 구독합니다 (비어 있으면 삼성전자).

mod alpha;
mod balance;
mod bol_toss;
mod capex;
mod cashflow;
mod chart;
mod cluster;
mod covcorl;
mod frontier;
mod fundamentals;
mod histo;
mod income;
mod lasso;
mod ma_toss;
mod marketcap;
mod netprofit;
mod overview;
mod prob_toss;
mod rank;
mod revenue;
mod rsi;
mod sd_toss;
mod sml_toss;
mod statement;
mod valuation;
mod watch;

use std::{
    collections::BTreeMap,
    env,
    time::{Duration, Instant},
};

use anyhow::{bail, Result};
use serde_json::Value;
use tokio::time::interval;
use toss_ticker::book_box::{self, BoxView, Level, BOLD, DIM, RST};
use toss_ticker::live::{Event, Live};
use toss_ticker::quotes;
use toss_ticker::{
    api_get, api_get_token, declaration, fetch_all, is_kr, load_credentials, normalize_code, TokenCache,
    MAX_SUBS_PER_CONN,
};

const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만
const CANDLE_FETCH_CONCURRENCY: usize = 8;

// ───────────────────────── 시세 상태 ─────────────────────────

#[derive(Default)]
struct Quote {
    price: String,
    prev: Option<f64>,
    dir: i8,        // 1 상승, -1 하락, 0 보합
    volume: String, // 마지막 체결 수량
    ts: String,
    currency: String,
    name: String,            // 종목명 (조회 실패 시 빈 문자열 → 코드만 표시)
    ohlc: Option<Ohlc>,      // 당일(최근 거래일) 시가·고가·저가·종가
    base: Option<f64>,       // 전일종가 (최근 일봉 직전 거래일 종가, 관심종목 화면과 같은 기준)
    day_volume: Option<f64>, // 누적 거래량 (최근 일봉 거래량 + 그 뒤 실시간 체결량)
    asks: Vec<Level>,        // 매도 1호가부터
    bids: Vec<Level>,        // 매수 1호가부터
    book_time: String,       // 호가 시각 (시:분:초)
    frac: usize,             // 받은 가격 문자열의 최대 소수 자릿수
}

impl Quote {
    fn note_frac(&mut self, p: &str) {
        let f = p.split_once('.').map_or(0, |(_, f)| f.trim_end_matches('0').len());
        self.frac = self.frac.max(f);
    }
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

fn fnum(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.trim().parse().ok()).or_else(|| v.as_f64())
}

/// 호가 배열 → Level. 잔량 직전대비는 같은 가격의 이전 잔량과 비교 (토스는 대비를 주지 않음)
fn parse_levels(v: Option<&Value>, prev: &[Level], frac: &mut usize) -> Vec<Level> {
    v.and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| {
                    let price = fnum(&x["price"])?;
                    if let Some(s) = x["price"].as_str() {
                        *frac = (*frac).max(s.split_once('.').map_or(0, |(_, f)| f.trim_end_matches('0').len()));
                    }
                    let qty = fnum(&x["volume"]).unwrap_or(0.0);
                    let delta = prev.iter().find(|l| l.price == price).map_or(0.0, |l| qty - l.qty);
                    Some(Level { price, qty, delta })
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
            q.note_frac(&price);
            q.price = price;
            q.volume = data["volume"].as_str().unwrap_or("").to_string();
            if let (Some(d), Ok(v)) = (q.day_volume.as_mut(), q.volume.parse::<f64>()) {
                *d += v;
            }
            q.ts = data["timestamp"].as_str().unwrap_or("").to_string();
            q.currency = data["currency"].as_str().unwrap_or("").to_string();
        }
        "orderbook" => {
            let mut frac = q.frac;
            let old: Vec<Level> = q.asks.iter().chain(&q.bids).copied().collect();
            q.asks = parse_levels(data.get("asks"), &old, &mut frac);
            q.bids = parse_levels(data.get("bids"), &old, &mut frac);
            q.frac = frac;
            if let Some(t) = data["timestamp"].as_str() {
                q.book_time = time_of(t);
            }
        }
        _ => {} // 모르는 타입은 무시
    }
}

// ───────────────────────── 화면 ─────────────────────────

/// 호가 제목: "삼성전자(005930)", 종목명을 모르면 코드만
fn orderbook_title(code: &str, q: &Quote) -> String {
    let name = q.name.trim();
    if name.is_empty() {
        code.to_string()
    } else {
        format!("{name}({code})")
    }
}

/// 원화면 소수 없이, 외화면 소수 둘째 자리 이상 (받은 값에 더 긴 소수가 있으면 그만큼)
fn decimals(code: &str, q: &Quote) -> usize {
    let krw = if q.currency.is_empty() { is_kr(code) } else { q.currency == "KRW" };
    if krw {
        q.frac
    } else {
        q.frac.max(2)
    }
}

/// 시각 문자열에서 시:분:초만. "2026-12-15T01:13:23.000+09:00" → "01:13:23", 그 밖의 형식은 그대로
fn time_of(ts: &str) -> String {
    let b = ts.as_bytes();
    if b.len() >= 19 && b[10] == b'T' && b[13] == b':' && b[16] == b':' {
        ts[11..19].to_string()
    } else {
        ts.to_string()
    }
}

/// 공용 호가 상자(`book_box`)에 넘길 값
fn box_view(code: &str, q: &Quote) -> BoxView {
    let p = |s: &str| s.trim().parse::<f64>().ok();
    let o = q.ohlc.as_ref();
    let total = |side: &[Level]| (!side.is_empty()).then(|| side.iter().map(|l| l.qty).sum());
    BoxView {
        title: orderbook_title(code, q),
        decimals: decimals(code, q),
        base: q.base,
        cur: p(&q.price),
        tick: q.dir,
        volume: q.day_volume,
        // 토스 체결에는 매수·매도 구분이 없어 체결량은 기본색
        last_qty: p(&q.volume),
        neutral_qty: true,
        trade_time: time_of(&q.ts),
        open: o.and_then(|o| p(&o.open)),
        high: o.and_then(|o| p(&o.high)),
        low: o.and_then(|o| p(&o.low)),
        asks: q.asks.clone(),
        bids: q.bids.clone(),
        // 토스는 총잔량을 주지 않아 받은 호가 잔량의 합
        ask_total: total(&q.asks),
        bid_total: total(&q.bids),
        book_time: q.book_time.clone(),
        ..Default::default()
    }
}

/// 위아래로 보일 호가 수: 받은 호가 중 가장 깊은 단계 (최대 10, 아직 없으면 10)
fn depth_of(quotes: &BTreeMap<String, Quote>) -> usize {
    match quotes.values().map(|q| q.asks.len().max(q.bids.len())).max().unwrap_or(0) {
        0 => 10,
        n => n.min(10),
    }
}

/// 실시간 화면을 다시 그린다. 커서만 맨 위로 옮겨 덮어쓰고(`ESC[H` … `ESC[J`), 터미널 크기에 맞춰 자르고,
/// 동기화 출력(?2026)으로 감싸 깜박이지 않게 한다. 터미널 크기가 바뀌면 한 번 지우고 다시 그림
fn render(quotes: &BTreeMap<String, Quote>, status: &str) {
    use std::sync::Mutex;
    // 터미널 크기는 stty를 띄워 읽으므로 1초마다만 확인
    static SIZE: Mutex<Option<((usize, usize), Instant)>> = Mutex::new(None);
    let (size, resized) = {
        let mut g = SIZE.lock().unwrap_or_else(|e| e.into_inner());
        match *g {
            Some((s, t)) if t.elapsed() < Duration::from_secs(1) => (s, false),
            prev => {
                let s = book_box::term_size();
                *g = Some((s, Instant::now()));
                (s, prev.is_none_or(|(p, _)| p != s))
            }
        }
    };
    if resized {
        print!("\x1b[2J");
    }
    // 커서 숨김: 덮어쓰는 동안 커서가 화면을 훑고 지나가는 것도 깜박임처럼 보임 (종료 시 main에서 복구)
    print!("\x1b[?25l");
    book_box::draw(&screen(quotes, status, size.0), size);
}

/// 실시간 호가 화면 한 프레임: 상태 줄 + 종목별 호가 상자 (kiwoom-ticker와 같은 양식)
fn screen(quotes: &BTreeMap<String, Quote>, status: &str, cols: usize) -> String {
    let head = format!("{BOLD}토스 실시간 호가{RST} {DIM}· {status} · {} · Ctrl-C 종료{RST}", book_box::now_hms());
    let depth = depth_of(quotes);
    let boxes: Vec<Vec<String>> =
        quotes.iter().map(|(code, q)| book_box::book_box(&box_view(code, q), depth)).collect();
    book_box::screen(&boxes, &head, cols)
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
                q.note_frac(price);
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
            q.day_volume = fnum(&c["volume"]);
            for k in ["openPrice", "highPrice", "lowPrice", "closePrice"] {
                q.note_frac(c[k].as_str().unwrap_or(""));
            }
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

// ───────────────────────── main ─────────────────────────

/// 종목 없이 명령만 쳤을 때 덧붙이는 안내. 명령 이름이 티커이기도 하면(FDS, CASH) 시세를 보려던 것일 수 있다
fn ticker_hint(args: &[String]) -> Option<String> {
    let [cmd] = args else { return None };
    let name = cmd.strip_prefix("--").unwrap_or(cmd);
    let up = name.to_ascii_uppercase();
    Some(format!("소문자 {name}은(는) 명령, 대문자 {up}은(는) 종목입니다. {up} 종목의 시세는 toss-ticker {up}"))
}

fn print_usage(args: &[String], usage: &str) {
    println!("{usage}");
    if let Some(h) = ticker_hint(args) {
        println!("\n{h}");
    }
}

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

    if matches!(args.first().map(String::as_str), Some("prob" | "--prob")) {
        let opts = prob_toss::parse_args(&args[1..])?;
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = prob_toss::run(opts, auth) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| rsi::is_cmd(a)) {
        let Some(opts) = rsi::parse_args(&args)? else {
            println!("{}", rsi::USAGE);
            return Ok(());
        };
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = rsi::run(opts, auth) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| toss_ticker::ma::is_cmd(a)) {
        let Some(opts) = ma_toss::parse_args(&args)? else {
            println!("{}", ma_toss::usage());
            return Ok(());
        };
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = ma_toss::run(opts, auth) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| toss_ticker::bollinger::is_cmd(a)) {
        let Some(opts) = bol_toss::parse_args(&args)? else {
            println!("{}", toss_ticker::bollinger::usage());
            return Ok(());
        };
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = bol_toss::run(opts, auth) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| toss_ticker::sd::is_cmd(a)) {
        let Some(opts) = sd_toss::parse_args(&args)? else {
            println!("{}", sd_toss::usage());
            return Ok(());
        };
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = sd_toss::run(opts, auth) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().and_then(|a| valuation::Kind::of(a)).is_some() {
        let Some(opts) = valuation::parse_args(&args)? else {
            print_usage(&args, valuation::USAGE);
            return Ok(());
        };
        return tokio::select! {
            r = valuation::run(opts) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| capex::is_cmd(a)) {
        let Some(symbols) = cashflow::parse_symbols(&args[1..], capex::USAGE)? else {
            print_usage(&args, capex::USAGE);
            return Ok(());
        };
        return tokio::select! {
            r = capex::run(symbols) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| netprofit::is_cmd(a)) {
        let Some(symbols) = cashflow::parse_symbols(&args[1..], netprofit::USAGE)? else {
            print_usage(&args, netprofit::USAGE);
            return Ok(());
        };
        return tokio::select! {
            r = netprofit::run(symbols) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| revenue::is_cmd(a)) {
        let Some(symbols) = cashflow::parse_symbols(&args[1..], revenue::USAGE)? else {
            print_usage(&args, revenue::USAGE);
            return Ok(());
        };
        return tokio::select! {
            r = revenue::run(symbols) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| income::is_cmd(a)) {
        let Some(symbols) = cashflow::parse_symbols(&args[1..], income::USAGE)? else {
            print_usage(&args, income::USAGE);
            return Ok(());
        };
        return tokio::select! {
            r = income::run(symbols) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| balance::is_cmd(a)) {
        let Some(symbols) = cashflow::parse_symbols(&args[1..], balance::USAGE)? else {
            print_usage(&args, balance::USAGE);
            return Ok(());
        };
        return tokio::select! {
            r = balance::run(symbols) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| overview::is_cmd(a)) {
        let Some(symbols) = cashflow::parse_symbols(&args[1..], overview::USAGE)? else {
            print_usage(&args, overview::USAGE);
            return Ok(());
        };
        return tokio::select! {
            r = overview::run(symbols) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| cashflow::is_cmd(a)) {
        let Some(opts) = cashflow::parse_args(&args)? else {
            print_usage(&args, cashflow::USAGE);
            return Ok(());
        };
        return tokio::select! {
            r = cashflow::run(opts) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| alpha::is_cmd(a)) {
        let Some(opts) = alpha::parse(&args)? else {
            println!("{}", alpha::USAGE);
            return Ok(());
        };
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = alpha::run(opts, auth) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if args.first().is_some_and(|a| lasso::is_cmd(a)) {
        let Some(opts) = lasso::parse_args(&args)? else {
            println!("{}", lasso::USAGE);
            return Ok(());
        };
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = lasso::run(opts, auth) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if let Some(kind) = args.first().and_then(|a| covcorl::Kind::of(a)) {
        let Some(opts) = covcorl::parse_args(&args)? else {
            println!("{}", kind.usage());
            return Ok(());
        };
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = covcorl::run(opts, auth) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }

    if matches!(args.first().map(String::as_str), Some("sml" | "--sml")) {
        let opts = sml_toss::parse_args(&args[1..])?;
        let (client_id, client_secret) = load_credentials()?;
        let auth = TokenCache::new(client_id, client_secret);
        return tokio::select! {
            r = sml_toss::run(opts, auth) => { print!("\x1b[?25h"); r }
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
            bail!("알 수 없는 종목코드·옵션: {c}\n\n사용법: toss-ticker [종목...]  (chart, histo, prob, rsi, ma, bol, per, eps, cash, cpx, np, rev, inc, bal, fds, sml, alpha, cov, corl, frontier, lasso, watch, --rank 는 각 --help 참고)");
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
    let http = toss_ticker::http::client(toss_ticker::http::READ_TIMEOUT)?;
    seed_quotes(&http, &mut auth, &codes, &mut quotes).await;

    // 로컬 허브를 거쳐 다른 toss 프로그램과 연결 하나를 같이 씀 (계정당 웹소켓 2개 제한)
    let mut live = Live::new(declaration(&codes)).waiting_text("연결됨");
    let work = async {
        let mut frame = interval(Duration::from_millis(FRAME_MS));
        frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut dirty = true; // 마지막으로 그린 뒤 바뀐 게 있는지
        loop {
            match live.ensure(&mut auth).await {
                Some(Err(e)) if toss_ticker::http::kind(&e) == toss_ticker::http::ErrorKind::Forbidden => {
                    return Err(e); // 허용 IP 미등록: 재시도해도 소용없음
                }
                Some(_) => dirty = true,
                None => {}
            }
            tokio::select! {
                _ = frame.tick(), if dirty => {
                    let status = match live.status() {
                        "실시간" => "실시간 수신 중",
                        s => s,
                    };
                    render(&quotes, status);
                    dirty = false;
                }
                ev = live.next() => match ev {
                    Event::Message { topic, data } => {
                        apply_message(&mut quotes, &topic, &data);
                        dirty = true;
                    }
                    Event::Rejected(rej) => {
                        // 거부된 항목은 다음 선언에서도 또 거부되므로 목록에서 빼고 다시 선언
                        for r in &rej {
                            if let Some(code) = r["target"].as_str().and_then(|t| t.rsplit(':').next()) {
                                codes.retain(|c| c != code);
                                quotes.remove(code);
                            }
                        }
                        live.set_declaration(declaration(&codes));
                        dirty = true;
                    }
                    Event::Idle => {}
                    _ => dirty = true,
                },
            }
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

    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut esc = false;
        for ch in s.chars() {
            if esc {
                esc = !ch.is_ascii_alphabetic();
            } else if ch == '\x1b' {
                esc = true;
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn orderbook_title_uses_name_when_known() {
        let q = Quote { name: "삼성전자".into(), ..Default::default() };
        assert_eq!(orderbook_title("005930", &q), "삼성전자(005930)");
        assert_eq!(orderbook_title("005930", &Quote::default()), "005930");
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
    fn trade_updates_high_low_close_and_volume() {
        let mut quotes = BTreeMap::new();
        quotes.insert(
            "005930".to_string(),
            Quote { ohlc: Ohlc::from_candle(&candle()), day_volume: Some(100.0), ..Default::default() },
        );
        apply_message(&mut quotes, "trade:kr:005930", &serde_json::json!({"price": "72500", "volume": "5"}));
        apply_message(&mut quotes, "trade:kr:005930", &serde_json::json!({"price": "70000", "volume": "7"}));
        apply_message(&mut quotes, "trade:kr:005930", &serde_json::json!({"price": "71200"}));
        let q = &quotes["005930"];
        let o = q.ohlc.clone().unwrap();
        assert_eq!(
            (o.open.as_str(), o.high.as_str(), o.low.as_str(), o.close.as_str()),
            ("71000", "72500", "70000", "71200")
        );
        assert_eq!(q.day_volume, Some(112.0));
        assert_eq!(q.dir, 1);
    }

    #[test]
    fn orderbook_delta_compares_same_price() {
        let mut quotes = BTreeMap::new();
        let book = |a: &str, b: &str| {
            serde_json::json!({
                "asks": [{"price": "70100", "volume": a}],
                "bids": [{"price": "70000", "volume": b}],
                "timestamp": "2026-12-15T09:31:02.000+09:00",
            })
        };
        apply_message(&mut quotes, "orderbook:kr:005930", &book("100", "50"));
        apply_message(&mut quotes, "orderbook:kr:005930", &book("90", "60"));
        let q = &quotes["005930"];
        assert_eq!(q.asks[0], Level { price: 70100.0, qty: 90.0, delta: -10.0 });
        assert_eq!(q.bids[0], Level { price: 70000.0, qty: 60.0, delta: 10.0 });
        assert_eq!(q.book_time, "09:31:02");
    }

    #[test]
    fn time_of_keeps_hms() {
        assert_eq!(time_of("2026-12-15T01:13:23.000+09:00"), "01:13:23");
        assert_eq!(time_of("2026-12-11 종가"), "2026-12-11 종가");
    }

    #[test]
    fn decimals_follow_currency() {
        let mut q = Quote::default();
        assert_eq!(decimals("005930", &q), 0);
        assert_eq!(decimals("AAPL", &q), 2);
        q.note_frac("12.3450");
        assert_eq!(decimals("AAPL", &q), 3);
    }

    #[test]
    fn screen_matches_kiwoom_layout() {
        let mut quotes = BTreeMap::new();
        quotes.insert(
            "005930".to_string(),
            Quote {
                name: "삼성전자".into(),
                price: "180800".into(),
                base: Some(174000.0),
                ohlc: Ohlc::from_candle(&serde_json::json!({
                    "openPrice": "180700", "highPrice": "181000", "lowPrice": "176200", "closePrice": "180800"
                })),
                day_volume: Some(17556721.0),
                asks: vec![Level { price: 180900.0, qty: 17621.0, delta: 0.0 }],
                bids: vec![Level { price: 180800.0, qty: 3506.0, delta: 0.0 }],
                ..Default::default()
            },
        );
        let s = plain(&screen(&quotes, "연결됨", 200));
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines[0].starts_with("토스 실시간 호가 · 연결됨 · "), "{s}");
        assert!(lines[2].starts_with("삼성전자(005930)") && lines[2].ends_with("180,800  ▲6,800 +3.91%"), "{s}");
        assert!(lines[3].starts_with("거래량 17,556,721"), "{s}");
        assert!(
            lines[4].starts_with("시 180,700  고 181,000  저 176,200") && lines[4].ends_with("기준 174,000"),
            "{s}"
        );
        assert!(s.contains("17,621 │   180,900  +3.97 │"), "{s}");
        assert!(s.contains("│   180,800  +3.91 │      3,506"), "{s}");
        // 받은 호가가 1단계뿐이면 위아래 1줄씩
        assert_eq!(lines.len(), 2 + 4 + 2 + 2);
    }
}

//! 키움증권 실시간 호가 터미널 뷰어
//!
//! 사용법:
//!   export KIWOOM_APP_KEY=...
//!   export KIWOOM_SECRET_KEY=...
//!   export KIWOOM_MOCK=1          # 모의투자 서버 (없으면 키에 맞는 서버를 자동으로 찾음)
//!   kiwoom-ticker 005930 000660   # 종목코드 생략 시 삼성전자
//!   kiwoom-ticker 005930 -n 5     # 5호가까지만
//!   kiwoom-ticker NVDA NY:IBM     # 미국주식 (거래소는 자동으로 찾음, ND:/NY:/NA:로 지정 가능)
//!
//! 키움 웹소켓에 `0D`(주식호가잔량)와 `0B`(주식체결)를 등록해 10호가 잔량·직전대비, 총잔량, 현재가·체결을
//! 실시간으로 그린다. 시작할 때 REST로 종목명·기준가(`ka10001`)와 현재 호가(`ka10004`)를 받아 장이 쉬는
//! 동안에도 화면이 비지 않게 한다. 연결이 끊기면 알아서 다시 접속하고 등록을 복구한다 (`kiwoom.rs`).
//! 코드 뒤에 `_NX`(넥스트레이드)·`_AL`(통합)을 붙이면 그 시장 호가를 본다.
//!
//! `kiwoom-ticker prob 005930`: 키움 일봉(`ka10081`, 미국 `usa06012`)으로 지금 사면 1거래일 안에
//! 비용 빼고 +N% 수익 낼 과거 확률을 표와 막대로 보인다 (계산·화면은 `toss_ticker::prob`, toss-ticker prob와 같음).
//!
//! 미국주식은 `/api/us/websocket`에 `FE`(체결)·`FT`(10호가)를 등록한다. 시작할 때 `usa20101`(10호가)을
//! 나스닥 → 뉴욕 → 아멕스 순서로 물어 거래소를 찾고, 그 응답으로 종목명·현재가·호가를 먼저 채운다.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use toss_ticker::book_box::{self, draw, now_hms, term_size, BoxView, BOLD, DIM, RST};
use toss_ticker::candles::Candle;
use toss_ticker::kiwoom::{us_item, Config, Event, Realtime, TokenManager};
use toss_ticker::prob;

const FRAME_MS: u64 = 250; // 호가가 몰려도 화면은 초당 4번까지만
const MAX_DEPTH: usize = 10;
const GRP: &str = "1";
/// REST 연속 호출 간격 (키움은 초당 호출 수 제한이 있음)
const REST_GAP: Duration = Duration::from_millis(250);

// ───────────────────────── 값 해석 ─────────────────────────

/// 키움 숫자 문자열 ("+70000", "-1,234", "+187.25", " 0") → 부호 있는 수
fn num(s: &str) -> Option<f64> {
    let s: String = s.trim().chars().filter(|c| *c != ',').collect();
    s.strip_prefix('+').unwrap_or(&s).parse::<f64>().ok().filter(|v| v.is_finite())
}

fn fnum(s: &str) -> Option<f64> {
    num(s)
}

/// "093102" → "09:31:02" (날짜가 붙은 "20261217083615"면 뒤의 시각만)
fn hms(s: &str) -> String {
    let s = s.trim();
    let s = if s.len() >= 12 && s.bytes().all(|b| b.is_ascii_digit()) { &s[s.len() - 6..] } else { s };
    if s.len() >= 6 && s.is_char_boundary(6) && s[..6].bytes().all(|b| b.is_ascii_digit()) {
        format!("{}:{}:{}", &s[0..2], &s[2..4], &s[4..6])
    } else {
        s.to_string()
    }
}

// ───────────────────────── 종목 상태 ─────────────────────────

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Level {
    price: f64,
    qty: f64,
    /// 잔량 직전대비
    delta: f64,
}

#[derive(Debug, Default)]
struct Book {
    code: String,
    /// 미국주식 거래소 (`ND`·`NY`·`NA`). 국내면 None, 미국인데 아직 못 찾았으면 Some("")
    us_exch: Option<String>,
    name: String,
    /// 기준가 (전일 종가). 상승·하락 색과 등락률 기준
    base: Option<f64>,
    cur: Option<f64>,
    change: Option<f64>,
    rate: Option<f64>,
    open: Option<f64>,
    high: Option<f64>,
    low: Option<f64>,
    volume: Option<f64>,
    /// 마지막 체결량 (+ 매수체결, - 매도체결)
    last_qty: Option<f64>,
    trade_time: String,
    strength: Option<f64>,
    /// 직전 체결 대비 (1 오름, -1 내림)
    tick: i8,
    asks: [Level; MAX_DEPTH],
    bids: [Level; MAX_DEPTH],
    ask_total: Option<f64>,
    bid_total: Option<f64>,
    book_time: String,
    /// 예상체결가 (동시호가 때만 0이 아님)
    expected: Option<f64>,
    /// 실시간 체결·호가를 한 번이라도 받았나 (그 뒤엔 REST 스냅샷으로 덮지 않음)
    got_trade: bool,
    got_book: bool,
}

type Fids = BTreeMap<String, String>;

impl Book {
    fn new(code: &str) -> Self {
        let us_exch = (!is_kr_code(code)).then(String::new);
        Self { code: code.to_string(), us_exch, ..Default::default() }
    }

    fn is_us(&self) -> bool {
        self.us_exch.is_some()
    }

    /// `0D` 주식호가잔량 (또는 같은 FID로 바꾼 REST 스냅샷)
    fn apply_book(&mut self, v: &Fids) {
        let g = |fid: usize| v.get(&fid.to_string()).and_then(|s| num(s));
        for i in 0..MAX_DEPTH {
            let set = |lv: &mut Level, p: Option<f64>, q: Option<f64>, d: Option<f64>| {
                if let Some(p) = p {
                    lv.price = p.abs();
                }
                if let Some(q) = q {
                    lv.qty = q.abs();
                }
                if let Some(d) = d {
                    lv.delta = d;
                }
            };
            set(&mut self.asks[i], g(41 + i), g(61 + i), g(81 + i));
            set(&mut self.bids[i], g(51 + i), g(71 + i), g(91 + i));
        }
        if let Some(t) = g(121) {
            self.ask_total = Some(t.abs());
        }
        if let Some(t) = g(125) {
            self.bid_total = Some(t.abs());
        }
        if let Some(e) = g(23) {
            self.expected = Some(e.abs()).filter(|e| *e > 0.0);
        }
        if let Some(t) = v.get("21") {
            self.book_time = hms(t);
        }
    }

    /// `0B` 주식체결
    fn apply_trade(&mut self, v: &Fids) {
        let g = |k: &str| v.get(k).and_then(|s| num(s));
        if let Some(p) = g("10").map(f64::abs) {
            if let Some(prev) = self.cur {
                self.tick = if p > prev {
                    1
                } else if p < prev {
                    -1
                } else {
                    0
                };
            }
            self.cur = Some(p);
        }
        if let Some(c) = g("11") {
            self.change = Some(c);
            if self.base.is_none() {
                self.base = self.cur.map(|p| p - c);
            }
        }
        if let Some(r) = v.get("12").and_then(|s| fnum(s)) {
            self.rate = Some(r);
        }
        if let Some(x) = g("13") {
            self.volume = Some(x.abs());
        }
        if let Some(x) = g("15") {
            self.last_qty = Some(x);
        }
        for (k, slot) in [("16", &mut self.open), ("17", &mut self.high), ("18", &mut self.low)] {
            if let Some(x) = g(k) {
                *slot = Some(x.abs());
            }
        }
        // 고가·저가는 체결가를 넘지 않게 (모의투자 서버는 시고저가 갱신되지 않고 전일 종가로 올 때가 있음)
        if let Some(p) = self.cur.filter(|p| *p > 0.0) {
            self.high = Some(self.high.map_or(p, |h| h.max(p)));
            self.low = Some(self.low.filter(|l| *l > 0.0).map_or(p, |l| l.min(p)));
        }
        if let Some(s) = v.get("228").and_then(|s| fnum(s)) {
            self.strength = Some(s);
        }
        // 미국주식(FE)은 51020 현지 체결시간(초 단위)이 따로 온다. 있으면 그걸 쓴다
        let local = v.get("51020").map(|t| t.trim()).filter(|t| !t.is_empty() && t.bytes().any(|b| b != b'0'));
        if let Some(t) = local.or(v.get("20").map(String::as_str)) {
            self.trade_time = hms(t);
        }
    }

    /// `ka10001` 주식기본정보: 종목명·기준가, 실시간 체결이 아직 없으면 현재가도
    fn apply_info(&mut self, v: &Value) {
        let s = |k: &str| v[k].as_str().unwrap_or("");
        let n = |k: &str| num(s(k));
        if !s("stk_nm").trim().is_empty() {
            self.name = s("stk_nm").trim().to_string();
        }
        if let Some(b) = n("base_pric").map(f64::abs).filter(|b| *b > 0.0) {
            self.base = Some(b);
        }
        if self.got_trade {
            return;
        }
        self.cur = n("cur_prc").map(f64::abs).filter(|p| *p > 0.0).or(self.cur);
        self.change = n("pred_pre").or(self.change);
        self.rate = fnum(s("flu_rt")).or(self.rate);
        self.volume = n("trde_qty").map(f64::abs).or(self.volume);
        self.open = n("open_pric").map(f64::abs).filter(|p| *p > 0.0).or(self.open);
        self.high = n("high_pric").map(f64::abs).filter(|p| *p > 0.0).or(self.high);
        self.low = n("low_pric").map(f64::abs).filter(|p| *p > 0.0).or(self.low);
    }
}

/// `ka10004` 주식호가 응답을 `0D`와 같은 FID 맵으로 바꾼다
fn snapshot_fids(v: &Value) -> Fids {
    let mut m = Fids::new();
    let mut put = |fid: usize, key: &str| {
        if let Some(s) = v[key].as_str().filter(|s| !s.trim().is_empty()) {
            m.insert(fid.to_string(), s.to_string());
        }
    };
    for lv in 1..=MAX_DEPTH {
        let i = lv - 1;
        let (sp, sq, bp, bq) = if lv == 1 {
            ("sel_fpr_bid".to_string(), "sel_fpr_req".to_string(), "buy_fpr_bid".to_string(), "buy_fpr_req".to_string())
        } else {
            (
                format!("sel_{lv}th_pre_bid"),
                format!("sel_{lv}th_pre_req"),
                format!("buy_{lv}th_pre_bid"),
                format!("buy_{lv}th_pre_req"),
            )
        };
        put(41 + i, &sp);
        put(61 + i, &sq);
        put(81 + i, &format!("sel_{lv}th_pre_req_pre"));
        put(51 + i, &bp);
        put(71 + i, &bq);
        put(91 + i, &format!("buy_{lv}th_pre_req_pre"));
    }
    put(121, "tot_sel_req");
    put(125, "tot_buy_req");
    put(21, "bid_req_base_tm");
    m
}

/// `usa20101` 미국주식 10호가 응답을 `FT`(= `0D`)와 같은 FID 맵으로 바꾼다
fn us_snapshot_fids(v: &Value) -> Fids {
    let mut m = Fids::new();
    let mut put = |fid: usize, key: &str| {
        if let Some(s) = v[key].as_str().filter(|s| !s.trim().is_empty()) {
            m.insert(fid.to_string(), s.to_string());
        }
    };
    for lv in 1..=MAX_DEPTH {
        let i = lv - 1;
        put(41 + i, &format!("sel_{lv}bid"));
        put(61 + i, &format!("sel_{lv}bid_req"));
        put(81 + i, &format!("sel_{lv}bid_jub_pre"));
        put(51 + i, &format!("buy_{lv}bid"));
        put(71 + i, &format!("buy_{lv}bid_req"));
        put(91 + i, &format!("buy_{lv}bid_jub_pre"));
    }
    put(121, "tot_sel_req");
    put(125, "tot_buy_req");
    put(21, "bid_tm");
    m
}

/// `usa20101` 응답에 종목이 들어 있나 (없는 거래소로 물으면 빈 값이 온다)
fn us_snapshot_found(v: &Value) -> bool {
    let has = |k: &str| v[k].as_str().is_some_and(|s| !s.trim().is_empty());
    has("stk_nm") || v["cur_prc"].as_str().and_then(num).is_some_and(|p| p != 0.0)
}

// ───────────────────────── 화면 ─────────────────────────

impl Book {
    /// 공용 호가 상자(`book_box`)에 넘길 값
    fn view(&self) -> BoxView {
        let lv = |l: &Level| book_box::Level { price: l.price, qty: l.qty, delta: l.delta };
        // 미국주식은 센트(1달러 미만은 0.0001달러) 단위
        let decimals = match (&self.us_exch, self.cur) {
            (None, _) => 0,
            (Some(_), Some(p)) if p > 0.0 && p < 1.0 => 4,
            (Some(_), _) => 2,
        };
        let code = match (self.us_exch.as_deref(), us_sym(self)) {
            (Some(x), Some(sym)) if !x.is_empty() => format!("{x}:{sym}"),
            _ => self.code.clone(),
        };
        BoxView {
            title: if self.name.is_empty() { code } else { format!("{}({code})", self.name) },
            decimals,
            base: self.base,
            cur: self.cur,
            change: self.change,
            rate: self.rate,
            tick: self.tick,
            volume: self.volume,
            last_qty: self.last_qty,
            neutral_qty: false,
            trade_time: self.trade_time.clone(),
            strength: self.strength,
            expected: self.expected,
            open: self.open,
            high: self.high,
            low: self.low,
            asks: self.asks.iter().map(lv).collect(),
            bids: self.bids.iter().map(lv).collect(),
            ask_total: self.ask_total,
            bid_total: self.bid_total,
            book_time: self.book_time.clone(),
        }
    }
}

fn screen(books: &[Book], depth: usize, status: &str, cols: usize) -> String {
    let boxes: Vec<Vec<String>> = books.iter().map(|b| book_box::book_box(&b.view(), depth)).collect();
    book_box::screen(&boxes, status, cols)
}

// ───────────────────────── 실행 ─────────────────────────

struct Opts {
    /// 국내 6자리 코드(뒤에 _NX/_AL) 또는 미국 티커(앞에 ND:/NY:/NA: 가능)
    codes: Vec<String>,
    depth: usize,
}

const HELP: &str = "\
키움 실시간 호가 뷰어

사용법: kiwoom-ticker [종목...] [-n 호가수]
       kiwoom-ticker prob <종목...> [-t 목표%,...] [-d 거래일] [-n 일봉 수] [-f 비용%]
         지금 사면 N거래일 안에 비용 빼고 +목표% 수익 낼 과거 확률 (키움 일봉, 자세히는 prob --help)

  종목       국내: 6자리 코드 (예: 005930). _NX(넥스트레이드)·_AL(통합)을 붙일 수 있음
             미국: 티커 (예: NVDA, BRK.B). 거래소는 자동으로 찾고, ND:/NY:/NA:로 정할 수도 있음
             생략하면 005930
  -n N       위아래로 보일 호가 수 (1~10, 기본 10)

환경변수: KIWOOM_APP_KEY, KIWOOM_SECRET_KEY, KIWOOM_MOCK=1(모의투자)/0(실전), 없으면 자동
종료: Ctrl-C";

/// 미국주식 거래소 (나스닥 → 뉴욕 → 아멕스 순서로 찾는다)
const US_EXCHANGES: [&str; 3] = ["ND", "NY", "NA"];

/// 국내 종목코드 (6자리, 뒤에 _NX/_AL)
fn is_kr_code(code: &str) -> bool {
    let (base, suffix) = code.split_once('_').map_or((code, ""), |(b, x)| (b, x));
    base.len() == 6
        && base.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && base.bytes().all(|b| b.is_ascii_alphanumeric())
        && ["", "NX", "AL"].contains(&suffix)
}

/// "NVDA" → (None, "NVDA"), "NY:IBM" → (Some("NY"), "IBM")
fn split_us(arg: &str) -> Option<(Option<&str>, &str)> {
    let (exch, sym) = match arg.split_once(':') {
        Some((x, s)) if US_EXCHANGES.contains(&x) => (Some(x), s),
        Some(_) => return None,
        None => (None, arg),
    };
    let ok = !sym.is_empty()
        && sym.len() <= 12
        && sym.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && sym.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    ok.then_some((exch, sym))
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Option<Opts>> {
    let mut codes = Vec::new();
    let mut depth = MAX_DEPTH;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "-n" | "--depth" => {
                let v = it.next().unwrap_or_default();
                depth = match v.parse::<usize>() {
                    Ok(n) if (1..=MAX_DEPTH).contains(&n) => n,
                    _ => bail!("-n 은 1~{MAX_DEPTH} 사이 숫자: {v:?}"),
                };
            }
            s if s.starts_with('-') => bail!("모르는 옵션: {s} (--help 참고)"),
            s => {
                let code = s.trim().to_uppercase();
                if !is_kr_code(&code) && split_us(&code).is_none() {
                    bail!("종목은 국내 6자리 코드(뒤에 _NX/_AL 가능) 또는 미국 티커(앞에 ND:/NY:/NA: 가능): {s}");
                }
                if !codes.contains(&code) {
                    codes.push(code);
                }
            }
        }
    }
    if codes.is_empty() {
        codes.push("005930".into());
    }
    Ok(Some(Opts { codes, depth }))
}

enum Rest {
    Info(String, Value),
    Snapshot(String, Value),
    /// 미국주식: 찾은 거래소와 10호가 응답 (종목명·현재가 포함)
    Us(String, String, Value),
    Error(String),
}

/// 종목명·기준가와 현재 호가를 차례로 받아 보낸다 (실패해도 실시간은 계속).
/// 미국주식은 거래소를 모르면 나스닥·뉴욕·아멕스 순서로 물어 찾는다
async fn fetch_initial(tokens: TokenManager, codes: Vec<String>, tx: mpsc::UnboundedSender<Rest>) {
    for arg in codes {
        if is_kr_code(&arg) {
            let body = json!({ "stk_cd": arg });
            match tokens.request("ka10001", "/api/dostk/stkinfo", &body).await {
                Ok(v) => drop(tx.send(Rest::Info(arg.clone(), v))),
                Err(e) => drop(tx.send(Rest::Error(format!("{arg} 기본정보: {e:#}")))),
            }
            tokio::time::sleep(REST_GAP).await;
            match tokens.request("ka10004", "/api/dostk/mrkcond", &body).await {
                Ok(v) => drop(tx.send(Rest::Snapshot(arg.clone(), v))),
                Err(e) => drop(tx.send(Rest::Error(format!("{arg} 호가: {e:#}")))),
            }
            tokio::time::sleep(REST_GAP).await;
            continue;
        }
        let Some((fixed, sym)) = split_us(&arg) else { continue };
        let tries: Vec<&str> = fixed.map_or(US_EXCHANGES.to_vec(), |x| vec![x]);
        // 거래소마다 결과: Some(Ok) 찾음, Some(Err(msg)) 오류, None 없음(1903 등)
        let mut tried = Vec::new();
        let mut found = false;
        for x in tries {
            let body = json!({ "stex_tp": x, "stk_cd": sym });
            let mut r = tokens.request("usa20101", "/api/us/mrkcond", &body).await;
            // 초당 호출 한도에 걸리면 조금 쉬었다가 다시
            for wait in [1, 2, 3] {
                match &r {
                    Err(e) if is_rate_limited(&format!("{e:#}")) => {
                        tokio::time::sleep(Duration::from_secs(wait)).await;
                        r = tokens.request("usa20101", "/api/us/mrkcond", &body).await;
                    }
                    _ => break,
                }
            }
            tokio::time::sleep(REST_GAP).await;
            match r {
                Ok(v) if us_snapshot_found(&v) || fixed.is_some() => {
                    let _ = tx.send(Rest::Us(arg.clone(), x.to_string(), v));
                    found = true;
                    break;
                }
                Ok(_) => tried.push((x, None)),
                Err(e) => {
                    let msg = format!("{e:#}");
                    tried.push((x, (!is_no_symbol(&msg)).then_some(msg)));
                }
            }
        }
        if found {
            continue;
        }
        // 호가 조회는 못 했어도 '없음'이 아닌 거래소가 있으면 거기로 실시간은 등록해 본다
        if let Some((x, _)) = tried.iter().find(|(_, e)| e.is_some()) {
            let _ = tx.send(Rest::Us(arg.clone(), x.to_string(), Value::Null));
        }
        let why = tried
            .iter()
            .map(|(x, e)| match e {
                Some(msg) => format!("{x} {}", short_err(msg)),
                None => format!("{x} 없음"),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let _ = tx.send(Rest::Error(format!("{sym} 미국 호가 조회 실패: {why}")));
    }
}

/// 키움 오류 메시지의 `[코드:설명]`만 (없으면 앞부분)
fn short_err(msg: &str) -> String {
    match (msg.rfind('['), msg.rfind(']')) {
        (Some(a), Some(b)) if a < b => msg[a + 1..b].to_string(),
        _ => msg.chars().take(60).collect(),
    }
}

/// 1903: 종목 정보 없음 (그 거래소에 없는 종목)
fn is_no_symbol(msg: &str) -> bool {
    msg.contains("1903")
}

/// 1700: 허용된 요청 개수 초과
fn is_rate_limited(msg: &str) -> bool {
    msg.contains("1700") || msg.contains("초과")
}

/// 실시간 데이터의 종목 → 화면 상자 번호. 미국주식은 거래소가 붙어 올 수도 있어 느슨하게 맞춘다
fn find_book(books: &[Book], item: &str) -> Option<usize> {
    let item = item.trim();
    if let Some(i) = books.iter().position(|b| b.code == item || us_sym(b) == Some(item)) {
        return Some(i);
    }
    let hits: Vec<usize> = books
        .iter()
        .enumerate()
        .filter(|(_, b)| us_sym(b).is_some_and(|s| item.ends_with(s) || item.starts_with(s)))
        .map(|(i, _)| i)
        .collect();
    (hits.len() == 1).then(|| hits[0])
}

/// 미국주식 상자의 티커 (거래소 접두어 없이)
fn us_sym(b: &Book) -> Option<&str> {
    b.us_exch.as_ref()?;
    split_us(&b.code).map(|(_, s)| s)
}

async fn run(opts: Opts) -> Result<()> {
    let cfg = Config::from_env()?;
    // 실행 중임을 알림: toss-ticker sml kr의 지수 상자가 같은 키로 접속해 이 연결을 끊지 않도록
    toss_ticker::kiwoom::hold_ticker_lock();
    // 토큰을 먼저 받아 키 문제를 화면 전에 바로 알린다 (KIWOOM_MOCK이 없으면 키에 맞는 서버를 찾음)
    let tokens = TokenManager::start(cfg).await?;
    let cfg = tokens.config().clone();
    let server = if cfg.mock { "모의투자" } else { "실전" };

    let mut books: Vec<Book> = opts.codes.iter().map(|c| Book::new(c)).collect();
    let kr: Vec<String> = books.iter().filter(|b| !b.is_us()).map(|b| b.code.clone()).collect();
    let has_us = books.iter().any(Book::is_us);

    // 국내(0B·0D)와 미국(FE·FT)은 웹소켓 주소가 달라 연결을 따로 둔다. 미국은 거래소를 찾은 뒤 등록
    // 쓰지 않는 쪽은 연결하지 않는다 (빈 수신기는 송신기를 쥐고 있어 닫히지 않음)
    let spawn = |on: bool, url: &str| {
        if on {
            let (rt, rx) = Realtime::spawn(tokens.clone(), url);
            (Some(rt), rx, None)
        } else {
            let (tx, rx) = mpsc::unbounded_channel::<Event>();
            (None, rx, Some(tx))
        }
    };
    let (kr_rt, mut kr_rx, _kr_idle) = spawn(!kr.is_empty(), cfg.ws_url());
    let (us_rt, mut us_rx, _us_idle) = spawn(has_us, cfg.us_ws_url());
    if let Some(rt) = &kr_rt {
        rt.register(GRP, &kr, &["0B", "0D"]);
    }

    let (rest_tx, mut rest_rx) = mpsc::unbounded_channel();
    tokio::spawn(fetch_initial(tokens.clone(), opts.codes.clone(), rest_tx));

    print!("\x1b[?1049h\x1b[?25l\x1b[2J");
    let mut kr_conn = if kr.is_empty() { String::new() } else { "접속 중".to_string() };
    let mut us_conn = if has_us { "미국 거래소 찾는 중".to_string() } else { String::new() };
    let mut notice = String::new();
    let mut dirty = true;
    // 같은 키로 다른 프로그램이 접속해 멈춘 연결 (Enter로 다시 접속)
    let (mut kr_paused, mut us_paused) = (false, false);
    let mut stdin = tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(tokio::io::stdin()));
    let mut size = term_size();
    let mut frame = tokio::time::interval(Duration::from_millis(FRAME_MS));
    let mut size_check = tokio::time::interval(Duration::from_secs(1));

    let on_real = |books: &mut Vec<Book>, r: toss_ticker::kiwoom::RealData| -> bool {
        let Some(i) = find_book(books, &r.item) else { return false };
        let b = &mut books[i];
        match r.kind.as_str() {
            "0D" | "FT" => {
                b.apply_book(&r.values);
                b.got_book = true;
            }
            "0B" | "FE" => {
                b.apply_trade(&r.values);
                b.got_trade = true;
            }
            _ => return false,
        }
        true
    };

    let result = loop {
        tokio::select! {
            ev = kr_rx.recv() => match ev {
                Some(Event::Connected) => { kr_conn = "연결됨".into(); dirty = true; }
                Some(Event::Disconnected(r)) => { kr_conn = format!("끊김, 다시 접속 중 ({r})"); dirty = true; }
                Some(Event::Notice(n)) => { notice = n; dirty = true; }
                Some(Event::Replaced(r)) => { kr_conn = format!("멈춤: {r} · Enter로 다시 접속"); kr_paused = true; dirty = true; }
                Some(Event::Real(r)) => dirty |= on_real(&mut books, r),
                None => break Ok(()),
            },
            ev = us_rx.recv() => match ev {
                Some(Event::Connected) => { us_conn = "연결됨".into(); dirty = true; }
                Some(Event::Disconnected(r)) => { us_conn = format!("끊김, 다시 접속 중 ({r})"); dirty = true; }
                Some(Event::Notice(n)) => { notice = format!("미국: {n}"); dirty = true; }
                Some(Event::Replaced(r)) => { us_conn = format!("멈춤: {r} · Enter로 다시 접속"); us_paused = true; dirty = true; }
                Some(Event::Real(r)) => dirty |= on_real(&mut books, r),
                None => break Ok(()),
            },
            Some(m) = rest_rx.recv() => {
                match m {
                    Rest::Info(code, v) => if let Some(i) = books.iter().position(|b| b.code == code) { books[i].apply_info(&v) },
                    Rest::Snapshot(code, v) => if let Some(i) = books.iter().position(|b| b.code == code) {
                        if !books[i].got_book { books[i].apply_book(&snapshot_fids(&v)) }
                    },
                    Rest::Us(code, exch, v) => if let Some(i) = books.iter().position(|b| b.code == code) {
                        let b = &mut books[i];
                        b.us_exch = Some(exch.clone());
                        b.apply_info(&v);
                        if !b.got_book { b.apply_book(&us_snapshot_fids(&v)) }
                        if let (Some(rt), Some(sym)) = (&us_rt, us_sym(b)) {
                            rt.register(GRP, &[us_item(&exch, sym)], &["FE", "FT"]);
                        }
                        if us_conn.starts_with("미국 거래소") { us_conn = "접속 중".into(); }
                    },
                    Rest::Error(e) => notice = if notice.is_empty() { e } else { format!("{notice} | {e}") },
                }
                dirty = true;
            }
            line = stdin.next_line(), if kr_paused || us_paused => {
                if matches!(line, Ok(None) | Err(_)) { kr_paused = false; us_paused = false; continue; }
                for (paused, rt, conn) in [(&mut kr_paused, &kr_rt, &mut kr_conn), (&mut us_paused, &us_rt, &mut us_conn)] {
                    if std::mem::take(paused) {
                        if let Some(rt) = rt { rt.reconnect(); }
                        *conn = "다시 접속 중".into();
                    }
                }
                print!("\x1b[2J");
                dirty = true;
            }
            _ = size_check.tick() => {
                let s = term_size();
                if s != size { size = s; print!("\x1b[2J"); dirty = true; }
            }
            _ = frame.tick() => if dirty {
                dirty = false;
                let conn = match (kr_conn.is_empty(), us_conn.is_empty()) {
                    (false, true) => kr_conn.clone(),
                    (true, false) => format!("미국 {us_conn}"),
                    _ => format!("국내 {kr_conn} · 미국 {us_conn}"),
                };
                let mut status = format!("{BOLD}키움 실시간 호가{RST} {DIM}({server}) · {conn} · {} · Ctrl-C 종료{RST}", now_hms());
                if !notice.is_empty() { status.push_str(&format!("  {DIM}{notice}{RST}")); }
                draw(&screen(&books, opts.depth, &status, size.0), size);
            },
            _ = tokio::signal::ctrl_c() => break Ok(()),
        }
    };

    print!("\x1b[?25h\x1b[?1049l");
    let _ = std::io::stdout().flush();
    for rt in kr_rt.iter().chain(us_rt.iter()) {
        rt.shutdown();
    }
    if let Err(e) = tokens.revoke().await {
        eprintln!("토큰 폐기 실패: {e:#}");
    }
    result
}

// ───────────────────────── prob (수익 확률) ─────────────────────────

const PROB_CMD: &str = "kiwoom-ticker prob";
/// 일봉 연속조회 최대 페이지 (무한 반복 방지)
const MAX_PAGES: usize = 20;

fn parse_prob_args(args: &[String]) -> Result<prob::Opts> {
    let o = prob::parse_args(args, PROB_CMD)?;
    for c in &o.symbols {
        if !is_kr_code(c) && split_us(c).is_none() {
            bail!("종목은 국내 6자리 코드(뒤에 _NX/_AL 가능) 또는 미국 티커(앞에 ND:/NY:/NA: 가능): {c}");
        }
    }
    Ok(o)
}

/// 유닉스 일수 → (년, 월, 일) (그레고리력, Howard Hinnant의 civil_from_days)
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

/// 한국 시간 기준 오늘에서 back일 전 날짜 "YYYYMMDD"
fn kst_ymd(back: i64) -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (y, m, d) = civil((secs + 9 * 3600).div_euclid(86_400) - back);
    format!("{y:04}{m:02}{d:02}")
}

/// 키움 일봉 목록 (`ka10081`의 stk_dt_pole_chart_qry, `usa06012`의 result_list) → 봉 (응답 순서 그대로).
/// 가격 앞의 +/- 부호는 등락 표시라 떼어 낸다
fn kiwoom_candles(rows: &Value) -> Vec<Candle> {
    let f = |r: &Value, k: &str| r[k].as_str().and_then(num).map(f64::abs).filter(|v| *v > 0.0);
    rows.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let dt = r["dt"].as_str()?.trim();
            if dt.len() != 8 {
                return None;
            }
            let c = f(r, "cur_prc")?;
            Some(Candle {
                ts: format!("{}-{}-{}", &dt[0..4], &dt[4..6], &dt[6..8]),
                o: f(r, "open_pric").unwrap_or(c),
                h: f(r, "high_pric").unwrap_or(c),
                l: f(r, "low_pric").unwrap_or(c),
                c,
                v: 0.0,
            })
        })
        .collect()
}

/// 받은 페이지들 → 날짜 순(오래된 것 먼저), 날짜 중복 제거, 최근 count개
fn tidy_candles(mut cs: Vec<Candle>, count: usize) -> Vec<Candle> {
    cs.sort_by(|a, b| a.ts.cmp(&b.ts));
    cs.dedup_by(|a, b| a.ts == b.ts);
    let n = cs.len();
    cs.drain(..n.saturating_sub(count));
    cs
}

/// 초당 한도(1700)에 걸리면 1·2·3초 쉬며 다시
async fn request_page_retry(
    tokens: &TokenManager,
    api_id: &str,
    path: &str,
    body: &Value,
    next: Option<&str>,
) -> Result<(Value, Option<String>)> {
    let mut r = tokens.request_page(api_id, path, body, next).await;
    for wait in [1, 2, 3] {
        match &r {
            Err(e) if is_rate_limited(&format!("{e:#}")) => {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                r = tokens.request_page(api_id, path, body, next).await;
            }
            _ => break,
        }
    }
    r
}

/// 연속조회로 일봉을 count개 이상 모을 때까지 받는다
async fn fetch_pages(
    tokens: &TokenManager,
    api_id: &str,
    path: &str,
    body: &Value,
    list: &str,
    count: usize,
) -> Result<Vec<Candle>> {
    let mut out = Vec::new();
    let mut next: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let (v, more) = request_page_retry(tokens, api_id, path, body, next.as_deref()).await?;
        let page = kiwoom_candles(&v[list]);
        let empty = page.is_empty();
        out.extend(page);
        tokio::time::sleep(REST_GAP).await;
        if empty || out.len() >= count || more.is_none() {
            break;
        }
        next = more;
    }
    Ok(tidy_candles(out, count))
}

/// 종목 하나의 이름과 일봉. 미국주식은 거래소를 모르면 나스닥 → 뉴욕 → 아멕스 순서로 찾는다
async fn fetch_prob_data(tokens: &TokenManager, arg: &str, count: usize) -> Result<(String, Vec<Candle>)> {
    if is_kr_code(arg) {
        let name = match tokens.request("ka10001", "/api/dostk/stkinfo", &json!({ "stk_cd": arg })).await {
            Ok(v) => v["stk_nm"].as_str().unwrap_or("").trim().to_string(),
            Err(_) => String::new(),
        };
        tokio::time::sleep(REST_GAP).await;
        let body = json!({ "stk_cd": arg, "base_dt": kst_ymd(0), "upd_stkpc_tp": "1" });
        let cs = fetch_pages(tokens, "ka10081", "/api/dostk/chart", &body, "stk_dt_pole_chart_qry", count).await?;
        return Ok((name, cs));
    }
    let (fixed, sym) = split_us(arg).ok_or_else(|| anyhow::anyhow!("미국 티커가 아님: {arg}"))?;
    // 거래일 count개 ≈ 달력일 count × 7/5, 휴장일 여유를 더 둔다
    let start = kst_ymd((count as i64 * 7 / 5) + 20);
    let mut why = Vec::new();
    for x in fixed.map_or(US_EXCHANGES.to_vec(), |x| vec![x]) {
        let body = json!({ "stex_tp": x, "stk_cd": sym, "strt_dt": start, "upd_stkpc_tp": "1", "exrt_appl_tp": "0" });
        match fetch_pages(tokens, "usa06012", "/api/us/chart", &body, "result_list", count).await {
            Ok(cs) if !cs.is_empty() => return Ok((format!("{x}:{sym}"), cs)),
            Ok(_) => why.push(format!("{x} 없음")),
            Err(e) => {
                let msg = format!("{e:#}");
                why.push(if is_no_symbol(&msg) { format!("{x} 없음") } else { format!("{x} {}", short_err(&msg)) });
            }
        }
    }
    bail!("{sym} 미국 일봉 조회 실패: {}", why.join(", "))
}

async fn run_prob(o: prob::Opts) -> Result<()> {
    let cfg = Config::from_env()?;
    let tokens = TokenManager::start(cfg).await?;
    let server = if tokens.config().mock { "모의투자" } else { "실전" };
    let color = std::io::IsTerminal::is_terminal(&std::io::stdout()) && std::env::var_os("NO_COLOR").is_none();
    let mut result = Ok(());
    for (i, arg) in o.symbols.iter().enumerate() {
        let krw = is_kr_code(arg);
        let fee = o.fee.unwrap_or(prob::default_fee(krw));
        let (name, cs) = match fetch_prob_data(&tokens, arg, o.days).await {
            Ok(r) => r,
            Err(e) => {
                result = Err(e);
                break;
            }
        };
        let title = if name.is_empty() || name.contains(':') {
            format!("{} (키움 {server})", if name.is_empty() { arg.as_str() } else { name.as_str() })
        } else {
            format!("{name} {arg} (키움 {server})")
        };
        if i > 0 {
            println!();
        }
        print!(
            "{}",
            prob::render(
                &title,
                &cs,
                &o.targets,
                &o.stops,
                o.hold,
                fee,
                &prob::View { krw, color, session_left: None }
            )
        );
    }
    let _ = tokens.revoke().await;
    result
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("prob") {
        let opts = parse_prob_args(&args[1..])?;
        return tokio::select! {
            r = run_prob(opts) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }
    let Some(opts) = parse_args(args)? else {
        println!("{HELP}");
        return Ok(());
    };
    run(opts).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fids(pairs: &[(&str, &str)]) -> Fids {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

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
    fn parses_signed_numbers() {
        assert_eq!(num("+70000"), Some(70000.0));
        assert_eq!(num("-69,900"), Some(-69900.0));
        assert_eq!(num(" 0 "), Some(0.0));
        assert_eq!(num(""), None);
        assert_eq!(fnum("+2.15"), Some(2.15));
        assert_eq!(hms("093102"), "09:31:02");
    }

    #[test]
    fn applies_realtime_book_and_trade() {
        let mut b = Book::new("005930");
        b.apply_book(&fids(&[
            ("21", "093102"),
            ("41", "+70100"),
            ("61", "1234"),
            ("81", "+12"),
            ("51", "-70000"),
            ("71", "5678"),
            ("91", "-3"),
            ("121", "100000"),
            ("125", "200000"),
            ("23", "0"),
        ]));
        assert_eq!(b.asks[0], Level { price: 70100.0, qty: 1234.0, delta: 12.0 });
        assert_eq!(b.bids[0], Level { price: 70000.0, qty: 5678.0, delta: -3.0 });
        assert_eq!((b.ask_total, b.bid_total), (Some(100000.0), Some(200000.0)));
        assert_eq!(b.book_time, "09:31:02");
        assert_eq!(b.expected, None);

        b.apply_trade(&fids(&[("10", "+70100"), ("11", "+100"), ("12", "+0.14"), ("15", "+7"), ("20", "093103")]));
        assert_eq!(b.cur, Some(70100.0));
        assert_eq!(b.base, Some(70000.0)); // 현재가 - 전일대비
        assert_eq!(b.last_qty, Some(7.0));
        b.apply_trade(&fids(&[("10", "-69900"), ("15", "-3")]));
        assert_eq!(b.tick, -1);
    }

    #[test]
    fn rest_snapshot_maps_to_book_fids() {
        let v = json!({
            "sel_fpr_bid": "+70100", "sel_fpr_req": "1234", "sel_1th_pre_req_pre": "+5",
            "sel_2th_pre_bid": "+70200", "sel_2th_pre_req": "99",
            "buy_fpr_bid": "70000", "buy_fpr_req": "777",
            "buy_3th_pre_bid": "-69800", "buy_3th_pre_req": "55",
            "tot_sel_req": "1000", "tot_buy_req": "2000", "bid_req_base_tm": "153000",
        });
        let mut b = Book::new("005930");
        b.apply_book(&snapshot_fids(&v));
        assert_eq!(b.asks[0], Level { price: 70100.0, qty: 1234.0, delta: 5.0 });
        assert_eq!(b.asks[1].price, 70200.0);
        assert_eq!(b.bids[0], Level { price: 70000.0, qty: 777.0, delta: 0.0 });
        assert_eq!(b.bids[2], Level { price: 69800.0, qty: 55.0, delta: 0.0 });
        assert_eq!(b.book_time, "15:30:00");
    }

    #[test]
    fn info_does_not_override_realtime_trade() {
        let mut b = Book::new("005930");
        b.apply_trade(&fids(&[("10", "+71000"), ("11", "+1000")]));
        b.got_trade = true;
        b.apply_info(&json!({"stk_nm": "삼성전자", "base_pric": "70000", "cur_prc": "+70500"}));
        assert_eq!(b.name, "삼성전자");
        assert_eq!(b.cur, Some(71000.0));
        assert_eq!(b.base, Some(70000.0));
    }

    #[test]
    fn box_lines_have_fixed_width() {
        let mut b = Book::new("005930");
        b.apply_info(&json!({"stk_nm": "삼성전자", "base_pric": "70000", "cur_prc": "+70100", "pred_pre": "+100", "flu_rt": "+0.14", "trde_qty": "1234567"}));
        b.apply_book(&fids(&[
            ("41", "+70100"),
            ("61", "1234"),
            ("51", "70000"),
            ("71", "5678"),
            ("121", "9"),
            ("125", "11"),
            ("21", "093102"),
        ]));
        b.last_qty = Some(-12.0);
        let lines = book_box::book_box(&b.view(), 5);
        assert_eq!(lines.len(), 5 * 2 + 6);
        for l in &lines {
            assert_eq!(book_box::vis_w(l), book_box::BOX_W, "{:?}", plain(l));
        }
        let all = lines.iter().map(|l| plain(l)).collect::<Vec<_>>().join("\n");
        assert!(all.contains("삼성전자(005930)"), "{all}");
        assert!(all.contains("70,100"), "{all}");
        assert!(all.contains("+0.14"), "{all}");
        // 현재가 호가는 반전 표시
        assert!(lines.iter().any(|l| l.contains(&format!("{}{BOLD}", book_box::REV))));
    }

    #[test]
    fn prob_args_and_dates() {
        let o = parse_prob_args(&["005930,nvda".into(), "-t".into(), "1,2".into()]).unwrap();
        assert_eq!(o.symbols, ["005930", "NVDA"]);
        assert_eq!(o.targets, [1.0, 2.0]);
        assert!(parse_prob_args(&["12345".into()]).is_err());
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_804), (2026, 12, 17));
        assert_eq!(civil(11_016), (2000, 2, 29));
        assert_eq!(kst_ymd(0).len(), 8);
    }

    #[test]
    fn kiwoom_daily_rows() {
        let kr = json!([
            {"cur_prc": "+70100", "dt": "20250908", "open_pric": "+69800", "high_pric": "+70500", "low_pric": "-69600"},
            {"cur_prc": "69500", "dt": "20250905", "open_pric": "70300", "high_pric": "70400", "low_pric": "69500"},
            {"cur_prc": "", "dt": "20250904"}
        ]);
        let cs = kiwoom_candles(&kr);
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[0].ts, "2025-09-08");
        assert_eq!((cs[0].o, cs[0].h, cs[0].l, cs[0].c), (69800.0, 70500.0, 69600.0, 70100.0));
        let us = json!([{"cur_prc": "201.3612", "dt": "20260624", "open_pric": "200.0400", "high_pric": "202.5", "low_pric": "199.1"}]);
        let mut all = kiwoom_candles(&us);
        all.extend(cs);
        all.push(all[1].clone());
        let t = tidy_candles(all, 2);
        assert_eq!(t.iter().map(|c| c.ts.as_str()).collect::<Vec<_>>(), ["2025-09-08", "2026-06-24"]);
    }

    #[test]
    fn args() {
        let o = parse_args(["005930".into(), "-n".into(), "5".into(), "000660_nx".into()]).unwrap().unwrap();
        assert_eq!(o.codes, ["005930", "000660_NX"]);
        assert_eq!(o.depth, 5);
        assert!(parse_args(["-n".into(), "11".into()]).is_err());
        assert!(parse_args(["12345".into()]).is_err());
        assert_eq!(parse_args(Vec::<String>::new()).unwrap().unwrap().codes, ["005930"]);
    }

    #[test]
    fn us_args_and_book() {
        let o = parse_args(["nvda".into(), "ny:ibm".into(), "BRK.B".into(), "005930".into()]).unwrap().unwrap();
        assert_eq!(o.codes, ["NVDA", "NY:IBM", "BRK.B", "005930"]);
        assert!(parse_args(["XX:NVDA".into()]).is_err());
        assert!(is_kr_code("005930_NX") && !is_kr_code("NVDA") && !is_kr_code("ABCDEF"));

        let mut books = vec![Book::new("005930"), Book::new("NVDA"), Book::new("NY:IBM")];
        assert!(!books[0].is_us() && books[1].is_us() && books[2].is_us());
        assert_eq!(find_book(&books, "NVDA"), Some(1));
        assert_eq!(find_book(&books, "IBM"), Some(2));
        assert_eq!(find_book(&books, "NDNVDA"), Some(1));
        assert_eq!(find_book(&books, "005930"), Some(0));

        let v = json!({
            "stk_nm": "엔비디아", "base_pric": "180.00", "cur_prc": "+187.25", "pred_pre": "+7.25", "flu_rt": "+4.03",
            "sel_1bid": "+187.26", "sel_1bid_req": "300", "sel_1bid_jub_pre": "+10",
            "buy_1bid": "+187.25", "buy_1bid_req": "120", "buy_2bid": "+187.24", "buy_2bid_req": "50",
            "tot_sel_req": "3000", "tot_buy_req": "2500", "bid_tm": "103015",
        });
        assert!(us_snapshot_found(&v));
        assert!(!us_snapshot_found(&json!({"stk_nm": "", "cur_prc": "0"})));
        let b = &mut books[1];
        b.us_exch = Some("ND".into());
        b.apply_info(&v);
        b.apply_book(&us_snapshot_fids(&v));
        assert_eq!(b.asks[0], Level { price: 187.26, qty: 300.0, delta: 10.0 });
        assert_eq!(b.bids[1].price, 187.24);
        assert_eq!(b.base, Some(180.0));
        b.apply_trade(&fids(&[("10", "+187.30"), ("15", "+5")]));
        assert_eq!(b.tick, 1);
        let view = b.view();
        assert_eq!(view.title, "엔비디아(ND:NVDA)");
        assert_eq!(view.decimals, 2);
        let all: String = book_box::book_box(&view, 3).iter().map(|l| plain(l)).collect::<Vec<_>>().join("\n");
        assert!(all.contains("187.30") && all.contains("187.26"), "{all}");
    }

    #[test]
    fn us_errors_and_high_low() {
        let m = "키움 usa20101 실패 (7): 서비스를 처리하는 중에 오류가 발생했습니다[1903:종목 정보가 없습니다]";
        assert!(is_no_symbol(m) && !is_rate_limited(m));
        assert_eq!(short_err(m), "1903:종목 정보가 없습니다");
        assert!(is_rate_limited("키움 usa20101 실패 (5): [1700:허용된 요청 개수를 초과하였습니다]"));

        let mut b = Book::new("NVDA");
        b.apply_info(
            &json!({"base_pric": "123.28", "open_pric": "123.28", "high_pric": "123.28", "low_pric": "123.28"}),
        );
        b.apply_trade(&fids(&[("10", "+129.52"), ("16", "123.28"), ("17", "123.28"), ("18", "123.28")]));
        assert_eq!((b.open, b.high, b.low), (Some(123.28), Some(129.52), Some(123.28)));
    }

    #[test]
    fn us_trade_time_prefers_local_fid() {
        let mut b = Book::new("NVDA");
        b.apply_trade(&fids(&[("10", "+128.80"), ("20", "083600"), ("51020", "083615")]));
        assert_eq!(b.trade_time, "08:36:15");
        b.apply_trade(&fids(&[("20", "083700"), ("51020", "20261217083742")]));
        assert_eq!(b.trade_time, "08:37:42");
        b.apply_trade(&fids(&[("20", "083800"), ("51020", "000000")]));
        assert_eq!(b.trade_time, "08:38:00");
    }
}

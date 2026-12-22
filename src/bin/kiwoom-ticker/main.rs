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
//! `kiwoom-ticker sd 005930`: 같은 키움 일봉으로 최근 250거래일 수익률 표준편차(σ)와 비용 뺀 σ 익절 목표를 한 줄씩
//! 보인다 (계산·표는 `toss_ticker::sd`, toss-ticker sd와 같음). 주문은 `kiwoom-order sdma`.
//!
//! `kiwoom-ticker ma 30 005930`: 키움 일봉·현재가로 N일 종가 이동평균과 괴리를 한 줄씩 보인다
//! (계산·표는 `toss_ticker::ma`, toss-ticker ma와 같음).
//!
//! `kiwoom-ticker sml kr`: 키움 일봉·실시간 체결로 증권시장선(β 대비 수익률)을 그린다 ([`sml`],
//! 계산·그래프는 `toss_ticker::sml`, toss-ticker sml과 같음).
//!
//! 미국주식은 `/api/us/websocket`에 `FE`(체결)·`FT`(10호가)를 등록한다. 시작할 때 `usa20101`(10호가)을
//! 나스닥 → 뉴욕 → 아멕스 순서로 물어 거래소를 찾고, 그 응답으로 종목명·현재가·호가를 먼저 채운다.

mod sml;

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use toss_ticker::book_box::{self, draw, now_hms, term_size, BoxView, BOLD, DIM, RST};
use toss_ticker::kiwoom::{
    is_kr_code, is_no_symbol, num, split_us, ticker_running, try_index_lock, us_item, us_snapshot_found, Config, Event,
    Realtime, TokenManager, US_EXCHANGES,
};
use toss_ticker::kiwoom_rest::{completed_daily, daily, daily_named, is_rate_limited, quote, short_err, REST_GAP};
use toss_ticker::{ma, prob, sd};

const FRAME_MS: u64 = 250; // 호가가 몰려도 화면은 초당 4번까지만
const MAX_DEPTH: usize = 10;
const GRP: &str = "1";

// ───────────────────────── 값 해석 ─────────────────────────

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
       kiwoom-ticker sd [기간] <종목...> [-k 배수] [-f 비용%]
         최근 250거래일 일간 수익률 표준편차(σ)와 비용 뺀 σ 익절 수익률·목표가 (키움 일봉, 자세히는 sd --help)
       kiwoom-ticker ma <N...> [종목...]
         N일 종가 이동평균과 현재가 괴리 (예: ma 5 20 60 005930, 키움 일봉, 자세히는 ma --help)
       kiwoom-ticker sml [kr|us] [종목...]
         증권시장선: 베타 대비 수익률 그래프와 알파 표, 실시간 (키움 일봉·체결, 자세히는 sml --help)
         소문자 ma·sd·sml은 명령, 대문자 MA·SD는 미국 티커(마스터카드 등)

  종목       국내: 6자리 코드 (예: 005930). _NX(넥스트레이드)·_AL(통합)을 붙일 수 있음
             미국: 티커 (예: NVDA, BRK.B). 거래소는 자동으로 찾고, ND:/NY:/NA:로 정할 수도 있음
             생략하면 005930
  -n N       위아래로 보일 호가 수 (1~10, 기본 10)

환경변수: KIWOOM_APP_KEY, KIWOOM_SECRET_KEY, KIWOOM_MOCK=1(모의투자)/0(실전), 없으면 자동
종료: Ctrl-C";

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
fn parse_prob_args(args: &[String]) -> Result<prob::Opts> {
    let o = prob::parse_args(args, PROB_CMD)?;
    for c in &o.symbols {
        if !is_kr_code(c) && split_us(c).is_none() {
            bail!("종목은 국내 6자리 코드(뒤에 _NX/_AL 가능) 또는 미국 티커(앞에 ND:/NY:/NA: 가능): {c}");
        }
    }
    Ok(o)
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
        let (name, cs) = match daily_named(&tokens, arg, o.days).await {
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

// ───────────────────────── sd (σ·익절 목표) ─────────────────────────

fn sd_usage() -> String {
    sd::usage(
        "kiwoom-ticker sd",
        "국내 6자리 코드(005930) 또는 미국 티커(NVDA, 거래소 지정은 NY:IBM). 쉼표나 공백으로 여러 개.\n            \
         생략하면 005930.",
        "kiwoom-order sdma <종목> [수량|all]",
    )
}

fn parse_sd_args(args: &[String]) -> Result<Option<sd::Opts>> {
    let symbol = |s: &str| Some(s.to_uppercase()).filter(|c| is_kr_code(c) || split_us(c).is_some());
    let mut o = sd::parse_args(args, &sd::Cmd { usage: sd_usage(), symbol })?;
    if let Some(o) = o.as_mut().filter(|o| o.symbols.is_empty()) {
        o.symbols.push("005930".into());
    }
    Ok(o)
}

async fn sd_line(tokens: &TokenManager, code: &str, o: &sd::Opts) -> sd::Line {
    let krw = is_kr_code(code);
    let mut line = sd::Line {
        code: code.to_string(),
        name: String::new(),
        krw,
        price: None,
        sigma: None,
        fee: o.fee.unwrap_or(prob::default_fee(krw)),
        err: None,
    };
    let q = match quote(tokens, code).await {
        Ok(q) => q,
        Err(e) => {
            line.err = Some(format!("종목 조회 실패: {}", short_err(&format!("{e:#}"))));
            return line;
        }
    };
    (line.name, line.price) = (q.name.clone(), q.last);
    match completed_daily(tokens, code, &q, o.days + 1).await {
        Ok(cs) => line.fill(&cs, o.days),
        Err(e) => line.err = Some(format!("일봉 조회 실패: {}", short_err(&format!("{e:#}")))),
    }
    line
}

async fn run_sd(o: sd::Opts) -> Result<()> {
    let tokens = TokenManager::start(Config::from_env()?).await?;
    let mut lines = Vec::new();
    for code in &o.symbols {
        lines.push(sd_line(&tokens, code, &o).await);
    }
    let color = std::io::IsTerminal::is_terminal(&std::io::stdout()) && std::env::var_os("NO_COLOR").is_none();
    print!("{}", sd::render(&lines, o.days, o.k, color));
    // 같은 키를 쓰는 호가 창·sml 지수 창이 떠 있으면 토큰을 같이 쓰고 있을 수 있어 폐기하지 않는다
    if !ticker_running() && try_index_lock().is_some() {
        let _ = tokens.revoke().await;
    }
    Ok(())
}

// ───────────────────────── ma (이동평균) ─────────────────────────

fn ma_usage() -> String {
    ma::usage(
        "kiwoom-ticker ma",
        "국내 6자리 코드(005930) 또는 미국 티커(NVDA, 거래소 지정은 NY:IBM). 쉼표나 공백으로 여러 개.\n        \
         생략하면 005930.",
    )
}

fn parse_ma_args(args: &[String]) -> Result<Option<ma::Opts>> {
    let symbol = |s: &str| Some(s.to_uppercase()).filter(|c| is_kr_code(c) || split_us(c).is_some());
    let mut o = ma::parse_args(args, &ma::Cmd { usage: ma_usage(), symbol })?;
    if let Some(o) = o.as_mut().filter(|o| o.symbols.is_empty()) {
        o.symbols.push("005930".into());
    }
    Ok(o)
}

async fn ma_line(tokens: &TokenManager, code: &str, periods: &[usize]) -> ma::Line {
    let mut line = ma::Line {
        code: code.to_string(),
        name: String::new(),
        krw: is_kr_code(code),
        price: None,
        mas: vec![None; periods.len()],
        err: None,
    };
    let q = match quote(tokens, code).await {
        Ok(q) => q,
        Err(e) => {
            line.err = Some(format!("종목 조회 실패: {}", short_err(&format!("{e:#}"))));
            return line;
        }
    };
    (line.name, line.price) = (q.name.clone(), q.last);
    match daily(tokens, code, &q, periods.iter().copied().max().unwrap_or(1)).await {
        Ok(cs) => line.fill(&cs.iter().map(|c| c.c).collect::<Vec<_>>(), periods),
        Err(e) => line.err = Some(format!("일봉 조회 실패: {}", short_err(&format!("{e:#}")))),
    }
    line
}

async fn run_ma(o: ma::Opts) -> Result<()> {
    let tokens = TokenManager::start(Config::from_env()?).await?;
    let mut lines = Vec::new();
    for code in &o.symbols {
        lines.push(ma_line(&tokens, code, &o.periods).await);
    }
    let color = std::io::IsTerminal::is_terminal(&std::io::stdout()) && std::env::var_os("NO_COLOR").is_none();
    print!("{}", ma::render(&lines, &o.periods, color));
    // run_sd와 같은 이유로, 다른 창이 토큰을 같이 쓰고 있을 수 있으면 폐기하지 않는다
    if !ticker_running() && try_index_lock().is_some() {
        let _ = tokens.revoke().await;
    }
    Ok(())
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
    if args.first().is_some_and(|a| sd::is_cmd(a)) {
        let Some(opts) = parse_sd_args(&args)? else {
            println!("{}", sd_usage());
            return Ok(());
        };
        return tokio::select! {
            r = run_sd(opts) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }
    if args.first().is_some_and(|a| ma::is_cmd(a)) {
        let Some(opts) = parse_ma_args(&args)? else {
            println!("{}", ma_usage());
            return Ok(());
        };
        return tokio::select! {
            r = run_ma(opts) => r,
            _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
        };
    }
    if args.first().is_some_and(|a| sml::is_cmd(a)) {
        let Some(opts) = sml::parse_args(&args[1..])? else {
            println!("{}", sml::usage());
            return Ok(());
        };
        return sml::run(opts).await;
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
    }

    #[test]
    fn ma_args() {
        let p = |s: &str| parse_ma_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>());
        let o = p("ma 5 20 005930_nx,ny:ibm").unwrap().unwrap();
        assert_eq!((o.periods, o.symbols), (vec![5, 20], vec!["005930_NX".to_string(), "NY:IBM".into()]));
        assert_eq!(p("ma60").unwrap().unwrap().symbols, ["005930"]);
        assert!(p("ma").unwrap().is_none() && p("ma 30 --help").unwrap().is_none());
        assert!(p("ma 30 -x").is_err() && p("ma 005930 30").is_err());
        assert!(!ma::is_cmd("MA")); // 마스터카드 호가
    }

    /// 가짜 키움 서버로 이름·현재가·일봉(오늘 봉 포함, 최신이 먼저)을 받아 표 한 줄까지
    #[tokio::test]
    async fn ma_lines_from_fake_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _ = rustls::crypto::ring::default_provider().install_default();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut req = String::new();
                let mut buf = [0u8; 4096];
                // 본문(JSON 객체)이 끝날 때까지 읽는다
                while !req.split_once("\r\n\r\n").is_some_and(|(_, b)| b.ends_with('}')) {
                    match s.read(&mut buf).await {
                        Ok(n) if n > 0 => req.push_str(&String::from_utf8_lossy(&buf[..n])),
                        _ => break,
                    }
                }
                let has = |t: &str| req.contains(t);
                let bar = |dt: &str, c: &str| json!({ "dt": dt, "cur_prc": c });
                let out = if has("/oauth2/token") {
                    json!({ "return_code": 0, "token": "tok", "expires_dt": "20991231235959" })
                } else if has("ka10001") && has("005930") {
                    json!({ "return_code": 0, "stk_nm": "삼성전자", "cur_prc": "-110" })
                } else if has("ka10001") {
                    json!({ "return_code": 0, "stk_nm": "" })
                } else if has("ka10081") {
                    let rows = [bar("20261222", "-105"), bar("20261221", "+100"), bar("20261218", "90")];
                    json!({ "return_code": 0, "stk_dt_pole_chart_qry": rows })
                } else if has("usa20101") && has("\"NY\"") {
                    json!({ "return_code": 0, "stk_nm": "IBM", "cur_prc": "200.5", "sel_1bid": "200.6" })
                } else if has("usa06012") && has("\"NY\"") {
                    json!({ "return_code": 0, "result_list": [bar("20261222", "199"), bar("20261221", "210.5")] })
                } else {
                    json!({ "return_code": 0 })
                }
                .to_string();
                let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close";
                let _ = s.write_all(format!("{head}\r\ncontent-length: {}\r\n\r\n{out}", out.len()).as_bytes()).await;
            }
        });
        let cfg = Config { app_key: "k".into(), secret_key: "s".into(), mock: true, detect_server: false };
        let t = TokenManager::with_base(cfg, &base);
        let mut lines = Vec::new();
        for code in ["005930", "IBM", "999999"] {
            lines.push(ma_line(&t, code, &[2, 3]).await);
        }
        // 오늘 종가(105) 자리에 현재가(110)
        assert_eq!((lines[0].price, &lines[0].mas), (Some(110.0), &vec![Some(105.0), Some(100.0)]));
        assert_eq!((lines[1].price, &lines[1].mas), (Some(200.5), &vec![Some(205.5), None]));
        let out = ma::render(&lines, &[2, 3], false);
        println!("{out}");
        let row = |c: &str| out.lines().find(|l| l.starts_with(c)).unwrap().to_string();
        assert!(row("005930").contains("삼성전자") && row("005930").contains("+10.00%"), "{out}");
        assert!(row("IBM").contains("$205.50") && row("IBM").contains("3일선 계산 불가"), "{out}");
        assert!(row("999999").contains("종목 조회 실패"), "{out}");
    }

    #[test]
    fn sd_args() {
        let p = |s: &str| parse_sd_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>());
        let o = p("sd 30 005930 ny:ibm").unwrap().unwrap();
        assert_eq!((o.days, o.symbols), (30, vec!["005930".to_string(), "NY:IBM".to_string()]));
        assert_eq!(p("sd").unwrap().unwrap().symbols, ["005930"]);
        assert!(p("sd --help").unwrap().is_none());
        assert!(p("sd 12345").is_err() && p("sd 005930 30").is_err());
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

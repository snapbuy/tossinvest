//! 키움증권 실시간 호가 터미널 뷰어
//!
//! 사용법:
//!   export KIWOOM_APP_KEY=...
//!   export KIWOOM_SECRET_KEY=...
//!   export KIWOOM_MOCK=1          # 모의투자 서버 (없으면 키에 맞는 서버를 자동으로 찾음)
//!   kiwoom-ticker 005930 000660   # 종목코드 생략 시 삼성전자
//!   kiwoom-ticker 005930 -n 5     # 5호가까지만
//!
//! 키움 웹소켓에 `0D`(주식호가잔량)와 `0B`(주식체결)를 등록해 10호가 잔량·직전대비, 총잔량, 현재가·체결을
//! 실시간으로 그린다. 시작할 때 REST로 종목명·기준가(`ka10001`)와 현재 호가(`ka10004`)를 받아 장이 쉬는
//! 동안에도 화면이 비지 않게 한다. 연결이 끊기면 알아서 다시 접속하고 등록을 복구한다 (`kiwoom.rs`).
//! 코드 뒤에 `_NX`(넥스트레이드)·`_AL`(통합)을 붙이면 그 시장 호가를 본다.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use toss_ticker::book_box::{self, draw, now_hms, term_size, BoxView, BOLD, DIM, RST};
use toss_ticker::kiwoom::{Config, Event, Realtime, TokenManager};

const FRAME_MS: u64 = 250; // 호가가 몰려도 화면은 초당 4번까지만
const MAX_DEPTH: usize = 10;
const GRP: &str = "1";
/// REST 연속 호출 간격 (키움은 초당 호출 수 제한이 있음)
const REST_GAP: Duration = Duration::from_millis(250);

// ───────────────────────── 값 해석 ─────────────────────────

/// 키움 숫자 문자열 ("+70000", "-1,234", " 0") → 부호 있는 정수
fn num(s: &str) -> Option<i64> {
    let s: String = s.trim().chars().filter(|c| *c != ',').collect();
    let (neg, digits) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(&s)),
    };
    let v: i64 = digits.parse().ok()?;
    Some(if neg { -v } else { v })
}

fn fnum(s: &str) -> Option<f64> {
    s.trim().trim_start_matches('+').replace(',', "").parse().ok()
}

/// "093102" → "09:31:02"
fn hms(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 6 && s.is_char_boundary(6) && s[..6].bytes().all(|b| b.is_ascii_digit()) {
        format!("{}:{}:{}", &s[0..2], &s[2..4], &s[4..6])
    } else {
        s.to_string()
    }
}

// ───────────────────────── 종목 상태 ─────────────────────────

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Level {
    price: i64,
    qty: i64,
    /// 잔량 직전대비
    delta: i64,
}

#[derive(Debug, Default)]
struct Book {
    code: String,
    name: String,
    /// 기준가 (전일 종가). 상승·하락 색과 등락률 기준
    base: Option<i64>,
    cur: Option<i64>,
    change: Option<i64>,
    rate: Option<f64>,
    open: Option<i64>,
    high: Option<i64>,
    low: Option<i64>,
    volume: Option<i64>,
    /// 마지막 체결량 (+ 매수체결, - 매도체결)
    last_qty: Option<i64>,
    trade_time: String,
    strength: Option<f64>,
    /// 직전 체결 대비 (1 오름, -1 내림)
    tick: i8,
    asks: [Level; MAX_DEPTH],
    bids: [Level; MAX_DEPTH],
    ask_total: Option<i64>,
    bid_total: Option<i64>,
    book_time: String,
    /// 예상체결가 (동시호가 때만 0이 아님)
    expected: Option<i64>,
    /// 실시간 체결·호가를 한 번이라도 받았나 (그 뒤엔 REST 스냅샷으로 덮지 않음)
    got_trade: bool,
    got_book: bool,
}

type Fids = BTreeMap<String, String>;

impl Book {
    fn new(code: &str) -> Self {
        Self { code: code.to_string(), ..Default::default() }
    }

    /// `0D` 주식호가잔량 (또는 같은 FID로 바꾼 REST 스냅샷)
    fn apply_book(&mut self, v: &Fids) {
        let g = |fid: usize| v.get(&fid.to_string()).and_then(|s| num(s));
        for i in 0..MAX_DEPTH {
            let set = |lv: &mut Level, p: Option<i64>, q: Option<i64>, d: Option<i64>| {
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
            self.expected = Some(e.abs()).filter(|e| *e > 0);
        }
        if let Some(t) = v.get("21") {
            self.book_time = hms(t);
        }
    }

    /// `0B` 주식체결
    fn apply_trade(&mut self, v: &Fids) {
        let g = |k: &str| v.get(k).and_then(|s| num(s));
        if let Some(p) = g("10").map(i64::abs) {
            if let Some(prev) = self.cur {
                self.tick = (p - prev).signum() as i8;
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
        if let Some(s) = v.get("228").and_then(|s| fnum(s)) {
            self.strength = Some(s);
        }
        if let Some(t) = v.get("20") {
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
        if let Some(b) = n("base_pric").map(i64::abs).filter(|b| *b > 0) {
            self.base = Some(b);
        }
        if self.got_trade {
            return;
        }
        self.cur = n("cur_prc").map(i64::abs).filter(|p| *p > 0).or(self.cur);
        self.change = n("pred_pre").or(self.change);
        self.rate = fnum(s("flu_rt")).or(self.rate);
        self.volume = n("trde_qty").map(i64::abs).or(self.volume);
        self.open = n("open_pric").map(i64::abs).filter(|p| *p > 0).or(self.open);
        self.high = n("high_pric").map(i64::abs).filter(|p| *p > 0).or(self.high);
        self.low = n("low_pric").map(i64::abs).filter(|p| *p > 0).or(self.low);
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

// ───────────────────────── 화면 ─────────────────────────

impl Book {
    /// 공용 호가 상자(`book_box`)에 넘길 값
    fn view(&self) -> BoxView {
        let f = |x: Option<i64>| x.map(|v| v as f64);
        let lv = |l: &Level| book_box::Level { price: l.price as f64, qty: l.qty as f64, delta: l.delta as f64 };
        BoxView {
            title: if self.name.is_empty() { self.code.clone() } else { format!("{}({})", self.name, self.code) },
            decimals: 0,
            base: f(self.base),
            cur: f(self.cur),
            change: f(self.change),
            rate: self.rate,
            tick: self.tick,
            volume: f(self.volume),
            last_qty: f(self.last_qty),
            neutral_qty: false,
            trade_time: self.trade_time.clone(),
            strength: self.strength,
            expected: f(self.expected),
            open: f(self.open),
            high: f(self.high),
            low: f(self.low),
            asks: self.asks.iter().map(lv).collect(),
            bids: self.bids.iter().map(lv).collect(),
            ask_total: f(self.ask_total),
            bid_total: f(self.bid_total),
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
    codes: Vec<String>,
    depth: usize,
}

const HELP: &str = "\
키움 실시간 호가 뷰어

사용법: kiwoom-ticker [종목코드...] [-n 호가수]

  종목코드   6자리 코드 (예: 005930). _NX(넥스트레이드)·_AL(통합)을 붙일 수 있음. 생략하면 005930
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
                let (base, suffix) = code.split_once('_').map_or((code.as_str(), ""), |(b, x)| (b, x));
                if base.len() != 6
                    || !base.bytes().all(|b| b.is_ascii_alphanumeric())
                    || !["", "NX", "AL"].contains(&suffix)
                {
                    bail!("종목코드는 6자리(뒤에 _NX/_AL 가능): {s}");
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
    Error(String),
}

/// 종목명·기준가와 현재 호가를 차례로 받아 보낸다 (실패해도 실시간은 계속)
async fn fetch_initial(tokens: TokenManager, codes: Vec<String>, tx: mpsc::UnboundedSender<Rest>) {
    for code in codes {
        let body = json!({ "stk_cd": code });
        match tokens.request("ka10001", "/api/dostk/stkinfo", &body).await {
            Ok(v) => drop(tx.send(Rest::Info(code.clone(), v))),
            Err(e) => drop(tx.send(Rest::Error(format!("{code} 기본정보: {e:#}")))),
        }
        tokio::time::sleep(REST_GAP).await;
        match tokens.request("ka10004", "/api/dostk/mrkcond", &body).await {
            Ok(v) => drop(tx.send(Rest::Snapshot(code.clone(), v))),
            Err(e) => drop(tx.send(Rest::Error(format!("{code} 호가: {e:#}")))),
        }
        tokio::time::sleep(REST_GAP).await;
    }
}

async fn run(opts: Opts) -> Result<()> {
    let cfg = Config::from_env()?;
    // 토큰을 먼저 받아 키 문제를 화면 전에 바로 알린다 (KIWOOM_MOCK이 없으면 키에 맞는 서버를 찾음)
    let tokens = TokenManager::start(cfg).await?;
    let cfg = tokens.config().clone();
    let server = if cfg.mock { "모의투자" } else { "실전" };

    let mut books: Vec<Book> = opts.codes.iter().map(|c| Book::new(c)).collect();
    let idx = |books: &[Book], code: &str| books.iter().position(|b| b.code == code);

    let (rt, mut rx) = Realtime::spawn(tokens.clone(), cfg.ws_url());
    rt.register(GRP, &opts.codes, &["0B", "0D"]);

    let (rest_tx, mut rest_rx) = mpsc::unbounded_channel();
    tokio::spawn(fetch_initial(tokens.clone(), opts.codes.clone(), rest_tx));

    print!("\x1b[?1049h\x1b[?25l\x1b[2J");
    let mut conn = "접속 중".to_string();
    let mut notice = String::new();
    let mut dirty = true;
    let mut size = term_size();
    let mut frame = tokio::time::interval(Duration::from_millis(FRAME_MS));
    let mut size_check = tokio::time::interval(Duration::from_secs(1));

    let result = loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(Event::Connected) => { conn = "연결됨".into(); dirty = true; }
                Some(Event::Disconnected(r)) => { conn = format!("끊김, 다시 접속 중 ({r})"); dirty = true; }
                Some(Event::Notice(n)) => { notice = n; dirty = true; }
                Some(Event::Real(r)) => {
                    if let Some(i) = idx(&books, &r.item) {
                        let b = &mut books[i];
                        match r.kind.as_str() {
                            "0D" => { b.apply_book(&r.values); b.got_book = true; }
                            "0B" => { b.apply_trade(&r.values); b.got_trade = true; }
                            _ => {}
                        }
                        dirty = true;
                    }
                }
                None => break Ok(()),
            },
            Some(m) = rest_rx.recv() => {
                match m {
                    Rest::Info(code, v) => if let Some(i) = idx(&books, &code) { books[i].apply_info(&v) },
                    Rest::Snapshot(code, v) => if let Some(i) = idx(&books, &code) {
                        if !books[i].got_book { books[i].apply_book(&snapshot_fids(&v)) }
                    },
                    Rest::Error(e) => notice = e,
                }
                dirty = true;
            }
            _ = size_check.tick() => {
                let s = term_size();
                if s != size { size = s; print!("\x1b[2J"); dirty = true; }
            }
            _ = frame.tick() => if dirty {
                dirty = false;
                let mut status = format!("{BOLD}키움 실시간 호가{RST} {DIM}({server}) · {conn} · {} · Ctrl-C 종료{RST}", now_hms());
                if !notice.is_empty() { status.push_str(&format!("  {DIM}{notice}{RST}")); }
                draw(&screen(&books, opts.depth, &status, size.0), size);
            },
            _ = tokio::signal::ctrl_c() => break Ok(()),
        }
    };

    print!("\x1b[?25h\x1b[?1049l");
    let _ = std::io::stdout().flush();
    rt.shutdown();
    if let Err(e) = tokens.revoke().await {
        eprintln!("토큰 폐기 실패: {e:#}");
    }
    result
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let Some(opts) = parse_args(std::env::args().skip(1))? else {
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
        assert_eq!(num("+70000"), Some(70000));
        assert_eq!(num("-69,900"), Some(-69900));
        assert_eq!(num(" 0 "), Some(0));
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
        assert_eq!(b.asks[0], Level { price: 70100, qty: 1234, delta: 12 });
        assert_eq!(b.bids[0], Level { price: 70000, qty: 5678, delta: -3 });
        assert_eq!((b.ask_total, b.bid_total), (Some(100000), Some(200000)));
        assert_eq!(b.book_time, "09:31:02");
        assert_eq!(b.expected, None);

        b.apply_trade(&fids(&[("10", "+70100"), ("11", "+100"), ("12", "+0.14"), ("15", "+7"), ("20", "093103")]));
        assert_eq!(b.cur, Some(70100));
        assert_eq!(b.base, Some(70000)); // 현재가 - 전일대비
        assert_eq!(b.last_qty, Some(7));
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
        assert_eq!(b.asks[0], Level { price: 70100, qty: 1234, delta: 5 });
        assert_eq!(b.asks[1].price, 70200);
        assert_eq!(b.bids[0], Level { price: 70000, qty: 777, delta: 0 });
        assert_eq!(b.bids[2], Level { price: 69800, qty: 55, delta: 0 });
        assert_eq!(b.book_time, "15:30:00");
    }

    #[test]
    fn info_does_not_override_realtime_trade() {
        let mut b = Book::new("005930");
        b.apply_trade(&fids(&[("10", "+71000"), ("11", "+1000")]));
        b.got_trade = true;
        b.apply_info(&json!({"stk_nm": "삼성전자", "base_pric": "70000", "cur_prc": "+70500"}));
        assert_eq!(b.name, "삼성전자");
        assert_eq!(b.cur, Some(71000));
        assert_eq!(b.base, Some(70000));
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
        b.last_qty = Some(-12);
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
    fn args() {
        let o = parse_args(["005930".into(), "-n".into(), "5".into(), "000660_nx".into()]).unwrap().unwrap();
        assert_eq!(o.codes, ["005930", "000660_NX"]);
        assert_eq!(o.depth, 5);
        assert!(parse_args(["-n".into(), "11".into()]).is_err());
        assert!(parse_args(["12345".into()]).is_err());
        assert_eq!(parse_args(Vec::<String>::new()).unwrap().unwrap().codes, ["005930"]);
    }
}

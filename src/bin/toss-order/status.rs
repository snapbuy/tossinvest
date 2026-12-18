//! `toss-order status`: 주문 상태 실시간 모니터 + 계좌 잔고 + 미체결 취소
//!
//! - 실시간: 웹소켓 `personal:order:{accountSeq}` 채널(접수·체결·취소·정정 이벤트). 로컬 허브를 거쳐
//!   다른 toss 프로그램과 연결 하나를 같이 쓴다(계정당 웹소켓 2개 제한).
//! - REST: 미체결 주문(`/orders?status=OPEN`), 보유종목(`/holdings`), 매수가능 금액(`/buying-power` KRW·USD).
//!   시작할 때, 재연결할 때(끊긴 동안 이벤트는 다시 오지 않음), `--interval`초(기본 30)마다 다시 받는다.
//!   체결·취소 이벤트가 오면 1.5초 뒤 잔고를 다시 받는다.
//! - 취소: 미체결 주문 번호를 입력하고 Enter → 확인 화면에서 `y`를 눌러야 취소 요청을 보낸다.
//!   `a` + Enter는 보이는 미체결 전부. 표준입력이 터미널이 아니면 키 입력을 받지 않는다(조회만).
//! - 표준출력이 터미널이 아니거나 `--once`면 한 번 출력하고 끝낸다.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{IsTerminal, Read, Write},
    time::Duration,
};

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{
    sync::mpsc,
    time::{interval, sleep_until, Instant},
};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use toss_ticker::{
    book_box::{draw, now_hms, term_size},
    hub::Ws,
    normalize_code, with_commas, ws_error_is_auth, ws_error_is_benign,
};

use crate::{api::Api, cli::Args, order::order_line};

const MAX_EVENTS: usize = 15;
const BALANCE_DELAY: Duration = Duration::from_millis(1500);
const PING_EVERY: Duration = Duration::from_secs(60);

/// 화면에 그릴 상태 (네트워크와 분리해 테스트한다)
#[derive(Default)]
pub struct Board {
    pub account: i64,
    pub symbol: Option<String>,
    pub cash_krw: Option<String>,
    pub cash_usd: Option<String>,
    pub holdings: Value,
    pub open: BTreeMap<String, Value>,
    pub more_open: bool,
    pub events: VecDeque<(String, String, Value)>,
    pub status: String,
    pub synced_at: String,
    /// 입력 중인 번호 (예: "1 3")
    pub input: String,
    /// 취소 확인 대기 중인 주문
    pub pending_cancel: Vec<Value>,
    pub notice: String,
}

/// 이벤트를 반영한 결과
#[derive(Debug, PartialEq)]
pub enum Applied {
    Ignored,
    Updated,
    /// 체결(부분 포함)·취소 등 잔고가 바뀌는 이벤트
    BalanceChanged {
        filled: bool,
    },
    /// 정정·취소 거부: 원래 주문이 이전 상태로 돌아가므로 REST로 다시 받는다
    NeedResync,
}

pub fn is_terminal_status(s: &str) -> bool {
    matches!(s, "FILLED" | "CANCELED" | "REJECTED" | "REPLACED")
}

pub fn event_label(ev: &str) -> &str {
    match ev {
        "PENDING" => "접수",
        "PARTIAL_FILL" => "부분체결",
        "FILL" => "체결",
        "CANCELING" => "취소중",
        "CANCELED" => "취소됨",
        "REPLACING" => "정정중",
        "REPLACED" => "정정됨",
        "REJECTED" => "거부",
        "CANCEL_REJECTED" => "취소거부",
        "REPLACE_REJECTED" => "정정거부",
        other => other,
    }
}

impl Board {
    /// `personal:order` 메시지의 `data`를 반영한다
    pub fn apply(&mut self, data: &Value, at: &str) -> Applied {
        let ev = data["event"].as_str().unwrap_or("?").to_string();
        let o = &data["order"];
        let Some(id) = o["orderId"].as_str().map(String::from) else { return Applied::Ignored };
        if let Some(want) = &self.symbol {
            if o["symbol"].as_str().map(normalize_code).as_deref() != Some(want.as_str()) {
                return Applied::Ignored;
            }
        }
        self.events.push_front((at.to_string(), ev.clone(), o.clone()));
        self.events.truncate(MAX_EVENTS);
        match ev.as_str() {
            // 거부 레코드는 별도 주문으로 오고 원래 주문은 이전 상태로 돌아간다
            "CANCEL_REJECTED" | "REPLACE_REJECTED" => return Applied::NeedResync,
            _ => {}
        }
        let status = o["status"].as_str().unwrap_or_default();
        if is_terminal_status(status) {
            self.open.remove(&id);
        } else {
            self.open.insert(id, o.clone());
        }
        match ev.as_str() {
            "FILL" | "PARTIAL_FILL" => Applied::BalanceChanged { filled: true },
            "CANCELED" | "REPLACED" => Applied::BalanceChanged { filled: false },
            _ => Applied::Updated,
        }
    }

    /// 화면에 보이는 순서(최근 주문 먼저)의 미체결 주문
    pub fn open_sorted(&self) -> Vec<&Value> {
        let mut v: Vec<&Value> = self.open.values().collect();
        v.sort_by(|a, b| b["orderedAt"].as_str().unwrap_or("").cmp(a["orderedAt"].as_str().unwrap_or("")));
        v
    }

    /// "1 3", "1,3", "a" → 고른 주문 (번호가 틀리면 Err)
    pub fn pick(&self, input: &str) -> Result<Vec<Value>, String> {
        let list = self.open_sorted();
        let t = input.trim();
        if t.is_empty() {
            return Err(String::new());
        }
        if t.eq_ignore_ascii_case("a") || t.eq_ignore_ascii_case("all") {
            return if list.is_empty() {
                Err("취소할 미체결 주문이 없습니다".into())
            } else {
                Ok(list.into_iter().cloned().collect())
            };
        }
        let mut out: Vec<Value> = Vec::new();
        for part in t.split([' ', ',']).filter(|p| !p.is_empty()) {
            let n: usize = part.parse().map_err(|_| format!("번호가 아닙니다: {part}"))?;
            let o = list.get(n.wrapping_sub(1)).ok_or_else(|| format!("{n}번 미체결 주문이 없습니다"))?;
            if !out.iter().any(|x| x["orderId"] == o["orderId"]) {
                out.push((*o).clone());
            }
        }
        Ok(out)
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.replace(',', "").parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// 금액 표시: 원화는 정수, 달러는 소수 둘째 자리. signed면 +/- 붙임
pub fn money(x: f64, usd: bool, signed: bool) -> String {
    let body = if usd { format!("{:.2}", x.abs()) } else { format!("{:.0}", x.abs()) };
    let body = with_commas(&body).unwrap_or(body);
    let sign = if x < 0.0 && !body.trim_matches(['0', '.', ',']).is_empty() {
        "-"
    } else if signed && x > 0.0 {
        "+"
    } else {
        ""
    };
    format!("{sign}{}{body}", if usd { "$" } else { "₩" })
}

fn paint(s: &str, x: f64, color: bool) -> String {
    if !color || x == 0.0 {
        return s.to_string();
    }
    let c = if x > 0.0 { "31" } else { "34" }; // 국내 관례: 이익 빨강, 손실 파랑
    format!("\x1b[{c}m{s}\x1b[0m")
}

fn pad(s: &str, w: usize) -> String {
    toss_ticker::book_box::pad(s, w)
}

fn padl(s: &str, w: usize) -> String {
    format!("{}{s}", " ".repeat(w.saturating_sub(toss_ticker::book_box::vis_w(s))))
}

/// 실시간 이벤트 한 줄
pub fn event_line(at: &str, ev: &str, o: &Value, color: bool) -> String {
    let s = |k: &str| o[k].as_str().unwrap_or("-").to_string();
    let side = match (o["side"].as_str(), color) {
        (Some("BUY"), true) => "\x1b[31m매수\x1b[0m",
        (Some("SELL"), true) => "\x1b[34m매도\x1b[0m",
        (Some("BUY"), false) => "매수",
        (Some("SELL"), false) => "매도",
        _ => "-",
    };
    let label = event_label(ev);
    let label = match (ev, color) {
        ("FILL" | "PARTIAL_FILL", true) => format!("\x1b[1;33m{}\x1b[0m", pad(label, 8)),
        ("REJECTED" | "CANCEL_REJECTED" | "REPLACE_REJECTED", true) => format!("\x1b[1;31m{}\x1b[0m", pad(label, 8)),
        _ => pad(label, 8),
    };
    let ex = &o["execution"];
    let filled = ex["filledQuantity"].as_str().unwrap_or("0");
    let qty = match o["orderAmount"].as_str() {
        Some(a) if o["quantity"].is_null() => format!("${a}어치"),
        _ => format!("{filled}/{}주", s("quantity")),
    };
    let price = match o["price"].as_str() {
        Some(p) => format!("지정가 {p}"),
        None => "시장가".into(),
    };
    let avg = match ex["averageFilledPrice"].as_str() {
        Some(p) if num(&ex["filledQuantity"]).unwrap_or(0.0) > 0.0 => format!("  평균 {p}"),
        _ => String::new(),
    };
    format!("{at}  {label} {side}  {:<8} {:<12} {price}{avg}  {}", s("symbol"), qty, s("orderId"))
}

/// 화면 전체 (tty=false면 키 안내 없이)
pub fn render(b: &Board, color: bool, interactive: bool) -> String {
    let (bold, dim, r) = if color { ("\x1b[1m", "\x1b[2m", "\x1b[0m") } else { ("", "", "") };
    let mut out = String::new();
    let filter = b.symbol.as_ref().map(|s| format!(" · {s}만")).unwrap_or_default();
    out += &format!("{bold}토스 주문 상태{r} · accountSeq {}{filter} · {} KST\n", b.account, now_hms());
    if !b.status.is_empty() {
        out += &format!("{dim}{}{r}\n", b.status);
    }

    // ── 계좌 잔고 ──
    let h = &b.holdings;
    out += &format!(
        "\n{bold}계좌 잔고{r}{dim}  (REST {} 기준){r}\n",
        if b.synced_at.is_empty() { "-" } else { &b.synced_at }
    );
    let cash = |v: &Option<String>, usd: bool| {
        v.as_deref().and_then(|s| s.replace(',', "").parse::<f64>().ok()).map(|x| money(x, usd, false))
    };
    out += &format!(
        "  {}{}  {}\n",
        pad("매수가능", 10),
        padl(&cash(&b.cash_krw, false).unwrap_or_else(|| "-".into()), 22),
        padl(&cash(&b.cash_usd, true).unwrap_or_else(|| "-".into()), 18)
    );
    let cur = |path: [&str; 2], c: &str| num(&h[path[0]][path[1]][c]).or_else(|| num(&h[path[0]][c]));
    for (label, key) in [("평가금액", ["marketValue", "amount"]), ("투자원금", ["totalPurchaseAmount", ""])] {
        let get = |c: &str| if key[1].is_empty() { num(&h[key[0]][c]) } else { cur(key, c) };
        out += &format!(
            "  {}{}  {}\n",
            pad(label, 10),
            padl(&get("krw").map(|x| money(x, false, false)).unwrap_or_else(|| "-".into()), 22),
            padl(&get("usd").map(|x| money(x, true, false)).unwrap_or_else(|| "-".into()), 18)
        );
    }
    // 손익률은 통화별로 직접 계산 (토스 rate는 원화 환산 기준이라 달러 보유분과 어긋남)
    let pl = |c: &str, usd: bool| -> String {
        let (Some(a), purchase) = (num(&h["profitLoss"]["amount"][c]), num(&h["totalPurchaseAmount"][c])) else {
            return "-".into();
        };
        let rate = purchase.filter(|p| *p > 0.0).map(|p| format!(" ({:+.2}%)", a / p * 100.0)).unwrap_or_default();
        paint(&format!("{}{rate}", money(a, usd, true)), a, color)
    };
    out += &format!("  {}{}  {}\n", pad("평가손익", 10), padl(&pl("krw", false), 22), padl(&pl("usd", true), 18));

    // ── 보유 종목 ──
    let items = h["items"].as_array().cloned().unwrap_or_default();
    out += &format!("\n{bold}보유 종목 {}{r}\n", items.len());
    if !items.is_empty() {
        out += &format!(
            "{dim}  {} {} {} {} {} {} {}{r}\n",
            pad("종목", 8),
            pad("이름", 16),
            padl("수량", 10),
            padl("평균가", 12),
            padl("현재가", 12),
            padl("평가금액", 16),
            padl("손익", 24)
        );
    }
    for it in &items {
        let usd = it["currency"].as_str() == Some("USD");
        let p = |v: &Value| {
            num(v).map(|x| if usd { format!("{x:.2}") } else { money(x, false, false) }).unwrap_or("-".into())
        };
        let name: String = it["name"].as_str().unwrap_or("-").chars().take(8).collect();
        let pl_amt = num(&it["profitLoss"]["amount"]);
        let pl_rate = num(&it["profitLoss"]["rate"]);
        let pl_s = match (pl_amt, pl_rate) {
            (Some(a), Some(rt)) => paint(&format!("{} ({:+.2}%)", money(a, usd, true), rt * 100.0), a, color),
            (Some(a), None) => paint(&money(a, usd, true), a, color),
            _ => "-".into(),
        };
        out += &format!(
            "  {} {} {} {} {} {} {}\n",
            pad(it["symbol"].as_str().unwrap_or("-"), 8),
            pad(&name, 16),
            padl(it["quantity"].as_str().unwrap_or("-"), 10),
            padl(&p(&it["averagePurchasePrice"]), 12),
            padl(&p(&it["lastPrice"]), 12),
            padl(&num(&it["marketValue"]["amount"]).map(|x| money(x, usd, false)).unwrap_or("-".into()), 16),
            padl(&pl_s, 24)
        );
    }

    // ── 미체결 ──
    let open = b.open_sorted();
    out += &format!(
        "\n{bold}미체결 주문 {}{r}{}\n",
        open.len(),
        if b.more_open { " (100건 넘음, 일부만 표시)" } else { "" }
    );
    if open.is_empty() {
        out += &format!("{dim}  없음{r}\n");
    }
    for (i, o) in open.iter().enumerate() {
        out += &format!("  {}{:>2}{r}  {}\n", bold, i + 1, order_line(o));
    }

    // ── 실시간 이벤트 ──
    out += &format!("\n{bold}실시간 주문 이벤트{r}{dim}  (이 화면을 켠 뒤부터, 최근 {MAX_EVENTS}건){r}\n");
    if b.events.is_empty() {
        out += &format!("{dim}  아직 없음 — 접수·체결·취소가 생기면 여기에 표시됩니다{r}\n");
    }
    for (at, ev, o) in &b.events {
        out += &format!("  {}\n", event_line(at, ev, o, color));
    }

    // ── 입력 ──
    if interactive {
        out += "\n";
        if !b.pending_cancel.is_empty() {
            out += &format!("\x1b[1;33m아래 {}건을 취소할까요?{r}\n", b.pending_cancel.len());
            for o in &b.pending_cancel {
                out += &format!("  {}\n", order_line(o));
            }
            out += &format!("{bold}y{r} 취소 요청 보내기 · 다른 키는 그만두기\n");
        } else {
            if !b.notice.is_empty() {
                out += &format!("{}\n", b.notice);
            }
            out += &format!(
                "{dim}취소: 번호 입력 후 Enter (여러 개는 1 3, 전부는 a) · r 새로고침 · q 종료{r}   > {}{bold}_{r}\n",
                b.input
            );
        }
    }
    out
}

// ───────────────────────── 네트워크 ─────────────────────────

async fn sync_orders(api: &mut Api, b: &mut Board) -> Result<()> {
    let mut q = vec![("status", "OPEN"), ("limit", "100")];
    let sym = b.symbol.clone();
    if let Some(s) = &sym {
        q.push(("symbol", s));
    }
    let r = api.get("/api/v1/orders", &q, Some(b.account)).await?;
    b.open = r["orders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| Some((o["orderId"].as_str()?.to_string(), o.clone())))
        .filter(|(_, o)| !is_terminal_status(o["status"].as_str().unwrap_or_default()))
        .collect();
    b.more_open = r["hasNext"].as_bool() == Some(true);
    Ok(())
}

async fn sync_balance(api: &mut Api, b: &mut Board) -> Result<()> {
    let acct = Some(b.account);
    b.holdings = api.get("/api/v1/holdings", &[], acct).await?;
    let cash = |v: Result<Value>| v.ok().and_then(|v| num(&v["cashBuyingPower"]).map(|_| v["cashBuyingPower"].clone()));
    let to_s = |v: Value| v.as_str().map(String::from).or_else(|| v.as_f64().map(|x| x.to_string()));
    b.cash_krw = cash(api.get("/api/v1/buying-power", &[("currency", "KRW")], acct).await).and_then(to_s);
    b.cash_usd = cash(api.get("/api/v1/buying-power", &[("currency", "USD")], acct).await).and_then(to_s);
    b.synced_at = now_hms();
    Ok(())
}

async fn sync_all(api: &mut Api, b: &mut Board) {
    let r1 = sync_orders(api, b).await;
    let r2 = sync_balance(api, b).await;
    if let Err(e) = r1.and(r2) {
        b.notice = format!("REST 조회 실패: {e:#}");
    }
}

async fn connect_ws(api: &mut Api, account: i64) -> Result<Ws> {
    let mut ws = toss_ticker::hub::connect(&mut api.auth).await?;
    let decl = json!([{"id": "order-status"}, {"type": "personal:order", "codes": [account.to_string()]}]);
    ws.send(Message::Text(decl.to_string().into())).await?;
    Ok(ws)
}

async fn next_msg(ws: &mut Option<Ws>) -> Option<Result<Message, WsError>> {
    match ws {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

/// 키를 한 글자씩 받도록 터미널을 바꾸고(에코 끔), 끝날 때 되돌린다. Ctrl-C는 그대로 동작.
struct RawKeys {
    saved: Option<String>,
}

impl RawKeys {
    fn enable() -> Option<(Self, mpsc::UnboundedReceiver<u8>)> {
        if !std::io::stdin().is_terminal() {
            return None;
        }
        let stty = |args: &[&str]| {
            let tty = std::fs::File::open("/dev/tty").ok()?;
            let out = std::process::Command::new("stty").args(args).stdin(tty).output().ok()?;
            out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        let saved = stty(&["-g"])?;
        stty(&["-icanon", "-echo", "min", "1"])?;
        let (tx, rx) = mpsc::unbounded_channel();
        // 표준입력 읽기는 막히므로 별도 스레드 (프로그램이 끝나면 같이 끝남)
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let mut stdin = std::io::stdin();
            while let Ok(n) = stdin.read(&mut buf) {
                if n == 0 {
                    break;
                }
                for &c in &buf[..n] {
                    if tx.send(c).is_err() {
                        return;
                    }
                }
            }
        });
        Some((Self { saved: Some(saved) }, rx))
    }
}

impl Drop for RawKeys {
    fn drop(&mut self) {
        if let Some(s) = self.saved.take() {
            if let Ok(tty) = std::fs::File::open("/dev/tty") {
                let _ = std::process::Command::new("stty").arg(&s).stdin(tty).status();
            }
        }
    }
}

async fn recv_key(rx: &mut Option<mpsc::UnboundedReceiver<u8>>) -> Option<u8> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

/// 고른 주문들에 취소 요청. 결과 요약을 돌려준다
async fn cancel_orders(api: &mut Api, account: i64, orders: &[Value]) -> String {
    let mut ok = 0;
    let mut errs = Vec::new();
    for o in orders {
        let Some(id) = o["orderId"].as_str() else { continue };
        let Ok(id) = crate::cli::check_id(id) else {
            errs.push(format!("{id}: 주문ID 형식 오류"));
            continue;
        };
        match api.post(&format!("/api/v1/orders/{id}/cancel"), account, &json!({})).await {
            Ok(_) => ok += 1,
            Err(e) => errs.push(format!("{id}: {e:#}")),
        }
    }
    let mut s = format!("취소 요청 {ok}건 접수 (체결 여부는 이벤트로 표시됩니다)");
    if !errs.is_empty() {
        s += &format!(" · 실패 {}건: {}", errs.len(), errs.join(" / "));
    }
    s
}

pub async fn status(api: &mut Api, a: &Args) -> Result<()> {
    let account = api.account(a.account).await?;
    let mut b = Board { account, symbol: a.positional.first().map(|s| normalize_code(s)), ..Default::default() };
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    sync_orders(api, &mut b).await?;
    sync_balance(api, &mut b).await?;
    if a.once || !tty {
        print!("{}", render(&b, color, false));
        return Ok(());
    }
    let every = Duration::from_secs(a.interval.unwrap_or(30).clamp(5, 3600));

    let (_raw_guard, mut key_rx) = match RawKeys::enable() {
        Some((g, rx)) => (Some(g), Some(rx)),
        None => (None, None),
    };
    let interactive = key_rx.is_some();
    print!("\x1b[?25l\x1b[2J");
    let _cursor = CursorGuard;

    let mut ws: Option<Ws> = None;
    let mut retry_at = Instant::now();
    let mut backoff = 1u64;
    let mut balance_due: Option<Instant> = None;
    let mut resync = interval(every);
    resync.tick().await;
    let mut ping = interval(PING_EVERY);
    ping.tick().await;
    let mut frame = interval(Duration::from_millis(200));
    let mut sec = interval(Duration::from_secs(1));
    let mut dirty = true;
    let mut size = term_size();
    b.status = "웹소켓 연결 중".into();

    loop {
        if ws.is_none() && Instant::now() >= retry_at {
            match connect_ws(api, account).await {
                Ok(s) => {
                    ws = Some(s);
                    backoff = 1;
                    b.status = "실시간 연결됨 · 주문 이벤트 대기 중".into();
                    // 끊긴 동안의 이벤트는 다시 오지 않으므로 REST로 맞춘다
                    sync_all(api, &mut b).await;
                }
                Err(e) => {
                    b.status = format!(
                        "웹소켓 연결 실패: {e:#} — {backoff}초 후 재시도 ({}초마다 REST 갱신)",
                        every.as_secs()
                    );
                    retry_at = Instant::now() + Duration::from_secs(backoff);
                    backoff = (backoff * 2).min(60);
                }
            }
            dirty = true;
        }
        let reconnect_at = ws.is_none().then_some(retry_at);

        tokio::select! {
            _ = frame.tick() => {
                if dirty {
                    draw(&render(&b, color, interactive), size);
                    dirty = false;
                }
            }
            _ = sec.tick() => {
                let new = term_size();
                if new != size {
                    size = new;
                    print!("\x1b[2J");
                }
                dirty = true;
            }
            _ = resync.tick() => {
                sync_all(api, &mut b).await;
                dirty = true;
            }
            _ = sleep_until(balance_due.unwrap_or_else(far_future)), if balance_due.is_some() => {
                balance_due = None;
                if let Err(e) = sync_balance(api, &mut b).await {
                    b.notice = format!("잔고 조회 실패: {e:#}");
                }
                dirty = true;
            }
            _ = sleep_until(reconnect_at.unwrap_or_else(far_future)), if reconnect_at.is_some() => {}
            _ = ping.tick(), if ws.is_some() => {
                if let Some(s) = ws.as_mut() {
                    if s.send(Message::Text("PING".into())).await.is_err() {
                        ws = None;
                    }
                }
            }
            k = recv_key(&mut key_rx) => {
                let Some(k) = k else { key_rx = None; continue };
                dirty = true;
                if !b.pending_cancel.is_empty() {
                    let orders = std::mem::take(&mut b.pending_cancel);
                    b.notice = if matches!(k, b'y' | b'Y') {
                        let msg = cancel_orders(api, account, &orders).await;
                        let _ = sync_orders(api, &mut b).await;
                        msg
                    } else {
                        "취소하지 않았습니다".into()
                    };
                    continue;
                }
                match k {
                    b'0'..=b'9' | b' ' | b',' => b.input.push(k as char),
                    b'a' | b'A' => b.input = "a".into(),
                    0x7f | 0x08 => { b.input.pop(); }
                    0x1b => b.input.clear(),
                    b'\n' | b'\r' => {
                        let input = std::mem::take(&mut b.input);
                        match b.pick(&input) {
                            Ok(v) => { b.notice.clear(); b.pending_cancel = v; }
                            Err(e) => b.notice = e,
                        }
                    }
                    b'r' | b'R' => {
                        sync_all(api, &mut b).await;
                        b.notice = format!("새로고침 {}", now_hms());
                    }
                    b'q' | b'Q' => return Ok(()),
                    _ => {}
                }
            }
            msg = next_msg(&mut ws) => {
                let text = match msg {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(_))) | None => {
                        ws = None;
                        b.status = "웹소켓이 닫힘 — 재연결".into();
                        dirty = true;
                        continue;
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => {
                        ws = None;
                        b.status = format!("웹소켓 끊김: {e} — 재연결");
                        retry_at = Instant::now() + Duration::from_secs(backoff);
                        dirty = true;
                        continue;
                    }
                };
                let Ok(f) = serde_json::from_str::<Value>(&text) else { continue };
                match f["type"].as_str().unwrap_or("") {
                    "message" if f["topic"].as_str().is_some_and(|t| t.starts_with("personal:order")) => {
                        match b.apply(&f["data"], &now_hms()) {
                            Applied::BalanceChanged { filled } => {
                                if filled {
                                    print!("\x07"); // 체결 알림음
                                }
                                balance_due = Some(Instant::now() + BALANCE_DELAY);
                            }
                            Applied::NeedResync => {
                                let _ = sync_orders(api, &mut b).await;
                            }
                            _ => {}
                        }
                        b.status = "실시간 연결됨".into();
                        dirty = true;
                    }
                    "subscriptions" => {
                        if let Some(rej) = f["rejected"].as_array().filter(|a| !a.is_empty()) {
                            b.status = format!(
                                "실시간 구독 거부: {} — {}초마다 REST로만 갱신",
                                Value::Array(rej.clone()),
                                every.as_secs()
                            );
                            dirty = true;
                        }
                    }
                    "error" if ws_error_is_benign(&f["error"]) => {
                        b.status = format!("웹소켓 오류(연결 유지): {}", f["error"]);
                        dirty = true;
                    }
                    "error" => {
                        if ws_error_is_auth(&f["error"]) {
                            api.auth.invalidate();
                        }
                        ws = None;
                        b.status = format!("웹소켓 오류: {} — 재연결", f["error"]);
                        retry_at = Instant::now() + Duration::from_secs(backoff);
                        backoff = (backoff * 2).min(60);
                        dirty = true;
                    }
                    _ => {}
                }
            }
        }
    }
}

/// 끝날 때(Ctrl-C로 future가 버려져도) 커서를 다시 보이게
struct CursorGuard;

impl Drop for CursorGuard {
    fn drop(&mut self) {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "\x1b[?25h");
        let _ = out.flush();
    }
}

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(86_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(id: &str, sym: &str, status: &str, filled: &str, at: &str) -> Value {
        json!({
            "orderId": id, "symbol": sym, "side": "BUY", "orderType": "LIMIT", "timeInForce": "DAY",
            "status": status, "price": "190", "quantity": "10", "currency": "USD", "orderedAt": at,
            "execution": {"filledQuantity": filled, "averageFilledPrice": if filled == "0" { Value::Null } else { json!("189.9") }}
        })
    }

    fn ev(event: &str, o: Value) -> Value {
        json!({"event": event, "accountSeq": "3", "order": o})
    }

    #[test]
    fn events_update_open_orders() {
        let mut b = Board { account: 3, ..Default::default() };
        let at = "2026-12-18T10:00:00";
        assert_eq!(b.apply(&ev("PENDING", order("o1", "AAPL", "PENDING", "0", at)), "10:00:00"), Applied::Updated);
        assert!(b.open.contains_key("o1"));
        assert_eq!(
            b.apply(&ev("PARTIAL_FILL", order("o1", "AAPL", "PARTIAL_FILLED", "4", at)), "10:00:01"),
            Applied::BalanceChanged { filled: true }
        );
        assert_eq!(b.open["o1"]["execution"]["filledQuantity"], "4");
        assert_eq!(
            b.apply(&ev("FILL", order("o1", "AAPL", "FILLED", "10", at)), "10:00:02"),
            Applied::BalanceChanged { filled: true }
        );
        assert!(b.open.is_empty(), "다 체결되면 미체결에서 빠짐");
        assert_eq!(b.events.len(), 3);
        assert_eq!(b.events[0].1, "FILL", "최근 이벤트가 먼저");

        b.apply(&ev("PENDING", order("o2", "AAPL", "PENDING", "0", at)), "t");
        assert_eq!(b.apply(&ev("CANCELING", order("o2", "AAPL", "PENDING_CANCEL", "0", at)), "t"), Applied::Updated);
        assert!(b.open.contains_key("o2"));
        assert_eq!(
            b.apply(&ev("CANCELED", order("o2", "AAPL", "CANCELED", "0", at)), "t"),
            Applied::BalanceChanged { filled: false }
        );
        assert!(b.open.is_empty());
        // 거부 레코드는 미체결에 넣지 않고 REST로 다시 받게
        assert_eq!(
            b.apply(&ev("CANCEL_REJECTED", order("o3", "AAPL", "CANCEL_REJECTED", "0", at)), "t"),
            Applied::NeedResync
        );
        assert!(b.open.is_empty());
        // 모르는 이벤트도 받아들임
        assert_eq!(b.apply(&ev("SOMETHING_NEW", order("o4", "AAPL", "PENDING", "0", at)), "t"), Applied::Updated);
        assert_eq!(b.apply(&json!({"event": "FILL"}), "t"), Applied::Ignored);
    }

    #[test]
    fn symbol_filter_ignores_other_symbols() {
        let mut b = Board { account: 3, symbol: Some("AAPL".into()), ..Default::default() };
        assert_eq!(b.apply(&ev("PENDING", order("o1", "TSLA", "PENDING", "0", "x")), "t"), Applied::Ignored);
        assert!(b.events.is_empty());
        assert_eq!(b.apply(&ev("PENDING", order("o2", "aapl", "PENDING", "0", "x")), "t"), Applied::Updated);
    }

    #[test]
    fn pick_by_number_in_display_order() {
        let mut b = Board::default();
        b.apply(&ev("PENDING", order("old", "AAPL", "PENDING", "0", "2026-12-18T09:00:00")), "t");
        b.apply(&ev("PENDING", order("new", "TSLA", "PENDING", "0", "2026-12-18T10:00:00")), "t");
        let ids = |v: Vec<Value>| v.iter().map(|o| o["orderId"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(ids(b.pick("1").unwrap()), ["new"], "최근 주문이 1번");
        assert_eq!(ids(b.pick("2, 1 2").unwrap()), ["old", "new"], "중복 제거");
        assert_eq!(ids(b.pick("a").unwrap()).len(), 2);
        assert!(b.pick("3").is_err());
        assert!(b.pick("0").is_err());
        assert!(b.pick("x").is_err());
        assert_eq!(b.pick("  "), Err(String::new()));
        assert!(Board::default().pick("a").is_err());
    }

    #[test]
    fn money_format() {
        assert_eq!(money(1234567.0, false, false), "₩1,234,567");
        assert_eq!(money(-12345.0, false, true), "-₩12,345");
        assert_eq!(money(12.5, true, true), "+$12.50");
        assert_eq!(money(1234.567, true, false), "$1,234.57");
        assert_eq!(money(0.0, true, true), "$0.00");
        assert_eq!(money(-0.001, true, true), "$0.00");
    }

    #[test]
    fn render_shows_balance_holdings_orders_and_events() {
        let mut b = Board {
            account: 3,
            cash_krw: Some("1500000".into()),
            cash_usd: Some("250.5".into()),
            holdings: json!({
                "totalPurchaseAmount": {"krw": "1000000", "usd": "1000"},
                "marketValue": {"amount": {"krw": "1100000", "usd": "950"}},
                "profitLoss": {"amount": {"krw": "100000", "usd": "-50"}},
                "items": [{"symbol": "005930", "name": "삼성전자", "currency": "KRW", "quantity": "10",
                    "averagePurchasePrice": "100000", "lastPrice": "110000",
                    "marketValue": {"amount": "1100000"}, "profitLoss": {"amount": "100000", "rate": "0.1"}}]
            }),
            ..Default::default()
        };
        b.apply(&ev("PARTIAL_FILL", order("o1", "AAPL", "PARTIAL_FILLED", "4", "2026-12-18T10:00:00")), "10:00:01");
        let s = render(&b, false, true);
        for want in [
            "₩1,500,000",
            "$250.50",
            "₩1,100,000",
            "$950.00",
            "+₩100,000 (+10.00%)",
            "-$50.00 (-5.00%)",
            "삼성전자",
            "미체결 주문 1",
            "부분체결",
            "4/10주",
            "평균 189.9",
            "취소: 번호 입력",
        ] {
            assert!(s.contains(want), "{want} 없음:\n{s}");
        }
        assert!(!render(&b, false, false).contains("취소: 번호 입력"), "조회 전용이면 키 안내 없음");
        b.pending_cancel = vec![b.open["o1"].clone()];
        assert!(render(&b, false, true).contains("1건을 취소할까요?"));
    }
}

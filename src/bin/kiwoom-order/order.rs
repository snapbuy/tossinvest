//! 매수·매도·취소: 인자 검증, 확인 화면, 전송
//!
//! TR: 국내 `/api/dostk/ordr` `kt10000` 매수 · `kt10001` 매도 · `kt10003` 취소,
//!     미국 `/api/us/ordr` `ust20000` 매수 · `ust20001` 매도 · `ust20003` 취소.
//!
//! 주문은 한 번만 보낸다. 서버가 거절했다고 답한 경우([`Rejected`])만 실패로 단정하고, 그 밖의 오류
//! (타임아웃, 끊김, 5xx, 알 수 없는 응답)는 접수됐을 수 있다고 안내한다.

use std::io::{IsTerminal, Write};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use toss_ticker::book_box::fmt_qty;
use toss_ticker::kiwoom::{
    is_kr_code, is_no_symbol, split_us, us_snapshot_found, Rejected, TokenManager, US_EXCHANGES,
};

use crate::api::{kr_cash, kr_code, kr_holdings, kr_open, money, num, query, text, us_cash, us_holdings, us_open};

const KR_ORDR: &str = "/api/dostk/ordr";
const US_ORDR: &str = "/api/us/ordr";
/// 지정가가 현재가와 이보다 더 차이나면 확인 화면에 경고
const MAX_GAP: f64 = 0.10;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    fn ko(self) -> &'static str {
        match self {
            Side::Buy => "매수",
            Side::Sell => "매도",
        }
    }

    fn color(self) -> &'static str {
        match self {
            Side::Buy => "\x1b[31m",
            Side::Sell => "\x1b[34m",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Qty {
    Shares(u64),
    /// 매도가능수량 전부
    All,
}

#[derive(Debug, Clone)]
pub struct Req {
    pub side: Side,
    /// 국내 6자리 코드 또는 미국 티커 (`NY:IBM`처럼 거래소를 붙일 수 있음)
    pub symbol: String,
    pub qty: Qty,
    /// None이면 시장가
    pub price: Option<String>,
    /// 국내 거래소 (KRX·NXT·SOR)
    pub exchange: String,
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
pub struct CancelReq {
    pub ord_no: String,
    pub symbol: Option<String>,
    pub dry_run: bool,
}

// ───────────────────────── 인자 ─────────────────────────

fn check_symbol(s: &str) -> Result<String> {
    let s = s.trim().to_uppercase();
    if s.contains('_') || (!is_kr_code(&s) && split_us(&s).is_none()) {
        bail!("종목은 국내 6자리 코드(005930) 또는 미국 티커(NVDA, NY:IBM)입니다: {s}");
    }
    Ok(s)
}

fn check_price(p: &str, kr: bool) -> Result<String> {
    let mut parts = p.split('.');
    let digits = |x: Option<&str>| x.is_some_and(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit()));
    let ok = digits(parts.next()) && (!p.contains('.') || digits(parts.next())) && parts.next().is_none();
    if !ok || p.len() > 12 || p.parse::<f64>().unwrap_or(0.0) <= 0.0 {
        bail!("가격은 0보다 큰 숫자여야 합니다: {p}");
    }
    if kr && p.contains('.') {
        bail!("국내 주식 가격은 원 단위 정수여야 합니다: {p}");
    }
    Ok(p.to_string())
}

pub fn parse(side: Side, args: &[String]) -> Result<Req> {
    let (mut pos, mut price, mut exchange, mut dry_run) = (Vec::new(), None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| anyhow!("{a} 값이 필요합니다"));
        match a.as_str() {
            "-p" | "--price" => price = Some(val()?),
            "--exchange" => exchange = Some(val()?.to_uppercase()),
            "--dry-run" => dry_run = true,
            f if f.starts_with('-') => bail!("알 수 없는 옵션 또는 값: {f}"),
            p => pos.push(p),
        }
    }
    let [symbol, qty] = pos[..] else {
        bail!(
            "종목과 수량이 필요합니다: kiwoom-order {} <종목> <수량> [-p 가격]",
            match side {
                Side::Buy => "buy",
                Side::Sell => "sell",
            }
        );
    };
    let symbol = check_symbol(symbol)?;
    let kr = is_kr_code(&symbol);
    let qty = match qty {
        q if q.eq_ignore_ascii_case("all") && side == Side::Sell => Qty::All,
        q if q.eq_ignore_ascii_case("all") => bail!("all은 매도에만 쓸 수 있습니다. 매수는 수량을 지정하세요"),
        q => match q.parse::<u64>() {
            Ok(n) if n > 0 && q.bytes().all(|b| b.is_ascii_digit()) => Qty::Shares(n),
            _ => bail!("수량은 1 이상의 정수여야 합니다 (소수점 주문은 지원하지 않음): {q}"),
        },
    };
    let price = price.map(|p| check_price(&p, kr)).transpose()?;
    match &exchange {
        Some(_) if !kr => bail!("--exchange는 국내 주식 전용입니다 (미국은 NY:IBM처럼 종목 앞에 붙이세요)"),
        Some(x) if !["KRX", "NXT", "SOR"].contains(&x.as_str()) => bail!("--exchange는 KRX, NXT, SOR 중 하나: {x}"),
        _ => {}
    }
    Ok(Req { side, symbol, qty, price, exchange: exchange.unwrap_or_else(|| "KRX".into()), dry_run })
}

pub fn parse_cancel(args: &[String]) -> Result<CancelReq> {
    let (mut pos, mut dry_run) = (Vec::new(), false);
    for a in args {
        match a.as_str() {
            "--dry-run" => dry_run = true,
            f if f.starts_with('-') => bail!("알 수 없는 옵션: {f}"),
            p => pos.push(p),
        }
    }
    let (no, symbol) = match pos[..] {
        [no] => (no, None),
        [no, s] => (no, Some(check_symbol(s)?)),
        _ => bail!("취소할 주문번호가 필요합니다: kiwoom-order cancel <주문번호> [종목]"),
    };
    if no.is_empty() || no.len() > 9 || !no.bytes().all(|b| b.is_ascii_digit()) {
        bail!("주문번호는 숫자입니다 (status로 확인): {no}");
    }
    Ok(CancelReq { ord_no: no.to_string(), symbol, dry_run })
}

// ───────────────────────── 요청 본문 ─────────────────────────

/// 보낼 주문 요청 하나
#[derive(Debug, Clone, PartialEq)]
struct Call {
    api_id: &'static str,
    path: &'static str,
    body: Value,
}

/// `us`는 (거래소, 티커)
fn order_call(r: &Req, us: Option<(&str, &str)>, qty: u64) -> Call {
    let price = r.price.as_deref().unwrap_or("");
    let market = r.price.is_none();
    match us {
        None => Call {
            api_id: if r.side == Side::Buy { "kt10000" } else { "kt10001" },
            path: KR_ORDR,
            body: json!({
                "dmst_stex_tp": r.exchange, "stk_cd": r.symbol, "ord_qty": qty.to_string(), "ord_uv": price,
                "trde_tp": if market { "3" } else { "0" }, "cond_uv": "",
            }),
        },
        Some((x, sym)) => {
            let mut body = json!({
                "stex_tp": x, "stk_cd": sym, "ord_qty": qty.to_string(), "ord_uv": price,
                "trde_tp": if market { "03" } else { "00" },
            });
            if r.side == Side::Sell {
                body["stop_pric"] = json!("");
            }
            Call { api_id: if r.side == Side::Buy { "ust20000" } else { "ust20001" }, path: US_ORDR, body }
        }
    }
}

/// 국내 미체결 한 줄 → 잔량 전부 취소 요청
fn kr_cancel_call(o: &Value) -> Call {
    let exchange = match (text(o, "sor_yn"), text(o, "stex_tp")) {
        ("Y", _) => "SOR",
        (_, "1") => "KRX",
        (_, "2") => "NXT",
        _ => "SOR",
    };
    Call {
        api_id: "kt10003",
        path: KR_ORDR,
        body: json!({"dmst_stex_tp": exchange, "orig_ord_no": text(o, "ord_no"),
            "stk_cd": kr_code(text(o, "stk_cd")), "cncl_qty": "0"}),
    }
}

fn us_cancel_call(o: &Value, exchange: &str) -> Call {
    Call {
        api_id: "ust20003",
        path: US_ORDR,
        body: json!({"orig_ord_no": text(o, "ord_no"), "stex_tp": exchange, "stk_cd": text(o, "stk_cd")}),
    }
}

// ───────────────────────── 전송 ─────────────────────────

/// 주문을 한 번 보내고 새 주문번호를 돌려준다. 다시 보내지 않는다
/// (토큰 무효 8005만 예외: 인증에서 막혀 주문이 처리되지 않은 경우라 [`TokenManager`]가 한 번 더 보냄)
async fn send(t: &TokenManager, call: &Call) -> Result<String> {
    // 토큰 갱신이 필요하면 먼저. 여기서 실패하면 주문은 나가지 않은 것
    t.get().await.context("주문을 보내지 않았습니다")?;
    let unknown = "주문 결과를 확인하지 못했습니다. 접수됐을 수 있으니 다시 보내기 전에 `kiwoom-order status`와 \
                   키움 앱에서 먼저 확인하세요";
    match t.request(call.api_id, call.path, &call.body).await {
        Ok(v) => match text(&v, "ord_no") {
            "" => bail!("{unknown} (응답에 주문번호 없음: {})", text(&v, "return_msg")),
            no => Ok(no.to_string()),
        },
        // 1999: 서버의 예기치 못한 오류라 처리 여부를 알 수 없음
        Err(e) if e.downcast_ref::<Rejected>().is_some_and(|r| !r.msg.contains("1999")) => {
            Err(e.context("키움이 주문을 거절했습니다"))
        }
        Err(e) => Err(e.context(unknown)),
    }
}

pub fn require_terminal() -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("표준입력이 터미널이 아니라 확인을 받을 수 없어 중단합니다. 터미널에서 직접 실행하세요.");
    }
    Ok(())
}

fn confirm(prompt: &str) -> Result<bool> {
    require_terminal()?;
    print!("\n{prompt} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"))
}

fn print_dry_run(c: &Call) -> Result<()> {
    println!(
        "\n[dry-run] 전송하지 않음. 보낼 요청:\nPOST {} (api-id {})\n{}",
        c.path,
        c.api_id,
        serde_json::to_string_pretty(&c.body)?
    );
    Ok(())
}

// ───────────────────────── 주문 ─────────────────────────

struct Quote {
    name: String,
    last: Option<f64>,
    /// 미국: (거래소, 티커)
    us: Option<(String, String)>,
}

/// 종목을 확인하고 이름·현재가를 받는다. 미국은 상장 거래소도 찾는다.
/// 확실하지 않은 채로 주문하지 않도록, 조회에 실패하면 멈춘다
async fn quote(t: &TokenManager, symbol: &str) -> Result<Quote> {
    let last = |v: &Value| num(&v["cur_prc"]).map(f64::abs).filter(|p| *p > 0.0);
    if is_kr_code(symbol) {
        let v = query(t, "ka10001", "/api/dostk/stkinfo", json!({"stk_cd": symbol}), "").await?;
        let name = text(&v, "stk_nm").to_string();
        if name.is_empty() {
            bail!("종목을 찾지 못했습니다: {symbol}");
        }
        return Ok(Quote { name, last: last(&v), us: None });
    }
    let (fixed, sym) = split_us(symbol).ok_or_else(|| anyhow!("종목 형식 오류: {symbol}"))?;
    for x in fixed.map_or(US_EXCHANGES.to_vec(), |x| vec![x]) {
        match query(t, "usa20101", "/api/us/mrkcond", json!({"stex_tp": x, "stk_cd": sym}), "").await {
            Ok(v) if us_snapshot_found(&v) => {
                return Ok(Quote {
                    name: text(&v, "stk_nm").to_string(),
                    last: last(&v),
                    us: Some((x.to_string(), sym.to_string())),
                })
            }
            Ok(_) => {}
            Err(e) if is_no_symbol(&format!("{e:#}")) => {}
            Err(e) => return Err(e.context(format!("{sym} 거래소({x}) 확인 실패"))),
        }
    }
    bail!("미국 종목을 찾지 못했습니다: {symbol}")
}

/// 매도가능수량. 신용 보유분은 현금 매도 주문으로 팔 수 없어 뺀다. 보유하지 않으면 0
fn sellable(holdings: &Value, us: bool, symbol: &str) -> f64 {
    let (list, col) = if us { ("result_list", "sell_alowq") } else { ("acnt_evlt_remn_indv_tot", "trde_able_qty") };
    holdings[list]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| if us { text(r, "stk_cd") == symbol } else { kr_code(text(r, "stk_cd")) == symbol })
        .filter(|r| us || matches!(text(r, "crd_tp"), "" | "00"))
        .filter_map(|r| num(&r[col]))
        .sum()
}

fn buying_power(v: &Value, us: bool) -> Option<f64> {
    if !us {
        return num(&v["ord_alow_amt"]);
    }
    let usd = v["result_list"].as_array()?.iter().find(|r| text(r, "crnc_code") == "USD")?;
    num(&usd["fc_ord_alowa"])
}

/// 확인 화면 경고. `limit_of_side`는 매수면 주문가능금액, 매도면 매도가능수량 (조회 실패면 None)
fn warnings(
    side: Side,
    qty: u64,
    limit: Option<f64>,
    last: Option<f64>,
    est: Option<f64>,
    available: Option<f64>,
) -> Vec<String> {
    let mut w = Vec::new();
    match (limit, last) {
        (Some(p), Some(l)) => {
            let gap = p / l - 1.0;
            if gap.abs() > MAX_GAP {
                let how = if (side == Side::Buy) == (gap > 0.0) {
                    "바로 체결될 수 있습니다"
                } else {
                    "체결되지 않을 수 있습니다"
                };
                w.push(format!("지정가가 현재가와 {:+.1}% 차이납니다. {how} (가격 오입력 아닌지 확인)", gap * 100.0));
            }
        }
        (_, None) => w.push("현재가를 받지 못해 가격과 예상금액을 확인할 수 없습니다".into()),
        _ => {}
    }
    match (side, available) {
        (Side::Buy, None) => w.push("주문가능금액을 조회하지 못했습니다".into()),
        (Side::Sell, None) => w.push("매도가능수량을 조회하지 못했습니다".into()),
        (Side::Buy, Some(c)) if est.is_some_and(|e| e > c) => w.push("예상금액이 주문가능금액보다 큽니다".into()),
        (Side::Sell, Some(h)) if qty as f64 > h => {
            w.push(format!("매도가능수량({}주)보다 많이 팔려고 합니다", fmt_qty(h)))
        }
        _ => {}
    }
    w
}

pub async fn order(t: &TokenManager, r: &Req) -> Result<()> {
    let q = quote(t, &r.symbol).await?;
    let us = q.us.as_ref().map(|(x, s)| (x.as_str(), s.as_str()));
    let usd = us.is_some();
    let symbol = us.map_or(r.symbol.as_str(), |(_, s)| s);

    let available = match (r.side, usd) {
        (Side::Buy, false) => kr_cash(t).await.map(|v| buying_power(&v, false)),
        (Side::Buy, true) => us_cash(t).await.map(|v| buying_power(&v, true)),
        (Side::Sell, false) => kr_holdings(t).await.map(|v| Some(sellable(&v, false, symbol))),
        (Side::Sell, true) => us_holdings(t).await.map(|v| Some(sellable(&v, true, symbol))),
    };
    let qty = match r.qty {
        Qty::Shares(n) => n,
        Qty::All => {
            let held = available.as_ref().map_err(|e| anyhow!("매도가능수량 조회 실패: {e:#}"))?.unwrap_or(0.0);
            if held < 1.0 {
                bail!("{} {symbol}: 매도가능수량이 없습니다", q.name);
            }
            held as u64
        }
    };
    let available = available.ok().flatten();
    let limit = r.price.as_deref().and_then(|p| p.parse::<f64>().ok());
    let est = limit.or(q.last).map(|p| p * qty as f64);

    let (c, ko, rst) = (r.side.color(), r.side.ko(), "\x1b[0m");
    println!("\n{c}━━━━━━━━ 키움 실계좌 {ko} 주문 확인 ━━━━━━━━{rst}");
    println!("  종목      {symbol} {} ({})", q.name, us.map_or(r.exchange.as_str(), |(x, _)| x));
    let how = limit.map_or("시장가".into(), |p| format!("지정가 {}", money_exact(r.price.as_deref(), p, usd)));
    println!("  주문      {c}{ko}{rst} {how} × {}주", fmt_qty(qty as f64));
    println!("  현재가    {}", money(q.last, usd));
    println!("  예상금액  {}{}", money(est, usd), if limit.is_none() { " (시장가라 달라질 수 있음)" } else { "" });
    match r.side {
        Side::Buy => println!("  주문가능  {}", money(available, usd)),
        Side::Sell => println!("  매도가능  {}", available.map_or("-".into(), |h| format!("{}주", fmt_qty(h)))),
    }
    for w in warnings(r.side, qty, limit, q.last, est, available) {
        println!("  \x1b[33m주의: {w}{rst}");
    }

    let call = order_call(r, us, qty);
    if r.dry_run {
        return print_dry_run(&call);
    }
    if !confirm(&format!("실계좌로 {ko} 주문을 전송할까요?"))? {
        println!("취소했습니다. 주문을 보내지 않았습니다.");
        return Ok(());
    }
    let no = send(t, &call).await?;
    println!("\n주문 접수됨: 주문번호 {no}");
    println!("미체결·잔고는 `kiwoom-order status`, 취소는 `kiwoom-order cancel {no}`");
    Ok(())
}

/// 확인 화면의 지정가: 반올림하지 않고 입력한 자릿수 그대로 (미국 1달러 미만은 소수 넷째 자리까지 씀)
fn money_exact(input: Option<&str>, p: f64, usd: bool) -> String {
    match input {
        Some(s) if usd => format!("${s}"),
        _ => money(Some(p), usd),
    }
}

// ───────────────────────── 취소 ─────────────────────────

fn same_no(a: &str, b: &str) -> bool {
    a.trim_start_matches('0') == b.trim_start_matches('0')
}

/// 미체결 목록에서 주문번호(와 종목)가 맞고 잔량이 남은 줄
fn find_open<'a>(v: &'a Value, us: bool, r: &CancelReq) -> Vec<&'a Value> {
    let (list, left) = if us { ("result_list", "ord_remnq") } else { ("oso", "oso_qty") };
    let want = r.symbol.as_deref().map(|s| split_us(s).map_or(s, |(_, sym)| sym));
    v[list]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|o| same_no(text(o, "ord_no"), &r.ord_no) && num(&o[left]) != Some(0.0))
        .filter(|o| want.is_none_or(|w| kr_code(text(o, "stk_cd")) == w))
        .collect()
}

pub async fn cancel(t: &TokenManager, r: &CancelReq) -> Result<()> {
    // 종목을 적었으면 그 시장만 조회
    let kr_wanted = r.symbol.as_deref().map(is_kr_code);
    let empty = || Ok(Value::Null);
    let kr = if kr_wanted != Some(false) { kr_open(t).await } else { empty() };
    let us = if kr_wanted != Some(true) { us_open(t).await } else { empty() };
    let kr_hits = kr.as_ref().map(|v| find_open(v, false, r)).unwrap_or_default();
    let us_hits = us.as_ref().map(|v| find_open(v, true, r)).unwrap_or_default();

    let (o, is_us) = match (&kr_hits[..], &us_hits[..]) {
        ([o], []) => (*o, false),
        ([], [o]) => (*o, true),
        ([], []) => {
            let failed: Vec<String> = [("국내", &kr), ("미국", &us)]
                .iter()
                .filter_map(|(m, r)| r.as_ref().err().map(|e| format!("{m} 미체결 조회 실패: {e:#}")))
                .collect();
            bail!("미체결 주문에서 {}번을 찾지 못했습니다. {}", r.ord_no, failed.join(" / "));
        }
        _ => bail!("{}번 미체결 주문이 여러 건입니다. 종목을 붙여 주세요: cancel {} <종목>", r.ord_no, r.ord_no),
    };
    let (name, side, price, left) = if is_us {
        ("frgn_stk_nm", "slby_tp_nm", "ord_uv", "ord_remnq")
    } else {
        ("stk_nm", "io_tp_nm", "ord_pric", "oso_qty")
    };
    let call = if is_us {
        let sym = r.symbol.as_deref().filter(|s| s.contains(':')).unwrap_or(text(o, "stk_cd"));
        let (x, _) = quote(t, sym).await?.us.ok_or_else(|| anyhow!("거래소를 찾지 못했습니다: {sym}"))?;
        us_cancel_call(o, &x)
    } else {
        kr_cancel_call(o)
    };

    println!("\n━━━━━━━━ 키움 실계좌 주문 취소 확인 ━━━━━━━━");
    println!("  주문번호  {}", text(o, "ord_no"));
    println!("  종목      {} {}", kr_code(text(o, "stk_cd")), text(o, name));
    let price = num(&o[price]).filter(|p| *p != 0.0).map_or("시장가".into(), |p| money(Some(p.abs()), is_us));
    println!("  주문      {} {price}", text(o, side).trim_start_matches(['+', '-']));
    println!("  취소수량  남은 {}주 전부", num(&o[left]).map_or("-".into(), fmt_qty));
    if r.dry_run {
        return print_dry_run(&call);
    }
    if !confirm("이 주문을 취소할까요?")? {
        println!("그대로 두었습니다.");
        return Ok(());
    }
    let no = send(t, &call).await?;
    println!("\n취소 요청 접수됨 (새 주문번호 {no}). `kiwoom-order status`로 확인하세요.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use toss_ticker::kiwoom::Config;

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn req(side: Side, s: &str) -> Req {
        parse(side, &v(s)).unwrap()
    }

    #[test]
    fn bodies_match_kiwoom_spec() {
        let c = order_call(&req(Side::Buy, "005930 10 -p 70000"), None, 10);
        assert_eq!((c.api_id, c.path), ("kt10000", "/api/dostk/ordr"));
        assert_eq!(
            c.body,
            json!({"dmst_stex_tp": "KRX", "stk_cd": "005930", "ord_qty": "10", "ord_uv": "70000", "trde_tp": "0", "cond_uv": ""})
        );
        let c = order_call(&req(Side::Sell, "005930 1 --exchange sor"), None, 1);
        assert_eq!((c.api_id, &c.body["trde_tp"], &c.body["ord_uv"]), ("kt10001", &json!("3"), &json!("")));
        assert_eq!(c.body["dmst_stex_tp"], "SOR");

        let c = order_call(&req(Side::Buy, "nvda 10 -p 213.04"), Some(("ND", "NVDA")), 10);
        assert_eq!((c.api_id, c.path), ("ust20000", "/api/us/ordr"));
        assert_eq!(
            c.body,
            json!({"stex_tp": "ND", "stk_cd": "NVDA", "ord_qty": "10", "ord_uv": "213.04", "trde_tp": "00"})
        );
        let c = order_call(&req(Side::Sell, "NY:IBM all"), Some(("NY", "IBM")), 3);
        assert_eq!(c.api_id, "ust20001");
        assert_eq!(
            c.body,
            json!({"stex_tp": "NY", "stk_cd": "IBM", "ord_qty": "3", "ord_uv": "", "stop_pric": "", "trde_tp": "03"})
        );
    }

    #[test]
    fn bad_input_is_rejected() {
        for bad in [
            "005930",
            "005930 0",
            "005930 1.5",
            "005930 +5",
            "005930 -5",
            "005930 all",
            "005930 1 2",
            "005930 1 -p 70000.5",
            "005930 1 -p 0",
            "005930 1 -p 7e4",
            "NVDA 1 -p 1.2.3",
            "NVDA 1 -p .5",
            "NVDA 1 --exchange NXT",
            "005930 1 --exchange XX",
            "005930_NX 1",
            "005930 1 -p",
            "005930 1 --yes",
        ] {
            assert!(parse(Side::Buy, &v(bad)).is_err(), "{bad}");
        }
        assert_eq!(req(Side::Sell, "005930 ALL").qty, Qty::All);
        assert!(parse_cancel(&v("12a")).is_err() && parse_cancel(&[]).is_err());
    }

    #[test]
    fn warns_on_price_gap_and_limits() {
        let w = |side, limit, avail| warnings(side, 10, limit, Some(100.0), limit.map(|p| p * 10.0), avail).join("\n");
        assert_eq!(w(Side::Buy, Some(105.0), Some(5000.0)), "");
        assert!(w(Side::Buy, Some(150.0), Some(5000.0)).contains("+50.0% 차이납니다. 바로 체결"));
        assert!(w(Side::Sell, Some(150.0), Some(10.0)).contains("체결되지 않을"));
        assert!(w(Side::Buy, Some(100.0), Some(999.0)).contains("주문가능금액보다"));
        assert!(w(Side::Sell, None, Some(9.0)).contains("매도가능수량(9주)보다"));
        assert!(w(Side::Buy, Some(100.0), None).contains("조회하지 못했습니다"));
    }

    #[test]
    fn sellable_only_counts_that_symbol_and_cash_shares() {
        let h = json!({"acnt_evlt_remn_indv_tot": [
            {"stk_cd": "A000660", "trde_able_qty": "000000000000099", "crd_tp": "00"},
            {"stk_cd": "A005930", "trde_able_qty": "000000000000003", "crd_tp": "00"},
            {"stk_cd": "A005930", "trde_able_qty": "000000000000008", "crd_tp": "03"}
        ]});
        assert_eq!(sellable(&h, false, "005930"), 3.0);
        assert_eq!(sellable(&h, false, "035720"), 0.0);
    }

    #[test]
    fn cancel_finds_the_right_order() {
        let kr = json!({"oso": [
            {"ord_no": "0000069", "stk_cd": "005930", "oso_qty": "2", "stex_tp": "2", "sor_yn": "N"},
            {"ord_no": "0000070", "stk_cd": "005930", "oso_qty": "0"}
        ]});
        let r = |s: &str| parse_cancel(&v(s)).unwrap();
        assert_eq!(find_open(&kr, false, &r("69")).len(), 1);
        assert_eq!(find_open(&kr, false, &r("0000069 005930")).len(), 1);
        assert!(find_open(&kr, false, &r("69 000660")).is_empty(), "종목이 다르면 취소하지 않음");
        assert!(find_open(&kr, false, &r("70")).is_empty(), "잔량 없음");
        assert_eq!(
            kr_cancel_call(&kr["oso"][0]).body,
            json!({"dmst_stex_tp": "NXT", "orig_ord_no": "0000069", "stk_cd": "005930", "cncl_qty": "0"})
        );
    }

    /// 가짜 키움 서버. 토큰은 내주고, 주문 요청에는 `reply`(상태줄, 본문)를 준다. None이면 답 없이 끊는다
    async fn fake(reply: Option<(&'static str, &'static str)>) -> (TokenManager, Arc<Mutex<Vec<String>>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = Vec::new();
                loop {
                    let mut b = [0u8; 4096];
                    let n = s.read(&mut b).await.unwrap_or(0);
                    buf.extend_from_slice(&b[..n]);
                    let t = String::from_utf8_lossy(&buf).to_lowercase();
                    let done = t.split_once("\r\n\r\n").is_some_and(|(h, body)| {
                        let len = h.lines().find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok());
                        body.len() >= len.unwrap_or(0)
                    });
                    if n == 0 || done {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let (status, body) = if text.starts_with("POST /oauth2/token") {
                    ("200 OK", r#"{"return_code":0,"token":"tok","expires_dt":"20991231235959"}"#)
                } else {
                    log.lock().unwrap().push(text);
                    match reply {
                        Some(r) => r,
                        None => continue,
                    }
                };
                let out = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
            }
        });
        let cfg = Config { app_key: "k".into(), secret_key: "s".into(), mock: false, detect_server: false };
        (TokenManager::with_base(cfg, &base), seen)
    }

    async fn send_to(reply: Option<(&'static str, &'static str)>) -> (Result<String>, Vec<String>) {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let (t, seen) = fake(reply).await;
        let r = send(&t, &order_call(&req(Side::Buy, "005930 1 -p 70000"), None, 1)).await;
        let seen = seen.lock().unwrap().clone();
        (r, seen)
    }

    #[tokio::test]
    async fn accepted_order_returns_number() {
        let (r, seen) = send_to(Some(("200 OK", r#"{"ord_no":"0000138","return_code":0}"#))).await;
        assert_eq!(r.unwrap(), "0000138");
        assert_eq!(seen.len(), 1);
        let s = seen[0].to_lowercase();
        assert!(s.starts_with("post /api/dostk/ordr") && s.contains("api-id: kt10000"), "{s}");
        assert!(s.contains("authorization: bearer tok") && s.contains(r#""ord_uv":"70000""#), "{s}");
    }

    #[tokio::test]
    async fn rejection_and_unknown_result_are_told_apart() {
        let (r, seen) = send_to(Some(("200 OK", r#"{"return_code":20,"return_msg":"증거금 부족"}"#))).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("거절했습니다") && e.contains("증거금 부족") && !e.contains("접수됐을 수"), "{e}");
        assert_eq!(seen.len(), 1);

        // 응답 없이 끊김, 5xx, 주문번호 없는 응답: 접수됐을 수 있고, 다시 보내지 않는다
        for reply in [
            None,
            Some(("502 Bad Gateway", "oops")),
            Some(("500 Internal Server Error", r#"{"return_code":1,"return_msg":"x"}"#)),
            Some(("200 OK", r#"{"return_code":1,"return_msg":"[1999:예기치 못한 에러]"}"#)),
            Some(("200 OK", "{}")),
        ] {
            let (r, seen) = send_to(reply).await;
            let e = format!("{:#}", r.unwrap_err());
            assert!(e.contains("접수됐을 수") && !e.contains("거절했습니다"), "{reply:?}: {e}");
            assert_eq!(seen.len(), 1, "{reply:?}: 한 번만 보내야 함");
        }
    }
}

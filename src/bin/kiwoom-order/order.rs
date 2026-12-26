//! 매수·매도·취소: 인자 검증, 확인 화면, 전송
//!
//! TR: 국내 `/api/dostk/ordr` `kt10000` 매수 · `kt10001` 매도 · `kt10003` 취소,
//!     미국 `/api/us/ordr` `ust20000` 매수 · `ust20001` 매도 · `ust20003` 취소.
//!
//! 전송은 [`send`] 하나로 모으고 공통 안전 규칙(`tossinvest_core::order_safety`)을 따른다. 서버가 거절했다고 답한
//! 경우([`Rejected`])만 실패로 단정하고, 그 밖의 오류(타임아웃, 끊김, 5xx, 알 수 없는 응답)는 불명으로 기록한다.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use tossinvest_brokers::kiwoom::{is_kr_code, split_us, Rejected, TokenManager};
use tossinvest_brokers::kiwoom_rest::quote;
use tossinvest_core::http::ApiError;
use tossinvest_core::order_safety::{
    confirm, from_status, from_transport, submit, warnings, Action, Intent, Journal, Outcome, PreCheck,
};
use tossinvest_tui::book_box::fmt_qty;

use crate::api::{kr_cash, kr_code, kr_holdings, kr_open, money, num, text, us_cash, us_holdings, us_open};

const KR_ORDR: &str = "/api/dostk/ordr";
const US_ORDR: &str = "/api/us/ordr";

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

    pub fn action(self) -> Action {
        match self {
            Side::Buy => Action::Buy,
            Side::Sell => Action::Sell,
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

pub fn check_symbol(s: &str) -> Result<String> {
    let s = s.trim().to_uppercase();
    if s.contains('_') || (!is_kr_code(&s) && split_us(&s).is_none()) {
        bail!("종목은 국내 6자리 코드(005930) 또는 미국 티커(NVDA, NY:IBM)입니다: {s}");
    }
    Ok(s)
}

/// `--exchange` 값 (없으면 KRX)
pub fn check_exchange(x: Option<String>, kr: bool) -> Result<String> {
    match x {
        Some(_) if !kr => bail!("--exchange는 국내 주식 전용입니다 (미국은 NY:IBM처럼 종목 앞에 붙이세요)"),
        Some(x) if !["KRX", "NXT", "SOR"].contains(&x.as_str()) => bail!("--exchange는 KRX, NXT, SOR 중 하나: {x}"),
        x => Ok(x.unwrap_or_else(|| "KRX".into())),
    }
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
    let exchange = check_exchange(exchange, kr)?;
    Ok(Req { side, symbol, qty, price, exchange, dry_run })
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
pub struct Call {
    api_id: &'static str,
    path: &'static str,
    body: Value,
}

/// `us`는 (거래소, 티커)
pub fn order_call(r: &Req, us: Option<(&str, &str)>, qty: u64) -> Call {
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

/// 주문을 기록하고 한 번 보낸 뒤 새 주문번호를 돌려준다. 다시 보내지 않는다
/// (토큰 무효 8005만 예외: 인증에서 막혀 주문이 처리되지 않은 경우라 [`TokenManager`]가 한 번 더 보냄)
pub async fn send(
    t: &TokenManager,
    j: &Journal,
    action: Action,
    symbol: &str,
    summary: String,
    call: &Call,
) -> Result<String> {
    let intent = Intent { action, symbol: symbol.to_string(), account: None, summary, body: call.body.clone() };
    submit(j, &intent, deliver(t, call)).await
}

async fn deliver(t: &TokenManager, call: &Call) -> Outcome {
    // 토큰 갱신이 필요하면 먼저. 여기서 실패하면 주문은 나가지 않은 것
    if let Err(e) = t.get().await {
        return Outcome::NotSent(e);
    }
    match t.request(call.api_id, call.path, &call.body).await {
        Ok(v) => match text(&v, "ord_no") {
            "" => Outcome::Unknown(anyhow!("응답에 주문번호 없음: {}", text(&v, "return_msg"))),
            no => Outcome::Accepted(no.to_string()),
        },
        Err(e) => match (e.downcast_ref::<Rejected>().map(|r| r.msg.contains("1999")), e.downcast_ref::<ApiError>()) {
            // 1999: 서버의 예기치 못한 오류라 처리 여부를 알 수 없음
            (Some(true), _) => Outcome::Unknown(e),
            (Some(false), _) => Outcome::Rejected(e),
            (None, Some(a)) => from_status(a.status, "", e),
            (None, None) => from_transport(e),
        },
    }
}

pub fn print_dry_run(c: &Call) -> Result<()> {
    println!(
        "\n[dry-run] 전송하지 않음. 보낼 요청:\nPOST {} (api-id {})\n{}",
        c.path,
        c.api_id,
        serde_json::to_string_pretty(&c.body)?
    );
    Ok(())
}

// ───────────────────────── 주문 ─────────────────────────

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

pub async fn order(t: &TokenManager, j: &Journal, r: &Req) -> Result<()> {
    let q = quote(t, &r.symbol).await?;
    let us = q.us.as_ref().map(|(x, s)| (x.as_str(), s.as_str()));
    let usd = us.is_some();
    let symbol = us.map_or(r.symbol.as_str(), |(_, s)| s);
    let action = r.side.action();
    if !r.dry_run {
        j.check(None, symbol, &[action])?;
    }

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
    let check =
        PreCheck { action, limit, last: q.last, est, cash: available, qty: Some(qty as f64), sellable: available };
    for w in warnings(&check) {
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
    let no = send(t, j, action, symbol, format!("{how} × {qty}주"), &call).await?;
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

pub fn same_no(a: &str, b: &str) -> bool {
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

pub async fn cancel(t: &TokenManager, j: &Journal, r: &CancelReq) -> Result<()> {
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
    let summary = format!("주문 {}", text(o, "ord_no"));
    let no = send(t, j, Action::Cancel, kr_code(text(o, "stk_cd")), summary, &call).await?;
    println!("\n취소 요청 접수됨 (새 주문번호 {no}). `kiwoom-order status`로 확인하세요.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tossinvest_brokers::kiwoom::Config;

    use crate::{
        mock_http::{MockServer, Reply},
        order_rules::{check_all, Cli, TempDir, TIMEOUT},
    };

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

    struct Kiwoom;

    impl Cli for Kiwoom {
        const BUY: &'static str = "kt10000";
        const SELL: &'static str = "kt10001";
        const CANCEL: &'static str = "kt10003";

        fn prepare(s: &MockServer) {
            s.on("POST /oauth2/token", [token()]);
        }

        fn accepted() -> (Reply, &'static str) {
            (Reply::json(200, json!({"ord_no": "0000138", "return_code": 0})), "0000138")
        }

        fn rejected() -> Reply {
            Reply::json(200, json!({"return_code": 20, "return_msg": "증거금 부족"}))
        }

        fn own_unclear() -> Vec<(&'static str, Reply)> {
            vec![
                ("return_code가 있는 500", Reply::json(500, json!({"return_code": 1, "return_msg": "x"}))),
                ("1999", Reply::json(200, json!({"return_code": 1, "return_msg": "[1999:예기치 못한 에러]"}))),
            ]
        }

        async fn send(base: &str, j: &Journal, action: Action, symbol: &str, qty: u64) -> Result<String> {
            let cfg = Config { app_key: "k".into(), secret_key: "s".into(), mock: false, detect_server: false };
            let t = TokenManager::with_base_timeout(cfg, base, TIMEOUT);
            let call = match action {
                Action::Cancel => kr_cancel_call(&json!({"ord_no": "0000138", "stk_cd": symbol, "stex_tp": "1"})),
                Action::Buy => order_call(&req(Side::Buy, &format!("{symbol} 1")), None, qty),
                Action::Sell => order_call(&req(Side::Sell, &format!("{symbol} 1")), None, qty),
            };
            send(&t, j, action, symbol, "테스트".into(), &call).await
        }
    }

    fn token() -> Reply {
        Reply::json(200, json!({"return_code": 0, "token": "tok", "expires_dt": "20991231235959"}))
    }

    #[tokio::test]
    async fn follows_the_shared_order_rules() {
        check_all::<Kiwoom>().await;
    }

    #[tokio::test]
    async fn invalid_token_is_the_only_automatic_resend() {
        let s = MockServer::start().await;
        let d = TempDir::new();
        let j = Journal::at(&d.0, "kiwoom-order", "status");
        s.on("POST /oauth2/token", [token()]);
        s.on("kt10000", [Reply::json(200, json!({"return_code": 8005, "return_msg": "Token"})), Kiwoom::accepted().0]);
        Kiwoom::send(&s.base, &j, Action::Buy, "005930", 1).await.unwrap();
        let sent = s.requests("kt10000");
        assert_eq!((sent.len(), sent[0].json()), (2, sent[1].json()));
        assert_eq!(sent[0].header("authorization"), "Bearer tok");
        assert_eq!(j.records().unwrap().len(), 1);
    }
}

//! 조건주문 (OTO 익절 매수, 보유분 익절, 조회·취소)
//!
//! 토스 서버가 가격을 감시하다가 조건이 맞으면 주문을 낸다 (POST /api/v1/conditional-orders).
//! 감시가는 절대 가격만 받으므로 수익률(%)은 여기서 계산해 호가 단위로 올림한다 ([`crate::price`]).

use anyhow::{anyhow, bail, Result};
use reqwest::Method;
use serde_json::{json, Value};
use tossinvest_core::order_safety::{warnings, Action, Intent, PreCheck};
use tossinvest_core::symbol::{is_kr, normalize_code};

use crate::{
    api::{client_order_id, Api, COND_PATH},
    cli::{check_id, confirm, decimal, expire_date, is_all, today_kst, Args, USAGE},
    price::{fmt_price, take_profit_price},
    sigma::{fee_pct, fetch_sigma, parse_tp, sigma_days, SigmaTp, TpSpec},
};

/// 인증 후 OTO 본문 확정: σ 익절이면 일봉으로 σ를 계산해 감시가를 채운다
pub async fn resolve_oto(api: &mut Api, a: &Args, client_order_id: &str) -> Result<(Value, String)> {
    let expire = expire_date(a.expire.as_deref(), today_kst())?;
    let sigma = match parse_tp(a.take_profit.as_deref().unwrap_or_default())? {
        TpSpec::Sigma(k) => {
            let symbol = normalize_code(a.positional.first().ok_or_else(|| anyhow!("종목이 필요합니다"))?);
            let fee = fee_pct(a.fee.as_deref(), is_kr(&symbol))?;
            let s = fetch_sigma(api, &symbol, k, fee, sigma_days(a)?).await?;
            println!("{}", s.detail(&symbol));
            Some(s)
        }
        TpSpec::Pct(_) => None,
    };
    build_oto(a, client_order_id, &expire, sigma.as_ref())
}

/// buy ... -p 가격 --take-profit R → OTO 조건주문 본문 (지정가 매수 체결 후 익절 매도 감시)
///
/// `--take-profit sigma`(σ 익절)이면 `sigma`에 계산된 σ를 넘긴다. σ 없이 부르면 입력 검증만 하는 용도로,
/// 익절가 자리에 "?"가 들어간 본문을 돌려준다 (인증 전 검증용, 그대로 보내지 않는다).
pub fn build_oto(a: &Args, client_order_id: &str, expire: &str, sigma: Option<&SigmaTp>) -> Result<(Value, String)> {
    let symbol = normalize_code(a.positional.first().ok_or_else(|| anyhow!("종목이 필요합니다\n\n{USAGE}"))?);
    let kr = is_kr(&symbol);
    let currency = if kr { "KRW" } else { "USD" };
    if a.amount.is_some() || a.tif.is_some() || a.market {
        bail!("--take-profit은 --amount·--tif·--market과 함께 쓸 수 없습니다 (지정가 수량 매수만)");
    }
    let qty = decimal(a.positional.get(1).ok_or_else(|| anyhow!("수량이 필요합니다\n\n{USAGE}"))?, "수량")?;
    if a.positional.len() > 2 {
        bail!("인자가 너무 많습니다: {:?}", &a.positional[2..]);
    }
    if qty.contains('.') {
        bail!("--take-profit 매수는 정수 수량만 가능합니다");
    }
    let price = decimal(
        a.price.as_deref().ok_or_else(|| {
            anyhow!("--take-profit은 지정가 매수(-p 가격)에서만 쓸 수 있습니다 (토스 OTO는 지정가 전용)")
        })?,
        "가격",
    )?;
    let (tp, label) = match (parse_tp(a.take_profit.as_deref().unwrap_or_default())?, sigma) {
        (TpSpec::Pct(rate), _) => (take_profit_price(price.parse()?, rate, kr), format!("+{rate}%")),
        (TpSpec::Sigma(_), Some(s)) => (take_profit_price(price.parse()?, s.rate(), kr), s.label()),
        (TpSpec::Sigma(k), None) => ("?".to_string(), format!("{k}σ, 일봉 조회 후 계산")),
    };

    let mut body = json!({
        "clientOrderId": client_order_id,
        "symbol": symbol,
        "type": "OTO",
        "quantity": qty,
        "orderType": "LIMIT",
        "expireDate": expire,
        "first": { "orderSide": "BUY", "triggerPrice": price, "orderPrice": price },
        "second": { "orderSide": "SELL", "triggerPrice": tp, "orderPrice": tp },
    });
    if a.high_value {
        body["confirmHighValueOrder"] = json!(true);
    }
    let summary = format!("지정가 {price} {currency} × {qty}주 매수 → 체결 후 {tp} {currency} ({label}) 지정가 매도");
    Ok((body, summary))
}

/// 소수점 수량은 일반 주문과 같은 규칙으로 미국 시장가 매도만 허용 (지정가 소수점은 서버가 거절)
pub fn check_tp_qty(qty: &str, kr: bool, market: bool) -> Result<()> {
    if !qty.contains('.') {
        return Ok(());
    }
    if kr {
        bail!("국내 주식은 소수점 수량으로 팔 수 없습니다: {qty}");
    }
    if !market {
        let whole = qty.split('.').next().unwrap_or("0");
        let hint = if whole.trim_start_matches('0').is_empty() {
            String::new()
        } else {
            format!(", 또는 정수 수량 지정 (예: {whole})")
        };
        bail!("소수점 수량({qty}주)은 지정가로 팔 수 없습니다 (소수점은 미국 시장가 매도만 가능).\n  --market 을 붙여 조건 충족 시 시장가로 팔게 하세요{hint}");
    }
    Ok(())
}

/// 소수점 수량 조건주문이 invalid-request로 거절되면 원인과 대안을 덧붙인다.
/// 토스는 소수점 수량을 "미국 시장가 매도, 정규장 시작~종료 1시간 전"에만 받는데(FAQ),
/// 조건주문은 정규장 밖에서도 발동할 수 있어 소수점 수량을 거절하는 것으로 보인다 (문서 미기재).
pub fn explain_tp_error(e: anyhow::Error, qty: &str) -> anyhow::Error {
    let msg = format!("{e:#}");
    if qty.contains('.') && msg.contains("invalid-request") {
        anyhow!(
            "{msg}\n  원인 추정: 소수점 수량({qty}주)은 조건주문으로 받지 않는 것으로 보입니다.\n  \
             - 1주 이상 보유 중이면 정수 수량으로 다시 시도: toss-order take-profit <종목> <R%> <정수수량>\n  \
             - 소수점 보유분은 정규장(종료 1시간 전까지)에 `toss-order sell <종목> --amount all`로 직접 매도"
        )
    } else {
        e
    }
}

/// 보유분 익절: SINGLE 매도 조건주문 본문
pub fn build_take_profit(
    symbol: &str,
    qty: &str,
    base: f64,
    rate: f64,
    market: bool,
    expire: &str,
    client_order_id: &str,
) -> Value {
    let tp = take_profit_price(base, rate, is_kr(symbol));
    let mut first = json!({ "orderSide": "SELL", "triggerPrice": tp });
    if !market {
        first["orderPrice"] = json!(tp);
    }
    json!({
        "clientOrderId": client_order_id,
        "symbol": symbol,
        "type": "SINGLE",
        "quantity": qty,
        "orderType": if market { "MARKET" } else { "LIMIT" },
        "expireDate": expire,
        "first": first,
    })
}

pub fn print_cond_dry_run(body: &Value) -> Result<()> {
    println!("\n[dry-run] 전송하지 않음. 보낼 요청:\nPOST {COND_PATH}\n{}", serde_json::to_string_pretty(body)?);
    Ok(())
}

/// 조건주문 등록 한 번. 접수되면 조건주문ID
pub async fn send_cond(api: &mut Api, account: i64, action: Action, body: &Value, summary: String) -> Result<String> {
    let intent = Intent {
        action,
        symbol: body["symbol"].as_str().unwrap_or_default().to_string(),
        account: Some(account),
        summary: format!("조건주문 {summary}"),
        body: body.clone(),
    };
    api.order(Method::POST, COND_PATH, &intent).await
}

async fn submit_cond(
    api: &mut Api,
    account: i64,
    action: Action,
    body: &Value,
    summary: String,
    prompt: &str,
) -> Result<()> {
    if !confirm(prompt)? {
        println!("취소했습니다. 조건주문을 보내지 않았습니다.");
        return Ok(());
    }
    let id = send_cond(api, account, action, body, summary).await?;
    println!("\n조건주문 등록됨");
    println!("  conditionalOrderId  {id}");
    println!("확인: `toss-order list --cond` / 취소: `toss-order cancel --cond <ID>`");
    Ok(())
}

/// buy --take-profit: OTO 확인 화면 → 전송
pub async fn place_oto(api: &mut Api, a: &Args, body: Value, summary: String) -> Result<()> {
    let symbol = body["symbol"].as_str().unwrap_or_default().to_string();
    let currency = if is_kr(&symbol) { "KRW" } else { "USD" };
    let account = api.account(a.account).await?;
    if !a.dry_run {
        api.journal.check(Some(account), &symbol, &[Action::Buy])?;
    }
    let last = api
        .get("/api/v1/prices", &[("symbols", &symbol)], None)
        .await
        .ok()
        .and_then(|v| v[0]["lastPrice"].as_str().map(String::from));
    let cash = api
        .get("/api/v1/buying-power", &[("currency", currency)], Some(account))
        .await
        .ok()
        .and_then(|v| v["cashBuyingPower"].as_str().map(String::from));

    println!("\n\x1b[35m━━━━━━━━━━ 조건주문 확인 (OTO) ━━━━━━━━━━\x1b[0m");
    println!("  종목      {symbol}");
    println!("  주문      {summary}");
    println!("  현재가    {} {currency}", last.as_deref().unwrap_or("-"));
    println!("  매수가능  {} {currency}", cash.as_deref().unwrap_or("-"));
    println!("  만료일    {} (이때까지 미체결이면 자동 만료)", body["expireDate"].as_str().unwrap_or("-"));
    println!("  계좌      accountSeq {account}");
    println!("  토스 서버가 감시합니다. 매수가 체결된 뒤부터 매도 조건을 감시합니다.");
    let num = |s: Option<&str>| s.and_then(|v| v.replace(',', "").parse::<f64>().ok());
    let limit = num(body["first"]["orderPrice"].as_str());
    let check = PreCheck {
        action: Action::Buy,
        limit,
        last: num(last.as_deref()),
        est: limit.zip(num(body["quantity"].as_str())).map(|(p, q)| p * q),
        cash: num(cash.as_deref()),
        qty: None,
        sellable: None,
    };
    for w in warnings(&check) {
        println!("  \x1b[33m주의: {w}\x1b[0m");
    }
    println!("\x1b[35m━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\x1b[0m");

    if a.dry_run {
        return print_cond_dry_run(&body);
    }
    submit_cond(api, account, Action::Buy, &body, summary, "위 내용으로 조건주문을 등록할까요?").await
}

/// take-profit <종목> <R%> [수량|all]: 보유분을 평균단가(또는 --base) 대비 R% 위에서 매도
pub async fn take_profit(api: &mut Api, a: &Args) -> Result<()> {
    let symbol = normalize_code(a.positional.first().ok_or_else(|| anyhow!("종목이 필요합니다\n\n{USAGE}"))?);
    let kr = is_kr(&symbol);
    let currency = if kr { "KRW" } else { "USD" };
    let spec =
        parse_tp(a.positional.get(1).ok_or_else(|| anyhow!("익절 수익률(예: 3%, sigma)이 필요합니다\n\n{USAGE}"))?)?;
    let fee = fee_pct(a.fee.as_deref(), kr)?;
    if a.positional.len() > 3 {
        bail!("인자가 너무 많습니다: {:?}", &a.positional[3..]);
    }
    if a.price.is_some() || a.amount.is_some() || a.tif.is_some() || a.take_profit.is_some() {
        bail!("take-profit에는 -p·--amount·--tif·--take-profit을 쓸 수 없습니다 (--market, --base, --expire만)");
    }
    let want = a.positional.get(2).filter(|s| !is_all(s)).map(|s| decimal(s, "수량")).transpose()?;
    let base_arg = a.base.as_deref().map(|b| decimal(b, "기준가")).transpose()?;
    let expire = expire_date(a.expire.as_deref(), today_kst())?;

    let account = api.account(a.account).await?;
    if !a.dry_run {
        api.journal.check(Some(account), &symbol, &[Action::Sell])?;
    }
    let h = api.get("/api/v1/holdings", &[("symbol", &symbol)], Some(account)).await?;
    let item = h["items"]
        .as_array()
        .and_then(|v| v.iter().find(|i| i["symbol"].as_str() == Some(symbol.as_str())))
        .cloned()
        .unwrap_or(Value::Null);
    let held = item["quantity"].as_str().unwrap_or("0").replace(',', "");
    let held_f: f64 = held.parse().unwrap_or(0.0);
    if held_f <= 0.0 {
        bail!("{symbol} 보유수량이 없습니다");
    }
    let qty = want.unwrap_or_else(|| held.clone());
    if qty.parse::<f64>().unwrap_or(0.0) > held_f {
        bail!("보유수량({held})보다 많이 팔 수 없습니다: {qty}");
    }
    check_tp_qty(&qty, kr, a.market)?;
    let (base, base_label) = match &base_arg {
        Some(b) => (b.parse::<f64>()?, "기준가 (--base)"),
        None => (
            item["averagePurchasePrice"]
                .as_str()
                .and_then(|p| p.replace(',', "").parse::<f64>().ok())
                .filter(|p| *p > 0.0)
                .ok_or_else(|| anyhow!("평균단가를 알 수 없습니다. --base 가격으로 기준가를 지정하세요"))?,
            "평균단가",
        ),
    };

    let (rate, rate_label) = match spec {
        TpSpec::Pct(r) => (r, format!("+{r}%")),
        TpSpec::Sigma(k) => {
            let s = fetch_sigma(api, &symbol, k, fee, sigma_days(a)?).await?;
            println!("{}", s.detail(&symbol));
            (s.rate(), s.label())
        }
    };
    let body = build_take_profit(&symbol, &qty, base, rate, a.market, &expire, &client_order_id());
    let tp = body["first"]["triggerPrice"].as_str().unwrap_or("-").to_string();
    let last = item["lastPrice"].as_str().map(String::from);
    let name = item["name"].as_str().unwrap_or_default();

    println!("\n\x1b[35m━━━━━━━━━━ 익절 조건주문 확인 ━━━━━━━━━━\x1b[0m");
    println!("  종목      {symbol} {name}");
    println!("  수량      {qty}주 매도 (보유 {held})");
    println!("  {base_label:<8}  {} {currency}", fmt_price(base, kr));
    println!(
        "  감시가    {tp} {currency} ({rate_label}) → {}",
        if a.market { "시장가 매도".to_string() } else { format!("{tp} {currency} 지정가 매도") }
    );
    println!("  현재가    {} {currency}", last.as_deref().unwrap_or("-"));
    if let (Some(l), Ok(t)) = (last.as_deref().and_then(|l| l.parse::<f64>().ok()), tp.parse::<f64>()) {
        if l >= t {
            println!("  \x1b[33m주의: 현재가가 이미 감시가 이상이라 등록 즉시 발동할 수 있습니다\x1b[0m");
        }
    }
    println!("  만료일    {expire}");
    println!("  계좌      accountSeq {account}");
    if qty.contains('.') {
        println!(
            "  \x1b[33m주의: 소수점 수량은 조건주문에서 거절될 수 있습니다 (400 invalid-request 사례 있음)\x1b[0m"
        );
    }
    println!("\x1b[35m━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\x1b[0m");

    if a.dry_run {
        return print_cond_dry_run(&body);
    }
    let summary = format!("{tp} {currency} × {qty}주");
    submit_cond(api, account, Action::Sell, &body, summary, "위 내용으로 익절 조건주문을 등록할까요?")
        .await
        .map_err(|e| explain_tp_error(e, &qty))
}

pub fn cond_line(o: &Value) -> String {
    let s = |v: &Value| v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
    let leg = |c: &Value| {
        if c.is_null() {
            return String::new();
        }
        let side = if c["orderSide"] == "BUY" { "매수" } else { "매도" };
        let when = match c["targetProfitRate"].as_str() {
            Some(r) => format!("+{r}%"),
            None => format!("@{}", s(&c["triggerPrice"])),
        };
        let price = c["orderPrice"].as_str().map(|p| format!("→{p}")).unwrap_or_else(|| "→시장가".into());
        format!("{side}{when}{price}[{}]", c["status"].as_str().unwrap_or("-"))
    };
    let at = s(&o["createdAt"]);
    let at = at.get(5..16).unwrap_or(&at).replace('T', " ");
    let legs =
        [leg(&o["first"]), leg(&o["second"])].into_iter().filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ⇒ ");
    format!(
        "{at}  {:<6} {:<9} {:<8} {}주  {}  ~{}  {}",
        s(&o["type"]),
        s(&o["status"]),
        s(&o["symbol"]),
        s(&o["quantity"]),
        legs,
        o["expireDate"].as_str().unwrap_or("-"),
        s(&o["conditionalOrderId"])
    )
}

pub async fn list_cond(api: &mut Api, a: &Args) -> Result<()> {
    let account = api.account(a.account).await?;
    let status = if a.closed { "CLOSED" } else { "OPEN" };
    let symbol = a.positional.first().map(|s| normalize_code(s));
    let limit = a.limit.unwrap_or(20).clamp(1, 100).to_string();
    let mut q = vec![("status", status), ("limit", limit.as_str())];
    if let Some(s) = &symbol {
        q.push(("symbol", s));
    }
    let r = api.get(COND_PATH, &q, Some(account)).await?;
    let orders = r["conditionalOrders"].as_array().cloned().unwrap_or_default();
    println!("{} 조건주문 {}건 (accountSeq {account})", if a.closed { "종료된" } else { "진행 중" }, orders.len());
    for o in &orders {
        println!("  {}", cond_line(o));
    }
    if r["hasNext"].as_bool() == Some(true) {
        println!("  … 더 있음 (-n으로 개수 조정)");
    }
    Ok(())
}

pub async fn cancel_cond(api: &mut Api, a: &Args) -> Result<()> {
    let id = check_id(
        a.positional
            .first()
            .ok_or_else(|| anyhow!("취소할 조건주문ID가 필요합니다 (toss-order list --cond로 확인)"))?,
    )?;
    let account = api.account(a.account).await?;
    let path = format!("{COND_PATH}/{id}");
    let o = api.get(&path, &[], Some(account)).await?;
    println!("취소 대상:\n  {}", cond_line(&o));
    if matches!(o["status"].as_str(), Some("ORDERED" | "ORDERING")) {
        println!("  이미 주문이 나갔습니다. 조건주문을 취소해도 그 주문은 남으니 필요하면 `toss-order cancel <주문ID>`로 취소하세요.");
    }
    if a.dry_run {
        println!("\n[dry-run] 전송하지 않음: DELETE {path}");
        return Ok(());
    }
    if !confirm("이 조건주문을 취소할까요?")? {
        println!("그대로 두었습니다.");
        return Ok(());
    }
    let intent = Intent {
        action: Action::Cancel,
        symbol: normalize_code(o["symbol"].as_str().unwrap_or_default()),
        account: Some(account),
        summary: format!("조건주문 {id}"),
        body: json!({}),
    };
    api.order(Method::DELETE, &path, &intent).await?;
    println!("조건주문을 취소했습니다.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::tests::args;

    fn oto(s: &str) -> Result<(Value, String)> {
        build_oto(&args(s), "cid-1", "2027-01-09", None)
    }

    #[test]
    fn oto_body() {
        let (b, summary) = oto("aapl 10 -p 190 --take-profit 3%").unwrap();
        assert_eq!(
            b,
            json!({
                "clientOrderId": "cid-1", "symbol": "AAPL", "type": "OTO", "quantity": "10",
                "orderType": "LIMIT", "expireDate": "2027-01-09",
                "first": { "orderSide": "BUY", "triggerPrice": "190", "orderPrice": "190" },
                "second": { "orderSide": "SELL", "triggerPrice": "195.7", "orderPrice": "195.7" }
            })
        );
        assert!(summary.contains("195.7") && summary.contains("+3%"));
        let (b, _) = oto("005930 5 -p 71200 --tp 3 --high-value").unwrap();
        assert_eq!(b["second"]["triggerPrice"], "73400");
        assert_eq!(b["confirmHighValueOrder"], true);
    }

    #[test]
    fn oto_rejections() {
        let e = |s: &str| format!("{:#}", oto(s).unwrap_err());
        assert!(e("aapl 10 --take-profit 3").contains("지정가"));
        assert!(e("aapl --amount 100 --take-profit 3").contains("--amount"));
        assert!(e("aapl 10 -p 190 --tif CLS --take-profit 3").contains("--tif"));
        assert!(e("aapl 1.5 -p 190 --take-profit 3").contains("정수"));
        assert!(e("aapl 10 -p 190 --take-profit 0").contains("수익률"));
        assert!(e("aapl -p 190 --take-profit 3").contains("수량"));
    }

    #[test]
    fn take_profit_body_limit_and_market() {
        let b = build_take_profit("NVDA", "12", 120.0, 3.0, false, "2027-01-09", "cid-1");
        assert_eq!(
            b,
            json!({
                "clientOrderId": "cid-1", "symbol": "NVDA", "type": "SINGLE", "quantity": "12",
                "orderType": "LIMIT", "expireDate": "2027-01-09",
                "first": { "orderSide": "SELL", "triggerPrice": "123.6", "orderPrice": "123.6" }
            })
        );
        let b = build_take_profit("NVDA", "0.5", 120.0, 3.0, true, "2027-01-09", "cid-1");
        assert_eq!(b["orderType"], "MARKET");
        assert_eq!(b["first"], json!({ "orderSide": "SELL", "triggerPrice": "123.6" }));
    }

    #[test]
    fn cond_line_formats_legs() {
        let o = json!({
            "conditionalOrderId": "co-1", "type": "OTO", "status": "WATCHING", "symbol": "AAPL",
            "quantity": "10", "orderType": "LIMIT", "expireDate": "2027-01-09",
            "createdAt": "2026-12-10T21:30:00+09:00",
            "first": { "type": "STOP", "status": "WATCHING", "orderSide": "BUY", "triggerPrice": "190", "orderPrice": "190" },
            "second": { "type": "STOP", "status": "HOLDING", "orderSide": "SELL", "triggerPrice": "195.7", "orderPrice": "195.7" }
        });
        let l = cond_line(&o);
        assert!(l.contains("매수@190→190[WATCHING] ⇒ 매도@195.7→195.7[HOLDING]"), "{l}");
        assert!(l.contains("12-10 21:30") && l.ends_with("co-1"), "{l}");
    }

    #[test]
    fn take_profit_fractional_quantity_rules() {
        assert!(check_tp_qty("12", false, false).is_ok());
        assert!(check_tp_qty("12", true, false).is_ok());
        assert!(check_tp_qty("0.122713", false, true).is_ok());
        let e = format!("{:#}", check_tp_qty("0.122713", false, false).unwrap_err());
        assert!(e.contains("--market") && !e.contains("예:"), "{e}");
        let e = format!("{:#}", check_tp_qty("3.5", false, false).unwrap_err());
        assert!(e.contains("예: 3"), "{e}");
        assert!(check_tp_qty("1.5", true, true).is_err());
    }

    #[test]
    fn fractional_take_profit_error_gets_hint() {
        let e = explain_tp_error(anyhow!("HTTP 400 Bad Request [invalid-request] 잘못된 요청"), "0.122713");
        let m = format!("{e:#}");
        assert!(m.contains("소수점 수량(0.122713주)") && m.contains("--amount all"), "{m}");
        // 정수 수량이거나 다른 오류면 그대로
        let m = format!("{:#}", explain_tp_error(anyhow!("HTTP 400 Bad Request [invalid-request] x"), "3"));
        assert!(!m.contains("원인 추정"));
        let m = format!("{:#}", explain_tp_error(anyhow!("HTTP 422 [condition-already-met]"), "0.5"));
        assert!(!m.contains("원인 추정"));
    }
}

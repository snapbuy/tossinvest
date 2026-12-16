//! 일반 주문: 본문 만들기·검증, 확인 화면, 전송, 미체결/종료 주문 조회, 취소

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use toss_ticker::{is_kr, normalize_code};

use crate::{
    api::Api,
    cli::{check_id, confirm, decimal, is_all, Args, USAGE},
};

/// 주문 요청 본문을 만들고 검증한다 (네트워크 없음). (본문, 확인 화면용 요약) 반환.
pub fn build_order(side: &str, a: &Args, client_order_id: &str) -> Result<(Value, String)> {
    let symbol = normalize_code(a.positional.first().ok_or_else(|| anyhow!("종목이 필요합니다\n\n{USAGE}"))?);
    let kr = is_kr(&symbol);
    let currency = if kr { "KRW" } else { "USD" };

    if a.market || a.base.is_some() || a.expire.is_some() {
        bail!("--market·--base·--expire는 조건주문(take-profit, --take-profit) 전용입니다");
    }
    let mut body = json!({ "clientOrderId": client_order_id, "symbol": symbol, "side": side });
    let summary;
    if let Some(amount) = a.amount.as_deref().filter(|s| is_all(s)) {
        if a.positional.len() > 1 || a.price.is_some() || a.tif.is_some() {
            bail!("--amount {amount}는 수량·가격·--tif와 함께 쓸 수 없습니다");
        }
        if side == "BUY" && kr {
            bail!("매수 --amount all은 미국 주식 전용입니다 (국내 주식은 수량을 지정하세요)");
        }
        // 금액(매수) / 수량(매도)은 계좌 조회 후 fill_all()이 채운다
        body["orderType"] = json!("MARKET");
        summary = if side == "BUY" {
            "시장가 · 매수가능 금액 전부".to_string()
        } else {
            "시장가 · 보유수량 전부".to_string()
        };
    } else if let Some(amount) = &a.amount {
        if kr {
            bail!("금액 주문(--amount)은 미국 주식 시장가 전용입니다");
        }
        if a.positional.len() > 1 || a.price.is_some() || a.tif.is_some() {
            bail!("--amount는 수량·가격·--tif와 함께 쓸 수 없습니다");
        }
        let amount = decimal(amount, "금액")?;
        body["orderType"] = json!("MARKET");
        body["orderAmount"] = json!(amount);
        summary = format!("시장가 ${amount}어치");
    } else {
        let qty = decimal(a.positional.get(1).ok_or_else(|| anyhow!("수량이 필요합니다\n\n{USAGE}"))?, "수량")?;
        if a.positional.len() > 2 {
            bail!("인자가 너무 많습니다: {:?}", &a.positional[2..]);
        }
        let fractional = qty.contains('.');
        let market = a.price.is_none();
        if fractional && !(side == "SELL" && market && !kr) {
            bail!("소수점 수량은 미국 주식 시장가 매도만 가능합니다 (소수점 매수는 --amount 사용)");
        }
        body["quantity"] = json!(qty);
        if let Some(p) = &a.price {
            body["orderType"] = json!("LIMIT");
            body["price"] = json!(decimal(p, "가격")?);
        } else {
            body["orderType"] = json!("MARKET");
        }
        if let Some(t) = &a.tif {
            if !matches!(t.as_str(), "DAY" | "CLS" | "OPG") {
                bail!("--tif는 DAY, CLS, OPG 중 하나");
            }
            body["timeInForce"] = json!(t);
        }
        summary = match &a.price {
            Some(p) => format!("지정가 {p} {currency} × {qty}주"),
            None => format!("시장가 × {qty}주"),
        };
    }
    if a.high_value {
        body["confirmHighValueOrder"] = json!(true);
    }
    Ok((body, summary))
}

/// 보유 조회 결과에서 해당 종목의 수량. 첫 항목을 그냥 쓰지 않고 symbol이 같은 항목만 본다
/// (서버가 필터를 무시하거나 다른 종목을 먼저 돌려줘도 엉뚱한 수량으로 전량 매도하지 않도록)
pub fn held_quantity(holdings: &Value, symbol: &str) -> Option<String> {
    holdings["items"]
        .as_array()?
        .iter()
        .find(|i| i["symbol"].as_str().map(normalize_code).as_deref() == Some(symbol))
        .and_then(|i| i["quantity"].as_str().map(String::from))
}

/// 확인 화면 경고: 가격 오입력(현재가 대비 ±10% 초과), 매수가능 금액 초과, 보유수량 초과 매도
pub fn order_warnings(
    side: &str,
    limit: Option<f64>,
    last: Option<f64>,
    est: Option<f64>,
    cash: Option<f64>,
    qty: Option<f64>,
    held: f64,
) -> Vec<String> {
    const MAX_GAP: f64 = 0.10;
    let mut w = Vec::new();
    if let (Some(p), Some(l)) = (limit, last.filter(|l| *l > 0.0)) {
        let gap = p / l - 1.0;
        if gap.abs() > MAX_GAP {
            let pct = gap * 100.0;
            w.push(match (side, gap > 0.0) {
                ("BUY", true) => format!("지정가가 현재가보다 {pct:+.1}% 높습니다. 현재가 근처에서 바로 체결됩니다 (가격 오입력 아닌지 확인)"),
                ("SELL", false) => format!("지정가가 현재가보다 {pct:+.1}% 낮습니다. 현재가 근처에서 바로 체결됩니다 (가격 오입력 아닌지 확인)"),
                _ => format!("지정가가 현재가와 {pct:+.1}% 차이납니다. 체결되지 않을 수 있습니다 (가격 오입력 아닌지 확인)"),
            });
        }
    }
    if side == "BUY" {
        if let (Some(e), Some(c)) = (est, cash) {
            if e > c {
                w.push("예상금액이 매수가능 금액보다 큽니다".to_string());
            }
        }
    } else if let Some(q) = qty {
        if q > held {
            w.push(format!("보유수량({held})보다 많이 팔려고 합니다"));
        }
    }
    w
}

/// --amount all 주문 본문에 실제 금액(매수: 매수가능 달러, 센트 단위 내림) 또는
/// 수량(매도: 보유수량 전부)을 채운다. 확인 화면용 설명을 반환.
pub fn fill_all(side: &str, body: &mut Value, cash: Option<&str>, held: &str) -> Result<String> {
    if side == "BUY" {
        let cash = cash
            .map(|c| c.replace(',', ""))
            .ok_or_else(|| anyhow!("매수가능 금액을 조회하지 못해 --amount all을 쓸 수 없습니다"))?;
        // 센트 단위로 내림 (반올림하면 매수가능 금액을 넘을 수 있음)
        let amount = match cash.split_once('.') {
            Some((int, frac)) => {
                let frac = &frac[..frac.len().min(2)];
                if frac.trim_end_matches('0').is_empty() {
                    int.to_string()
                } else {
                    format!("{int}.{frac}")
                }
            }
            None => cash.clone(),
        };
        let amount = decimal(&amount, "매수가능 금액").map_err(|_| anyhow!("매수가능 금액이 없습니다 ({cash} USD)"))?;
        body["orderAmount"] = json!(amount);
        Ok(format!("${amount}어치"))
    } else {
        let qty = decimal(&held.replace(',', ""), "보유수량")
            .map_err(|_| anyhow!("보유수량이 없어 매도할 수 없습니다 (보유 {held})"))?;
        body["quantity"] = json!(qty);
        Ok(format!("{qty}주"))
    }
}

pub fn print_dry_run(body: &Value) -> Result<()> {
    println!("\n[dry-run] 전송하지 않음. 보낼 요청:\nPOST /api/v1/orders\n{}", serde_json::to_string_pretty(body)?);
    Ok(())
}

pub async fn place(api: &mut Api, side: &str, a: &Args, mut body: Value, mut summary: String) -> Result<()> {
    let symbol = body["symbol"].as_str().unwrap_or_default().to_string();
    let currency = if is_kr(&symbol) { "KRW" } else { "USD" };

    let account = api.account(a.account).await?;

    // 확인 화면용 참고 정보 (실패해도 주문 흐름은 계속)
    let name = api
        .get("/api/v1/stocks", &[("symbols", &symbol)], None)
        .await
        .ok()
        .and_then(|v| v[0]["name"].as_str().map(String::from))
        .unwrap_or_default();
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
    let held = api
        .get("/api/v1/holdings", &[("symbol", &symbol)], Some(account))
        .await
        .ok()
        .and_then(|v| held_quantity(&v, &symbol))
        .unwrap_or_else(|| "0".into());

    if a.amount.as_deref().is_some_and(is_all) {
        let what = fill_all(side, &mut body, cash.as_deref(), &held)?;
        summary = format!("{summary} ({what})");
    }

    let est = match (body["orderAmount"].as_str(), body["quantity"].as_str(), a.price.as_deref().or(last.as_deref())) {
        (Some(amt), _, _) => amt.parse::<f64>().ok(),
        (None, Some(q), Some(p)) => Some(q.parse::<f64>().unwrap_or(0.0) * p.parse::<f64>().unwrap_or(0.0)),
        _ => None,
    };

    let (side_ko, color) = if side == "BUY" { ("매수", "\x1b[31m") } else { ("매도", "\x1b[34m") };
    println!("\n{color}━━━━━━━━━━ {side_ko} 주문 확인 ━━━━━━━━━━\x1b[0m");
    println!("  종목      {symbol} {name}");
    println!("  주문      {color}{side_ko}\x1b[0m {summary}");
    if let Some(t) = body["timeInForce"].as_str() {
        println!("  유효조건  {t}");
    }
    println!("  현재가    {} {currency}", last.as_deref().unwrap_or("-"));
    if let Some(e) = est {
        println!(
            "  예상금액  약 {e:.2} {currency}{}",
            if body["orderType"] == "MARKET" { " (시장가라 달라질 수 있음)" } else { "" }
        );
    }
    println!("  매수가능  {} {currency}", cash.as_deref().unwrap_or("-"));
    println!("  보유수량  {held}");
    println!("  계좌      accountSeq {account}");
    let num = |s: Option<&str>| s.and_then(|v| v.replace(',', "").parse::<f64>().ok());
    let warnings = order_warnings(
        side,
        num(a.price.as_deref()),
        num(last.as_deref()),
        est,
        num(cash.as_deref()),
        num(body["quantity"].as_str()),
        num(Some(&held)).unwrap_or(0.0),
    );
    for w in &warnings {
        println!("  \x1b[33m주의: {w}\x1b[0m");
    }
    println!("{color}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\x1b[0m");

    if a.dry_run {
        return print_dry_run(&body);
    }
    if !confirm(&format!("\n위 내용으로 {side_ko} 주문을 전송할까요?"))? {
        println!("취소했습니다. 주문을 보내지 않았습니다.");
        return Ok(());
    }

    let r = api.post("/api/v1/orders", account, &body).await?;
    println!("\n주문 접수됨");
    println!("  orderId        {}", r["orderId"].as_str().unwrap_or("-"));
    println!("  clientOrderId  {}", r["clientOrderId"].as_str().unwrap_or("-"));
    println!("체결 여부는 `toss-order list` (미체결) / `toss-order list --closed` 로 확인하세요.");
    Ok(())
}

pub fn order_line(o: &Value) -> String {
    let s = |k: &str| o[k].as_str().unwrap_or("-").to_string();
    let side = match o["side"].as_str() {
        Some("BUY") => "\x1b[31m매수\x1b[0m",
        Some("SELL") => "\x1b[34m매도\x1b[0m",
        _ => "-",
    };
    let what = match (o["orderAmount"].as_str(), o["price"].as_str()) {
        (Some(amt), _) => format!("${amt}어치"),
        (None, Some(p)) => format!("{} × {p}", s("quantity")),
        (None, None) => format!("{} × 시장가", s("quantity")),
    };
    let ex = &o["execution"];
    let filled = match (ex["filledQuantity"].as_str(), ex["averageFilledPrice"].as_str()) {
        (Some(q), Some(p)) if q != "0" => format!("체결 {q} @ {p}"),
        _ => String::new(),
    };
    let at = s("orderedAt");
    let at = at.get(5..16).unwrap_or(&at).replace('T', " ");
    format!("{at}  {side}  {:<8} {:<22} {:<10} {:<16} {}", s("symbol"), what, s("status"), filled, s("orderId"))
}

pub async fn list(api: &mut Api, a: &Args) -> Result<()> {
    let account = api.account(a.account).await?;
    let status = if a.closed { "CLOSED" } else { "OPEN" };
    let symbol = a.positional.first().map(|s| normalize_code(s));
    let limit = a.limit.unwrap_or(20).clamp(1, 100).to_string();
    let mut q = vec![("status", status), ("limit", limit.as_str())];
    if let Some(s) = &symbol {
        q.push(("symbol", s));
    }
    let r = api.get("/api/v1/orders", &q, Some(account)).await?;
    let orders = r["orders"].as_array().cloned().unwrap_or_default();
    println!("{} 주문 {}건 (accountSeq {account})", if a.closed { "종료된" } else { "미체결" }, orders.len());
    for o in &orders {
        println!("  {}", order_line(o));
    }
    if r["hasNext"].as_bool() == Some(true) {
        println!("  … 더 있음 (-n으로 개수 조정)");
    }
    Ok(())
}

pub async fn cancel(api: &mut Api, a: &Args) -> Result<()> {
    let id =
        check_id(a.positional.first().ok_or_else(|| anyhow!("취소할 주문ID가 필요합니다 (toss-order list로 확인)"))?)?;
    let account = api.account(a.account).await?;
    let path = format!("/api/v1/orders/{id}");
    let o = api.get(&path, &[], Some(account)).await?;
    println!("취소 대상:\n  {}", order_line(&o));
    if a.dry_run {
        println!("\n[dry-run] 전송하지 않음: POST {path}/cancel");
        return Ok(());
    }
    if !confirm("이 주문을 취소할까요?")? {
        println!("그대로 두었습니다.");
        return Ok(());
    }
    let r = api.post(&format!("{path}/cancel"), account, &json!({})).await?;
    println!("취소 요청 접수됨 (새 orderId {})", r["orderId"].as_str().unwrap_or("-"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::tests::args;

    fn build(side: &str, s: &str) -> Result<(Value, String)> {
        build_order(side, &args(s), "cid-1")
    }

    fn err(side: &str, s: &str) -> String {
        format!("{:#}", build(side, s).unwrap_err())
    }

    #[test]
    fn us_limit_buy_body() {
        let (b, summary) = build("BUY", "aapl 3 -p 190.5 --tif cls").unwrap();
        assert_eq!(
            b,
            json!({
                "clientOrderId": "cid-1", "symbol": "AAPL", "side": "BUY",
                "quantity": "3", "orderType": "LIMIT", "price": "190.5", "timeInForce": "CLS"
            })
        );
        assert!(summary.contains("190.5 USD") && summary.contains("3주"));
    }

    #[test]
    fn kr_market_sell_body() {
        let (b, _) = build("SELL", "005930 10").unwrap();
        assert_eq!(
            b,
            json!({ "clientOrderId": "cid-1", "symbol": "005930", "side": "SELL", "quantity": "10", "orderType": "MARKET" })
        );
    }

    #[test]
    fn us_amount_order_body() {
        let (b, summary) = build("BUY", "tsla --amount 25.5 --high-value").unwrap();
        assert_eq!(
            b,
            json!({
                "clientOrderId": "cid-1", "symbol": "TSLA", "side": "BUY",
                "orderType": "MARKET", "orderAmount": "25.5", "confirmHighValueOrder": true
            })
        );
        assert!(summary.contains("$25.5"));
    }

    #[test]
    fn fractional_quantity_only_for_us_market_sell() {
        assert!(build("SELL", "aapl 0.5").is_ok());
        assert!(err("BUY", "aapl 0.5").contains("소수점"));
        assert!(err("SELL", "aapl 0.5 -p 100").contains("소수점"));
        assert!(err("SELL", "005930 0.5").contains("소수점"));
    }

    #[test]
    fn invalid_orders_are_rejected() {
        assert!(err("BUY", "").contains("종목"));
        assert!(err("BUY", "aapl").contains("수량"));
        assert!(err("BUY", "aapl 1 2").contains("너무 많"));
        assert!(err("BUY", "aapl 0").contains("0보다"));
        assert!(err("BUY", "aapl 1 -p 0").contains("0보다"));
        assert!(err("BUY", "aapl 1 --tif GTC").contains("--tif"));
        assert!(err("BUY", "005930 --amount 100").contains("미국"));
        assert!(err("BUY", "aapl 1 --amount 100").contains("--amount"));
        assert!(err("BUY", "aapl --amount 100 -p 5").contains("--amount"));
    }

    #[test]
    fn amount_all_builds_market_order_without_value() {
        let (b, summary) = build("BUY", "aapl --amount ALL").unwrap();
        assert_eq!(b, json!({ "clientOrderId": "cid-1", "symbol": "AAPL", "side": "BUY", "orderType": "MARKET" }));
        assert!(summary.contains("매수가능 금액 전부"));

        let (b, summary) = build("SELL", "005930 --amount all").unwrap();
        assert_eq!(b, json!({ "clientOrderId": "cid-1", "symbol": "005930", "side": "SELL", "orderType": "MARKET" }));
        assert!(summary.contains("보유수량 전부"));
    }

    #[test]
    fn amount_all_rejections() {
        assert!(err("BUY", "005930 --amount all").contains("미국"));
        assert!(err("BUY", "aapl 3 --amount all").contains("함께"));
        assert!(err("SELL", "aapl --amount all -p 100").contains("함께"));
        assert!(err("SELL", "aapl --amount all --tif DAY").contains("함께"));
    }

    fn fill(side: &str, cash: Option<&str>, held: &str) -> Result<(Value, String)> {
        let (mut b, _) = build(side, "aapl --amount all").unwrap();
        let what = fill_all(side, &mut b, cash, held)?;
        Ok((b, what))
    }

    #[test]
    fn fill_all_buy_uses_buying_power_rounded_down_to_cents() {
        let (b, what) = fill("BUY", Some("1234.5678"), "0").unwrap();
        assert_eq!(b["orderAmount"], "1234.56");
        assert_eq!(what, "$1234.56어치");
        assert!(b.get("quantity").is_none());
        assert_eq!(fill("BUY", Some("1,500.1"), "0").unwrap().0["orderAmount"], "1500.1");
        assert_eq!(fill("BUY", Some("800.00"), "0").unwrap().0["orderAmount"], "800");
        assert_eq!(fill("BUY", Some("42"), "0").unwrap().0["orderAmount"], "42");
    }

    #[test]
    fn fill_all_buy_fails_without_cash() {
        assert!(fill("BUY", None, "0").is_err());
        assert!(fill("BUY", Some("0"), "0").is_err());
        assert!(fill("BUY", Some("0.004"), "0").is_err());
    }

    #[test]
    fn fill_all_sell_uses_whole_position() {
        let (b, what) = fill("SELL", None, "0.123456").unwrap();
        assert_eq!(b["quantity"], "0.123456");
        assert_eq!(what, "0.123456주");
        assert!(b.get("orderAmount").is_none());
        assert_eq!(fill("SELL", None, "1,500").unwrap().0["quantity"], "1500");
        assert!(fill("SELL", None, "0").is_err());
    }

    #[test]
    fn regular_orders_reject_conditional_only_flags() {
        assert!(err("BUY", "aapl 1 --market").contains("전용"));
        assert!(err("SELL", "aapl 1 --expire 7d").contains("전용"));
    }

    #[test]
    fn held_quantity_matches_symbol_not_first_item() {
        let h = json!({"items": [
            {"symbol": "TSLA", "quantity": "50"},
            {"symbol": "AAPL", "quantity": "3"},
        ]});
        assert_eq!(held_quantity(&h, "AAPL").as_deref(), Some("3"));
        assert_eq!(held_quantity(&h, "NVDA"), None);
        assert_eq!(held_quantity(&json!({"items": []}), "AAPL"), None);
        assert_eq!(held_quantity(&Value::Null, "AAPL"), None);
        // 소문자로 와도 정규화해서 비교
        assert_eq!(
            held_quantity(&json!({"items": [{"symbol": "aapl", "quantity": "1"}]}), "AAPL").as_deref(),
            Some("1")
        );
    }

    #[test]
    fn warnings_for_far_limit_price() {
        let w = order_warnings("BUY", Some(115.0), Some(100.0), None, None, None, 0.0);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("+15.0%") && w[0].contains("바로 체결"), "{w:?}");
        let w = order_warnings("SELL", Some(80.0), Some(100.0), None, None, Some(1.0), 5.0);
        assert!(w[0].contains("-20.0%") && w[0].contains("바로 체결"), "{w:?}");
        let w = order_warnings("BUY", Some(50.0), Some(100.0), None, None, None, 0.0);
        assert!(w[0].contains("체결되지 않을 수"), "{w:?}");
        // 10% 이내, 시장가, 현재가 모름 → 경고 없음
        assert!(order_warnings("BUY", Some(109.0), Some(100.0), None, None, None, 0.0).is_empty());
        assert!(order_warnings("BUY", None, Some(100.0), None, None, None, 0.0).is_empty());
        assert!(order_warnings("BUY", Some(500.0), None, None, None, None, 0.0).is_empty());
    }

    #[test]
    fn warnings_for_cash_and_holdings() {
        let w = order_warnings("BUY", None, None, Some(1_000.0), Some(999.0), Some(1.0), 0.0);
        assert!(w.iter().any(|x| x.contains("매수가능")), "{w:?}");
        assert!(order_warnings("BUY", None, None, Some(999.0), Some(999.0), None, 0.0).is_empty());
        let w = order_warnings("SELL", None, None, None, None, Some(10.0), 3.0);
        assert!(w.iter().any(|x| x.contains("보유수량(3)")), "{w:?}");
        assert!(order_warnings("SELL", None, None, None, None, Some(3.0), 3.0).is_empty());
    }
}

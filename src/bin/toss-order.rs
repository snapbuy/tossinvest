//! 토스증권 주문 CLI (터미널 전용)
//!
//!   toss-order buy  <종목> <수량> [-p 가격] [--tif DAY|CLS|OPG]   수량 주문 (가격 있으면 지정가, 없으면 시장가)
//!   toss-order buy  <종목> --amount <달러>                        미국 시장가 금액 주문
//!   toss-order sell <종목> <수량> [-p 가격] [--tif ...]           매도 (미국 시장가 매도만 소수점 수량 가능)
//!   toss-order sell <종목> --amount <달러>
//!   toss-order buy  <종목> --amount all                          미국: 매수가능 달러 전부로 시장가 매수
//!   toss-order sell <종목> --amount all                          보유수량 전부 시장가 매도 (국내·미국)
//!   toss-order list [--closed] [종목] [-n N]                      미체결(기본) / 종료된 주문
//!   toss-order cancel <주문ID>                                    주문 취소
//!
//!   공통: --account <accountSeq> (생략 시 첫 계좌), --dry-run (보낼 요청만 출력)
//!
//! 안전장치:
//!   - 주문·취소는 내용을 보여준 뒤 터미널에서 직접 `y`를 입력해야 전송된다.
//!     표준입력이 터미널이 아니면(파이프, 스크립트, AI 에이전트 등) 거부한다. 확인 생략 옵션은 일부러 두지 않음.
//!   - clientOrderId(멱등성 키)를 매번 생성해 붙인다 → 재시도해도 같은 주문이 두 번 들어가지 않음.
//!   - 이 기능은 MCP 서버(toss-mcp)에는 노출하지 않는다.

use std::{
    io::{IsTerminal, Write},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use toss_ticker::{is_kr, load_credentials, normalize_code, TokenCache, API_BASE};

const USAGE: &str = "\
사용법:
  toss-order buy  <종목> <수량> [-p 가격] [--tif DAY|CLS|OPG]
  toss-order buy  <종목> --amount <달러>          (미국 시장가 금액 주문, 정규장 중에만)
  toss-order sell <종목> <수량> [-p 가격] [--tif DAY|CLS|OPG]
  toss-order sell <종목> --amount <달러>
  toss-order buy  <종목> --amount all             (미국, 매수가능 달러 전부)
  toss-order sell <종목> --amount all             (국내·미국, 보유수량 전부 시장가 매도)
  toss-order list [--closed] [종목] [-n 개수]
  toss-order cancel <주문ID>

  -p, --price P     지정가 (생략하면 시장가)
  --tif T           DAY(기본) / CLS(미국 지정가 장마감) / OPG(국내 시가단일가)
  --amount A        금액 주문 (달러, 미국 시장가 전용). all이면 매수는 매수가능 금액 전부,
                    매도는 보유수량 전부
  --high-value      1억원 이상 주문 확인 플래그 (API가 요구할 때만)
  --account N       accountSeq (생략 시 첫 계좌)
  --dry-run         실제로 보내지 않고 요청 내용만 출력

  주문·취소는 실행 전 터미널에서 y를 직접 입력해야 전송됩니다.";

// ───────────────────────── HTTP ─────────────────────────

struct Api {
    http: reqwest::Client,
    auth: TokenCache,
}

impl Api {
    async fn call(
        &mut self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, &str)],
        account: Option<i64>,
        body: Option<&Value>,
    ) -> Result<Value> {
        for attempt in 0..2 {
            let tok = self.auth.get().await?;
            let mut req = self
                .http
                .request(method.clone(), format!("{API_BASE}{path}"))
                .query(query)
                .bearer_auth(&tok);
            if let Some(seq) = account {
                req = req.header("X-Tossinvest-Account", seq.to_string());
            }
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = req.send().await.with_context(|| format!("{path} 요청 실패"))?;
            let status = resp.status();
            // 401은 요청이 처리되기 전 인증 단계 실패 → 재시도해도 주문이 중복되지 않음 (clientOrderId도 동일)
            if status.as_u16() == 401 && attempt == 0 {
                self.auth.invalidate();
                continue;
            }
            let text = resp.text().await.unwrap_or_default();
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            if !status.is_success() {
                let e = &v["error"];
                let code = e["code"].as_str().unwrap_or("");
                let msg = e["message"].as_str().unwrap_or("");
                let mut out = format!("HTTP {status}");
                if !code.is_empty() {
                    out += &format!(" [{code}]");
                }
                if !msg.is_empty() {
                    out += &format!(" {msg}");
                }
                if code.is_empty() && msg.is_empty() {
                    out += &format!(" {text}");
                }
                if let Some(d) = e.get("data").filter(|d| !d.is_null()) {
                    out += &format!("\n  상세: {d}");
                }
                if let Some(r) = e["requestId"].as_str() {
                    out += &format!("\n  requestId: {r}");
                }
                match status.as_u16() {
                    403 if code.is_empty() => bail!("{out}\n  허용 IP 미등록일 수 있음 (WTS > Open API > 허용 IP 관리)"),
                    _ if code == "confirm-high-value-required" => {
                        bail!("{out}\n  1억원 이상 주문입니다. 금액을 확인했다면 --high-value를 붙여 다시 실행하세요.")
                    }
                    _ => bail!("{out}"),
                }
            }
            return Ok(v["result"].clone());
        }
        bail!("인증 실패 (401)")
    }

    async fn get(&mut self, path: &str, query: &[(&str, &str)], account: Option<i64>) -> Result<Value> {
        self.call(reqwest::Method::GET, path, query, account, None).await
    }

    async fn post(&mut self, path: &str, account: i64, body: &Value) -> Result<Value> {
        self.call(reqwest::Method::POST, path, &[], Some(account), Some(body)).await
    }

    async fn account(&mut self, wanted: Option<i64>) -> Result<i64> {
        let list = self.get("/api/v1/accounts", &[], None).await?;
        let seqs: Vec<i64> = list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["accountSeq"].as_i64())
            .collect();
        match wanted {
            Some(w) if seqs.contains(&w) => Ok(w),
            Some(w) => bail!("accountSeq {w} 계좌가 없습니다 (있는 계좌: {seqs:?})"),
            None => seqs.first().copied().ok_or_else(|| anyhow!("주문 가능한 계좌가 없습니다")),
        }
    }
}

// ───────────────────────── 인자 ─────────────────────────

#[derive(Default)]
struct Args {
    positional: Vec<String>,
    price: Option<String>,
    tif: Option<String>,
    amount: Option<String>,
    high_value: bool,
    account: Option<i64>,
    dry_run: bool,
    closed: bool,
    limit: Option<u32>,
}

fn parse(args: &[String]) -> Result<Args> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(s) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| anyhow!("{s} 값이 필요합니다"));
        match s.as_str() {
            "-p" | "--price" => a.price = Some(val()?),
            "--tif" => a.tif = Some(val()?.to_uppercase()),
            "--amount" => a.amount = Some(val()?),
            "--high-value" => a.high_value = true,
            "--account" => a.account = Some(val()?.parse().map_err(|_| anyhow!("--account는 숫자"))?),
            "--dry-run" => a.dry_run = true,
            "--closed" => a.closed = true,
            "-n" => a.limit = Some(val()?.parse().map_err(|_| anyhow!("-n은 숫자"))?),
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            f if f.starts_with('-') && f.parse::<f64>().is_err() => bail!("알 수 없는 옵션: {f}"),
            p => a.positional.push(p.to_string()),
        }
    }
    Ok(a)
}

/// 양의 decimal 문자열인지 (API 패턴 ^\d+(\.\d+)?$ 와 동일, 0은 거부)
fn decimal(s: &str, what: &str) -> Result<String> {
    let ok = !s.is_empty()
        && s.split('.').count() <= 2
        && s.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    let v: f64 = s.parse().unwrap_or(0.0);
    if !ok || v <= 0.0 {
        bail!("{what}은(는) 0보다 큰 숫자여야 합니다: {s}");
    }
    Ok(s.to_string())
}

// ───────────────────────── 주문 ─────────────────────────

fn client_order_id() -> String {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    format!("cli-{}-{}-{}", t.as_secs(), t.subsec_nanos(), std::process::id())
}

fn confirm(prompt: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("표준입력이 터미널이 아니라 확인을 받을 수 없어 중단합니다. 터미널에서 직접 실행하세요.");
    }
    print!("{prompt} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"))
}

/// 주문 요청 본문을 만들고 검증한다 (네트워크 없음). (본문, 확인 화면용 요약) 반환.
fn build_order(side: &str, a: &Args, client_order_id: &str) -> Result<(Value, String)> {
    let symbol = normalize_code(a.positional.first().ok_or_else(|| anyhow!("종목이 필요합니다\n\n{USAGE}"))?);
    let kr = is_kr(&symbol);
    let currency = if kr { "KRW" } else { "USD" };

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
        summary = if side == "BUY" { "시장가 · 매수가능 금액 전부".to_string() } else { "시장가 · 보유수량 전부".to_string() };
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

/// --amount all 인지
fn is_all(s: &str) -> bool {
    s.eq_ignore_ascii_case("all")
}

/// --amount all 주문 본문에 실제 금액(매수: 매수가능 달러, 센트 단위 내림) 또는
/// 수량(매도: 보유수량 전부)을 채운다. 확인 화면용 설명을 반환.
fn fill_all(side: &str, body: &mut Value, cash: Option<&str>, held: &str) -> Result<String> {
    if side == "BUY" {
        let cash = cash.map(|c| c.replace(',', "")).ok_or_else(|| anyhow!("매수가능 금액을 조회하지 못해 --amount all을 쓸 수 없습니다"))?;
        // 센트 단위로 내림 (반올림하면 매수가능 금액을 넘을 수 있음)
        let amount = match cash.split_once('.') {
            Some((int, frac)) => {
                let frac = &frac[..frac.len().min(2)];
                if frac.trim_end_matches('0').is_empty() { int.to_string() } else { format!("{int}.{frac}") }
            }
            None => cash.clone(),
        };
        let amount = decimal(&amount, "매수가능 금액").map_err(|_| anyhow!("매수가능 금액이 없습니다 ({cash} USD)"))?;
        body["orderAmount"] = json!(amount);
        Ok(format!("${amount}어치"))
    } else {
        let qty = decimal(&held.replace(',', ""), "보유수량").map_err(|_| anyhow!("보유수량이 없어 매도할 수 없습니다 (보유 {held})"))?;
        body["quantity"] = json!(qty);
        Ok(format!("{qty}주"))
    }
}

fn print_dry_run(body: &Value) -> Result<()> {
    println!("\n[dry-run] 전송하지 않음. 보낼 요청:\nPOST /api/v1/orders\n{}", serde_json::to_string_pretty(body)?);
    Ok(())
}

async fn place(api: &mut Api, side: &str, a: &Args, mut body: Value, mut summary: String) -> Result<()> {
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
        .and_then(|v| v["items"][0]["quantity"].as_str().map(String::from))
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
        println!("  예상금액  약 {e:.2} {currency}{}", if body["orderType"] == "MARKET" { " (시장가라 달라질 수 있음)" } else { "" });
    }
    println!("  매수가능  {} {currency}", cash.as_deref().unwrap_or("-"));
    println!("  보유수량  {held}");
    println!("  계좌      accountSeq {account}");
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

// ───────────────────────── 조회 / 취소 ─────────────────────────

fn order_line(o: &Value) -> String {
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
    format!(
        "{at}  {side}  {:<8} {:<22} {:<10} {:<16} {}",
        s("symbol"),
        what,
        s("status"),
        filled,
        s("orderId")
    )
}

async fn list(api: &mut Api, a: &Args) -> Result<()> {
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

async fn cancel(api: &mut Api, a: &Args) -> Result<()> {
    let id = a.positional.first().ok_or_else(|| anyhow!("취소할 주문ID가 필요합니다 (toss-order list로 확인)"))?;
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

// ───────────────────────── main ─────────────────────────

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = argv.first().map(|s| s.to_lowercase()) else {
        println!("{USAGE}");
        return Ok(());
    };
    let args = parse(&argv[1..])?;
    if !matches!(cmd.as_str(), "buy" | "sell" | "list" | "ls" | "cancel") {
        bail!("알 수 없는 명령: {cmd}\n\n{USAGE}");
    }

    // 주문 본문은 인증 전에 만들고 검증한다 → 입력 오류는 키 없이도 바로 드러남
    let order = match cmd.as_str() {
        "buy" => Some(build_order("BUY", &args, &client_order_id())?),
        "sell" => Some(build_order("SELL", &args, &client_order_id())?),
        _ => None,
    };

    let (id, secret) = match load_credentials() {
        Ok(c) => c,
        // 인증 정보가 없어도 dry-run 주문은 검증된 요청 본문까지는 보여준다
        Err(e) if args.dry_run && order.is_some() => {
            eprintln!("인증 정보를 불러오지 못해 계좌·시세 조회 없이 요청 본문만 출력합니다: {e:#}");
            if args.amount.as_deref().is_some_and(is_all) {
                eprintln!("--amount all: 금액(매수)·수량(매도)은 계좌 조회 후 채워지므로 아래 본문에는 빠져 있습니다");
            }
            return print_dry_run(&order.unwrap().0);
        }
        Err(e) => return Err(e),
    };
    let mut api = Api {
        http: reqwest::Client::builder().timeout(Duration::from_secs(15)).build()?,
        auth: TokenCache::new(id, secret),
    };
    match cmd.as_str() {
        "buy" | "sell" => {
            let (body, summary) = order.expect("buy/sell은 위에서 본문을 만든다");
            let side = if cmd == "buy" { "BUY" } else { "SELL" };
            place(&mut api, side, &args, body, summary).await
        }
        "list" | "ls" => list(&mut api, &args).await,
        "cancel" => cancel(&mut api, &args).await,
        _ => unreachable!(),
    }
}

// ───────────────────────── 테스트 ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Args {
        let v: Vec<String> = s.split_whitespace().map(String::from).collect();
        parse(&v).unwrap()
    }

    fn build(side: &str, s: &str) -> Result<(Value, String)> {
        build_order(side, &args(s), "cid-1")
    }

    fn err(side: &str, s: &str) -> String {
        format!("{:#}", build(side, s).unwrap_err())
    }

    #[test]
    fn parse_reads_dry_run_and_options() {
        let a = args("aapl 3 -p 190.5 --tif cls --account 2 --dry-run --high-value");
        assert!(a.dry_run && a.high_value);
        assert_eq!(a.positional, ["aapl", "3"]);
        assert_eq!(a.price.as_deref(), Some("190.5"));
        assert_eq!(a.tif.as_deref(), Some("CLS"));
        assert_eq!(a.account, Some(2));
        assert!(!args("aapl 3").dry_run);
    }

    #[test]
    fn parse_rejects_unknown_flag_and_missing_value() {
        let v = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert!(parse(&v("aapl 1 --dryrun")).is_err());
        assert!(parse(&v("aapl 1 -p")).is_err());
        assert!(parse(&v("--account x")).is_err());
    }

    #[test]
    fn decimal_validation() {
        for ok in ["1", "0.5", "190.25", "10"] {
            assert_eq!(decimal(ok, "x").unwrap(), ok);
        }
        for bad in ["0", "0.0", "", "1.", ".5", "1.2.3", "-1", "1e3", "abc"] {
            assert!(decimal(bad, "x").is_err(), "{bad} should be rejected");
        }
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
}

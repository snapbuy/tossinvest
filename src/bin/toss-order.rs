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
//!   조건주문 (토스 서버가 감시 → 이 프로그램을 켜 둘 필요 없음):
//!   toss-order buy <종목> <수량> -p 가격 --take-profit 3%          OTO: 지정가 매수 체결 후 +3% 지정가 매도 감시
//!   toss-order take-profit <종목> 3% [수량|all] [--market] [--base 기준가]
//!                                                                 보유분 익절: 평균단가(또는 기준가) +3%에 매도
//!   toss-order list --cond [--closed] [종목]                      조건주문 목록
//!   toss-order cancel --cond <조건주문ID>                         조건주문 취소 (이미 나간 주문은 그대로)
//!
//!   매매 전략 (신호 계산은 src/strategy.rs, 일봉 기준 하루 한 번 직접 실행):
//!   toss-order signal   [ma-cross] <종목> [--fast 20 --slow 60]       신호만 조회 (주문 없음)
//!   toss-order strategy [ma-cross] <종목> <수량|--amount A> [-p 가격] [--take-profit R]
//!                                                                 매수 신호면 미보유일 때만 매수, 매도 신호면 보유분 전량 시장가 매도
//!   toss-order backtest [ma-cross] <종목> [--days 500] [--fee 0.1]  과거 일봉으로 성과 확인 (주문 없음)
//!
//!   공통: --account <accountSeq> (생략 시 첫 계좌), --dry-run (보낼 요청만 출력)
//!
//! 안전장치:
//!   - 주문·취소는 내용을 보여준 뒤 터미널에서 직접 `y`를 입력해야 전송된다.
//!     표준입력이 터미널이 아니면(파이프, 스크립트, AI 에이전트 등) 거부한다. 확인 생략 옵션은 일부러 두지 않음.
//!   - clientOrderId(멱등성 키)를 붙인다. 401 재시도는 같은 키로 보낸다. 응답을 못 받은 주문(타임아웃 등)은
//!     자동으로 다시 보내지 않고, 접수됐을 수 있으니 `list`로 확인하라고 clientOrderId와 함께 안내한다.
//!   - 지정가가 현재가와 10% 넘게 다르거나 예상금액이 매수가능 금액을 넘으면 확인 화면에 경고를 띄운다.
//!   - 이 기능은 MCP 서버(toss-mcp)에는 노출하지 않는다.

use std::{
    io::{IsTerminal, Write},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use toss_ticker::{
    candles::{fetch_daily, Candle},
    is_kr, load_credentials, normalize_code, read_body,
    strategy::{
        backtest_ma_cross, check_periods, completed, ma_cross, Backtest, MaCross, Signal, Trade, DEFAULT_BACKTEST_DAYS,
        DEFAULT_FAST, DEFAULT_FEE_PCT, DEFAULT_SLOW,
    },
    TokenCache, API_BASE,
};

/// 한 번에 받을 일봉 최대 개수 (백테스트 --days 상한)
const MAX_DAYS: usize = 1000;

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

조건주문 (토스 서버가 감시, 만료일까지 유효):
  toss-order buy <종목> <수량> -p 가격 --take-profit 3%   지정가 매수 체결 후 +3%에 지정가 매도 (OTO)
  toss-order take-profit <종목> 3% [수량|all]             보유분을 평균단가 +3%에 매도 (기본 지정가, 전량)
  toss-order list --cond [--closed] [종목]
  toss-order cancel --cond <조건주문ID>

매매 전략 (이동평균 교차, 기본값은 src/strategy.rs에서 편집):
  toss-order signal   [ma-cross] <종목>                    20일선·60일선과 매수/매도/관망 신호 (조회만)
  toss-order strategy [ma-cross] <종목> <수량> [-p 가격]    신호대로 주문: 매수 신호 + 미보유면 매수,
  toss-order strategy [ma-cross] <종목> --amount <달러>       매도 신호 + 보유면 전량 시장가 매도, 아니면 아무것도 안 함
  toss-order backtest [ma-cross] <종목> [--days 500]        과거 일봉 성과 vs 그냥 보유 (조회만)

  -p, --price P     지정가 (생략하면 시장가)
  --tif T           DAY(기본) / CLS(미국 지정가 장마감) / OPG(국내 시가단일가)
  --amount A        금액 주문 (달러, 미국 시장가 전용). all이면 매수는 매수가능 금액 전부,
                    매도는 보유수량 전부
  --high-value      1억원 이상 주문 확인 플래그 (API가 요구할 때만)
  --account N       accountSeq (생략 시 첫 계좌)
  --dry-run         실제로 보내지 않고 요청 내용만 출력
  --take-profit R   익절 수익률 % (예: 3, 3%, 2.5%). 감시가는 호가 단위로 올림
  --expire E        조건주문 만료일: YYYY-MM-DD 또는 30d (기본 30일, 최대 1년)
  --market          take-profit 조건 충족 시 시장가로 매도 (기본은 감시가 지정가)
  --base P          take-profit 기준가 (생략 시 보유 평균단가)
  --cond            list/cancel을 조건주문 대상으로
  --fast N / --slow N   이동평균 기간 (기본 20 / 60거래일)
  --days N          backtest 일봉 수 (기본 500, 최대 1000)
  --fee P           backtest 매매마다 빼는 비용 % (기본 0.1)
  --include-today   오늘(장중일 수 있는) 봉도 신호 계산에 포함 (기본은 끝난 봉만)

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
            let mut req = self.http.request(method.clone(), format!("{API_BASE}{path}")).query(query).bearer_auth(&tok);
            if let Some(seq) = account {
                req = req.header("X-Tossinvest-Account", seq.to_string());
            }
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = match req.send().await {
                Ok(r) => r,
                // 조회(GET)는 그냥 실패. 주문·취소는 서버에 도달했을 수 있으므로 다시 보내기 전에 확인하게 한다
                Err(e) if method != reqwest::Method::GET => bail!("{}", unsent_hint(path, body, &e)),
                Err(e) => return Err(e).with_context(|| format!("{path} 요청 실패")),
            };
            let status = resp.status();
            // 401은 요청이 처리되기 전 인증 단계 실패 → 재시도해도 주문이 중복되지 않음 (clientOrderId도 동일)
            if status.as_u16() == 401 && attempt == 0 {
                self.auth.invalidate();
                continue;
            }
            let text = read_body(resp).await;
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            // 성공인데 본문을 해석하지 못하면 결과(주문ID 등)를 모르므로 조용히 넘어가지 않는다
            if status.is_success() && v.is_null() && !text.trim().is_empty() {
                bail!("HTTP {status} 응답을 해석하지 못했습니다: {text}\n  요청은 처리됐을 수 있으니 `toss-order list` / `list --cond`로 확인하세요.");
            }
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
                    403 if code.is_empty() => {
                        bail!("{out}\n  허용 IP 미등록일 수 있음 (WTS > Open API > 허용 IP 관리)")
                    }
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
        let seqs: Vec<i64> = list.as_array().into_iter().flatten().filter_map(|a| a["accountSeq"].as_i64()).collect();
        match wanted {
            Some(w) if seqs.contains(&w) => Ok(w),
            Some(w) => bail!("accountSeq {w} 계좌가 없습니다 (있는 계좌: {seqs:?})"),
            None => seqs.first().copied().ok_or_else(|| anyhow!("주문 가능한 계좌가 없습니다")),
        }
    }
}

/// 주문·취소 요청이 응답 없이 실패했을 때 메시지. 접수 여부를 알 수 없으니 재실행 전에 확인하도록 안내한다.
/// (다시 실행하면 clientOrderId가 새로 만들어져 서버가 중복을 막아 주지 못한다)
fn unsent_hint(path: &str, body: Option<&Value>, e: &reqwest::Error) -> String {
    let what = if e.is_timeout() { "응답 시간 초과" } else { "응답을 받지 못함" };
    let mut out = format!(
        "{path} {what}: {e}\n  \x1b[33m서버에 접수됐을 수 있습니다. 다시 실행하기 전에 반드시 확인하세요.\x1b[0m"
    );
    let cond = path.starts_with(COND_PATH);
    out += if cond {
        "\n  확인: toss-order list --cond"
    } else {
        "\n  확인: toss-order list  /  toss-order list --closed"
    };
    if let Some(cid) = body.and_then(|b| b["clientOrderId"].as_str()) {
        out += &format!("\n  clientOrderId: {cid}");
    }
    out
}

// ───────────────────────── 인자 ─────────────────────────

#[derive(Clone, Default)]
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
    take_profit: Option<String>,
    expire: Option<String>,
    market: bool,
    base: Option<String>,
    cond: bool,
    fast: Option<usize>,
    slow: Option<usize>,
    days: Option<usize>,
    fee: Option<String>,
    include_today: bool,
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
            "--take-profit" | "--tp" => a.take_profit = Some(val()?),
            "--expire" => a.expire = Some(val()?),
            "--market" => a.market = true,
            "--base" => a.base = Some(val()?),
            "--cond" => a.cond = true,
            "--fast" => a.fast = Some(val()?.parse().map_err(|_| anyhow!("--fast는 숫자"))?),
            "--slow" => a.slow = Some(val()?.parse().map_err(|_| anyhow!("--slow는 숫자"))?),
            "--days" => a.days = Some(val()?.parse().map_err(|_| anyhow!("--days는 숫자"))?),
            "--fee" => a.fee = Some(val()?),
            "--include-today" => a.include_today = true,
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
fn held_quantity(holdings: &Value, symbol: &str) -> Option<String> {
    holdings["items"]
        .as_array()?
        .iter()
        .find(|i| i["symbol"].as_str().map(normalize_code).as_deref() == Some(symbol))
        .and_then(|i| i["quantity"].as_str().map(String::from))
}

/// 확인 화면 경고: 가격 오입력(현재가 대비 ±10% 초과), 매수가능 금액 초과, 보유수량 초과 매도
fn order_warnings(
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

/// 주문ID·조건주문ID 형식 검사 (URL 경로에 그대로 들어가므로 영문·숫자·`-`·`_`만 허용)
fn check_id(id: &str) -> Result<&str> {
    if id.is_empty() || id.len() > 100 || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        bail!("주문ID 형식이 아닙니다: {id}");
    }
    Ok(id)
}

/// --amount all 인지
fn is_all(s: &str) -> bool {
    s.eq_ignore_ascii_case("all")
}

/// --amount all 주문 본문에 실제 금액(매수: 매수가능 달러, 센트 단위 내림) 또는
/// 수량(매도: 보유수량 전부)을 채운다. 확인 화면용 설명을 반환.
fn fill_all(side: &str, body: &mut Value, cash: Option<&str>, held: &str) -> Result<String> {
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

// ───────────────────────── 조건주문 ─────────────────────────
//
// 토스 서버가 가격을 감시하다가 조건이 맞으면 주문을 낸다 (POST /api/v1/conditional-orders).
// 감시가는 절대 가격만 받으므로 수익률(%)은 여기서 계산해 호가 단위로 올림한다.

const COND_PATH: &str = "/api/v1/conditional-orders";

/// "3", "3%", "2.5%" → 3.0
fn percent(s: &str) -> Result<f64> {
    let t = s.trim().trim_end_matches('%');
    let r: f64 =
        decimal(t, "익절 수익률").map_err(|_| anyhow!("익절 수익률은 0보다 큰 숫자(%)여야 합니다: {s}"))?.parse()?;
    if r > 1000.0 {
        bail!("익절 수익률이 너무 큽니다: {s}");
    }
    Ok(r)
}

/// 호가 단위. KR: KRX 2023 개편 기준 주식 호가, US: $1 미만 0.0001 / 이상 0.01
///
/// 국내 ETF·ETN은 2,000원 미만 1원, 이상 5원이다. 위 주식 호가는 모든 가격대에서 ETF 호가의 배수라서
/// 이 값으로 맞춘 가격은 ETF에도 유효하다 (ETF는 필요보다 조금 높은 가격으로 올림될 뿐 거절되지 않음).
fn tick(price: f64, kr: bool) -> f64 {
    if kr {
        match price {
            p if p < 2_000.0 => 1.0,
            p if p < 5_000.0 => 5.0,
            p if p < 20_000.0 => 10.0,
            p if p < 50_000.0 => 50.0,
            p if p < 200_000.0 => 100.0,
            p if p < 500_000.0 => 500.0,
            _ => 1_000.0,
        }
    } else if price < 1.0 {
        0.0001
    } else {
        0.01
    }
}

fn fmt_price(p: f64, kr: bool) -> String {
    if kr {
        format!("{}", p.round() as i64)
    } else {
        let s = format!("{p:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// 기준가 × (1 + rate%) 를 호가 단위로 올림 → 수익률이 rate% 이상이 되도록
fn take_profit_price(base: f64, rate: f64, kr: bool) -> String {
    let up = |x: f64| {
        let t = tick(x, kr);
        (x / t - 1e-9).ceil() * t
    };
    // 올림으로 가격대가 바뀌면 새 호가 단위로 한 번 더 맞춘다
    let p = up(up(base * (1.0 + rate / 100.0)));
    fmt_price(p, kr)
}

/// 일수(1970-01-01 기준) → (년, 월, 일)
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn today_kst() -> i64 {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    (secs + 9 * 3600).div_euclid(86_400)
}

/// --expire 값 → YYYY-MM-DD. 없으면 30일 뒤, "Nd"는 N일 뒤, 오늘~1년 사이만 허용
fn expire_date(arg: Option<&str>, today: i64) -> Result<String> {
    let day = match arg {
        None => today + 30,
        Some(s) if s.ends_with(['d', 'D']) => {
            let n: i64 = s[..s.len() - 1].parse().map_err(|_| anyhow!("--expire 형식: YYYY-MM-DD 또는 30d"))?;
            today + n
        }
        Some(s) => {
            let p: Vec<&str> = s.split('-').collect();
            let parsed = (p.len() == 3)
                .then(|| Some((p[0].parse::<i64>().ok()?, p[1].parse::<u32>().ok()?, p[2].parse::<u32>().ok()?)))
                .flatten()
                .filter(|&(_, m, d)| (1..=12).contains(&m) && (1..=31).contains(&d));
            let (y, m, d) = parsed.ok_or_else(|| anyhow!("--expire 형식: YYYY-MM-DD 또는 30d ({s})"))?;
            let day = days_from_civil(y, m, d);
            if civil_from_days(day) != (y, m, d) {
                bail!("없는 날짜입니다: {s}");
            }
            day
        }
    };
    if day < today || day > today + 365 {
        bail!("만료일은 오늘부터 1년 이내여야 합니다");
    }
    let (y, m, d) = civil_from_days(day);
    Ok(format!("{y:04}-{m:02}-{d:02}"))
}

/// buy ... -p 가격 --take-profit R → OTO 조건주문 본문 (지정가 매수 체결 후 익절 매도 감시)
fn build_oto(a: &Args, client_order_id: &str, expire: &str) -> Result<(Value, String)> {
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
    let rate = percent(a.take_profit.as_deref().unwrap_or_default())?;
    let tp = take_profit_price(price.parse()?, rate, kr);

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
    let summary = format!("지정가 {price} {currency} × {qty}주 매수 → 체결 후 {tp} {currency} (+{rate}%) 지정가 매도");
    Ok((body, summary))
}

/// 소수점 수량은 일반 주문과 같은 규칙으로 미국 시장가 매도만 허용 (지정가 소수점은 서버가 거절)
fn check_tp_qty(qty: &str, kr: bool, market: bool) -> Result<()> {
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
fn explain_tp_error(e: anyhow::Error, qty: &str) -> anyhow::Error {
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
fn build_take_profit(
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

fn print_cond_dry_run(body: &Value) -> Result<()> {
    println!("\n[dry-run] 전송하지 않음. 보낼 요청:\nPOST {COND_PATH}\n{}", serde_json::to_string_pretty(body)?);
    Ok(())
}

async fn submit_cond(api: &mut Api, account: i64, body: &Value, prompt: &str) -> Result<()> {
    if !confirm(prompt)? {
        println!("취소했습니다. 조건주문을 보내지 않았습니다.");
        return Ok(());
    }
    let r = api.post(COND_PATH, account, body).await?;
    println!("\n조건주문 등록됨");
    println!("  conditionalOrderId  {}", r["conditionalOrderId"].as_str().unwrap_or("-"));
    println!("확인: `toss-order list --cond` / 취소: `toss-order cancel --cond <ID>`");
    Ok(())
}

/// buy --take-profit: OTO 확인 화면 → 전송
async fn place_oto(api: &mut Api, a: &Args, body: Value, summary: String) -> Result<()> {
    let symbol = body["symbol"].as_str().unwrap_or_default().to_string();
    let currency = if is_kr(&symbol) { "KRW" } else { "USD" };
    let account = api.account(a.account).await?;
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
    println!("\x1b[35m━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\x1b[0m");

    if a.dry_run {
        return print_cond_dry_run(&body);
    }
    submit_cond(api, account, &body, "\n위 내용으로 조건주문을 등록할까요?").await
}

/// take-profit <종목> <R%> [수량|all]: 보유분을 평균단가(또는 --base) 대비 R% 위에서 매도
async fn take_profit(api: &mut Api, a: &Args) -> Result<()> {
    let symbol = normalize_code(a.positional.first().ok_or_else(|| anyhow!("종목이 필요합니다\n\n{USAGE}"))?);
    let kr = is_kr(&symbol);
    let currency = if kr { "KRW" } else { "USD" };
    let rate = percent(a.positional.get(1).ok_or_else(|| anyhow!("익절 수익률(예: 3%)이 필요합니다\n\n{USAGE}"))?)?;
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

    let body = build_take_profit(&symbol, &qty, base, rate, a.market, &expire, &client_order_id());
    let tp = body["first"]["triggerPrice"].as_str().unwrap_or("-").to_string();
    let last = item["lastPrice"].as_str().map(String::from);
    let name = item["name"].as_str().unwrap_or_default();

    println!("\n\x1b[35m━━━━━━━━━━ 익절 조건주문 확인 ━━━━━━━━━━\x1b[0m");
    println!("  종목      {symbol} {name}");
    println!("  수량      {qty}주 매도 (보유 {held})");
    println!("  {base_label:<8}  {} {currency}", fmt_price(base, kr));
    println!(
        "  감시가    {tp} {currency} (+{rate}%) → {}",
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
    submit_cond(api, account, &body, "\n위 내용으로 익절 조건주문을 등록할까요?")
        .await
        .map_err(|e| explain_tp_error(e, &qty))
}

fn cond_line(o: &Value) -> String {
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

async fn list_cond(api: &mut Api, a: &Args) -> Result<()> {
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

async fn cancel_cond(api: &mut Api, a: &Args) -> Result<()> {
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
    api.call(reqwest::Method::DELETE, &path, &[], Some(account), None).await?;
    println!("조건주문을 취소했습니다.");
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
    format!("{at}  {side}  {:<8} {:<22} {:<10} {:<16} {}", s("symbol"), what, s("status"), filled, s("orderId"))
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

// ───────────────────────── 매매 전략 ─────────────────────────
//
// 신호 계산은 src/strategy.rs(라이브러리)에 있다. 여기서는 일봉을 받아 신호를 보여 주고,
// 신호가 있으면 기존 주문 흐름(place / place_oto)에 넘긴다. 확인 화면과 `y` 입력은 그대로 거친다.
// 반복 실행·확인 생략 옵션은 두지 않는다 (하루 한 번 사람이 실행하는 용도).

const STRATEGIES: &str = "ma-cross";

/// `[ma-cross] <종목> ...` → 전략 이름을 뗀 인자. 이름을 생략하면 ma-cross
fn strategy_args(a: &Args) -> Result<Args> {
    let mut r = a.clone();
    if r.positional.first().is_some_and(|s| s.eq_ignore_ascii_case("ma-cross")) {
        r.positional.remove(0);
    }
    if r.positional.is_empty() {
        bail!("종목이 필요합니다 (전략: {STRATEGIES})\n\n{USAGE}");
    }
    Ok(r)
}

fn periods(a: &Args) -> Result<(usize, usize)> {
    let (fast, slow) = (a.fast.unwrap_or(DEFAULT_FAST), a.slow.unwrap_or(DEFAULT_SLOW));
    check_periods(fast, slow).map_err(|e| anyhow!(e))?;
    if slow > MAX_DAYS / 2 {
        bail!("--slow는 {}일 이하로 지정하세요", MAX_DAYS / 2);
    }
    Ok((fast, slow))
}

/// --fee "0.1" / "0.1%" → 0.001
fn fee_rate(a: &Args) -> Result<f64> {
    let Some(s) = &a.fee else { return Ok(DEFAULT_FEE_PCT / 100.0) };
    let r: f64 = s.trim().trim_end_matches('%').parse().map_err(|_| anyhow!("--fee는 % 숫자 (예: 0.1): {s}"))?;
    if !(0.0..=5.0).contains(&r) {
        bail!("--fee는 0~5% 사이로 지정하세요: {s}");
    }
    Ok(r / 100.0)
}

/// 전략이 매수 신호에서 낼 주문을 인증 전에 만들어 입력 오류를 바로 드러낸다
fn build_strategy_buy(a: &Args) -> Result<(Value, String)> {
    if a.take_profit.is_some() {
        build_oto(a, &client_order_id(), &expire_date(a.expire.as_deref(), today_kst())?)
    } else {
        build_order("BUY", a, &client_order_id())
    }
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or_default()
}

/// 신호 계산용 일봉 (오래된 봉이 먼저). 기본은 오늘(진행 중일 수 있는) 봉을 뺀다
async fn signal_candles(api: &mut Api, symbol: &str, count: usize, include_today: bool) -> Result<Vec<Candle>> {
    let cs = fetch_daily(&api.http, &mut api.auth, symbol, count + 1).await?;
    Ok(if include_today { cs } else { completed(cs, now_secs()) })
}

fn date(ts: &str) -> &str {
    ts.get(..10).unwrap_or(ts)
}

fn signal_report(symbol: &str, fast: usize, slow: usize, m: &MaCross, last: &Candle) -> String {
    let kr = is_kr(symbol);
    let p = |v: f64| if kr { format!("{v:.0}") } else { format!("{v:.2}") };
    let (word, why) = match m.signal {
        Signal::Buy => ("\x1b[31m매수\x1b[0m", "골든크로스: 단기선이 장기선을 위로 뚫음".to_string()),
        Signal::Sell => ("\x1b[34m매도\x1b[0m", "데드크로스: 단기선이 장기선을 아래로 뚫음".to_string()),
        Signal::Hold => (
            "관망",
            format!(
                "교차 없음, 단기선이 장기선 {}",
                if m.fast_above() { "위 (상승 추세)" } else { "아래 (하락 추세)" }
            ),
        ),
    };
    format!(
        "이동평균 교차 ({fast}일 / {slow}일) · {symbol} · 기준 {} 종가 {}\n  {fast}일선  {}  (전일 {})\n  {slow}일선  {}  (전일 {})\n  신호    {word} ({why})",
        date(&last.ts),
        fmt_price(last.c, kr),
        p(m.fast_now),
        p(m.fast_prev),
        p(m.slow_now),
        p(m.slow_prev),
    )
}

/// 마지막 끝난 봉 기준 이동평균 교차 신호 계산 + 출력
async fn compute_signal(api: &mut Api, a: &Args) -> Result<(String, MaCross)> {
    let symbol = normalize_code(&a.positional[0]);
    let (fast, slow) = periods(a)?;
    let cs = signal_candles(api, &symbol, slow + 2, a.include_today).await?;
    let closes: Vec<f64> = cs.iter().map(|c| c.c).collect();
    let m = ma_cross(&closes, fast, slow)
        .ok_or_else(|| anyhow!("{symbol}: 일봉이 {}개뿐이라 {slow}일 이동평균 교차를 계산할 수 없습니다", cs.len()))?;
    println!("{}", signal_report(&symbol, fast, slow, &m, cs.last().expect("ma_cross가 봉을 확인함")));
    if !a.include_today {
        println!("  (오늘 봉은 장중에 바뀌므로 빼고 계산했습니다. 포함하려면 --include-today)");
    }
    Ok((symbol, m))
}

async fn signal(api: &mut Api, a: &Args) -> Result<()> {
    if a.positional.len() > 1 {
        bail!("signal은 종목 하나만 받습니다: {:?}", &a.positional[1..]);
    }
    compute_signal(api, a).await.map(|_| ())
}

/// 신호를 보고, 매수 신호면 미보유일 때만 매수, 매도 신호면 보유분 전량 시장가 매도
async fn strategy(api: &mut Api, a: &Args) -> Result<()> {
    let (symbol, m) = compute_signal(api, a).await?;
    if m.signal == Signal::Hold {
        println!("\n신호가 없어 주문하지 않습니다.");
        return Ok(());
    }
    let account = api.account(a.account).await?;
    let held = api
        .get("/api/v1/holdings", &[("symbol", &symbol)], Some(account))
        .await
        .context("보유수량을 조회하지 못해 중단합니다 (중복 매수·없는 주식 매도를 막기 위해)")?;
    let held = held_quantity(&held, &symbol).unwrap_or_else(|| "0".into());
    let held_n: f64 = held.replace(',', "").parse().unwrap_or(0.0);

    if m.signal == Signal::Buy {
        if held_n > 0.0 {
            println!("\n이미 {held}주 보유 중이라 매수하지 않습니다.");
            return Ok(());
        }
        println!("\n매수 신호에 따른 주문입니다.");
        let (body, summary) = build_strategy_buy(a)?;
        return if a.take_profit.is_some() {
            place_oto(api, a, body, summary).await
        } else {
            place(api, "BUY", a, body, summary).await
        };
    }

    if held_n <= 0.0 {
        println!("\n보유하지 않아 매도할 주식이 없습니다.");
        return Ok(());
    }
    println!("\n매도 신호에 따른 주문입니다 (보유수량 전부 시장가).");
    let sell = Args {
        positional: vec![symbol],
        amount: Some("all".into()),
        account: Some(account),
        dry_run: a.dry_run,
        ..Default::default()
    };
    let (body, summary) = build_order("SELL", &sell, &client_order_id())?;
    place(api, "SELL", &sell, body, summary).await
}

fn pct(x: f64) -> String {
    format!("{:+.1}%", x * 100.0)
}

fn backtest_report(symbol: &str, fast: usize, slow: usize, fee: f64, days: usize, bt: &Backtest) -> String {
    let kr = is_kr(symbol);
    let closed: Vec<&Trade> = bt.trades.iter().filter(|t| !t.open).collect();
    let wins = closed.iter().filter(|t| t.ret > 0.0).count();
    let mut out = format!(
        "이동평균 교차 백테스트 ({fast}일 / {slow}일) · {symbol} · {} ~ {} (일봉 {days}개 중 신호 가능 구간)\n",
        date(&bt.from),
        date(&bt.to)
    );
    out += &format!("  가정: 신호 다음 날 시가에 전액 매수·전량 매도, 매매마다 비용 {:.2}%\n", fee * 100.0);
    out += &format!(
        "  전략      수익률 {:>8}   최대낙폭 {:>7}   매매 {}회 (이익 {} / 손실 {}{})\n",
        pct(bt.total),
        pct(-bt.mdd),
        bt.trades.len(),
        wins,
        closed.len() - wins,
        if bt.trades.iter().any(|t| t.open) { ", 1회 보유 중" } else { "" }
    );
    out += &format!("  그냥 보유 수익률 {:>8}   최대낙폭 {:>7}\n", pct(bt.buy_hold), pct(-bt.buy_hold_mdd));
    if !bt.trades.is_empty() {
        out += "  매매 내역\n";
        for t in &bt.trades {
            let exit = if t.open {
                format!("보유 중 ({} 종가 {})", date(&t.exit_ts), fmt_price(t.exit, kr))
            } else {
                format!("{} 매도 {}", date(&t.exit_ts), fmt_price(t.exit, kr))
            };
            out += &format!("    {} 매수 {} → {exit}  {}\n", date(&t.entry_ts), fmt_price(t.entry, kr), pct(t.ret));
        }
    }
    out += "  과거 성과는 앞으로의 수익을 보장하지 않습니다. 세금·호가 공백은 비용(--fee)으로만 대략 반영합니다.";
    out
}

async fn backtest(api: &mut Api, a: &Args) -> Result<()> {
    if a.positional.len() > 1 {
        bail!("backtest는 종목 하나만 받습니다: {:?}", &a.positional[1..]);
    }
    let symbol = normalize_code(&a.positional[0]);
    let (fast, slow) = periods(a)?;
    let fee = fee_rate(a)?;
    let days = a.days.unwrap_or(DEFAULT_BACKTEST_DAYS);
    if days > MAX_DAYS {
        bail!("--days는 {MAX_DAYS} 이하");
    }
    if days < slow + 2 {
        bail!("--days는 장기 기간 + 2({}) 이상이어야 합니다", slow + 2);
    }
    let cs = signal_candles(api, &symbol, days, a.include_today).await?;
    let bt = backtest_ma_cross(&cs, fast, slow, fee)
        .ok_or_else(|| anyhow!("{symbol}: 일봉이 {}개뿐이라 {slow}일 이동평균으로 백테스트할 수 없습니다", cs.len()))?;
    println!("{}", backtest_report(&symbol, fast, slow, fee, cs.len(), &bt));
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
    if !matches!(
        cmd.as_str(),
        "buy" | "sell" | "list" | "ls" | "cancel" | "take-profit" | "tp" | "signal" | "strategy" | "backtest"
    ) {
        bail!("알 수 없는 명령: {cmd}\n\n{USAGE}");
    }

    // 주문 본문은 인증 전에 만들고 검증한다 → 입력 오류는 키 없이도 바로 드러남
    let oto = match cmd.as_str() {
        "buy" if args.take_profit.is_some() => {
            Some(build_oto(&args, &client_order_id(), &expire_date(args.expire.as_deref(), today_kst())?)?)
        }
        "sell" if args.take_profit.is_some() => {
            bail!("--take-profit은 buy에서만 씁니다. 보유분 익절은 `toss-order take-profit <종목> 3%`")
        }
        _ => None,
    };
    let order = match cmd.as_str() {
        _ if oto.is_some() => None,
        "buy" => Some(build_order("BUY", &args, &client_order_id())?),
        "sell" => Some(build_order("SELL", &args, &client_order_id())?),
        _ => None,
    };

    // 전략 명령: 전략 이름을 떼고, 매수 신호에서 낼 주문과 기간·비용 입력을 미리 검증한다
    let strat = match cmd.as_str() {
        "signal" | "strategy" | "backtest" => {
            let s = strategy_args(&args)?;
            periods(&s)?;
            fee_rate(&s)?;
            if cmd == "strategy" {
                build_strategy_buy(&s)?;
            } else if s.take_profit.is_some() || s.amount.is_some() || s.price.is_some() {
                bail!("{cmd}는 조회 전용이라 주문 옵션(-p, --amount, --take-profit)을 받지 않습니다");
            }
            Some(s)
        }
        _ => None,
    };

    let (id, secret) = match load_credentials() {
        Ok(c) => c,
        // 인증 정보가 없어도 dry-run 주문은 검증된 요청 본문까지는 보여준다
        Err(e) if args.dry_run && oto.is_some() => {
            eprintln!("인증 정보를 불러오지 못해 계좌·시세 조회 없이 요청 본문만 출력합니다: {e:#}");
            return print_cond_dry_run(&oto.unwrap().0);
        }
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
        "buy" if oto.is_some() => {
            let (body, summary) = oto.expect("위에서 확인");
            place_oto(&mut api, &args, body, summary).await
        }
        "take-profit" | "tp" => take_profit(&mut api, &args).await,
        "signal" => signal(&mut api, strat.as_ref().expect("위에서 만듦")).await,
        "strategy" => strategy(&mut api, strat.as_ref().expect("위에서 만듦")).await,
        "backtest" => backtest(&mut api, strat.as_ref().expect("위에서 만듦")).await,
        "list" | "ls" if args.cond => list_cond(&mut api, &args).await,
        "cancel" if args.cond => cancel_cond(&mut api, &args).await,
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

    // ── 조건주문 ──

    #[test]
    fn percent_parsing() {
        assert_eq!(percent("3").unwrap(), 3.0);
        assert_eq!(percent("3%").unwrap(), 3.0);
        assert_eq!(percent("2.5%").unwrap(), 2.5);
        for bad in ["0", "0%", "-3", "abc", "%", "1001"] {
            assert!(percent(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn take_profit_price_rounds_up_to_tick() {
        // US: 0.01 단위
        assert_eq!(take_profit_price(190.0, 3.0, false), "195.7");
        assert_eq!(take_profit_price(100.0, 3.0, false), "103");
        assert_eq!(take_profit_price(10.01, 3.0, false), "10.32"); // 10.3103 → 10.32
                                                                   // US: $1 미만 0.0001 단위
        assert_eq!(take_profit_price(0.5, 3.0, false), "0.515");
        assert_eq!(take_profit_price(0.12345, 3.0, false), "0.1272"); // 0.12715 → 0.1272
                                                                      // KR 호가 단위
        assert_eq!(take_profit_price(1_000.0, 3.0, true), "1030");
        assert_eq!(take_profit_price(3_000.0, 3.0, true), "3090");
        assert_eq!(take_profit_price(10_000.0, 3.0, true), "10300");
        assert_eq!(take_profit_price(30_000.0, 3.0, true), "30900");
        assert_eq!(take_profit_price(71_200.0, 3.0, true), "73400"); // 73336 → 100원 단위 올림
        assert_eq!(take_profit_price(300_000.0, 3.0, true), "309000");
        assert_eq!(take_profit_price(700_000.0, 3.0, true), "721000");
        // 가격대 경계를 넘으면 새 호가 단위에 맞춘다: 1950 × 1.03 = 2008.5 → 5원 단위 2010
        assert_eq!(take_profit_price(1_950.0, 3.0, true), "2010");
    }

    #[test]
    fn take_profit_is_at_least_the_rate() {
        for base in [1.0, 7.77, 123.45, 999.99] {
            let p: f64 = take_profit_price(base, 3.0, false).parse().unwrap();
            assert!(p >= base * 1.03 - 1e-9, "{base} → {p}");
        }
        for base in [1_999.0, 4_870.0, 19_990.0, 49_950.0, 199_900.0, 499_500.0] {
            let p: f64 = take_profit_price(base, 3.0, true).parse().unwrap();
            assert!(p >= base * 1.03 && p % tick(p, true) == 0.0, "{base} → {p}");
        }
    }

    #[test]
    fn dates() {
        let d = days_from_civil(2026, 12, 10);
        assert_eq!(civil_from_days(d), (2026, 12, 10));
        assert_eq!(expire_date(None, d).unwrap(), "2027-01-09");
        assert_eq!(expire_date(Some("7d"), d).unwrap(), "2026-12-17");
        assert_eq!(expire_date(Some("2027-02-28"), d).unwrap(), "2027-02-28");
        assert_eq!(expire_date(Some("2026-12-10"), d).unwrap(), "2026-12-10");
        assert!(expire_date(Some("2027-02-29"), d).is_err()); // 없는 날짜
        assert!(expire_date(Some("2026-12-09"), d).is_err()); // 과거
        assert!(expire_date(Some("400d"), d).is_err()); // 1년 초과
        assert!(expire_date(Some("12/31"), d).is_err());
        assert_eq!(civil_from_days(days_from_civil(2028, 2, 29)), (2028, 2, 29));
    }

    fn oto(s: &str) -> Result<(Value, String)> {
        build_oto(&args(s), "cid-1", "2027-01-09")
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
    fn regular_orders_reject_conditional_only_flags() {
        assert!(err("BUY", "aapl 1 --market").contains("전용"));
        assert!(err("SELL", "aapl 1 --expire 7d").contains("전용"));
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

    #[test]
    fn order_ids_are_validated() {
        assert!(check_id("ord-123_ABC").is_ok());
        for bad in ["", "../accounts", "a/b", "a?x=1", "a b", "주문"] {
            assert!(check_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn kr_tick_prices_are_valid_for_etfs_too() {
        // ETF·ETN 호가: 2,000원 미만 1원, 이상 5원
        let etf_tick = |p: f64| if p < 2_000.0 { 1.0 } else { 5.0 };
        for base in [990.0, 1_999.0, 2_000.0, 4_990.0, 9_995.0, 33_335.0, 61_005.0, 250_000.0, 777_777.0] {
            for rate in [0.5, 1.0, 3.0, 7.5] {
                let p: f64 = take_profit_price(base, rate, true).parse().unwrap();
                assert_eq!(p % etf_tick(p), 0.0, "{base} +{rate}% → {p}");
                assert_eq!(p % tick(p, true), 0.0, "{base} +{rate}% → {p}");
            }
        }
    }

    #[test]
    fn strategy_args_strip_optional_name() {
        assert_eq!(strategy_args(&args("ma-cross 005930 10")).unwrap().positional, ["005930", "10"]);
        assert_eq!(strategy_args(&args("MA-CROSS aapl")).unwrap().positional, ["aapl"]);
        assert_eq!(strategy_args(&args("005930")).unwrap().positional, ["005930"]);
        assert!(strategy_args(&args("ma-cross")).is_err());
        assert!(strategy_args(&args("")).is_err());
    }

    #[test]
    fn strategy_periods_and_fee() {
        assert_eq!(periods(&args("x")).unwrap(), (DEFAULT_FAST, DEFAULT_SLOW));
        assert_eq!(periods(&args("x --fast 5 --slow 20")).unwrap(), (5, 20));
        assert!(periods(&args("x --fast 60 --slow 20")).is_err());
        assert!(periods(&args("x --fast 5 --slow 900")).is_err());
        assert!(parse(&["--fast".into(), "abc".into()]).is_err());
        assert!((fee_rate(&args("x")).unwrap() - DEFAULT_FEE_PCT / 100.0).abs() < 1e-12);
        assert!((fee_rate(&args("x --fee 0.25%")).unwrap() - 0.0025).abs() < 1e-12);
        assert_eq!(fee_rate(&args("x --fee 0")).unwrap(), 0.0);
        assert!(fee_rate(&args("x --fee 10")).is_err());
        assert!(fee_rate(&args("x --fee abc")).is_err());
    }

    #[test]
    fn strategy_buy_order_is_validated_before_auth() {
        let s = |x: &str| build_strategy_buy(&strategy_args(&args(x)).unwrap());
        let (b, _) = s("ma-cross 005930 10").unwrap();
        assert_eq!(
            (b["side"].as_str(), b["orderType"].as_str(), b["quantity"].as_str()),
            (Some("BUY"), Some("MARKET"), Some("10"))
        );
        let (b, _) = s("aapl --amount 100").unwrap();
        assert_eq!(b["orderAmount"], "100");
        let (b, _) = s("aapl 3 -p 190 --take-profit 5%").unwrap();
        assert_eq!(b["type"], "OTO");
        // 수량이 없거나, 지정가 없이 익절을 걸면 인증 전에 거부
        assert!(s("ma-cross 005930").is_err());
        assert!(s("aapl 3 --take-profit 5%").is_err());
    }

    fn candle(ts: &str, c: f64) -> Candle {
        Candle { ts: ts.into(), o: c, h: c, l: c, c, v: 0.0 }
    }

    #[test]
    fn signal_report_lines() {
        let m = MaCross { fast_now: 101.0, slow_now: 100.0, fast_prev: 99.0, slow_prev: 100.0, signal: Signal::Buy };
        let r = signal_report("005930", 20, 60, &m, &candle("2026-12-14T00:00:00+09:00", 70_000.0));
        assert!(r.contains("기준 2026-12-14 종가 70000"), "{r}");
        assert!(r.contains("20일선  101  (전일 99)"), "{r}");
        assert!(r.contains("골든크로스"), "{r}");
        let m = MaCross { signal: Signal::Hold, ..m };
        let r = signal_report("AAPL", 20, 60, &m, &candle("2026-12-12T00:00:00-05:00", 190.5));
        assert!(r.contains("관망") && r.contains("상승 추세") && r.contains("101.00"), "{r}");
    }

    #[test]
    fn backtest_report_lists_trades() {
        let bt = Backtest {
            trades: vec![
                Trade {
                    entry_ts: "2026-01-02T00:00:00+09:00".into(),
                    entry: 100.0,
                    exit_ts: "2026-02-02T00:00:00+09:00".into(),
                    exit: 110.0,
                    ret: 0.098,
                    open: false,
                },
                Trade {
                    entry_ts: "2026-03-02T00:00:00+09:00".into(),
                    entry: 120.0,
                    exit_ts: "2026-04-01T00:00:00+09:00".into(),
                    exit: 118.0,
                    ret: -0.018,
                    open: true,
                },
            ],
            total: 0.078,
            buy_hold: 0.18,
            mdd: 0.05,
            buy_hold_mdd: 0.2,
            from: "2025-12-01T00:00:00+09:00".into(),
            to: "2026-04-01T00:00:00+09:00".into(),
        };
        let r = backtest_report("005930", 20, 60, 0.001, 500, &bt);
        assert!(r.contains("2025-12-01 ~ 2026-04-01"), "{r}");
        assert!(r.contains("매매 2회 (이익 1 / 손실 0, 1회 보유 중)"), "{r}");
        assert!(r.contains("2026-01-02 매수 100 → 2026-02-02 매도 110  +9.8%"), "{r}");
        assert!(r.contains("보유 중 (2026-04-01 종가 118)"), "{r}");
        assert!(r.contains("+18.0%") && r.contains("-20.0%"), "{r}");
    }
}

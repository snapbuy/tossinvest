//! 변동성(표준편차) 기준 익절: `--take-profit sigma` / `take-profit <종목> sigma`
//!
//! 최근 250거래일 일간 종가 수익률(전일 대비)의 표본 표준편차 σ를 구해,
//! 비용(왕복 수수료·세금)을 빼고도 k×σ 만큼 남도록 익절 감시가를 정한다.
//!
//!   감시가 = 매수가(기준가) × (1 + 왕복 비용) × (1 + k×σ)   → 호가 단위로 올림
//!
//! `toss-ticker prob`의 목표 매도가와 같은 식이고, σ는 `toss-ticker histo`의 표준편차와 같은 정의다.
//! 끝난 봉만 쓴다(장중의 오늘 봉은 뺌). 토스 조건주문은 감시가를 절대 가격으로만 받으므로
//! σ는 주문을 등록하는 순간 한 번 계산해 고정한다 (이후 변동성이 바뀌어도 감시가는 그대로).

use anyhow::{anyhow, bail, Result};
use toss_ticker::{candles::Candle, is_kr, normalize_code, prob};

use std::time::Duration;

use serde_json::{json, Value};

use crate::{
    api::{client_order_id, Api, COND_PATH},
    cli::{confirm, expire_date, is_all, percent, today_kst, Args, USAGE},
    cond::{build_oto, build_take_profit, place_oto, print_cond_dry_run},
    order::{held_quantity, print_dry_run},
    price::{fmt_price, take_profit_price, tick},
    strategy::date,
};

/// σ를 계산할 일간 수익률 개수 (거래일) 기본값. `sd 30 <종목>`이나 `--days 30`으로 바꾼다
pub const SIGMA_DAYS: usize = 250;
/// 산출기간 허용 범위 (거래일)
pub const SIGMA_DAYS_RANGE: std::ops::RangeInclusive<usize> = 10..=1000;
/// 상장 직후처럼 일봉이 적으면 σ가 불안정하므로 이보다 적으면 거부 (산출기간이 더 짧으면 그 기간만큼)
pub const MIN_RETURNS: usize = 60;

/// σ 산출기간: --days, 없으면 250
pub fn sigma_days(a: &Args) -> Result<usize> {
    let d = a.days.unwrap_or(SIGMA_DAYS);
    if !SIGMA_DAYS_RANGE.contains(&d) {
        bail!("σ 산출기간은 {}~{}거래일로 지정하세요: {d}", SIGMA_DAYS_RANGE.start(), SIGMA_DAYS_RANGE.end());
    }
    Ok(d)
}

/// `sd 30 <종목> ...` / `sdma 30 <종목> ...`: 맨 앞 숫자(4자리 이하)를 σ 산출기간으로 떼어 --days에 넣는다.
/// 국내 종목코드는 6자리라 겹치지 않는다. 종목 하나만 있으면 그대로 둔다.
pub fn take_days_prefix(a: &mut Args) -> Result<()> {
    let is_days =
        a.positional.len() >= 2 && a.positional[0].len() <= 4 && a.positional[0].chars().all(|c| c.is_ascii_digit());
    if is_days {
        if a.days.is_some() {
            bail!("σ 산출기간을 두 번 지정했습니다 ({}와 --days)", a.positional[0]);
        }
        a.days = Some(a.positional.remove(0).parse()?);
    }
    sigma_days(a).map(|_| ())
}

/// --take-profit 값: 고정 수익률(%) 또는 σ 배수
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TpSpec {
    Pct(f64),
    Sigma(f64),
}

/// "3", "3%" → Pct(3). "sigma", "sd", "σ", "1.5sigma", "2sd" → Sigma(k)
pub fn parse_tp(s: &str) -> Result<TpSpec> {
    let t = s.trim().to_lowercase();
    for suffix in ["sigma", "std", "sd", "σ"] {
        if let Some(k) = t.strip_suffix(suffix) {
            let k = k.trim().trim_end_matches(['x', '*']);
            let k: f64 = if k.is_empty() {
                1.0
            } else {
                k.parse().map_err(|_| anyhow!("σ 배수는 숫자여야 합니다 (예: sigma, 1.5sigma): {s}"))?
            };
            if !(k > 0.0 && k <= 10.0) {
                bail!("σ 배수는 0보다 크고 10 이하여야 합니다: {s}");
            }
            return Ok(TpSpec::Sigma(k));
        }
    }
    Ok(TpSpec::Pct(percent(s)?))
}

/// 왕복 비용(%) : --fee가 있으면 그 값, 없으면 prob와 같은 기본값 (국내 0.23 = 거래세 0.20 + 수수료, 해외 0.2)
pub fn fee_pct(fee: Option<&str>, kr: bool) -> Result<f64> {
    let Some(s) = fee else { return Ok(prob::default_fee(kr)) };
    let r: f64 = s.trim().trim_end_matches('%').parse().map_err(|_| anyhow!("--fee는 % 숫자 (예: 0.23): {s}"))?;
    if !(0.0..=5.0).contains(&r) {
        bail!("--fee는 0~5% 사이로 지정하세요: {s}");
    }
    Ok(r)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SigmaTp {
    pub k: f64,
    /// 일간 수익률 표본 표준편차 (%)
    pub std: f64,
    /// 수익률 개수
    pub n: usize,
    pub from: String,
    pub to: String,
    /// 왕복 비용 (%)
    pub fee: f64,
}

impl SigmaTp {
    /// 기준가 대비 감시가 수익률(%) = (1+비용)(1+kσ) - 1
    pub fn rate(&self) -> f64 {
        (prob::multiple(self.k * self.std, self.fee) - 1.0) * 100.0
    }

    /// 확인 화면용 한 줄: "+1.85% (250일 σ 1.62% + 비용 0.23%)"
    pub fn label(&self) -> String {
        let k = if self.k == 1.0 { String::new() } else { format!("{}×", self.k) };
        format!("+{:.2}% ({}일 {k}σ {:.2}% + 비용 {}%)", self.rate(), self.n, self.k * self.std, self.fee)
    }

    /// `sd <종목>`(수량 없음) 출력: σ 한 줄
    pub fn sigma_line(&self, symbol: &str) -> String {
        format!("{symbol} {}일 σ {:.2}% ({} ~ {})", self.n, self.std, date(&self.from), date(&self.to))
    }

    pub fn detail(&self, symbol: &str) -> String {
        format!(
            "{symbol} 변동성 익절: {} ~ {} 일간 수익률 {}개의 표준편차 σ = {:.2}%\n  \
             목표: 비용 {}%를 빼고 {}σ = {:.2}% 수익 → 감시가 = 기준가 × (1+{}%) × (1+{:.2}%) = 기준가 +{:.2}%",
            date(&self.from),
            date(&self.to),
            self.n,
            self.std,
            self.fee,
            self.k,
            self.k * self.std,
            self.fee,
            self.k * self.std,
            self.rate()
        )
    }
}

/// 오래된 봉이 먼저인 일봉 → 최근 days개 일간 수익률의 σ
pub fn sigma_from_candles(cs: &[Candle], k: f64, fee: f64, days: usize) -> Option<SigmaTp> {
    let start = cs.len().saturating_sub(days + 1);
    let cs = &cs[start..];
    let rs: Vec<(&str, f64)> =
        cs.windows(2).filter(|w| w[0].c > 0.0).map(|w| (w[1].ts.as_str(), (w[1].c / w[0].c - 1.0) * 100.0)).collect();
    if rs.len() < MIN_RETURNS.min(days) {
        return None;
    }
    let n = rs.len() as f64;
    let mean = rs.iter().map(|r| r.1).sum::<f64>() / n;
    let std = (rs.iter().map(|r| (r.1 - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt();
    if std.is_nan() || std <= 0.0 {
        return None;
    }
    Some(SigmaTp { k, std, n: rs.len(), from: rs[0].0.to_string(), to: rs[rs.len() - 1].0.to_string(), fee })
}

/// 일봉을 받아 σ 익절 수익률 계산 (끝난 봉만)
pub async fn fetch_sigma(api: &mut Api, symbol: &str, k: f64, fee: f64, days: usize) -> Result<SigmaTp> {
    let cs = crate::strategy::signal_candles(api, symbol, days + 1, false).await?;
    let min = MIN_RETURNS.min(days);
    sigma_from_candles(&cs, k, fee, days).ok_or_else(|| {
        anyhow!("{symbol}: 일봉이 {}개뿐이라 표준편차를 계산할 수 없습니다 (수익률 {min}개 이상 필요)", cs.len())
    })
}

/// `sd [기간] <종목> [수량] [-p 가격]`: 수량이 없으면 σ 값만 보여 주고,
/// 수량이 있으면 지정가(기본 현재가) 매수 + 체결 후 σ 익절 매도(OTO) 조건주문을 낸다
pub async fn sd(api: &mut Api, a: &Args) -> Result<()> {
    let symbol = normalize_code(a.positional.first().ok_or_else(|| anyhow!("종목이 필요합니다\n\n{USAGE}"))?);
    if a.positional.len() > 2 {
        bail!("인자가 너무 많습니다: {:?} (sd <종목> [수량] [-p 가격])", &a.positional[2..]);
    }
    if a.amount.is_some() || a.tif.is_some() || a.market || a.base.is_some() {
        bail!("sd에는 --amount·--tif·--market·--base를 쓸 수 없습니다 (지정가 수량 매수만, 토스 OTO는 지정가 전용)");
    }
    let k = match a.take_profit.as_deref().map(parse_tp).transpose()? {
        None => 1.0,
        Some(TpSpec::Sigma(k)) => k,
        Some(TpSpec::Pct(_)) => bail!("sd의 --take-profit은 σ 배수만 받습니다 (예: 1.5sigma)"),
    };
    let kr = is_kr(&symbol);
    let currency = if kr { "KRW" } else { "USD" };
    let fee = fee_pct(a.fee.as_deref(), kr)?;
    // 주문 입력(수량·가격)은 일봉을 받기 전에 확인
    let price_arg = a.price.as_deref().map(|p| crate::cli::decimal(p, "가격")).transpose()?;
    let qty = a.positional.get(1).map(|q| crate::cli::decimal(q, "수량")).transpose()?;
    if qty.as_deref().is_some_and(|q| q.contains('.')) {
        bail!("sd 매수는 정수 수량만 가능합니다 (조건주문)");
    }
    let expire = expire_date(a.expire.as_deref(), today_kst())?;

    let s = fetch_sigma(api, &symbol, k, fee, sigma_days(a)?).await?;
    // 수량이 없으면 σ 값만 보여 주고 끝 (주문 없음)
    let Some(qty) = qty else {
        println!("{}", s.sigma_line(&symbol));
        return Ok(());
    };
    println!("{}", s.detail(&symbol));

    let price = match price_arg {
        Some(p) => p,
        None => {
            let v = api.get("/api/v1/prices", &[("symbols", &symbol)], None).await?;
            let last: f64 = v[0]["lastPrice"]
                .as_str()
                .and_then(|p| p.replace(',', "").parse().ok())
                .filter(|p: &f64| *p > 0.0)
                .ok_or_else(|| anyhow!("{symbol} 현재가를 받지 못했습니다. -p 가격으로 매수가를 지정하세요"))?;
            let t = tick(last, kr);
            fmt_price((last / t).round() * t, kr)
        }
    };
    let tp = take_profit_price(price.parse()?, s.rate(), kr);
    let src = if a.price.is_some() { "지정가" } else { "현재가" };
    println!("  {src} {price} {currency}에 사면 → {tp} {currency}에 자동 매도 ({})", s.label());

    let args = Args {
        positional: vec![symbol, qty],
        price: Some(price),
        take_profit: Some(format!("{k}sigma")),
        tif: None,
        ..a.clone()
    };
    let (body, summary) = build_oto(&args, &client_order_id(), &expire, Some(&s))?;
    place_oto(api, &args, body, summary).await
}

/// sdma 전량 매수 수량 계산 때 시장가 체결가 상승·비용에 대비해 남겨 두는 여유 (%)
pub const SDMA_BUFFER_PCT: f64 = 1.0;
/// sdma 시장가 매수 체결을 기다리는 최대 시간
pub const SDMA_FILL_WAIT: Duration = Duration::from_secs(60);

/// 매수가능 금액으로 살 수 있는 정수 수량: floor(현금 / (현재가 × (1 + 여유 + 비용)))
pub fn all_in_qty(cash: f64, last: f64, fee_pct: f64) -> u64 {
    if !(cash > 0.0 && last > 0.0) {
        return 0;
    }
    (cash / (last * (1.0 + (SDMA_BUFFER_PCT + fee_pct) / 100.0))).floor() as u64
}

/// 주문 조회 응답 → (체결수량, 끝난 주문인지)
pub fn fill_state(o: &Value) -> (f64, bool) {
    let n = |v: &Value| v.as_str().and_then(|s| s.replace(',', "").parse::<f64>().ok()).unwrap_or(0.0);
    let filled = n(&o["execution"]["filledQuantity"]);
    let qty = n(&o["quantity"]);
    let status = o["status"].as_str().unwrap_or_default().to_uppercase();
    let done = (qty > 0.0 && filled >= qty)
        || ["CANCEL", "REJECT", "EXPIRE", "FAIL", "CLOSED"].iter().any(|w| status.contains(w))
        || (status.contains("FILLED") && !status.contains("PARTIAL"));
    (filled, done)
}

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.replace(',', "").parse::<f64>().ok())
}

/// `sdma <종목> [수량|all]`: 시장가로 (기본 매수가능 금액 전부) 사고, 체결되면 보유수량 전부를
/// 평균단가 × (1+비용) × (1+σ) 지정가 매도 조건주문으로 자동 등록한다. 확인(`y`)은 한 번에 받는다.
pub async fn sdma(api: &mut Api, a: &Args) -> Result<()> {
    let symbol = normalize_code(a.positional.first().ok_or_else(|| anyhow!("종목이 필요합니다\n\n{USAGE}"))?);
    if a.positional.len() > 2 {
        bail!("인자가 너무 많습니다: {:?} (sdma <종목> [수량|all] [--amount 금액])", &a.positional[2..]);
    }
    if a.price.is_some() || a.tif.is_some() || a.market || a.base.is_some() {
        bail!("sdma는 시장가 매수 전용이라 -p·--tif·--market·--base를 받지 않습니다 (지정가는 `sd`)");
    }
    let k = match a.take_profit.as_deref().map(parse_tp).transpose()? {
        None => 1.0,
        Some(TpSpec::Sigma(k)) => k,
        Some(TpSpec::Pct(_)) => bail!("sdma의 --take-profit은 σ 배수만 받습니다 (예: 1.5sigma)"),
    };
    let kr = is_kr(&symbol);
    let want = a.positional.get(1).filter(|s| !is_all(s)).map(|q| crate::cli::decimal(q, "수량")).transpose()?;
    let amount_arg = a.amount.as_deref().filter(|s| !is_all(s)).map(|m| crate::cli::decimal(m, "금액")).transpose()?;
    if want.is_some() && a.amount.is_some() {
        bail!("수량과 --amount는 함께 쓸 수 없습니다");
    }
    if kr && (a.amount.is_some() || want.as_deref().is_some_and(|q| q.contains('.'))) {
        bail!("국내 주식은 소수점·금액 주문이 안 됩니다 (정수 수량만)");
    }
    let currency = if kr { "KRW" } else { "USD" };
    let fee = fee_pct(a.fee.as_deref(), kr)?;
    let expire = expire_date(a.expire.as_deref(), today_kst())?;

    let s = fetch_sigma(api, &symbol, k, fee, sigma_days(a)?).await?;
    println!("{}", s.detail(&symbol));

    let account = api.account(a.account).await?;
    let last = api
        .get("/api/v1/prices", &[("symbols", &symbol)], None)
        .await
        .ok()
        .and_then(|v| num(&v[0]["lastPrice"]))
        .filter(|p| *p > 0.0)
        .ok_or_else(|| anyhow!("{symbol} 현재가를 받지 못했습니다"))?;
    let cash_s = api
        .get("/api/v1/buying-power", &[("currency", currency)], Some(account))
        .await
        .ok()
        .and_then(|v| v["cashBuyingPower"].as_str().map(String::from));
    let cash = cash_s.as_deref().and_then(|c| c.replace(',', "").parse::<f64>().ok());
    let held_before: f64 = api
        .get("/api/v1/holdings", &[("symbol", &symbol)], Some(account))
        .await
        .ok()
        .and_then(|v| held_quantity(&v, &symbol))
        .and_then(|q| q.replace(',', "").parse().ok())
        .unwrap_or(0.0);

    // 매수 방법: 국내는 정수 수량, 미국은 정수 수량 또는 금액(소수점 주식)
    let order = match (&want, &amount_arg) {
        (Some(q), _) if !q.contains('.') => BuyAs::Qty(q.clone()),
        // 미국 소수점 수량: 토스는 소수점 매수를 금액 주문으로만 받으므로 현재가로 금액을 환산
        (Some(q), _) => BuyAs::Amount(floor_cents(q.parse::<f64>()? * last), format!("약 {q}주어치")),
        (None, Some(m)) => BuyAs::Amount(m.clone(), String::new()),
        (None, None) => {
            let cash = cash.ok_or_else(|| anyhow!("매수가능 금액을 조회하지 못했습니다. 수량을 지정하세요"))?;
            if kr {
                let q = all_in_qty(cash, last, fee);
                if q == 0 {
                    bail!(
                        "매수가능 {} {currency}로는 {symbol}을(를) 1주도 살 수 없습니다 (현재가 {})",
                        cash_s.as_deref().unwrap_or("-"),
                        fmt_price(last, kr)
                    );
                }
                BuyAs::Qty(q.to_string())
            } else {
                let m = floor_cents(all_in_amount(cash, fee));
                if m.parse::<f64>().unwrap_or(0.0) < 1.0 {
                    bail!("매수가능 금액이 부족합니다 ({} USD)", cash_s.as_deref().unwrap_or("-"));
                }
                BuyAs::Amount(m, "매수가능 금액 전부, 소수점 주식".to_string())
            }
        }
    };
    let mut buy = json!({ "clientOrderId": client_order_id(), "symbol": symbol, "side": "BUY", "orderType": "MARKET" });
    let (what, est) = match &order {
        BuyAs::Qty(q) => {
            buy["quantity"] = json!(q);
            let note = if want.is_none() {
                format!(" (매수가능 금액 전부, 여유 {SDMA_BUFFER_PCT}%+비용 남김)")
            } else {
                String::new()
            };
            (format!("시장가 {q}주{note}"), last * q.parse::<f64>().unwrap_or(0.0))
        }
        BuyAs::Amount(m, note) => {
            buy["orderAmount"] = json!(m);
            let note = if note.is_empty() { String::new() } else { format!(" ({note})") };
            (format!("시장가 ${m}어치{note}"), m.parse().unwrap_or(0.0))
        }
    };
    if a.high_value {
        buy["confirmHighValueOrder"] = json!(true);
    }
    let est_tp = take_profit_price(last, s.rate(), kr);

    println!("\n\x1b[35m━━━━━━━━━━ σ 익절 시장가 매수 확인 (sdma) ━━━━━━━━━━\x1b[0m");
    println!("  종목      {symbol}");
    println!("  1) 매수    \x1b[31m{what}\x1b[0m");
    println!("  2) 매도    체결되면 보유수량 전부를 평균단가 {} 매도 조건주문으로 자동 등록", s.label());
    println!("             정수 주식은 감시가 지정가 매도, 소수점 부분은 감시가 도달 시 시장가 매도");
    println!("  현재가    {} {currency} → 이 값에 체결되면 감시가 약 {est_tp} {currency}", fmt_price(last, kr));
    println!("  예상금액  약 {est:.2} {currency} (시장가라 달라질 수 있음)");
    println!("  매수가능  {} {currency}", cash_s.as_deref().unwrap_or("-"));
    if held_before > 0.0 {
        println!("  \x1b[33m주의: 이미 {held_before}주 보유 중입니다. 매도는 기존 보유분까지 합친 전량, 합친 평균단가 기준입니다\x1b[0m");
    }
    if matches!(order, BuyAs::Amount(..)) {
        println!("  \x1b[33m주의: 소수점(금액) 매수는 미국 정규장 중에만 됩니다. 소수점 조건주문은 거절될 수 있으며, 그때는 안내를 따라 직접 파세요\x1b[0m");
    }
    println!("  만료일    {expire} (매도 조건주문)");
    println!("  계좌      accountSeq {account}");
    println!("\x1b[35m━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\x1b[0m");

    if a.dry_run {
        print_dry_run(&buy)?;
        println!("(체결 후) POST {COND_PATH}: 보유수량 전부, 평균단가 +{:.2}%에 매도", s.rate());
        return Ok(());
    }
    if !confirm("\n시장가 매수 후 익절 매도 조건주문까지 자동으로 등록할까요?")? {
        println!("취소했습니다. 주문을 보내지 않았습니다.");
        return Ok(());
    }

    let r = api.post("/api/v1/orders", account, &buy).await?;
    let order_id = r["orderId"].as_str().unwrap_or_default().to_string();
    println!("\n매수 주문 접수됨  orderId {order_id}");

    // 체결 대기: 주문 조회로 끝났는지 보고, 마지막엔 보유수량이 늘었는지로 확인
    let manual = format!("toss-order take-profit {symbol} {k}sigma all");
    if let Ok(id) = crate::cli::check_id(&order_id) {
        let path = format!("/api/v1/orders/{id}");
        let started = std::time::Instant::now();
        while started.elapsed() < SDMA_FILL_WAIT {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if let Ok(o) = api.get(&path, &[], Some(account)).await {
                if fill_state(&o).1 {
                    break;
                }
            }
        }
    }
    let h = api.get("/api/v1/holdings", &[("symbol", &symbol)], Some(account)).await?;
    let item = h["items"]
        .as_array()
        .and_then(|v| v.iter().find(|i| i["symbol"].as_str().map(normalize_code).as_deref() == Some(symbol.as_str())))
        .cloned()
        .unwrap_or(Value::Null);
    let held = num(&item["quantity"]).unwrap_or(0.0);
    let avg = num(&item["averagePurchasePrice"]).filter(|p| *p > 0.0);
    if held <= held_before + 1e-9 {
        println!(
            "\x1b[33m{}초 안에 체결이 확인되지 않아 익절 조건주문은 등록하지 않았습니다 (장 시작 전이면 장 시작 후 체결됩니다).\x1b[0m\n  체결 확인 후 직접 등록하세요: {manual}",
            SDMA_FILL_WAIT.as_secs()
        );
        return Ok(());
    }
    println!("체결 확인: 보유 {held_before} → {held}주");
    let Some(avg) = avg else {
        println!(
            "\x1b[33m평균단가를 확인하지 못해 익절 조건주문을 등록하지 않았습니다.\x1b[0m\n  직접 등록하세요: {manual}"
        );
        return Ok(());
    };

    let (whole, frac) = split_qty(held);
    let tp = take_profit_price(avg, s.rate(), kr);
    println!("  평균단가 {} → 감시가 {tp} {currency} ({})", fmt_price(avg, kr), s.label());
    let mut failed = None;
    if let Some(q) = &whole {
        let body = build_take_profit(&symbol, q, avg, s.rate(), false, &expire, &client_order_id());
        match api.post(COND_PATH, account, &body).await {
            Ok(r) => println!(
                "익절 조건주문 등록됨: {q}주 {tp} {currency} 지정가 매도, ~{expire}  ({})",
                r["conditionalOrderId"].as_str().unwrap_or("-")
            ),
            Err(e) => {
                let _ = print_cond_dry_run(&body);
                failed = Some(e.context(format!(
                    "매수는 체결됐지만 익절 조건주문 등록에 실패했습니다. 직접 등록하세요: {manual}"
                )));
            }
        }
    }
    if let Some(q) = &frac {
        let body = build_take_profit(&symbol, q, avg, s.rate(), true, &expire, &client_order_id());
        match api.post(COND_PATH, account, &body).await {
            Ok(r) => println!(
                "익절 조건주문 등록됨: 소수점 {q}주 {tp} {currency} 도달 시 시장가 매도, ~{expire}  ({})",
                r["conditionalOrderId"].as_str().unwrap_or("-")
            ),
            Err(e) => println!(
                "\x1b[33m소수점 {q}주는 조건주문이 거절됐습니다 ({e:#}).\n  {tp} {currency} 이상이 되면 정규장(종료 1시간 전까지)에 직접 파세요: toss-order sell {symbol} {q}\x1b[0m"
            ),
        }
    }
    match failed {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// sdma 매수 방법
enum BuyAs {
    /// 정수 수량
    Qty(String),
    /// 금액 (미국 소수점), 확인 화면 설명
    Amount(String, String),
}

/// 미국 전액 매수 금액: 매수가능 금액에서 매수 쪽 비용(왕복 비용의 절반)을 남긴다
pub fn all_in_amount(cash: f64, fee_pct: f64) -> f64 {
    cash / (1.0 + fee_pct / 2.0 / 100.0)
}

/// 달러 금액을 센트 단위로 내림한 문자열 ("123.45", "100")
pub fn floor_cents(x: f64) -> String {
    let c = (x * 100.0 + 1e-6).floor() as i64;
    if c % 100 == 0 {
        format!("{}", c / 100)
    } else {
        format!("{}.{:02}", c / 100, c % 100)
    }
}

/// 보유수량 → (정수 부분, 소수 부분) 문자열. 없는 쪽은 None. 소수는 6자리에서 내림
pub fn split_qty(held: f64) -> (Option<String>, Option<String>) {
    let whole = held.floor();
    let frac = ((held - whole) * 1e6 + 1e-6).floor() / 1e6;
    let w = (whole >= 1.0).then(|| format!("{whole}"));
    let f = (frac > 0.0).then(|| {
        let s = format!("{frac:.6}");
        s.trim_end_matches('0').to_string()
    });
    (w, f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tp_forms() {
        assert_eq!(parse_tp("3%").unwrap(), TpSpec::Pct(3.0));
        assert_eq!(parse_tp("2.5").unwrap(), TpSpec::Pct(2.5));
        for s in ["sigma", "SIGMA", "sd", "σ", "std", "1sigma", "1x sd"] {
            assert_eq!(parse_tp(s).unwrap(), TpSpec::Sigma(1.0), "{s}");
        }
        assert_eq!(parse_tp("1.5sigma").unwrap(), TpSpec::Sigma(1.5));
        assert_eq!(parse_tp("2σ").unwrap(), TpSpec::Sigma(2.0));
        for bad in ["0sigma", "-1sd", "abcsd", "11sigma", "abc", "0"] {
            assert!(parse_tp(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fee_defaults_and_override() {
        assert_eq!(fee_pct(None, true).unwrap(), 0.23);
        assert_eq!(fee_pct(None, false).unwrap(), 0.2);
        assert_eq!(fee_pct(Some("0.1%"), true).unwrap(), 0.1);
        assert!(fee_pct(Some("9"), true).is_err());
    }

    fn candles(closes: &[f64]) -> Vec<Candle> {
        closes
            .iter()
            .enumerate()
            .map(|(i, &c)| Candle {
                ts: format!("2026-01-{:02}T00:00:00+09:00", i % 28 + 1),
                o: c,
                h: c,
                l: c,
                c,
                v: 0.0,
            })
            .collect()
    }

    #[test]
    fn sigma_uses_last_250_returns() {
        // +1%, -1% 를 번갈아: 수익률 표준편차 ≈ 1%
        let mut closes = vec![100.0];
        for i in 0..400 {
            let last = *closes.last().unwrap();
            closes.push(if i % 2 == 0 { last * 1.01 } else { last * 0.99 });
        }
        // 앞쪽에 큰 변동을 넣어도 최근 250개만 쓰면 영향 없음
        closes[1] = 200.0;
        let s = sigma_from_candles(&candles(&closes), 1.0, 0.23, SIGMA_DAYS).unwrap();
        assert_eq!(s.n, SIGMA_DAYS);
        assert!((s.std - 1.0).abs() < 0.01, "{}", s.std);
        // (1.0023)(1+σ) - 1
        assert!((s.rate() - ((1.0023 * (1.0 + s.std / 100.0)) - 1.0) * 100.0).abs() < 1e-12);
        let s2 = sigma_from_candles(&candles(&closes), 2.0, 0.0, SIGMA_DAYS).unwrap();
        assert!((s2.rate() - 2.0 * s2.std).abs() < 1e-12);
        assert!(s.label().contains("250일 σ") && s2.label().contains("2×σ"), "{} / {}", s.label(), s2.label());
    }

    #[test]
    fn oto_body_uses_sigma_target() {
        let a = crate::cli::tests::args("005930 10 -p 70000 --take-profit sigma");
        let s = SigmaTp { k: 1.0, std: 2.0, n: 250, from: "a".into(), to: "b".into(), fee: 0.23 };
        // 70000 × 1.0023 × 1.02 = 71563.... → 100원 단위 올림 71600
        let (b, summary) = build_oto(&a, "cid", "2027-01-09", Some(&s)).unwrap();
        assert_eq!(b["second"]["triggerPrice"], "71600");
        assert_eq!(b["second"]["orderPrice"], "71600");
        assert_eq!(b["first"]["orderPrice"], "70000");
        assert!(summary.contains("250일 σ 2.00% + 비용 0.23%"), "{summary}");
        // σ를 아직 모르면 검증만 하고 감시가는 비워 둔다
        let (b, _) = build_oto(&a, "cid", "2027-01-09", None).unwrap();
        assert_eq!(b["second"]["triggerPrice"], "?");
        // 지정가 없는 σ 익절은 인증 전에 거부
        assert!(build_oto(&crate::cli::tests::args("005930 10 --tp sd"), "cid", "2027-01-09", None).is_err());
    }

    #[test]
    fn all_in_quantity_leaves_buffer() {
        // 1,000,000원 / (70,000 × 1.0123) = 14.11 → 14주
        assert_eq!(all_in_qty(1_000_000.0, 70_000.0, 0.23), 14);
        assert_eq!(all_in_qty(70_000.0, 70_000.0, 0.23), 0); // 딱 1주 값이면 여유가 없어 0
        assert_eq!(all_in_qty(0.0, 100.0, 0.2), 0);
        assert_eq!(all_in_qty(1000.0, 0.0, 0.2), 0);
    }

    #[test]
    fn fractional_helpers() {
        assert_eq!(floor_cents(123.456), "123.45");
        assert_eq!(floor_cents(100.0), "100");
        assert_eq!(floor_cents(0.999), "0.99");
        assert_eq!(floor_cents(10.1), "10.10");
        assert!((all_in_amount(1000.0, 0.2) - 1000.0 / 1.001).abs() < 1e-9);
        assert_eq!(split_qty(3.25), (Some("3".into()), Some("0.25".into())));
        assert_eq!(split_qty(5.0), (Some("5".into()), None));
        assert_eq!(split_qty(0.123456789), (None, Some("0.123456".into())));
        assert_eq!(split_qty(0.0), (None, None));
    }

    #[test]
    fn fill_state_detects_done() {
        let o = |q: &str, f: &str, st: &str| json!({"quantity": q, "status": st, "execution": {"filledQuantity": f}});
        assert_eq!(fill_state(&o("10", "10", "OPEN")), (10.0, true));
        assert_eq!(fill_state(&o("10", "3", "PARTIALLY_FILLED")), (3.0, false));
        assert_eq!(fill_state(&o("10", "0", "OPEN")), (0.0, false));
        assert_eq!(fill_state(&o("10", "0", "REJECTED")), (0.0, true));
        assert_eq!(fill_state(&o("10", "0", "FILLED")), (0.0, true));
        assert_eq!(fill_state(&json!({})), (0.0, false));
    }

    #[test]
    fn sigma_period_can_be_shortened() {
        let mut closes = vec![100.0];
        for i in 0..300 {
            let last = *closes.last().unwrap();
            // 최근 30일만 ±3%, 그 전은 ±1%
            let r = if i >= 270 { 0.03 } else { 0.01 };
            closes.push(if i % 2 == 0 { last * (1.0 + r) } else { last * (1.0 - r) });
        }
        let s30 = sigma_from_candles(&candles(&closes), 1.0, 0.0, 30).unwrap();
        assert_eq!(s30.n, 30);
        assert!((s30.std - 3.0).abs() < 0.1, "{}", s30.std);
        assert!(s30.label().contains("30일 σ"), "{}", s30.label());
        assert!(s30.sigma_line("005930").starts_with("005930 30일 σ 3.0"), "{}", s30.sigma_line("005930"));
        // 30일이면 수익률 30개만 있어도 됨
        assert!(sigma_from_candles(&candles(&closes[..31]), 1.0, 0.0, 30).is_some());
        assert!(sigma_from_candles(&candles(&closes[..30]), 1.0, 0.0, 30).is_none());
    }

    #[test]
    fn days_prefix() {
        let t = |s: &str| {
            let mut a = crate::cli::tests::args(s);
            take_days_prefix(&mut a).map(|_| (a.days, a.positional))
        };
        assert_eq!(t("30 005930").unwrap(), (Some(30), vec!["005930".to_string()]));
        assert_eq!(t("120 aapl 3").unwrap(), (Some(120), vec!["aapl".to_string(), "3".to_string()]));
        assert_eq!(t("005930 10").unwrap(), (None, vec!["005930".to_string(), "10".to_string()]));
        assert_eq!(t("005930").unwrap(), (None, vec!["005930".to_string()]));
        assert_eq!(t("005930 --days 60").unwrap().0, Some(60));
        assert!(t("5 005930").is_err()); // 10거래일 미만
        assert!(t("30 005930 --days 60").is_err()); // 두 번 지정
        assert!(t("005930 --days 2000").is_err());
    }

    #[test]
    fn sigma_needs_enough_history() {
        let closes: Vec<f64> = (0..MIN_RETURNS).map(|i| 100.0 + (i % 3) as f64).collect();
        assert!(sigma_from_candles(&candles(&closes), 1.0, 0.2, SIGMA_DAYS).is_none()); // 수익률 59개
        let closes: Vec<f64> = (0..=MIN_RETURNS).map(|i| 100.0 + (i % 3) as f64).collect();
        assert_eq!(sigma_from_candles(&candles(&closes), 1.0, 0.2, SIGMA_DAYS).unwrap().n, MIN_RETURNS);
        assert!(sigma_from_candles(&candles(&[100.0; 100]), 1.0, 0.2, SIGMA_DAYS).is_none());
        // 변동 0
    }
}

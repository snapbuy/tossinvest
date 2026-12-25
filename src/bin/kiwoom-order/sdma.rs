//! `kiwoom-order sdma [기간] <종목> [수량|all]`: 시장가 매수 → 체결 확인 → 보유 전량 σ 익절 지정가 매도
//!
//! `toss-order sdma`와 같은 흐름·같은 식이다. 매도가 = 평균단가 × (1 + 왕복 비용) × (1 + k×σ), 호가 단위로 올림.
//! 다른 점은 키움 REST API에 조건주문(감시 주문)이 없어서, 목표가에 일반 지정가 매도를 바로 내 둔다는 것이다.
//! 지정가 주문은 당일만 유효하므로 그날 체결되지 않으면 다음 거래일에 다시 내야 한다.
//!
//! 확인 `y`는 매수 전에 한 번 받고 매도까지 이어서 보낸다. 매수가 거절되면 아무것도 남지 않고,
//! 매수 결과를 알 수 없거나 체결을 확인하지 못하면 매도는 내지 않고 직접 할 일을 안내한다.

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use toss_ticker::book_box::fmt_qty;
use toss_ticker::kiwoom::{is_kr_code, Rejected, TokenManager};
use toss_ticker::kiwoom_rest::{completed_daily, quote, Quote};
use toss_ticker::order_safety::{confirm, Action, Journal};
use toss_ticker::price::{fmt_price, take_profit_price};
use toss_ticker::sigma::{
    all_in_qty, fee_pct, sigma_from_candles, sigma_mult, SigmaTp, MIN_RETURNS, SDMA_BUFFER_PCT, SDMA_FILL_WAIT,
    SIGMA_DAYS, SIGMA_DAYS_RANGE,
};

use crate::api::{kr_code, kr_holdings, money, num, query, text, us_holdings, KR_ACNT, US_ACNT};
use crate::order::{check_exchange, check_symbol, order_call, print_dry_run, same_no, send, Qty, Req, Side};

#[derive(Debug, Clone, PartialEq)]
pub struct SdmaReq {
    pub symbol: String,
    /// None이면 살 수 있는 만큼 전부
    pub qty: Option<u64>,
    pub days: usize,
    /// σ 배수
    pub k: f64,
    /// 왕복 비용 %
    pub fee: f64,
    pub exchange: String,
    pub dry_run: bool,
}

const USAGE: &str = "kiwoom-order sdma [기간] <종목> [수량|all]";

pub fn parse(args: &[String]) -> Result<SdmaReq> {
    let (mut pos, mut days, mut tp, mut fee, mut exchange, mut dry_run) = (Vec::new(), None, None, None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| anyhow!("{a} 값이 필요합니다"));
        match a.as_str() {
            "--days" => days = Some(val()?),
            "--take-profit" | "--tp" => tp = Some(val()?),
            "--fee" => fee = Some(val()?),
            "--exchange" => exchange = Some(val()?.to_uppercase()),
            "--dry-run" => dry_run = true,
            "-p" | "--price" => bail!("sdma는 시장가 매수 전용이라 {a}를 받지 않습니다"),
            f if f.starts_with('-') => bail!("알 수 없는 옵션 또는 값: {f}"),
            p => pos.push(p.to_string()),
        }
    }
    // 맨 앞 4자리 이하 숫자는 σ 산출기간 (국내 종목코드는 6자리)
    if pos.len() >= 2 && pos[0].len() <= 4 && pos[0].bytes().all(|b| b.is_ascii_digit()) {
        if days.is_some() {
            bail!("σ 산출기간을 두 번 지정했습니다 ({}와 --days)", pos[0]);
        }
        days = Some(pos.remove(0));
    }
    let days = match days {
        None => SIGMA_DAYS,
        Some(d) => d.parse().ok().filter(|d| SIGMA_DAYS_RANGE.contains(d)).ok_or_else(|| {
            anyhow!("σ 산출기간은 {}~{}거래일로 지정하세요: {d}", SIGMA_DAYS_RANGE.start(), SIGMA_DAYS_RANGE.end())
        })?,
    };
    let (symbol, qty) = match &pos[..] {
        [s] => (s, None),
        [s, q] if q.eq_ignore_ascii_case("all") => (s, None),
        [s, q] => match q.parse::<u64>() {
            Ok(n) if n > 0 && q.bytes().all(|b| b.is_ascii_digit()) => (s, Some(n)),
            _ => bail!("수량은 1 이상의 정수 또는 all이어야 합니다 (소수점 주문은 지원하지 않음): {q}"),
        },
        _ => bail!("종목이 필요합니다: {USAGE}"),
    };
    let symbol = check_symbol(symbol)?;
    let kr = is_kr_code(&symbol);
    let k = match tp {
        None => 1.0,
        Some(s) => {
            sigma_mult(&s)?.ok_or_else(|| anyhow!("sdma의 --take-profit은 σ 배수만 받습니다 (예: 1.5sigma): {s}"))?
        }
    };
    let fee = fee_pct(fee.as_deref(), kr)?;
    Ok(SdmaReq { symbol, qty, days, k, fee, exchange: check_exchange(exchange, kr)?, dry_run })
}

/// 미수 없이 살 수 있는 (금액, 수량). 증거금률이 낮은 종목에서 빌려 사지 않도록 '미수불가' 값만 쓴다
async fn cash_limit(t: &TokenManager, q: &Quote, symbol: &str, price: &str) -> Result<(f64, u64)> {
    let (v, amt, qty) = match &q.us {
        None => {
            let body = json!({"stk_cd": symbol, "uv": price});
            (query(t, "kt00011", KR_ACNT, body, "").await?, "min_ord_alow_amt", "min_ord_alowq")
        }
        Some((x, sym)) => {
            let body = json!({"stex_tp": x, "stk_cd": sym, "uv": price});
            (query(t, "ust31490", "/api/us/ordr", body, "").await?, "min_ord_alowa", "min_ord_alowq")
        }
    };
    match (num(&v[amt]), num(&v[qty])) {
        (Some(a), Some(n)) => Ok((a, n.max(0.0) as u64)),
        _ => bail!("응답에 미수불가 주문가능금액·수량이 없습니다"),
    }
}

/// 현금 보유분 (신용 제외)
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Held {
    /// 매도가능수량
    sellable: f64,
    /// 평균단가 (모르면 None)
    avg: Option<f64>,
}

fn held(v: &Value, us: bool, symbol: &str) -> Held {
    let (list, qty, avg) = if us {
        ("result_list", "sell_alowq", "frgn_stk_book_uv")
    } else {
        ("acnt_evlt_remn_indv_tot", "trde_able_qty", "pur_pric")
    };
    let row = v[list].as_array().into_iter().flatten().find(|r| {
        if us {
            text(r, "stk_cd") == symbol
        } else {
            kr_code(text(r, "stk_cd")) == symbol && matches!(text(r, "crd_tp"), "" | "00")
        }
    });
    row.map_or(Held::default(), |r| Held {
        sellable: num(&r[qty]).unwrap_or(0.0),
        avg: num(&r[avg]).map(f64::abs).filter(|p| *p > 0.0),
    })
}

async fn fetch_held(t: &TokenManager, us: bool, symbol: &str) -> Result<Held> {
    let v = if us { us_holdings(t).await? } else { kr_holdings(t).await? };
    Ok(held(&v, us, symbol))
}

/// 주문 하나의 (체결수량, 취소·거부로 끝났는지). 목록에 아직 없으면 (0, false)
fn fill_state(v: &Value, us: bool, no: &str) -> (f64, bool) {
    // 미국 응답 예시는 목록 이름이 result_lsit으로 적혀 있어 둘 다 본다
    let lists: &[&str] = if us { &["result_list", "result_lsit"] } else { &["acnt_ord_cntr_prps_dtl"] };
    let mut filled: f64 = 0.0;
    let mut dead = false;
    for r in lists.iter().filter_map(|l| v[*l].as_array()).flatten().filter(|r| same_no(text(r, "ord_no"), no)) {
        filled = filled.max(num(&r["cntr_qty"]).unwrap_or(0.0).abs());
        dead |= ["acpt_tp", "mdfy_cncl", "ord_stat"]
            .iter()
            .any(|k| ["취소", "거부", "거절"].iter().any(|w| text(r, k).contains(w)));
    }
    (filled, dead)
}

async fn fetch_fill(t: &TokenManager, us: Option<(&str, &str)>, symbol: &str, no: &str) -> Result<(f64, bool)> {
    let v = match us {
        None => {
            let body = json!({"ord_dt": "", "qry_tp": "1", "stk_bond_tp": "1", "sell_tp": "2", "stk_cd": symbol,
                "fr_ord_no": "", "dmst_stex_tp": "%"});
            query(t, "kt00007", KR_ACNT, body, "acnt_ord_cntr_prps_dtl").await?
        }
        Some((x, sym)) => {
            let body = json!({"slby_tp": "2", "stex_tp": x, "stk_cd": sym});
            query(t, "ust21510", US_ACNT, body, "result_list").await?
        }
    };
    Ok(fill_state(&v, us.is_some(), no))
}

/// 체결·잔고를 기다리는 시간 (테스트에서 줄임)
struct Wait {
    fill: Duration,
    /// 체결 뒤 잔고에 반영되기를 기다리는 시간
    balance: Duration,
    gap: Duration,
}

const WAIT: Wait = Wait { fill: SDMA_FILL_WAIT, balance: Duration::from_secs(15), gap: Duration::from_secs(1) };

pub async fn sdma(t: &TokenManager, j: &Journal, r: &SdmaReq) -> Result<()> {
    run(t, j, r, &WAIT, confirm).await
}

async fn run(
    t: &TokenManager,
    j: &Journal,
    r: &SdmaReq,
    wait: &Wait,
    ask: impl Fn(&str) -> Result<bool>,
) -> Result<()> {
    let q = quote(t, &r.symbol).await?;
    let us = q.us.as_ref().map(|(x, s)| (x.as_str(), s.as_str()));
    let (usd, kr) = (us.is_some(), us.is_none());
    let symbol = us.map_or(r.symbol.as_str(), |(_, s)| s);
    if !r.dry_run {
        // 매수 뒤 익절 매도까지 이어서 내므로 두 방향 모두 확인한다
        j.check(None, symbol, &[Action::Buy, Action::Sell])?;
    }
    let last = q.last.ok_or_else(|| anyhow!("{symbol} 현재가를 받지 못했습니다"))?;

    let cs = completed_daily(t, &r.symbol, &q, r.days + 1).await?;
    let s: SigmaTp = sigma_from_candles(&cs, r.k, r.fee, r.days).ok_or_else(|| {
        let min = MIN_RETURNS.min(r.days);
        anyhow!("{symbol}: 일봉이 {}개뿐이라 표준편차를 계산할 수 없습니다 (수익률 {min}개 이상 필요)", cs.len())
    })?;
    println!("{}", s.detail(symbol).replace("감시가", "매도가"));

    // 체결 뒤 잔고가 늘었는지로 확인하므로, 지금 잔고를 모르면 주문하지 않는다
    let before = fetch_held(t, usd, symbol).await.map_err(|e| e.context("보유수량 조회 실패"))?;
    // 시장가가 현재가보다 조금 비싸게 체결돼도 되도록 여유를 둔 가격으로 물어본다
    let limit = cash_limit(t, &q, symbol, &take_profit_price(last, SDMA_BUFFER_PCT, kr)).await;
    let qty = match (r.qty, &limit) {
        (Some(n), _) => n,
        (None, Err(e)) => bail!("주문가능수량을 조회하지 못했습니다. 수량을 지정하세요 ({e:#})"),
        (None, Ok((cash, max))) => match all_in_qty(*cash, last, r.fee).min(*max) {
            0 => bail!(
                "주문가능 {}로는 {symbol}을(를) 1주도 살 수 없습니다 (현재가 {})",
                money(Some(*cash), usd),
                money(Some(last), usd)
            ),
            n => n,
        },
    };
    let est = last * qty as f64;
    let est_tp = take_profit_price(last, s.rate(), kr);
    let unit = |p: &str| if usd { format!("${p}") } else { money(p.parse().ok(), false) };

    println!("\n\x1b[35m━━━━━━ 키움 실계좌 σ 익절 시장가 매수 확인 (sdma) ━━━━━━\x1b[0m");
    println!("  종목      {symbol} {} ({})", q.name, us.map_or(r.exchange.as_str(), |(x, _)| x));
    let note = if r.qty.is_none() {
        format!(" (현금으로 살 수 있는 만큼, 여유 {SDMA_BUFFER_PCT}%+비용 남김)")
    } else {
        String::new()
    };
    println!("  1) 매수    \x1b[31m시장가 {}주\x1b[0m{note}", fmt_qty(qty as f64));
    println!("  2) 매도    체결되면 매도가능수량 전부를 평균단가 {} \x1b[34m지정가 매도\x1b[0m", s.label());
    println!("  현재가    {} → 이 값에 체결되면 매도가 약 {}", money(Some(last), usd), unit(&est_tp));
    println!("  예상금액  {} (시장가라 달라질 수 있음)", money(Some(est), usd));
    println!("  주문가능  {} (미수 없이)", limit.as_ref().map_or("-".into(), |l| money(Some(l.0), usd)));
    let warn = |m: &str| println!("  \x1b[33m주의: {m}\x1b[0m");
    warn("매도 지정가는 오늘만 유효합니다. 오늘 안 팔리면 다음 거래일에 다시 내야 합니다 (키움 API에 조건주문이 없음)");
    if before.sellable > 0.0 {
        warn(&format!(
            "이미 {}주 보유 중입니다. 매도는 기존 보유분까지 합친 전량, 합친 평균단가 기준입니다",
            fmt_qty(before.sellable)
        ));
    }
    match &limit {
        Ok((cash, _)) if est > *cash => warn("예상금액이 미수 없이 살 수 있는 금액보다 큽니다"),
        Err(_) => warn("주문가능금액을 조회하지 못했습니다"),
        _ => {}
    }
    if q.upper.is_some_and(|u| est_tp.parse::<f64>().is_ok_and(|p| p > u)) {
        warn("매도가가 오늘 상한가보다 높아 매도 주문이 거절될 수 있습니다");
    }

    let req = |side, price| Req {
        side,
        symbol: r.symbol.clone(),
        qty: Qty::All,
        price,
        exchange: r.exchange.clone(),
        dry_run: false,
    };
    let buy = |n| order_call(&req(Side::Buy, None), us, n);
    if r.dry_run {
        print_dry_run(&buy(qty))?;
        println!("\n(체결 후, 현재가에 체결됐을 때 예시)");
        return print_dry_run(&order_call(
            &req(Side::Sell, Some(est_tp)),
            us,
            (before.sellable + qty as f64).floor() as u64,
        ));
    }
    if !ask("실계좌로 시장가 매수 후 익절 지정가 매도까지 자동으로 보낼까요?")? {
        println!("취소했습니다. 주문을 보내지 않았습니다.");
        return Ok(());
    }

    let (no, qty) = match send(t, j, Action::Buy, symbol, format!("시장가 × {qty}주"), &buy(qty)).await {
        Ok(no) => (no, qty),
        Err(e) => {
            // 증권사가 시장가 증거금을 상한가로 잡으면 전액 수량이 거절된다. 거절은 주문이 안 들어간 것이
            // 확실하므로, 상한가로 계산한 수량으로 줄여 한 번만 더 물어본다
            let short_of_cash = e
                .downcast_ref::<Rejected>()
                .is_some_and(|x| ["증거금", "부족", "가능금액", "가능수량"].iter().any(|w| x.msg.contains(w)));
            let fewer = match (&limit, q.upper) {
                (Ok((cash, _)), Some(u)) if r.qty.is_none() && short_of_cash => all_in_qty(*cash, u, r.fee),
                _ => 0,
            };
            if fewer == 0 || fewer >= qty {
                return Err(e);
            }
            println!("\n{e:#}");
            println!("시장가 증거금을 상한가({}) 기준으로 잡으면 {fewer}주까지 살 수 있습니다.", money(q.upper, usd));
            if !ask(&format!("{fewer}주로 줄여 다시 보낼까요? (체결 후 익절 매도까지 자동)"))? {
                println!("취소했습니다. 접수된 주문은 없습니다.");
                return Ok(());
            }
            (send(t, j, Action::Buy, symbol, format!("시장가 × {fewer}주"), &buy(fewer)).await?, fewer)
        }
    };
    println!("\n매수 주문 접수됨: 주문번호 {no}");
    println!("체결을 기다립니다 (최대 {}초). 도중에 끄면 익절 매도가 나가지 않습니다.", wait.fill.as_secs());

    let started = Instant::now();
    let mut filled = 0.0;
    while started.elapsed() < wait.fill {
        tokio::time::sleep(wait.gap).await;
        // 조회 실패는 넘어간다: 마지막에 잔고로 다시 확인한다
        if let Ok((n, dead)) = fetch_fill(t, us, symbol, &no).await {
            filled = n;
            if dead || n >= qty as f64 {
                break;
            }
        }
    }
    // 잔고에 체결분이 반영될 때까지. 체결 조회가 안 됐으면 잔고가 늘었는지만 본다
    let need = before.sellable + f64::max(filled, 1.0);
    let started = Instant::now();
    let mut now = before;
    let balance_err = loop {
        let err = match fetch_held(t, usd, symbol).await {
            Ok(h) => {
                now = h;
                None
            }
            Err(e) => Some(e),
        };
        if now.sellable >= need || started.elapsed() >= wait.balance {
            break err;
        }
        tokio::time::sleep(wait.gap).await;
    };

    let manual = |p: &str| format!("kiwoom-order sell {} all -p {p}", r.symbol);
    let by_hand = format!(
        "체결을 `kiwoom-order status`로 확인한 뒤 직접 매도를 거세요: {}\n  (매도가 = 평균단가 +{:.2}%)",
        manual("<매도가>"),
        s.rate()
    );
    if now.sellable < need {
        if filled > 0.0 {
            bail!(
                "매수는 {}주 체결됐지만 잔고에서 확인하지 못해 익절 매도를 내지 않았습니다{}.\n  {by_hand}",
                fmt_qty(filled),
                balance_err.map_or(String::new(), |e| format!(" ({e:#})"))
            );
        }
        bail!(
            "체결이 확인되지 않아 익절 매도를 내지 않았습니다. 매수 주문이 남아 있을 수 있습니다.\n  \
             취소: kiwoom-order cancel {no}\n  {by_hand}"
        );
    }
    println!("체결 확인: 매도가능 {} → {}주", fmt_qty(before.sellable), fmt_qty(now.sellable));
    let bought = f64::max(filled, now.sellable - before.sellable);
    if bought < qty as f64 {
        println!(
            "\x1b[33m주의: {}주 중 {}주만 확인됐습니다. 나중에 체결되는 수량에는 익절 매도가 걸리지 않습니다 \
             (남은 매수 취소: kiwoom-order cancel {no})\x1b[0m",
            fmt_qty(qty as f64),
            fmt_qty(bought)
        );
    }
    let Some(avg) = now.avg else {
        bail!("매수는 체결됐지만 평균단가를 확인하지 못해 익절 매도를 내지 않았습니다.\n  {by_hand}");
    };

    let tp = take_profit_price(avg, s.rate(), kr);
    println!("  평균단가 {} → 매도가 {} ({})", unit(&fmt_price(avg, kr)), unit(&tp), s.label());
    let n = now.sellable.floor() as u64;
    let sell = order_call(&req(Side::Sell, Some(tp.clone())), us, n);
    let summary = format!("지정가 {} × {n}주", unit(&tp));
    let sell_no = send(t, j, Action::Sell, symbol, summary, &sell).await.map_err(|e| {
        e.context(format!("매수는 체결됐지만 익절 매도는 접수를 확인하지 못했습니다. 직접 매도: {}", manual(&tp)))
    })?;
    println!("익절 매도 접수됨: {}주 {} 지정가, 주문번호 {sell_no}", fmt_qty(n as f64), unit(&tp));
    println!("오늘만 유효합니다. 오늘 안 팔리면 다음 거래일에 다시 내세요: {}", manual(&tp));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use toss_ticker::kiwoom::Config;

    use crate::order_rules::TempDir;

    fn p(s: &str) -> Result<SdmaReq> {
        parse(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn args() {
        let r = p("005930").unwrap();
        assert_eq!((r.qty, r.days, r.k, r.fee, r.exchange.as_str()), (None, 250, 1.0, 0.23, "KRX"));
        let r = p("30 nvda 5 --tp 1.5sigma --fee 0.5").unwrap();
        assert_eq!((r.symbol.as_str(), r.qty, r.days, r.k, r.fee), ("NVDA", Some(5), 30, 1.5, 0.5));
        assert_eq!(p("005930 all --days 60").unwrap().days, 60);
        for bad in [
            "",
            "5 005930",
            "30 005930 --days 60",
            "005930 0",
            "NVDA 1.5",
            "005930 1 2",
            "005930 -p 70000",
            "005930 --tp 3%",
            "NVDA --exchange NXT",
            "005930 --yes",
        ] {
            assert!(p(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fills_are_matched_by_order_number() {
        let kr = json!({"acnt_ord_cntr_prps_dtl": [
            {"ord_no": "0000050", "cntr_qty": "0000000009"},
            {"ord_no": "0000051", "cntr_qty": "0000000003", "acpt_tp": "접수"}
        ]});
        assert_eq!(fill_state(&kr, false, "51"), (3.0, false));
        assert_eq!(fill_state(&kr, false, "52"), (0.0, false));
        let us = json!({"result_lsit": [{"ord_no": "000000281", "cntr_qty": "000000000000", "ord_stat": "주문거부"}]});
        assert_eq!(fill_state(&us, true, "281"), (0.0, true));
    }

    /// 가짜 증권사: 매수하면 `fill`주 체결되어 잔고에 더해진다
    struct Broker {
        us: bool,
        /// 이 수량을 넘는 매수는 증거금 부족으로 거절
        max_buy: u64,
        /// 주문 수량 중 체결되는 비율의 상한 (주)
        fill: u64,
        shares: u64,
        filled: u64,
        sell_reply: Option<&'static str>,
        orders: Vec<(String, Value)>,
    }

    impl Broker {
        fn new(us: bool) -> Self {
            Broker { us, max_buy: 9999, fill: 9999, shares: 2, filled: 0, sell_reply: None, orders: Vec::new() }
        }

        fn reply(&mut self, id: &str, body: Value) -> Value {
            let ok = |mut v: Value| {
                v["return_code"] = json!(0);
                v
            };
            let bars = |list: &str| {
                // ±2%를 번갈아 움직인 일봉 300개 (최신이 먼저)
                let mut c = 100.0;
                let mut rows: Vec<Value> = (0..300)
                    .map(|i| {
                        c *= if i % 2 == 0 { 1.02 } else { 0.98 };
                        let ymd = toss_ticker::strategy::ymd((20_000 + i) * 86_400).replace('-', "");
                        json!({"dt": ymd, "cur_prc": format!("{c:.6}")})
                    })
                    .collect();
                rows.reverse();
                json!({ list: rows })
            };
            match id {
                "ka10001" => ok(json!({"stk_nm": "삼성전자", "cur_prc": "-70000", "upl_pric": "+91000"})),
                "usa20101" if body["stex_tp"] != "NY" => {
                    json!({"return_code": 5, "return_msg": "[1903:종목 정보 없음]"})
                }
                "usa20101" => ok(json!({"stk_nm": "IBM", "cur_prc": "200.00"})),
                "ka10081" => ok(bars("stk_dt_pole_chart_qry")),
                "usa06012" => ok(bars("result_list")),
                "kt00011" => ok(json!({"min_ord_alow_amt": "000001000000", "min_ord_alowq": "000000000014"})),
                "ust31490" => ok(json!({"min_ord_alowa": "1000.00", "min_ord_alowq": "000000000004"})),
                "kt00018" => ok(json!({"acnt_evlt_remn_indv_tot": [{"stk_cd": "A005930", "crd_tp": "00",
                    "trde_able_qty": format!("{:015}", self.shares), "pur_pric": "000000000070100"}]})),
                "ust21070" => ok(json!({"result_list": [{"stk_cd": "IBM",
                    "sell_alowq": format!("{:012}", self.shares), "frgn_stk_book_uv": "200.1000"}]})),
                "kt00007" => ok(json!({"acnt_ord_cntr_prps_dtl": [{"ord_no": "0000138",
                    "cntr_qty": self.filled.to_string()}]})),
                "ust21510" => {
                    ok(json!({"result_list": [{"ord_no": "000000138", "cntr_qty": self.filled.to_string()}]}))
                }
                "kt10000" | "ust20000" => {
                    let n: u64 = body["ord_qty"].as_str().unwrap().parse().unwrap();
                    self.orders.push((id.into(), body));
                    if n > self.max_buy {
                        return json!({"return_code": 20, "return_msg": "[2000:매수증거금이 부족합니다]"});
                    }
                    self.filled = n.min(self.fill);
                    self.shares += self.filled;
                    ok(json!({"ord_no": if self.us { "000000138" } else { "0000138" }}))
                }
                "kt10001" | "ust20001" => {
                    self.orders.push((id.into(), body));
                    match self.sell_reply {
                        Some(m) => json!({"return_code": 20, "return_msg": m}),
                        None => ok(json!({"ord_no": "0000139"})),
                    }
                }
                _ => panic!("예상하지 못한 TR {id}"),
            }
        }
    }

    async fn serve(b: Broker) -> (TokenManager, Arc<Mutex<Broker>>) {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let shared = Arc::new(Mutex::new(b));
        let broker = shared.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = Vec::new();
                let (head, body) = loop {
                    let mut b = [0u8; 4096];
                    let n = s.read(&mut b).await.unwrap_or(0);
                    buf.extend_from_slice(&b[..n]);
                    let t = String::from_utf8_lossy(&buf).to_string();
                    if let Some((h, body)) = t.split_once("\r\n\r\n") {
                        let h = h.to_lowercase();
                        let len = h.lines().find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok());
                        if n == 0 || body.len() >= len.unwrap_or(0) {
                            break (h, body.to_string());
                        }
                    }
                    if n == 0 {
                        break (String::new(), String::new());
                    }
                };
                let out = if head.starts_with("post /oauth2/token") {
                    json!({"return_code": 0, "token": "tok", "expires_dt": "20991231235959"})
                } else {
                    let id = head.lines().find_map(|l| l.strip_prefix("api-id: ")).unwrap_or("").trim().to_string();
                    broker.lock().unwrap().reply(&id, serde_json::from_str(&body).unwrap_or(Value::Null))
                }
                .to_string();
                let out = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
            }
        });
        let cfg = Config { app_key: "k".into(), secret_key: "s".into(), mock: false, detect_server: false };
        (TokenManager::with_base(cfg, &base), shared)
    }

    /// 결과, 보낸 주문, 물어본 횟수
    async fn go(b: Broker, args: &str, yes: bool) -> (Result<()>, Vec<(String, Value)>, usize) {
        let (t, broker) = serve(b).await;
        let ms = Duration::from_millis;
        let wait = Wait { fill: ms(300), balance: ms(300), gap: ms(1) };
        let asked = std::cell::Cell::new(0);
        let ask = |_: &str| {
            asked.set(asked.get() + 1);
            Ok(yes)
        };
        let dir = TempDir::new();
        let j = Journal::at(&dir.0, "kiwoom-order", "status");
        let r = run(&t, &j, &p(args).unwrap(), &wait, ask).await;
        let orders = broker.lock().unwrap().orders.clone();
        (r, orders, asked.get())
    }

    /// 가짜 일봉(±2%)의 σ로 계산한 매도가
    fn target(avg: f64, fee: f64, kr: bool) -> String {
        // 수익률이 +2%·-2%로 반반이라 표본표준편차 = 2 × √(250/249)
        let std = 2.0 * (250.0f64 / 249.0).sqrt();
        take_profit_price(avg, ((1.0 + fee / 100.0) * (1.0 + std / 100.0) - 1.0) * 100.0, kr)
    }

    #[tokio::test]
    async fn buys_all_cash_then_sells_everything_at_target() {
        let (r, o, asked) = go(Broker::new(false), "005930", true).await;
        r.unwrap();
        assert_eq!((o.len(), asked), (2, 1));
        // 1,000,000 / (70,000 × 1.0123) = 14.1 → 14주 시장가
        assert_eq!((o[0].0.as_str(), &o[0].1["ord_qty"], &o[0].1["trde_tp"]), ("kt10000", &json!("14"), &json!("3")));
        // 기존 2주 + 14주를 평균단가 기준 지정가로
        assert_eq!((o[1].0.as_str(), &o[1].1["ord_qty"], &o[1].1["trde_tp"]), ("kt10001", &json!("16"), &json!("0")));
        assert_eq!(o[1].1["ord_uv"], target(70_100.0, 0.23, true));
    }

    #[tokio::test]
    async fn us_uses_found_exchange_and_cents() {
        let (r, o, _) = go(Broker::new(true), "IBM", true).await;
        r.unwrap();
        assert_eq!((o[0].0.as_str(), &o[0].1["ord_qty"], &o[0].1["stex_tp"]), ("ust20000", &json!("4"), &json!("NY")));
        assert_eq!((o[1].0.as_str(), &o[1].1["ord_qty"], &o[1].1["trde_tp"]), ("ust20001", &json!("6"), &json!("00")));
        assert_eq!(o[1].1["ord_uv"], target(200.1, 0.2, false));
    }

    #[tokio::test]
    async fn nothing_is_sent_without_yes_or_in_dry_run() {
        let (r, o, asked) = go(Broker::new(false), "005930 3", false).await;
        assert!(r.is_ok() && o.is_empty() && asked == 1);
        let (r, o, asked) = go(Broker::new(false), "005930 3 --dry-run", true).await;
        assert!(r.is_ok() && o.is_empty() && asked == 0);
    }

    #[tokio::test]
    async fn unfilled_buy_does_not_sell_old_shares() {
        let (r, o, _) = go(Broker { fill: 0, ..Broker::new(false) }, "005930 3", true).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("체결이 확인되지 않아") && e.contains("cancel 0000138"), "{e}");
        assert_eq!(o.len(), 1, "매도는 내지 않음");
    }

    #[tokio::test]
    async fn partial_fill_sells_what_was_bought() {
        let (r, o, _) = go(Broker { fill: 1, ..Broker::new(false) }, "005930 3", true).await;
        r.unwrap();
        assert_eq!(o[1].1["ord_qty"], "3"); // 기존 2 + 체결 1
    }

    #[tokio::test]
    async fn margin_rejection_asks_again_with_fewer_shares() {
        // 1,000,000 / (91,000 × 1.0123) = 10.8 → 상한가 기준 10주
        let (r, o, asked) = go(Broker { max_buy: 10, ..Broker::new(false) }, "005930", true).await;
        r.unwrap();
        assert_eq!(asked, 2);
        let qty: Vec<_> = o.iter().map(|x| x.1["ord_qty"].as_str().unwrap()).collect();
        assert_eq!(qty, ["14", "10", "12"]);
        // 수량을 직접 지정했으면 줄이지 않고 거절을 그대로 알린다
        let (r, o, asked) = go(Broker { max_buy: 10, ..Broker::new(false) }, "005930 14", true).await;
        assert!(format!("{:#}", r.unwrap_err()).contains("거절했습니다"));
        assert_eq!((o.len(), asked), (1, 1));
    }

    #[tokio::test]
    async fn failed_sell_tells_the_manual_command() {
        let (r, o, _) = go(Broker { sell_reply: Some("장종료"), ..Broker::new(false) }, "005930 3", true).await;
        let e = format!("{:#}", r.unwrap_err());
        let cmd = format!("kiwoom-order sell 005930 all -p {}", target(70_100.0, 0.23, true));
        assert!(e.contains(&cmd) && e.contains("장종료"), "{e}");
        assert_eq!(o.len(), 2, "다시 보내지 않음");
    }
}

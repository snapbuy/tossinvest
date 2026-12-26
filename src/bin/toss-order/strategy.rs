//! 매매 전략 명령 (signal / strategy / backtest)
//!
//! 신호 계산은 crates/analytics/src/strategy.rs에 있다. 여기서는 일봉을 받아 신호를 보여 주고,
//! 신호가 있으면 기존 주문 흐름(place / place_oto)에 넘긴다. 확인 화면과 `y` 입력은 그대로 거친다.
//! 반복 실행·확인 생략 옵션은 두지 않는다 (하루 한 번 사람이 실행하는 용도).

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use tossinvest_analytics::strategy::{
    backtest_bol_hold, backtest_ma_cross, bol_band, check_periods, completed, ma_cross, Backtest, MaCross, Signal,
    Trade, DEFAULT_BACKTEST_DAYS, DEFAULT_BOL_MULT, DEFAULT_BOL_PERIOD, DEFAULT_FAST, DEFAULT_FEE_PCT, DEFAULT_SLOW,
};
use tossinvest_brokers::candles::{fetch_daily, Candle};
use tossinvest_core::symbol::{is_kr, normalize_code};
use tossinvest_tui::bollinger::{as_period, Band, MAX_PERIOD};

use crate::{
    api::{client_order_id, Api},
    cli::{expire_date, today_kst, Args, USAGE},
    cond::{build_oto, place_oto, resolve_oto},
    order::{build_order, held_quantity, order_line, place},
    price::{floor_price, fmt_price},
};

/// 한 번에 받을 일봉 최대 개수 (백테스트 --days 상한)
pub const MAX_DAYS: usize = 1000;

pub const STRATEGIES: &str = "ma-cross, bol";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// 이동평균 교차
    MaCross { fast: usize, slow: usize },
    /// 볼린저 밴드 하단에 지정가 매수 후 홀딩 (매도 없음)
    Bol { period: usize, k: f64 },
}

/// 전략 종류와, 전략 이름·기간을 뗀 나머지 인자
#[derive(Clone)]
pub struct Strat {
    pub kind: Kind,
    pub args: Args,
}

impl Strat {
    /// 매수 신호에서 낼 주문을 인증 전에 만들어 입력 오류를 바로 드러낸다
    pub fn check_buy(&self) -> Result<()> {
        match self.kind {
            Kind::MaCross { .. } => build_strategy_buy(&self.args).map(|_| ()),
            // 실제 가격은 일봉을 받아야 정해지므로 자리만 채워 검증한다
            Kind::Bol { .. } => build_order("BUY", &bol_buy_args(&self.args, "1")?, &client_order_id()).map(|_| ()),
        }
    }
}

/// `[ma-cross] <종목> ...` 또는 `bol [기간] <종목> ...` (`bol30`도 가능). 전략 이름을 생략하면 ma-cross
pub fn strategy_args(a: &Args) -> Result<Strat> {
    let mut args = a.clone();
    let name = args.positional.first().map(|s| s.to_lowercase()).unwrap_or_default();
    // "bol" → Some(""), "bol30" → Some("30")
    let bol = name.strip_prefix("bol").filter(|r| r.is_empty() || as_period(r).is_some());
    if bol.is_some() || name == "ma-cross" {
        args.positional.remove(0);
    }
    let kind = if let Some(suffix) = bol {
        if args.fast.is_some() || args.slow.is_some() {
            bail!("--fast·--slow는 ma-cross 전용입니다 (bol 기간은 `bol 30 <종목>`처럼 적으세요)");
        }
        let mut period = as_period(suffix);
        if let Some(n) = args.positional.first().and_then(|s| as_period(s)) {
            if period.is_some() {
                bail!("기간을 두 번 지정했습니다: {n}");
            }
            args.positional.remove(0);
            period = Some(n);
        }
        let (period, k) = (period.unwrap_or(DEFAULT_BOL_PERIOD), args.mult.unwrap_or(DEFAULT_BOL_MULT));
        if !(2..=MAX_PERIOD).contains(&period) {
            bail!("볼린저 밴드 기간은 2~{MAX_PERIOD}일이어야 합니다 (받은 값: {period})");
        }
        if !(k > 0.0 && k <= 10.0) {
            bail!("표준편차 배수는 0보다 크고 10 이하여야 합니다: {k}");
        }
        Kind::Bol { period, k }
    } else {
        if args.mult.is_some() {
            bail!("-k(--mult)는 bol 전략 전용입니다");
        }
        let (fast, slow) = periods(&args)?;
        Kind::MaCross { fast, slow }
    };
    if args.positional.is_empty() {
        bail!("종목이 필요합니다 (전략: {STRATEGIES})\n\n{USAGE}");
    }
    Ok(Strat { kind, args })
}

pub fn periods(a: &Args) -> Result<(usize, usize)> {
    let (fast, slow) = (a.fast.unwrap_or(DEFAULT_FAST), a.slow.unwrap_or(DEFAULT_SLOW));
    check_periods(fast, slow).map_err(|e| anyhow!(e))?;
    if slow > MAX_DAYS / 2 {
        bail!("--slow는 {}일 이하로 지정하세요", MAX_DAYS / 2);
    }
    Ok((fast, slow))
}

/// --fee "0.1" / "0.1%" → 0.001
pub fn fee_rate(a: &Args) -> Result<f64> {
    let Some(s) = &a.fee else { return Ok(DEFAULT_FEE_PCT / 100.0) };
    let r: f64 = s.trim().trim_end_matches('%').parse().map_err(|_| anyhow!("--fee는 % 숫자 (예: 0.1): {s}"))?;
    if !(0.0..=5.0).contains(&r) {
        bail!("--fee는 0~5% 사이로 지정하세요: {s}");
    }
    Ok(r / 100.0)
}

/// 이동평균 교차가 매수 신호에서 낼 주문
pub fn build_strategy_buy(a: &Args) -> Result<(Value, String)> {
    if a.take_profit.is_some() {
        build_oto(a, &client_order_id(), &expire_date(a.expire.as_deref(), today_kst())?, None)
    } else {
        build_order("BUY", a, &client_order_id())
    }
}

/// 볼린저 하단 매수 주문의 인자: 수량은 사용자가, 지정가는 전략이 정한다
fn bol_buy_args(a: &Args, price: &str) -> Result<Args> {
    if a.price.is_some() {
        bail!("bol 전략은 밴드 하단을 지정가로 쓰므로 -p를 받지 않습니다");
    }
    if a.amount.is_some() {
        bail!("bol 전략은 지정가 주문이라 --amount 대신 수량(주)을 지정하세요");
    }
    if a.take_profit.is_some() {
        bail!("bol 전략은 매도 없이 홀딩하므로 --take-profit을 받지 않습니다");
    }
    Ok(Args { price: Some(price.to_string()), ..a.clone() })
}

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or_default()
}

/// 신호 계산용 일봉 (오래된 봉이 먼저). 기본은 오늘(진행 중일 수 있는) 봉을 뺀다
pub async fn signal_candles(api: &mut Api, symbol: &str, count: usize, include_today: bool) -> Result<Vec<Candle>> {
    let cs = fetch_daily(&api.http, &mut api.auth, symbol, count + 1).await?;
    Ok(if include_today { cs } else { completed(cs, now_secs()) })
}

pub fn date(ts: &str) -> &str {
    ts.get(..10).unwrap_or(ts)
}

pub fn signal_report(symbol: &str, fast: usize, slow: usize, m: &MaCross, last: &Candle) -> String {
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
async fn compute_signal(api: &mut Api, a: &Args, fast: usize, slow: usize) -> Result<(String, MaCross)> {
    let symbol = normalize_code(&a.positional[0]);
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

/// 볼린저 하단을 호가 단위로 내린 지정가
fn bol_limit(b: &Band, kr: bool) -> Result<String> {
    let p = floor_price(b.lower, kr);
    if p <= 0.0 {
        bail!("밴드 하단({:.4})이 호가 단위보다 작아 지정가를 낼 수 없습니다", b.lower);
    }
    Ok(fmt_price(p, kr))
}

pub fn bol_report(symbol: &str, period: usize, k: f64, b: &Band, limit: &str, last: &Candle) -> String {
    let kr = is_kr(symbol);
    let p = |v: f64| if kr { format!("{v:.0}") } else { format!("{v:.2}") };
    let gap = limit.parse::<f64>().map(|l| pct(l / last.c - 1.0)).unwrap_or_default();
    format!(
        "볼린저 하단 매수·홀딩 ({period}일, {k}σ) · {symbol} · 기준 {} 종가 {}\n  상단    {}\n  중심    {}\n  하단    {}\n  매수가  \x1b[31m{limit}\x1b[0m (기준 종가 대비 {gap}, 호가 단위로 내림) · 매도 없이 홀딩",
        date(&last.ts),
        fmt_price(last.c, kr),
        p(b.upper),
        p(b.mid),
        p(b.lower),
    )
}

/// 마지막 끝난 봉까지의 밴드 하단으로 지정가 매수가 계산 + 출력. (종목, 지정가)
async fn compute_bol(api: &mut Api, a: &Args, period: usize, k: f64) -> Result<(String, String)> {
    let symbol = normalize_code(&a.positional[0]);
    let cs = signal_candles(api, &symbol, period, a.include_today).await?;
    let closes: Vec<f64> = cs.iter().map(|c| c.c).collect();
    if closes.len() < period {
        bail!("{symbol}: 일봉이 {}개뿐이라 {period}일 볼린저 밴드를 계산할 수 없습니다", cs.len());
    }
    let b = bol_band(&closes, period, k)
        .ok_or_else(|| anyhow!("{symbol}: {period}일 {k}σ 밴드의 하단이 0 이하라 매수가로 쓸 수 없습니다"))?;
    let limit = bol_limit(&b, is_kr(&symbol))?;
    println!("{}", bol_report(&symbol, period, k, &b, &limit, cs.last().expect("위에서 개수를 확인함")));
    if !a.include_today {
        println!("  (오늘 봉은 장중에 바뀌므로 빼고 계산했습니다. 포함하려면 --include-today)");
    }
    Ok((symbol, limit))
}

pub async fn signal(api: &mut Api, s: &Strat) -> Result<()> {
    let a = &s.args;
    if a.positional.len() > 1 {
        bail!("signal은 종목 하나만 받습니다: {:?}", &a.positional[1..]);
    }
    match s.kind {
        Kind::MaCross { fast, slow } => compute_signal(api, a, fast, slow).await.map(|_| ()),
        Kind::Bol { period, k } => compute_bol(api, a, period, k).await.map(|_| ()),
    }
}

pub async fn strategy(api: &mut Api, s: &Strat) -> Result<()> {
    match s.kind {
        Kind::MaCross { fast, slow } => strategy_ma_cross(api, &s.args, fast, slow).await,
        Kind::Bol { period, k } => strategy_bol(api, &s.args, period, k).await,
    }
}

/// 미체결 주문 목록에서 해당 종목의 매수 주문
fn open_buys<'a>(orders: &'a Value, symbol: &str) -> Result<Vec<&'a Value>> {
    let list = orders["orders"].as_array().ok_or_else(|| anyhow!("미체결 주문 응답 형식이 예상과 다릅니다"))?;
    Ok(list
        .iter()
        .filter(|o| o["side"] == "BUY" && o["symbol"].as_str().map(normalize_code).as_deref() == Some(symbol))
        .collect())
}

/// 미보유면 밴드 하단 가격에 지정가 매수, 보유 중이면 그대로 홀딩. 매도 주문은 내지 않는다
async fn strategy_bol(api: &mut Api, a: &Args, period: usize, k: f64) -> Result<()> {
    let (symbol, limit) = compute_bol(api, a, period, k).await?;
    let account = api.account(a.account).await?;
    let held = api
        .get("/api/v1/holdings", &[("symbol", &symbol)], Some(account))
        .await
        .context("보유수량을 조회하지 못해 중단합니다 (중복 매수를 막기 위해)")?;
    let held = held_quantity(&held, &symbol).unwrap_or_else(|| "0".into());
    if held.replace(',', "").parse::<f64>().unwrap_or(0.0) > 0.0 {
        println!("\n이미 {held}주 보유 중이라 홀딩합니다 (추가 매수·매도 없음).");
        return Ok(());
    }
    // 하루에 두 번 실행해도 매수 주문이 겹치지 않게 한다
    let open = api
        .get("/api/v1/orders", &[("status", "OPEN"), ("symbol", &symbol), ("limit", "100")], Some(account))
        .await
        .context("미체결 주문을 조회하지 못해 중단합니다 (중복 매수를 막기 위해)")?;
    let open = open_buys(&open, &symbol)?;
    if !open.is_empty() {
        println!("\n이미 걸려 있는 매수 주문이 있어 새로 주문하지 않습니다.");
        for o in open {
            println!("  {}", order_line(o));
        }
        println!("  새 하단 가격으로 바꾸려면 `toss-order cancel <주문ID>` 후 다시 실행하세요.");
        return Ok(());
    }
    println!("\n밴드 하단 지정가 매수입니다. 당일 안에 체결되지 않으면 다음 거래일에 다시 실행하세요.");
    let buy = Args { account: Some(account), ..bol_buy_args(a, &limit)? };
    let (body, summary) = build_order("BUY", &buy, &client_order_id())?;
    place(api, "BUY", &buy, body, summary).await
}

/// 신호를 보고, 매수 신호면 미보유일 때만 매수, 매도 신호면 보유분 전량 시장가 매도
async fn strategy_ma_cross(api: &mut Api, a: &Args, fast: usize, slow: usize) -> Result<()> {
    let (symbol, m) = compute_signal(api, a, fast, slow).await?;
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
        return if a.take_profit.is_some() {
            let (body, summary) = resolve_oto(api, a, &client_order_id()).await?;
            place_oto(api, a, body, summary).await
        } else {
            let (body, summary) = build_strategy_buy(a)?;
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

pub fn pct(x: f64) -> String {
    format!("{:+.1}%", x * 100.0)
}

pub fn backtest_report(symbol: &str, kind: Kind, fee: f64, days: usize, bt: &Backtest) -> String {
    let kr = is_kr(symbol);
    let closed: Vec<&Trade> = bt.trades.iter().filter(|t| !t.open).collect();
    let wins = closed.iter().filter(|t| t.ret > 0.0).count();
    let (title, rule) = match kind {
        Kind::MaCross { fast, slow } => {
            (format!("이동평균 교차 백테스트 ({fast}일 / {slow}일)"), "신호 다음 날 시가에 전액 매수·전량 매도")
        }
        Kind::Bol { period, k } => (
            format!("볼린저 하단 매수·홀딩 백테스트 ({period}일, {k}σ)"),
            "전날까지의 밴드 하단에 지정가, 저가가 처음 닿은 날 전액 매수 후 매도 없이 보유",
        ),
    };
    let mut out =
        format!("{title} · {symbol} · {} ~ {} (일봉 {days}개 중 신호 가능 구간)\n", date(&bt.from), date(&bt.to));
    out += &format!("  가정: {rule}, 매매마다 비용 {:.2}%\n", fee * 100.0);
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
    if bt.trades.is_empty() && matches!(kind, Kind::Bol { .. }) {
        out += "  이 기간에는 하단에 닿은 날이 없어 매수하지 못했습니다.\n";
    }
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

pub async fn backtest(api: &mut Api, s: &Strat) -> Result<()> {
    let a = &s.args;
    if a.positional.len() > 1 {
        bail!("backtest는 종목 하나만 받습니다: {:?}", &a.positional[1..]);
    }
    let symbol = normalize_code(&a.positional[0]);
    let fee = fee_rate(a)?;
    let days = a.days.unwrap_or(DEFAULT_BACKTEST_DAYS);
    if days > MAX_DAYS {
        bail!("--days는 {MAX_DAYS} 이하");
    }
    let min = match s.kind {
        Kind::MaCross { slow, .. } => slow + 2,
        Kind::Bol { period, .. } => period + 1,
    };
    if days < min {
        bail!("이 기간 설정에서 --days는 {min} 이상이어야 합니다");
    }
    let cs = signal_candles(api, &symbol, days, a.include_today).await?;
    let bt = match s.kind {
        Kind::MaCross { fast, slow } => backtest_ma_cross(&cs, fast, slow, fee),
        Kind::Bol { period, k } => backtest_bol_hold(&cs, period, k, fee),
    }
    .ok_or_else(|| anyhow!("{symbol}: 일봉이 {}개뿐이라 백테스트할 수 없습니다 ({min}개 이상 필요)", cs.len()))?;
    println!("{}", backtest_report(&symbol, s.kind, fee, cs.len(), &bt));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{parse, tests::args};

    #[test]
    fn strategy_args_strip_optional_name() {
        assert_eq!(strategy_args(&args("ma-cross 005930 10")).unwrap().args.positional, ["005930", "10"]);
        assert_eq!(strategy_args(&args("MA-CROSS aapl")).unwrap().args.positional, ["aapl"]);
        assert_eq!(strategy_args(&args("005930")).unwrap().args.positional, ["005930"]);
        assert!(strategy_args(&args("ma-cross")).is_err());
        assert!(strategy_args(&args("")).is_err());
    }

    #[test]
    fn bol_args_take_optional_period() {
        let s = |x: &str| strategy_args(&args(x));
        for (x, period, k, rest) in [
            ("bol 005930 10", 30, 2.0, vec!["005930", "10"]),
            ("bol 60 aapl 3", 60, 2.0, vec!["aapl", "3"]),
            ("BOL20 nvda -k 2.5", 20, 2.5, vec!["nvda"]),
        ] {
            let r = s(x).unwrap();
            assert_eq!(r.kind, Kind::Bol { period, k }, "{x}");
            assert_eq!(r.args.positional, rest, "{x}");
        }
        for bad in
            ["bol", "bol 30", "bol 1 aapl", "bol 501 aapl", "bol20 30 aapl", "bol aapl --fast 5", "bol aapl -k 0"]
        {
            assert!(s(bad).is_err(), "{bad}");
        }
        assert!(s("aapl -k 2").is_err()); // -k는 bol 전용
        assert_eq!(s("bolt 3").unwrap().args.positional, ["bolt", "3"]); // bol로 시작하는 티커
    }

    #[test]
    fn bol_buy_is_a_limit_order_at_the_lower_band() {
        let s = |x: &str| strategy_args(&args(x)).unwrap();
        assert!(s("bol 30 005930 10").check_buy().is_ok());
        // 수량이 없거나, 전략이 정하는 가격·홀딩과 어긋나는 옵션은 거부
        for bad in
            ["bol aapl", "bol aapl 0.5", "bol aapl 3 -p 190", "bol aapl --amount 100", "bol aapl 3 --take-profit 5%"]
        {
            assert!(s(bad).check_buy().is_err(), "{bad}");
        }
        let b = Band { upper: 80_000.0, mid: 75_000.0, lower: 71_290.0 };
        let limit = bol_limit(&b, true).unwrap();
        let (body, _) = build_order("BUY", &bol_buy_args(&s("bol 005930 10").args, &limit).unwrap(), "cid").unwrap();
        assert_eq!(
            (body["orderType"].as_str(), body["price"].as_str(), body["quantity"].as_str()),
            (Some("LIMIT"), Some("71200"), Some("10"))
        );
        assert!(bol_limit(&Band { lower: 0.4, ..b }, true).is_err());
        let r = bol_report("005930", 30, 2.0, &b, &limit, &candle("2026-12-22T00:00:00+09:00", 80_000.0));
        assert!(r.contains("기준 2026-12-22 종가 80000") && r.contains("71200") && r.contains("-11.0%"), "{r}");
    }

    #[test]
    fn open_buys_only_match_same_symbol_buy_orders() {
        let v = serde_json::json!({"orders": [
            {"symbol": "AAPL", "side": "SELL"}, {"symbol": "NVDA", "side": "BUY"}, {"symbol": "AAPL", "side": "BUY"}
        ]});
        assert_eq!(open_buys(&v, "AAPL").unwrap().len(), 1);
        assert!(open_buys(&v, "TSLA").unwrap().is_empty());
        assert!(open_buys(&serde_json::json!({}), "AAPL").is_err()); // 모르는 응답이면 주문하지 않는다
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
        let s = |x: &str| build_strategy_buy(&strategy_args(&args(x)).unwrap().args);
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
        let r = backtest_report("005930", Kind::MaCross { fast: 20, slow: 60 }, 0.001, 500, &bt);
        assert!(r.contains("2025-12-01 ~ 2026-04-01"), "{r}");
        assert!(r.contains("매매 2회 (이익 1 / 손실 0, 1회 보유 중)"), "{r}");
        assert!(r.contains("2026-01-02 매수 100 → 2026-02-02 매도 110  +9.8%"), "{r}");
        assert!(r.contains("보유 중 (2026-04-01 종가 118)"), "{r}");
        assert!(r.contains("+18.0%") && r.contains("-20.0%"), "{r}");
    }
}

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

use crate::{
    api::{client_order_id, Api},
    cli::{expire_date, percent, today_kst, Args, USAGE},
    cond::{build_oto, place_oto},
    price::{fmt_price, take_profit_price, tick},
    strategy::date,
};

/// σ를 계산할 일간 수익률 개수 (거래일)
pub const SIGMA_DAYS: usize = 250;
/// 상장 직후처럼 일봉이 적으면 σ가 불안정하므로 이보다 적으면 거부
pub const MIN_RETURNS: usize = 60;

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

/// 오래된 봉이 먼저인 일봉 → 최근 SIGMA_DAYS개 일간 수익률의 σ
pub fn sigma_from_candles(cs: &[Candle], k: f64, fee: f64) -> Option<SigmaTp> {
    let start = cs.len().saturating_sub(SIGMA_DAYS + 1);
    let cs = &cs[start..];
    let rs: Vec<(&str, f64)> =
        cs.windows(2).filter(|w| w[0].c > 0.0).map(|w| (w[1].ts.as_str(), (w[1].c / w[0].c - 1.0) * 100.0)).collect();
    if rs.len() < MIN_RETURNS {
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
pub async fn fetch_sigma(api: &mut Api, symbol: &str, k: f64, fee: f64) -> Result<SigmaTp> {
    let cs = crate::strategy::signal_candles(api, symbol, SIGMA_DAYS + 1, false).await?;
    sigma_from_candles(&cs, k, fee).ok_or_else(|| {
        anyhow!(
            "{symbol}: 일봉이 {}개뿐이라 표준편차를 계산할 수 없습니다 (수익률 {MIN_RETURNS}개 이상 필요)",
            cs.len()
        )
    })
}

/// `sd <종목> [수량] [-p 가격]`: 수량이 없으면 σ와 지금 사면 걸릴 익절가만 보여 주고,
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

    let s = fetch_sigma(api, &symbol, k, fee).await?;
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

    let Some(qty) = qty else {
        println!("\n주문하려면 수량을 붙이세요: toss-order sd {symbol} <수량> [-p 가격]");
        return Ok(());
    };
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
        let s = sigma_from_candles(&candles(&closes), 1.0, 0.23).unwrap();
        assert_eq!(s.n, SIGMA_DAYS);
        assert!((s.std - 1.0).abs() < 0.01, "{}", s.std);
        // (1.0023)(1+σ) - 1
        assert!((s.rate() - ((1.0023 * (1.0 + s.std / 100.0)) - 1.0) * 100.0).abs() < 1e-12);
        let s2 = sigma_from_candles(&candles(&closes), 2.0, 0.0).unwrap();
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
    fn sigma_needs_enough_history() {
        let closes: Vec<f64> = (0..MIN_RETURNS).map(|i| 100.0 + (i % 3) as f64).collect();
        assert!(sigma_from_candles(&candles(&closes), 1.0, 0.2).is_none()); // 수익률 59개
        let closes: Vec<f64> = (0..=MIN_RETURNS).map(|i| 100.0 + (i % 3) as f64).collect();
        assert_eq!(sigma_from_candles(&candles(&closes), 1.0, 0.2).unwrap().n, MIN_RETURNS);
        assert!(sigma_from_candles(&candles(&[100.0; 100]), 1.0, 0.2).is_none());
        // 변동 0
    }
}

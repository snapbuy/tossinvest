//! 일간 수익률 표준편차(σ): 최근 N거래일 전일 대비 종가 수익률의 표본 표준편차
//!
//! `toss-ticker sd`·`kiwoom-ticker sd`(σ 값 보기)와 `toss-order sd`·`sdma`·`--take-profit sigma`,
//! `kiwoom-order sdma`(σ 익절 주문)가 함께 쓴다.
//! `toss-ticker histo`의 표준편차와 같은 정의다.

use std::time::Duration;

use anyhow::{anyhow, bail, Result};

use tossinvest_core::candle::Candle;

use crate::prob;

/// σ를 계산할 일간 수익률 개수 (거래일) 기본값
pub const SIGMA_DAYS: usize = 250;
/// 산출기간 허용 범위 (거래일)
pub const SIGMA_DAYS_RANGE: std::ops::RangeInclusive<usize> = 10..=1000;
/// 상장 직후처럼 일봉이 적으면 σ가 불안정하므로 이보다 적으면 거부 (산출기간이 더 짧으면 그 기간만큼)
pub const MIN_RETURNS: usize = 60;

#[derive(Clone, Debug, PartialEq)]
pub struct DailySigma {
    /// 일간 수익률 표본 표준편차 (%)
    pub std: f64,
    /// 수익률 개수
    pub n: usize,
    /// 첫 수익률의 봉 시각
    pub from: String,
    /// 마지막 수익률의 봉 시각
    pub to: String,
}

/// 오래된 봉이 먼저인 일봉 → 최근 days개 일간 수익률의 σ. 수익률이 모자라거나 변동이 0이면 None
pub fn daily_sigma(cs: &[Candle], days: usize) -> Option<DailySigma> {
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
    Some(DailySigma { std, n: rs.len(), from: rs[0].0.to_string(), to: rs[rs.len() - 1].0.to_string() })
}

// ───────────────────────── σ 익절 ─────────────────────────

fn date(ts: &str) -> &str {
    ts.get(..10).unwrap_or(ts)
}

/// σ 배수 표기: "sigma", "sd", "σ", "1.5sigma", "2sd" → Some(k). σ 표기가 아니면 None
pub fn sigma_mult(s: &str) -> Result<Option<f64>> {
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
            return Ok(Some(k));
        }
    }
    Ok(None)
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

/// 익절 수익률(%) = (1+비용)(1+kσ) - 1
pub fn tp_rate(std: f64, k: f64, fee: f64) -> f64 {
    (prob::multiple(k * std, fee) - 1.0) * 100.0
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
        tp_rate(self.std, self.k, self.fee)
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

/// 오래된 봉이 먼저인 일봉 → 최근 days개 일간 수익률의 σ
pub fn sigma_from_candles(cs: &[Candle], k: f64, fee: f64, days: usize) -> Option<SigmaTp> {
    let d = daily_sigma(cs, days)?;
    Some(SigmaTp { k, std: d.std, n: d.n, from: d.from, to: d.to, fee })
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

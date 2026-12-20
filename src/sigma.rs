//! 일간 수익률 표준편차(σ): 최근 N거래일 전일 대비 종가 수익률의 표본 표준편차
//!
//! `toss-ticker sd`(σ 값 보기)와 `toss-order sd`·`sdma`·`--take-profit sigma`(σ 익절 주문)가 함께 쓴다.
//! `toss-ticker histo`의 표준편차와 같은 정의다.

use crate::candles::Candle;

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

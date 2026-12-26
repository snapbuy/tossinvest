//! 목표·손절 가격에 닿은 과거 비율과 정규모형 확률 계산

use tossinvest_core::candle::Candle;

/// 과거 구간이 이보다 적으면 계산하지 않음
pub const MIN_WINDOWS: usize = 20;
/// 왕복 매매비용 기본값(%). 국내: 증권거래세 0.20% + 매수·매도 수수료 0.015%×2,
/// 해외: 매수·매도 수수료 0.1%×2 (환전 비용은 넣지 않음)
const FEE_KR: f64 = 0.23;
const FEE_US: f64 = 0.2;

/// 국내(원화)·해외 기본 왕복 비용(%)
pub fn default_fee(krw: bool) -> f64 {
    if krw {
        FEE_KR
    } else {
        FEE_US
    }
}

/// 일간 로그수익률(종가 대비)의 표본표준편차
pub fn daily_sigma(cs: &[Candle]) -> Option<f64> {
    let l: Vec<f64> = cs.windows(2).filter(|w| w[0].c > 0.0 && w[1].c > 0.0).map(|w| (w[1].c / w[0].c).ln()).collect();
    if l.len() < 2 {
        return None;
    }
    let n = l.len() as f64;
    let mu = l.iter().sum::<f64>() / n;
    Some((l.iter().map(|x| (x - mu).powi(2)).sum::<f64>() / (n - 1.0)).sqrt())
}

/// 목표 매도가(손절가) 배수: (1+비용)(1+목표). 손절은 목표에 음수(-2 = -2%)
pub fn multiple(target_pct: f64, fee_pct: f64) -> f64 {
    (1.0 + fee_pct / 100.0) * (1.0 + target_pct / 100.0)
}

/// 성공 횟수와 전체 횟수
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Count {
    pub hit: usize,
    pub n: usize,
}

impl Count {
    pub fn pct(&self) -> Option<f64> {
        (self.n >= MIN_WINDOWS).then_some(self.hit as f64 / self.n as f64 * 100.0)
    }
}

/// 종가에 사서 h거래일 안에 m배에 닿은 횟수(목표 up: 고가 ≥, 손절: 저가 ≤)와
/// h거래일 뒤 종가가 m배 이상(손절: 이하)인 횟수. 매수일이 `from` 이후인 것만 (최근 구간용)
pub fn after_close(cs: &[Candle], h: usize, m: f64, up: bool, from: usize) -> (Count, Count) {
    let (mut touch, mut close) = (Count::default(), Count::default());
    for i in from..cs.len().saturating_sub(h) {
        let base = cs[i].c;
        if base <= 0.0 {
            continue;
        }
        let goal = base * m;
        let path = &cs[i + 1..=i + h];
        let touched = if up {
            path.iter().map(|c| c.h).fold(f64::MIN, f64::max) >= goal
        } else {
            path.iter().map(|c| c.l).fold(f64::MAX, f64::min) <= goal
        };
        let end = cs[i + h].c;
        touch.n += 1;
        close.n += 1;
        touch.hit += touched as usize;
        close.hit += (if up { end >= goal } else { end <= goal }) as usize;
    }
    (touch, close)
}

/// 시가에 사서 그날 장중 m배에 닿은 횟수 (up: 고가 ≥, 손절: 저가 ≤)
pub fn same_day(cs: &[Candle], m: f64, up: bool) -> Count {
    let mut k = Count::default();
    for c in cs.iter().filter(|c| c.o > 0.0) {
        k.n += 1;
        k.hit += (if up { c.h >= c.o * m } else { c.l <= c.o * m }) as usize;
    }
    k
}

/// 추세 0 랜덤워크가 h일 안에 로그거리 |ln(m)|에 닿을 확률(%) (반사 원리, 위아래 대칭)
pub fn model_touch(sigma: f64, h: usize, m: f64) -> f64 {
    let b = m.ln().abs();
    if sigma <= 0.0 {
        return if b <= 0.0 { 100.0 } else { 0.0 };
    }
    (2.0 * (1.0 - norm_cdf(b / (sigma * (h as f64).sqrt())))).min(1.0) * 100.0
}

/// 표준정규 누적분포 (Abramowitz–Stegun 7.1.26, 오차 < 1.5e-7)
pub fn norm_cdf(z: f64) -> f64 {
    let x = z.abs() / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let poly = t * (0.254829592 + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    let erf = 1.0 - poly * (-x * x).exp();
    if z >= 0.0 {
        0.5 * (1.0 + erf)
    } else {
        0.5 * (1.0 - erf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(o: f64, h: f64, cl: f64) -> Candle {
        Candle { ts: "2026-12-17T00:00:00+09:00".into(), o, h, l: o.min(cl), c: cl, v: 0.0 }
    }

    #[test]
    fn target_multiple_includes_fee() {
        assert!((multiple(1.0, 0.23) - 1.0023 * 1.01).abs() < 1e-12);
        assert_eq!(multiple(2.0, 0.0), 1.02);
    }

    #[test]
    fn touch_and_close_counts() {
        // 종가 100에 사면 다음날 고가 101.5 (닿음 +1%), 종가 100.5 (종가로는 실패)
        // 종가 100.5에 사면 다음날 고가 101 (+0.5%만), 종가 99
        // 종가 99에 사면 다음날 고가 102 (+3%), 종가 101.5
        let cs = vec![c(100.0, 100.0, 100.0), c(100.0, 101.5, 100.5), c(100.5, 101.0, 99.0), c(99.0, 102.0, 101.5)];
        let (t, cl) = after_close(&cs, 1, 1.01, true, 0);
        assert_eq!((t.hit, t.n), (2, 3));
        assert_eq!((cl.hit, cl.n), (1, 3));
        let (t, _) = after_close(&cs, 2, 1.01, true, 0);
        assert_eq!((t.hit, t.n), (2, 2));
        let (t, _) = after_close(&cs, 1, 1.01, true, 2);
        assert_eq!((t.hit, t.n), (1, 1));
        // 당일: 시가 대비 고가 +1% 이상은 1번째(+1.5%)와 3번째(+3.03%)
        let k = same_day(&cs, 1.01, true);
        assert_eq!((k.hit, k.n), (2, 4));
        assert_eq!(k.pct(), None, "표본이 적으면 표시 안 함");
        // 손절 -1%: 저가는 min(시가, 종가) → 100.5에 산 다음날 저가 99 (99.5 이하) 한 번,
        // 종가 기준도 그 한 번
        let (t, cl) = after_close(&cs, 1, 0.99, false, 0);
        assert_eq!((t.hit, cl.hit, t.n), (1, 1, 3));
        // 당일 시가 대비 -1%: 시가 100.5 → 저가 99 한 번
        assert_eq!(same_day(&cs, 0.99, false).hit, 1);
    }

    #[test]
    fn model_touch_values() {
        // 목표가 1σ 거리면 2·(1-Φ(1)) ≈ 31.7%
        let p = model_touch(0.02, 1, (0.02f64).exp());
        assert!((p - 31.73).abs() < 0.05, "{p}");
        // 목표가 멀수록, 기간이 짧을수록 낮음
        assert!(model_touch(0.02, 1, 1.02) < model_touch(0.02, 1, 1.01));
        assert!(model_touch(0.02, 1, 1.02) < model_touch(0.02, 5, 1.02));
        assert_eq!(model_touch(0.0, 1, 1.01), 0.0);
        // 위아래 대칭
        assert!((model_touch(0.02, 1, 1.0 / 1.02) - model_touch(0.02, 1, 1.02)).abs() < 1e-9);
    }

    #[test]
    fn normal_cdf_values() {
        assert!((norm_cdf(0.0) - 0.5).abs() < 1e-7);
        assert!((norm_cdf(1.96) - 0.975).abs() < 1e-4);
        assert!((norm_cdf(-1.0) - 0.158_655).abs() < 1e-5);
    }
}

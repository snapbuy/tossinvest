//! 일간 수익률 분포: 요약 통계와 히스토그램 구간

use tossinvest_core::candle::Candle;

/// 하루 수익률(%)과 그날 날짜("2026-12-15")
#[derive(Clone, Debug, PartialEq)]
pub struct Ret {
    pub date: String,
    pub pct: f64,
    pub prev: f64,  // 전일 종가
    pub close: f64, // 그날 종가
}

/// 오래된 봉이 먼저인 일봉 → 전일 대비 종가 수익률(%). 전일 종가가 0 이하인 날은 건너뜀
pub fn daily_returns(cs: &[Candle]) -> Vec<Ret> {
    cs.windows(2)
        .filter(|w| w[0].c > 0.0)
        .map(|w| Ret {
            date: w[1].ts.get(..10).unwrap_or(&w[1].ts).to_string(),
            pct: (w[1].c / w[0].c - 1.0) * 100.0,
            prev: w[0].c,
            close: w[1].c,
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    pub n: usize,
    pub mean: f64,
    pub std: f64, // 표본 표준편차
    pub median: f64,
    pub p5: f64,
    pub p95: f64,
    pub min: Ret,
    pub max: Ret,
    pub skew: f64,
    pub kurt: f64, // 초과 첨도 (정규분포 0)
    pub up: usize,
    pub down: usize,
    pub flat: usize,
    pub total: f64, // 기간 누적 수익률(%)
}

/// 정렬된 값의 분위수 (선형 보간)
fn quantile(sorted: &[f64], q: f64) -> f64 {
    let pos = q * (sorted.len() - 1) as f64;
    let (i, f) = (pos.floor() as usize, pos.fract());
    match sorted.get(i + 1) {
        Some(next) => sorted[i] + (next - sorted[i]) * f,
        None => sorted[i],
    }
}

pub fn stats(rs: &[Ret]) -> Option<Stats> {
    if rs.len() < 2 {
        return None;
    }
    let n = rs.len() as f64;
    let mean = rs.iter().map(|r| r.pct).sum::<f64>() / n;
    let m = |k: i32| rs.iter().map(|r| (r.pct - mean).powi(k)).sum::<f64>() / n;
    let (m2, m3, m4) = (m(2), m(3), m(4));
    let std = (m2 * n / (n - 1.0)).sqrt();
    let (skew, kurt) = if m2 > 0.0 { (m3 / m2.powf(1.5), m4 / (m2 * m2) - 3.0) } else { (0.0, 0.0) };
    let mut sorted: Vec<f64> = rs.iter().map(|r| r.pct).collect();
    sorted.sort_by(f64::total_cmp);
    let by = |a: &&Ret, b: &&Ret| a.pct.total_cmp(&b.pct);
    Some(Stats {
        n: rs.len(),
        mean,
        std,
        median: quantile(&sorted, 0.5),
        p5: quantile(&sorted, 0.05),
        p95: quantile(&sorted, 0.95),
        min: rs.iter().min_by(by)?.clone(),
        max: rs.iter().max_by(by)?.clone(),
        skew,
        kurt,
        up: rs.iter().filter(|r| r.pct > 0.0).count(),
        down: rs.iter().filter(|r| r.pct < 0.0).count(),
        flat: rs.iter().filter(|r| r.pct == 0.0).count(),
        total: (rs.iter().map(|r| 1.0 + r.pct / 100.0).product::<f64>() - 1.0) * 100.0,
    })
}

/// 보기 좋은 구간 폭 (%p): 1·2·2.5·5 × 10^k
pub fn nice(x: f64) -> f64 {
    let x = x.max(1e-6);
    let p = 10f64.powf(x.log10().floor());
    let f = x / p;
    let s = if f <= 1.0 {
        1.0
    } else if f <= 2.0 {
        2.0
    } else if f <= 2.5 {
        2.5
    } else if f <= 5.0 {
        5.0
    } else {
        10.0
    };
    s * p
}

/// 자동 구간 폭: Freedman–Diaconis(2·IQR/n^⅓)를 보기 좋은 값으로 올리고, 구간이 40개를 넘지 않게
pub fn auto_bin(rs: &[Ret]) -> f64 {
    let mut v: Vec<f64> = rs.iter().map(|r| r.pct).collect();
    v.sort_by(f64::total_cmp);
    let (lo, hi) = (v[0], v[v.len() - 1]);
    let iqr = quantile(&v, 0.75) - quantile(&v, 0.25);
    let fd = 2.0 * iqr / (v.len() as f64).cbrt();
    let mut w = nice(if fd > 0.0 { fd } else { ((hi - lo) / 10.0).max(0.1) });
    while (hi / w).floor() - (lo / w).floor() + 1.0 > 40.0 {
        w = nice(w * 1.01);
    }
    w
}

/// 0%를 경계로 하는 폭 w의 구간: (구간 번호 k → [k·w, (k+1)·w)), 최소 번호와 횟수
pub fn histogram(rs: &[Ret], w: f64) -> (i64, Vec<usize>) {
    let k = |p: f64| (p / w).floor() as i64;
    let lo = rs.iter().map(|r| k(r.pct)).min().unwrap_or(0);
    let hi = rs.iter().map(|r| k(r.pct)).max().unwrap_or(0);
    let mut counts = vec![0usize; (hi - lo + 1) as usize];
    for r in rs {
        counts[(k(r.pct) - lo) as usize] += 1;
    }
    (lo, counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candle(ts: &str, c: f64) -> Candle {
        Candle { ts: ts.into(), o: c, h: c, l: c, c, v: 0.0 }
    }

    fn rets(v: &[f64]) -> Vec<Ret> {
        v.iter()
            .enumerate()
            .map(|(i, &p)| Ret { date: format!("d{i}"), pct: p, prev: 100.0, close: 100.0 + p })
            .collect()
    }

    #[test]
    fn returns_from_closes() {
        let cs = vec![
            candle("2026-12-11T00:00:00+09:00", 100.0),
            candle("2026-12-14T00:00:00+09:00", 110.0),
            candle("2026-12-15T00:00:00+09:00", 99.0),
        ];
        let rs = daily_returns(&cs);
        assert_eq!(rs.len(), 2);
        assert_eq!(rs[0].date, "2026-12-14");
        assert!((rs[0].pct - 10.0).abs() < 1e-9);
        assert!((rs[1].pct + 10.0).abs() < 1e-9);
        assert_eq!((rs[1].prev, rs[1].close), (110.0, 99.0));
    }

    #[test]
    fn summary_stats() {
        let s = stats(&rets(&[-2.0, -1.0, 0.0, 1.0, 2.0])).unwrap();
        assert!(s.mean.abs() < 1e-12);
        assert!((s.median).abs() < 1e-12);
        assert!((s.std - 2.5f64.sqrt()).abs() < 1e-12);
        assert!(s.skew.abs() < 1e-12);
        assert_eq!((s.up, s.down, s.flat), (2, 2, 1));
        assert_eq!(s.min.date, "d0");
        assert_eq!(s.max.date, "d4");
        assert!((s.p5 - -1.8).abs() < 1e-12);
        assert!(stats(&rets(&[1.0])).is_none());
    }

    #[test]
    fn bins_split_at_zero() {
        let (lo, counts) = histogram(&rets(&[-0.1, 0.0, 0.4, 0.6, -1.2]), 0.5);
        assert_eq!(lo, -3); // -1.2 → [-1.5, -1.0)
        assert_eq!(counts, vec![1, 0, 1, 2, 1]); // [-1.5,-1) [-1,-0.5) [-0.5,0) [0,0.5) [0.5,1)
    }

    #[test]
    fn nice_widths() {
        assert_eq!(nice(0.3), 0.5);
        assert_eq!(nice(0.7), 1.0);
        assert_eq!(nice(2.2), 2.5);
        assert_eq!(nice(0.11), 0.2);
        let rs = rets(&(0..250).map(|i| ((i * 37 % 101) as f64 - 50.0) / 10.0).collect::<Vec<_>>());
        let w = auto_bin(&rs);
        let (_, counts) = histogram(&rs, w);
        assert!(counts.len() <= 40 && counts.len() >= 5, "w={w} bins={}", counts.len());
    }
}

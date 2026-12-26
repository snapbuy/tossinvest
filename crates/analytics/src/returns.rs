//! 여러 종목의 공통 거래일 수익률과 공분산·상관계수 (`cov`·`corl`·`frontier`·`lasso`가 함께 씀)

use std::collections::HashMap;

use tossinvest_core::candle::Candle;

fn day(ts: &str) -> &str {
    ts.get(..10).unwrap_or(ts)
}

/// 모든 종목이 함께 거래한 날짜로 맞춘 일간 수익률(%)
#[derive(Debug, PartialEq)]
pub struct Returns {
    /// 종목별 수익률 (길이가 모두 같음)
    pub series: Vec<Vec<f64>>,
    /// 첫·마지막 수익률의 날짜
    pub from: String,
    pub to: String,
}

/// 종목별 일봉(오래된 봉이 먼저) → 공통 날짜의 최근 days개 수익률. 공통 수익률이 2개 미만이면 None
pub fn common_returns(candles: &[&[Candle]], days: usize) -> Option<Returns> {
    let maps: Vec<HashMap<&str, f64>> =
        candles.iter().map(|cs| cs.iter().filter(|c| c.c > 0.0).map(|c| (day(&c.ts), c.c)).collect()).collect();
    let mut dates: Vec<&str> =
        maps.first()?.keys().copied().filter(|d| maps.iter().all(|m| m.contains_key(d))).collect();
    dates.sort_unstable();
    let dates = &dates[dates.len().saturating_sub(days + 1)..];
    if dates.len() < 3 {
        return None;
    }
    let series = maps.iter().map(|m| dates.windows(2).map(|w| (m[w[1]] / m[w[0]] - 1.0) * 100.0).collect()).collect();
    Some(Returns { series, from: dates[1].to_string(), to: dates[dates.len() - 1].to_string() })
}

/// 표본 공분산 행렬 (수익률 %끼리라 단위는 %²)
pub fn covariance(series: &[Vec<f64>]) -> Vec<Vec<f64>> {
    let dev: Vec<Vec<f64>> = series
        .iter()
        .map(|r| {
            let mean = r.iter().sum::<f64>() / r.len() as f64;
            r.iter().map(|x| x - mean).collect()
        })
        .collect();
    let cov = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>() / (a.len() as f64 - 1.0);
    dev.iter().map(|a| dev.iter().map(|b| cov(a, b)).collect()).collect()
}

/// 공분산 행렬 → 상관계수 행렬. 변동이 없는 종목과의 상관계수는 정의되지 않아 None
pub fn correlation(cov: &[Vec<f64>]) -> Vec<Vec<Option<f64>>> {
    let n = cov.len();
    let corr = |i: usize, j: usize| {
        let d = (cov[i][i] * cov[j][j]).sqrt();
        (d > 0.0).then(|| (cov[i][j] / d).clamp(-1.0, 1.0))
    };
    (0..n).map(|i| (0..n).map(|j| corr(i, j)).collect()).collect()
}

/// (종목코드, 일봉)
pub type Stock = (String, Vec<Candle>);

/// 수익률 days개를 못 만드는(상장한 지 얼마 안 된) 종목을 이유와 함께 떼어 낸다.
/// 상위 목록에 한 종목만 끼어도 표 전체의 기간이 짧아지기 때문
pub fn drop_short(stocks: &[Stock], days: usize) -> (Vec<Stock>, Vec<(String, String)>) {
    let (ok, short): (Vec<Stock>, Vec<Stock>) = stocks.iter().cloned().partition(|(_, cs)| cs.len() > days);
    let why = |(c, cs): Stock| (c, format!("일봉이 {}개뿐이라 {days}거래일을 채우지 못합니다", cs.len()));
    (ok, short.into_iter().map(why).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cs(v: &[(u32, f64)]) -> Vec<Candle> {
        v.iter()
            .map(|&(d, c)| Candle { ts: format!("2026-12-{d:02}T00:00:00+09:00"), o: c, h: c, l: c, c, v: 0.0 })
            .collect()
    }

    #[test]
    fn known_covariance_and_correlation() {
        // 편차 (-1,0,1), (-2,0,2), (1,0,-1): 분산 1·4·1, 공분산 2·-1·-2
        let cov = covariance(&[vec![1.0, 2.0, 3.0], vec![0.0, 2.0, 4.0], vec![3.0, 2.0, 1.0]]);
        assert_eq!(cov, vec![vec![1.0, 2.0, -1.0], vec![2.0, 4.0, -2.0], vec![-1.0, -2.0, 1.0]]);
        let c = correlation(&cov);
        assert_eq!((c[0][0], c[0][1], c[0][2]), (Some(1.0), Some(1.0), Some(-1.0)));
        // 변동이 없는 종목은 상관계수 없음
        let c = correlation(&covariance(&[vec![1.0, 2.0, 4.0], vec![0.0; 3]]));
        assert_eq!((c[0][1], c[1][1]), (None, None));
    }

    #[test]
    fn uses_only_common_dates_and_recent_days() {
        let x = cs(&[(1, 100.0), (2, 110.0), (3, 121.0), (4, 133.1), (5, 146.41)]);
        let y = cs(&[(1, 50.0), (2, 55.0), (4, 66.0), (5, 60.0)]); // 3일 휴장
        let r = common_returns(&[&x, &y], 250).unwrap();
        assert_eq!((r.from.as_str(), r.to.as_str()), ("2026-12-02", "2026-12-05"));
        // x의 4일 수익률은 2일 종가 대비 +21%
        assert!((r.series[0][1] - 21.0).abs() < 1e-9 && (r.series[1][1] - 20.0).abs() < 1e-9);
        let r = common_returns(&[&x, &y], 2).unwrap();
        assert_eq!((r.series[0].len(), r.from.as_str()), (2, "2026-12-04"));
        assert!(common_returns(&[&x, &cs(&[(8, 1.0), (9, 2.0)])], 250).is_none());
    }

    #[test]
    fn newly_listed_stock_is_dropped_from_top_table() {
        let flat = |n: u32| cs(&(1..=n).map(|d| (d, 100.0)).collect::<Vec<_>>());
        let stocks = vec![("AAA".to_string(), flat(13)), ("NEW".to_string(), flat(6))];
        let (ok, short) = drop_short(&stocks, 12);
        assert_eq!((ok.len(), ok[0].0.as_str(), short.len(), short[0].0.as_str()), (1, "AAA", 1, "NEW"));
        assert_eq!(drop_short(&stocks, 5).0.len(), 2);
    }
}

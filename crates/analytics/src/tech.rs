//! 워치리스트 지표 계산: RSI(Wilder)·이동평균. 종가만 받는 순수 계산이라 통신·출력과 무관하다

pub const RSI_PERIOD: usize = 14;
/// 표에 함께 보이는 긴 RSI 기간 (RSI(30))
pub const LONG_RSI_PERIOD: usize = 30;
/// 표에 함께 보이는 단기 이동평균 기간 (MA(5)·MA(30))
pub const SHORT_MAS: [usize; 2] = [5, 30];
pub const MA_PERIOD: usize = 200;

/// 마지막 봉 직전까지의 Wilder RSI 상태와 200일선용 합계.
/// 마지막 봉 종가 자리에 현재가를 넣어 RSI14·200일선을 바로 구할 수 있게 한다.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tech {
    /// RSI 기간 (watch는 RSI_PERIOD)
    pub period: usize,
    /// 직전 거래일 종가
    pub prev_close: f64,
    /// 직전 거래일까지의 평균 상승폭·하락폭 (Wilder 평활). 종가가 RSI_PERIOD개 이하면 None
    pub avg: Option<(f64, f64)>,
    /// 직전 거래일까지 최근 MA_PERIOD-1개 종가 합. 모자라면 None
    pub ma_sum: Option<f64>,
    /// 직전 거래일까지 최근 (SHORT_MAS[i]-1)개 종가 합. 모자라면 None
    pub short_sums: [Option<f64>; 2],
    /// LONG_RSI_PERIOD일 RSI용 평균 상승폭·하락폭 (avg와 같은 방식)
    pub long_avg: Option<(f64, f64)>,
}

/// Wilder 평활한 (평균 상승폭, 평균 하락폭). 종가가 period개 이하면 None
fn wilder_avg(hist: &[f64], period: usize) -> Option<(f64, f64)> {
    if hist.len() <= period {
        return None;
    }
    let diffs: Vec<f64> = hist.windows(2).map(|w| w[1] - w[0]).collect();
    let n = period as f64;
    let (mut g, mut l) = diffs[..period].iter().fold((0.0, 0.0), |(g, l), d| (g + d.max(0.0), l + (-d).max(0.0)));
    g /= n;
    l /= n;
    for d in &diffs[period..] {
        g = (g * (n - 1.0) + d.max(0.0)) / n;
        l = (l * (n - 1.0) + (-d).max(0.0)) / n;
    }
    Some((g, l))
}

impl Tech {
    /// 종가(오래된 것이 먼저)에서 마지막 하나를 뺀 상태. 마지막 종가는 현재가로 대신한다
    pub fn from_closes(closes: &[f64]) -> Option<Tech> {
        Self::with_period(closes, RSI_PERIOD)
    }

    /// RSI 기간을 지정. period가 0이면 None
    pub fn with_period(closes: &[f64], period: usize) -> Option<Tech> {
        if period == 0 {
            return None;
        }
        let hist = &closes[..closes.len().checked_sub(1)?];
        let prev_close = *hist.last()?;
        let avg = wilder_avg(hist, period);
        let ma_sum = (hist.len() >= MA_PERIOD - 1).then(|| hist[hist.len() - (MA_PERIOD - 1)..].iter().sum());
        let short_sums = SHORT_MAS.map(|n| (hist.len() >= n - 1).then(|| hist[hist.len() - (n - 1)..].iter().sum()));
        let long_avg = wilder_avg(hist, LONG_RSI_PERIOD);
        Some(Tech { period, prev_close, avg, ma_sum, short_sums, long_avg })
    }

    /// 현재가를 오늘 종가로 본 RSI (0~100)
    pub fn rsi(&self, price: f64) -> Option<f64> {
        Some(self.rsi_of(self.avg?, self.period, price))
    }

    /// 현재가를 오늘 종가로 본 LONG_RSI_PERIOD일 RSI
    pub fn long_rsi(&self, price: f64) -> Option<f64> {
        Some(self.rsi_of(self.long_avg?, LONG_RSI_PERIOD, price))
    }

    fn rsi_of(&self, (g, l): (f64, f64), period: usize, price: f64) -> f64 {
        let n = period as f64;
        let d = price - self.prev_close;
        let g = (g * (n - 1.0) + d.max(0.0)) / n;
        let l = (l * (n - 1.0) + (-d).max(0.0)) / n;
        if l == 0.0 {
            if g == 0.0 {
                50.0
            } else {
                100.0
            }
        } else {
            100.0 - 100.0 / (1.0 + g / l)
        }
    }

    /// 현재가를 오늘 종가로 본 200일 이동평균
    pub fn ma(&self, price: f64) -> Option<f64> {
        Some((self.ma_sum? + price) / MA_PERIOD as f64)
    }

    /// 현재가를 오늘 종가로 본 SHORT_MAS[i]일 이동평균
    pub fn short_ma(&self, i: usize, price: f64) -> Option<f64> {
        Some((self.short_sums[i]? + price) / SHORT_MAS[i] as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(n: usize) -> Vec<f64> {
        (0..n).map(|i| 100.0 + (i as f64 * 0.7).sin() * 5.0 + i as f64 * 0.1).collect()
    }

    /// 교과서식 Wilder RSI: 전체 종가로 한 번에 계산
    fn rsi_full(closes: &[f64], period: usize) -> f64 {
        let d: Vec<f64> = closes.windows(2).map(|w| w[1] - w[0]).collect();
        let n = period as f64;
        let mut g = d[..period].iter().map(|x| x.max(0.0)).sum::<f64>() / n;
        let mut l = d[..period].iter().map(|x| (-x).max(0.0)).sum::<f64>() / n;
        for x in &d[period..] {
            g = (g * (n - 1.0) + x.max(0.0)) / n;
            l = (l * (n - 1.0) + (-x).max(0.0)) / n;
        }
        100.0 - 100.0 / (1.0 + g / l)
    }

    #[test]
    fn rsi_with_live_price_matches_full_series() {
        let closes = wave(200);
        let t = Tech::from_closes(&closes).unwrap();
        let last = *closes.last().unwrap();
        assert!((t.rsi(last).unwrap() - rsi_full(&closes, RSI_PERIOD)).abs() < 1e-9);
        // 현재가가 바뀌면 오늘 종가만 바꾼 것과 같다
        let mut moved = closes.clone();
        *moved.last_mut().unwrap() = last + 3.0;
        assert!((t.rsi(last + 3.0).unwrap() - rsi_full(&moved, RSI_PERIOD)).abs() < 1e-9);
        assert!((t.long_rsi(last + 3.0).unwrap() - rsi_full(&moved, LONG_RSI_PERIOD)).abs() < 1e-9);
        // RSI(30)은 종가 32개부터
        assert!(Tech::from_closes(&wave(31)).unwrap().long_rsi(100.0).is_none());
        assert!(Tech::from_closes(&wave(32)).unwrap().long_rsi(100.0).is_some());
        let ma = closes.iter().sum::<f64>() / 200.0;
        assert!((t.ma(last).unwrap() - ma).abs() < 1e-9);
    }

    #[test]
    fn rsi_known_value_and_edges() {
        // 계속 오르기만 하면 100, 그대로면 50
        let up: Vec<f64> = (0..20).map(|i| 100.0 + i as f64).collect();
        assert_eq!(Tech::from_closes(&up).unwrap().rsi(120.0), Some(100.0));
        assert_eq!(Tech::from_closes(&[5.0; 20]).unwrap().rsi(5.0), Some(50.0));
        // 종가 15개(변화 14개 + 오늘)부터 RSI, 200개부터 200일선
        assert!(Tech::from_closes(&wave(15)).unwrap().rsi(100.0).is_none());
        assert!(Tech::from_closes(&wave(16)).unwrap().rsi(100.0).is_some());
        assert!(Tech::from_closes(&wave(199)).unwrap().ma(100.0).is_none());
        assert!(Tech::from_closes(&[1.0, 2.0]).unwrap().rsi(1.0).is_none());
        assert!(Tech::from_closes(&[1.0]).is_none());
    }
}

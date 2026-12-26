//! 볼린저 밴드 계산

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub upper: f64,
    pub mid: f64,
    pub lower: f64,
}

impl Band {
    /// %B: 가격의 밴드 안 위치 (하단 0, 상단 100). 밴드 폭이 0이면 None
    pub fn percent_b(&self, price: f64) -> Option<f64> {
        let w = self.upper - self.lower;
        (w > 0.0).then_some((price - self.lower) / w * 100.0)
    }

    /// 밴드폭(%): (상단 - 하단) / 중심
    pub fn width_pct(&self) -> Option<f64> {
        (self.mid > 0.0).then_some((self.upper - self.lower) / self.mid * 100.0)
    }
}

/// `closes` 전체를 한 구간으로 본 밴드. 비어 있으면 None
pub fn band(closes: &[f64], k: f64) -> Option<Band> {
    if closes.is_empty() {
        return None;
    }
    let n = closes.len() as f64;
    let mid = closes.iter().sum::<f64>() / n;
    let std = (closes.iter().map(|c| (c - mid).powi(2)).sum::<f64>() / n).sqrt();
    Some(Band { upper: mid + k * std, mid, lower: mid - k * std })
}

/// 종가(오래된 것이 먼저)마다 그날까지 최근 n개로 구한 밴드. 앞쪽 n-1개는 None
pub fn series(closes: &[f64], n: usize, k: f64) -> Vec<Option<Band>> {
    (1..=closes.len()).map(|end| end.checked_sub(n).and_then(|start| band(&closes[start..end], k))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_uses_population_std() {
        // 평균 5, 모표준편차 2
        let b = band(&[2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0], 2.0).unwrap();
        assert_eq!(b, Band { upper: 9.0, mid: 5.0, lower: 1.0 });
        assert_eq!((b.percent_b(9.0), b.percent_b(1.0), b.percent_b(3.0)), (Some(100.0), Some(0.0), Some(25.0)));
        assert_eq!(b.width_pct(), Some(160.0));
        assert_eq!(band(&[], 2.0), None);
        let flat = band(&[3.0, 3.0], 2.0).unwrap();
        assert_eq!((flat.upper, flat.lower, flat.percent_b(3.0)), (3.0, 3.0, None));
    }

    #[test]
    fn series_slides_window() {
        let s = series(&[1.0, 3.0, 7.0], 2, 1.0);
        assert_eq!(s[0], None);
        assert_eq!(s[1], Some(Band { upper: 3.0, mid: 2.0, lower: 1.0 }));
        assert_eq!(s[2], Some(Band { upper: 7.0, mid: 5.0, lower: 3.0 }));
        assert_eq!(series(&[1.0], 2, 1.0), [None]);
    }
}

//! 호가 단위와 익절 가격 계산 (네트워크 없음, toss-order·kiwoom-order 공용)

/// 호가 단위. KR: KRX 2023 개편 기준 주식 호가, US: $1 미만 0.0001 / 이상 0.01
///
/// 국내 ETF·ETN은 2,000원 미만 1원, 이상 5원이다. 위 주식 호가는 모든 가격대에서 ETF 호가의 배수라서
/// 이 값으로 맞춘 가격은 ETF에도 유효하다 (ETF는 필요보다 조금 높은 가격으로 올림될 뿐 거절되지 않음).
pub fn tick(price: f64, kr: bool) -> f64 {
    if kr {
        match price {
            p if p < 2_000.0 => 1.0,
            p if p < 5_000.0 => 5.0,
            p if p < 20_000.0 => 10.0,
            p if p < 50_000.0 => 50.0,
            p if p < 200_000.0 => 100.0,
            p if p < 500_000.0 => 500.0,
            _ => 1_000.0,
        }
    } else if price < 1.0 {
        0.0001
    } else {
        0.01
    }
}

pub fn fmt_price(p: f64, kr: bool) -> String {
    if kr {
        format!("{}", p.round() as i64)
    } else {
        let s = format!("{p:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// 호가 단위로 내린 가격 (지정가 매수가 기준가를 넘지 않도록)
pub fn floor_price(p: f64, kr: bool) -> f64 {
    let t = tick(p, kr);
    (p / t + 1e-9).floor() * t
}

/// 기준가 × (1 + rate%) 를 호가 단위로 올림 → 수익률이 rate% 이상이 되도록
pub fn take_profit_price(base: f64, rate: f64, kr: bool) -> String {
    let up = |x: f64| {
        let t = tick(x, kr);
        (x / t - 1e-9).ceil() * t
    };
    // 올림으로 가격대가 바뀌면 새 호가 단위로 한 번 더 맞춘다
    let p = up(up(base * (1.0 + rate / 100.0)));
    fmt_price(p, kr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_profit_price_rounds_up_to_tick() {
        // US: 0.01 단위
        assert_eq!(take_profit_price(190.0, 3.0, false), "195.7");
        assert_eq!(take_profit_price(100.0, 3.0, false), "103");
        assert_eq!(take_profit_price(10.01, 3.0, false), "10.32"); // 10.3103 → 10.32
                                                                   // US: $1 미만 0.0001 단위
        assert_eq!(take_profit_price(0.5, 3.0, false), "0.515");
        assert_eq!(take_profit_price(0.12345, 3.0, false), "0.1272"); // 0.12715 → 0.1272
                                                                      // KR 호가 단위
        assert_eq!(take_profit_price(1_000.0, 3.0, true), "1030");
        assert_eq!(take_profit_price(3_000.0, 3.0, true), "3090");
        assert_eq!(take_profit_price(10_000.0, 3.0, true), "10300");
        assert_eq!(take_profit_price(30_000.0, 3.0, true), "30900");
        assert_eq!(take_profit_price(71_200.0, 3.0, true), "73400"); // 73336 → 100원 단위 올림
        assert_eq!(take_profit_price(300_000.0, 3.0, true), "309000");
        assert_eq!(take_profit_price(700_000.0, 3.0, true), "721000");
        // 가격대 경계를 넘으면 새 호가 단위에 맞춘다: 1950 × 1.03 = 2008.5 → 5원 단위 2010
        assert_eq!(take_profit_price(1_950.0, 3.0, true), "2010");
    }

    #[test]
    fn floor_price_rounds_down_to_tick() {
        assert_eq!(fmt_price(floor_price(71_290.0, true), true), "71200");
        assert_eq!(fmt_price(floor_price(71_200.0, true), true), "71200");
        assert_eq!(fmt_price(floor_price(2_003.9, true), true), "2000");
        assert_eq!(fmt_price(floor_price(171.239, false), false), "171.23");
        assert_eq!(fmt_price(floor_price(0.29, false), false), "0.29");
        assert_eq!(fmt_price(floor_price(0.12349, false), false), "0.1234");
    }

    #[test]
    fn take_profit_is_at_least_the_rate() {
        for base in [1.0, 7.77, 123.45, 999.99] {
            let p: f64 = take_profit_price(base, 3.0, false).parse().unwrap();
            assert!(p >= base * 1.03 - 1e-9, "{base} → {p}");
        }
        for base in [1_999.0, 4_870.0, 19_990.0, 49_950.0, 199_900.0, 499_500.0] {
            let p: f64 = take_profit_price(base, 3.0, true).parse().unwrap();
            assert!(p >= base * 1.03 && p % tick(p, true) == 0.0, "{base} → {p}");
        }
    }

    #[test]
    fn kr_tick_prices_are_valid_for_etfs_too() {
        // ETF·ETN 호가: 2,000원 미만 1원, 이상 5원
        let etf_tick = |p: f64| if p < 2_000.0 { 1.0 } else { 5.0 };
        for base in [990.0, 1_999.0, 2_000.0, 4_990.0, 9_995.0, 33_335.0, 61_005.0, 250_000.0, 777_777.0] {
            for rate in [0.5, 1.0, 3.0, 7.5] {
                let p: f64 = take_profit_price(base, rate, true).parse().unwrap();
                assert_eq!(p % etf_tick(p), 0.0, "{base} +{rate}% → {p}");
                assert_eq!(p % tick(p, true), 0.0, "{base} +{rate}% → {p}");
            }
        }
    }
}

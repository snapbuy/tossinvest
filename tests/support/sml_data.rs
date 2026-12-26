//! SML 테스트용 자료: 일봉·시장 경로·점 만들기 (계산과 그리기 테스트가 함께 씀)

use super::{Point, Sml, MIN_ANNUALIZE_DAYS};
use tossinvest_core::candle::Candle;

pub fn cs(prices: &[f64], start_day: usize) -> Vec<Candle> {
    prices
        .iter()
        .enumerate()
        .map(|(i, &p)| Candle {
            ts: format!("2026-{:02}-{:02}T00:00:00+09:00", 1 + (start_day + i) / 28, 1 + (start_day + i) % 28),
            o: p,
            h: p,
            l: p,
            c: p,
            v: 0.0,
        })
        .collect()
}

/// 시장 가격 경로 (오르내림이 있어야 분산이 생김)
pub fn market_path(n: usize) -> Vec<f64> {
    let mut p = 100.0;
    (0..n)
        .map(|i| {
            p *= 1.0 + 0.01 * ((i as f64) * 1.3).sin();
            p
        })
        .collect()
}

/// 일간 수익률이 시장의 k배인 종목
pub fn levered(m: &[f64], k: f64) -> Vec<f64> {
    let mut p = 50.0;
    let mut out = vec![p];
    for w in m.windows(2) {
        p *= 1.0 + k * (w[1] / w[0] - 1.0);
        out.push(p);
    }
    out
}

pub fn sml_with(points: Vec<Point>) -> Sml {
    Sml {
        title: "증권시장선 · 해외".into(),
        market: "SPY".into(),
        rf: 0.043,
        rm: 0.14,
        rm_given: false,
        period: ("2025-12-10".into(), "2026-12-12".into()),
        days: 250,
        points,
        skipped: vec![],
    }
}

pub fn pt(c: &str, b: f64, ret: f64, mret: f64, days: usize) -> Point {
    Point {
        code: c.into(),
        name: String::new(),
        beta: b,
        r2: 0.5,
        ret,
        mret,
        days,
        short: days < 245,
        periodic: days < MIN_ANNUALIZE_DAYS,
        trail: vec![],
        price: 0.0,
        chg: None,
    }
}

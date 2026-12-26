//! SML 계산: 일봉 → β·수익률·알파·궤적. 통신·터미널 출력 없이 값만 다룬다 (단위 테스트로 바로 검증)

use std::collections::HashMap;

use anyhow::{bail, Result};

use tossinvest_core::candle::Candle;

#[cfg(test)]
#[path = "../../../tests/support/sml_data.rs"]
mod testdata;

/// 이보다 짧은 기간은 연율화하지 않는다. 16거래일 +30%를 연율화하면 +6,000%가 넘는 식으로
/// 복리 외삽이 터무니없이 커지므로, 짧은 종목은 그 기간 그대로의 수익률·알파로 본다 (약 3개월)
pub const MIN_ANNUALIZE_DAYS: usize = 60;
const MIN_PAIRS: usize = 10; // 수익률 쌍이 이보다 적으면 베타를 믿기 어려워 제외 (갓 상장한 종목도 2주쯤이면 표시)
const TRADING_DAYS: f64 = 252.0;

/// 분석 기간과 궤적 설정
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub days: usize,       // 분석 기간(거래일)
    pub trail: usize,      // 궤적 점 개수 (0이면 없음)
    pub trail_step: usize, // 궤적 간격(거래일)
}

impl Window {
    /// 받을 일봉 개수: 분석 기간 + 궤적만큼 더 과거
    pub fn fetch_count(&self) -> usize {
        self.days + 1 + self.trail * self.trail_step
    }
}

/// 시장 하나(국내/해외)에서 받을 것
#[derive(Clone, Debug)]
pub struct Spec {
    pub label: &'static str,
    pub mcode: String,
    pub rf_pct: f64,
    pub stocks: Vec<String>,
}

/// 날짜 키 (타임스탬프 앞 10자리)
fn day(ts: &str) -> &str {
    ts.get(..10).unwrap_or(ts)
}

/// 두 종목 모두 거래한 날짜만 남겨 (종목 종가, 시장 종가) 쌍을 오래된 순으로. 입력은 오래된 봉이 먼저.
pub fn align(stock: &[Candle], market: &[Candle]) -> Vec<(f64, f64)> {
    let s: HashMap<&str, f64> = stock.iter().map(|c| (day(&c.ts), c.c)).collect();
    market.iter().filter_map(|m| s.get(day(&m.ts)).map(|&p| (p, m.c))).filter(|(p, m)| *p > 0.0 && *m > 0.0).collect()
}

/// 종가 쌍 → 일간 수익률 쌍
pub fn returns(closes: &[(f64, f64)]) -> Vec<(f64, f64)> {
    closes.windows(2).map(|w| (w[1].0 / w[0].0 - 1.0, w[1].1 / w[0].1 - 1.0)).collect()
}

/// (β, R²). 시장 분산이 0이면 None
pub fn beta(rets: &[(f64, f64)]) -> Option<(f64, f64)> {
    let n = rets.len() as f64;
    if rets.len() < 2 {
        return None;
    }
    let (mx, my) = rets.iter().fold((0.0, 0.0), |(a, b), (s, m)| (a + m, b + s));
    let (mm, ms) = (mx / n, my / n);
    let (mut cov, mut vm, mut vs) = (0.0, 0.0, 0.0);
    for (s, m) in rets {
        cov += (s - ms) * (m - mm);
        vm += (m - mm) * (m - mm);
        vs += (s - ms) * (s - ms);
    }
    if vm <= 0.0 {
        return None;
    }
    let b = cov / vm;
    let r2 = if vs > 0.0 { cov * cov / (vm * vs) } else { 0.0 };
    Some((b, r2))
}

/// 처음→끝 가격의 기간 수익률을 연율화 (n = 일간 수익률 개수)
pub fn annualize(first: f64, last: f64, n: usize) -> f64 {
    if first <= 0.0 || n == 0 {
        return 0.0;
    }
    (last / first).powf(TRADING_DAYS / n as f64) - 1.0
}

#[derive(Clone, Debug)]
pub struct Point {
    pub code: String,
    pub name: String,
    pub beta: f64,
    pub r2: f64,
    pub ret: f64,               // 실현수익률 (소수). periodic이면 기간 수익률, 아니면 연율화
    pub mret: f64,              // 같은 기간 시장수익률 (ret과 같은 단위)
    pub days: usize,            // 쓰인 일간 수익률 개수
    pub short: bool,            // 시장보다 짧은 기간 (상장 후 기간 등)
    pub periodic: bool,         // 기간이 짧아(MIN_ANNUALIZE_DAYS 미만) 연율화하지 않음
    pub trail: Vec<(f64, f64)>, // 과거 (β, 알파), 오래된 것이 먼저. 지금 위치는 포함하지 않음
    pub price: f64,             // 현재가 (종목 마지막 봉 종가, 실시간 체결 반영)
    pub chg: Option<f64>,       // 전일 종가 대비 등락률 (소수). 봉이 하나뿐이면 None
}

/// 시장 하나의 SML
pub struct Sml {
    pub title: String,
    pub market: String,
    pub rf: f64, // 소수
    pub rm: f64, // 소수
    pub rm_given: bool,
    pub period: (String, String),
    pub days: usize,
    pub points: Vec<Point>,
    pub skipped: Vec<(String, String)>, // (종목, 이유)
}

impl Sml {
    pub fn expected(&self, beta: f64) -> f64 {
        self.rf + beta * (self.rm - self.rf)
    }

    /// 종목 자신의 기간으로 본 SML 기대수익률 (p.ret과 같은 단위).
    /// 기간이 짧은 종목은 시장수익률도 같은 기간 값으로 맞추고, 연율화하지 않는 종목은 rf도 그 기간 몫으로 줄인다
    pub fn expected_for(&self, p: &Point) -> f64 {
        let to_period = |annual: f64| (1.0 + annual).powf(p.days as f64 / TRADING_DAYS) - 1.0;
        let rf = if p.periodic { to_period(self.rf) } else { self.rf };
        let rm = match (self.rm_given, p.short, p.periodic) {
            (true, _, true) => to_period(self.rm),
            (true, _, false) | (false, false, _) => self.rm,
            (false, true, _) => p.mret,
        };
        rf + p.beta * (rm - rf)
    }

    /// 젠센 알파 (p.ret과 같은 단위)
    pub fn alpha(&self, p: &Point) -> f64 {
        p.ret - self.expected_for(p)
    }

    /// 그래프 위치: 연율 SML 위에서 알파만큼 위/아래. 전체 기간 종목은 실현수익률과 같고,
    /// 짧은 종목은 선과의 거리가 자기 기간 알파가 되도록 놓는다
    pub fn plot_y(&self, p: &Point) -> f64 {
        self.expected(p.beta) + self.alpha(p)
    }
}

/// 종목 하나의 점. 데이터가 부족하면 Err(이유)
pub fn point(code: &str, name: &str, stock: &[Candle], market: &[Candle]) -> std::result::Result<Point, String> {
    let closes = align(stock, market);
    let rets = returns(&closes);
    if rets.len() < MIN_PAIRS {
        return Err(format!("겹치는 거래일 부족 ({}일, 최소 {MIN_PAIRS}일)", rets.len()));
    }
    let (b, r2) = beta(&rets).ok_or_else(|| "시장 수익률 분산이 0".to_string())?;
    let n = rets.len();
    let (first, last) = (closes[0], closes[closes.len() - 1]);
    let periodic = n < MIN_ANNUALIZE_DAYS;
    let (ret, mret) = if periodic {
        (last.0 / first.0 - 1.0, last.1 / first.1 - 1.0)
    } else {
        (annualize(first.0, last.0, n), annualize(first.1, last.1, n))
    };
    // 현재가·등락률은 분석 기간과 상관없이 종목 자신의 마지막 두 봉으로
    let price = stock.last().map(|c| c.c).unwrap_or(0.0);
    let chg = match stock {
        [.., prev, last] if prev.c > 0.0 => Some(last.c / prev.c - 1.0),
        _ => None,
    };
    Ok(Point {
        code: code.to_string(),
        name: name.to_string(),
        beta: b,
        r2,
        ret,
        mret,
        days: n,
        short: n + 5 < market.len().saturating_sub(1),
        periodic,
        trail: Vec::new(),
        price,
        chg,
    })
}

/// 시장 하나(국내/해외)의 원자료. 실시간 체결은 이 봉들의 마지막 종가를 고친다
#[derive(Clone)]
pub struct Group {
    pub label: &'static str,
    pub mcode: String,
    pub rf: f64, // 소수
    pub market: Vec<Candle>,
    pub stocks: Vec<(String, Vec<Candle>)>,
    pub errors: Vec<(String, String)>, // 조회 실패
    pub window: Window,
}

impl Group {
    /// 시장 봉으로 빈 그룹을 만든다. 봉이 너무 적으면 오류
    pub fn new(spec: &Spec, market: Vec<Candle>, window: Window) -> Result<Group> {
        if market.len() < MIN_PAIRS + 1 {
            bail!("시장 대용 {}의 일봉이 부족합니다 ({}개)", spec.mcode, market.len());
        }
        Ok(Group {
            label: spec.label,
            mcode: spec.mcode.clone(),
            rf: spec.rf_pct / 100.0,
            market,
            stocks: Vec::new(),
            errors: Vec::new(),
            window,
        })
    }

    /// 시장 대용 종목과 그래프의 종목들
    pub fn codes(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.mcode).chain(self.stocks.iter().map(|(c, _)| c))
    }
}

/// 체결 1건을 일봉에 반영. 같은 날이면 마지막 봉의 종가·고저를 고치고, `dated`이고 날짜가 바뀌었으면
/// 오늘 봉을 새로 붙인다(가장 오래된 봉은 버려 기간 유지). 토스 해외 종목은 일봉 날짜 경계가 KST와 달라
/// (`dated` = false) 마지막 봉만 고치고 새 봉은 REST 재동기화 때 붙인다. 반영했으면 true
pub fn apply_live(cs: &mut Vec<Candle>, price: f64, ts: &str, dated: bool) -> bool {
    if price <= 0.0 || ts.len() < 10 {
        return false;
    }
    let Some(last) = cs.last() else { return false };
    let (today, last_day) = (day(ts), day(&last.ts).to_string());
    if dated && today > last_day.as_str() {
        cs.push(Candle { ts: ts.to_string(), o: price, h: price, l: price, c: price, v: 0.0 });
        cs.remove(0);
        return true;
    }
    if dated && today < last_day.as_str() {
        return false; // 늦게 온 이전 날 체결
    }
    let c = cs.last_mut().expect("비어 있지 않음");
    c.c = price;
    c.h = c.h.max(price);
    c.l = c.l.min(price);
    true
}

impl Group {
    /// 체결 메시지를 해당 종목(또는 시장 ETF) 봉에 반영.
    /// `dated`: `ts`의 날짜가 일봉과 같은 기준이라 날짜가 바뀌면 새 봉을 붙여도 됨 ([`apply_live`])
    pub fn apply(&mut self, code: &str, price: f64, ts: &str, dated: bool) -> bool {
        let mut hit = false;
        if self.mcode == code {
            hit |= apply_live(&mut self.market, price, ts, dated);
        }
        for (c, cs) in self.stocks.iter_mut() {
            if c == code {
                hit |= apply_live(cs, price, ts, dated);
            }
        }
        hit
    }
}

/// 원자료 → 그릴 SML (마지막 분석 기간) + 종목별 궤적
pub fn build(g: &Group, names: &HashMap<String, String>, rm: Option<f64>) -> Sml {
    let len = g.market.len();
    let mut s = build_at(g, names, rm, len);
    let w = g.window;
    for k in (1..=w.trail).rev() {
        let Some(end) = len.checked_sub(k * w.trail_step) else { continue };
        if end < MIN_PAIRS + 1 {
            continue;
        }
        let past = build_at(g, names, rm, end);
        for p in s.points.iter_mut() {
            if let Some(q) = past.points.iter().find(|q| q.code == p.code) {
                p.trail.push((q.beta, past.alpha(q)));
            }
        }
    }
    s
}

/// 시장 봉 end개째까지에서 분석 기간(days+1개)만 잘라 계산한 SML
pub fn build_at(g: &Group, names: &HashMap<String, String>, rm: Option<f64>, end: usize) -> Sml {
    let end = end.min(g.market.len());
    let start = end.saturating_sub(g.window.days + 1);
    let m = &g.market[start..end];
    let n = m.len().saturating_sub(1);
    let mret = if n > 0 { annualize(m[0].c, m[n].c, n) } else { 0.0 };
    let mut s = Sml {
        title: format!("증권시장선 · {}", g.label),
        market: format!("{} {}", names.get(&g.mcode).cloned().unwrap_or_default(), g.mcode).trim().to_string(),
        rf: g.rf,
        rm: rm.map(|v| v / 100.0).unwrap_or(mret),
        rm_given: rm.is_some(),
        period: (
            m.first().map(|c| day(&c.ts).to_string()).unwrap_or_default(),
            m.last().map(|c| day(&c.ts).to_string()).unwrap_or_default(),
        ),
        days: n,
        points: Vec::new(),
        skipped: Vec::new(),
    };
    // 분석 기간 끝 이후의 종목 봉은 쓰지 않는다 (align은 시장 날짜만 보므로 자동으로 빠짐)
    for (code, cs) in &g.stocks {
        if *code == g.mcode {
            s.skipped.push((code.clone(), "시장 대용 종목 자체 (β=1)".into()));
            continue;
        }
        let name = names.get(code).cloned().unwrap_or_default();
        match point(code, &name, cs, m) {
            Ok(p) => s.points.push(p),
            Err(why) => s.skipped.push((code.clone(), why)),
        }
    }
    s.skipped.extend(g.errors.iter().cloned());
    s
}

#[cfg(test)]
mod tests {
    use super::testdata::{cs, levered, market_path, pt, sml_with};
    use super::*;

    #[test]
    fn beta_of_levered_stock() {
        let m = market_path(120);
        for k in [0.5, 1.0, 2.0, -0.7] {
            let p = point("X", "", &cs(&levered(&m, k), 0), &cs(&m, 0)).unwrap();
            assert!((p.beta - k).abs() < 1e-9, "k={k} beta={}", p.beta);
            assert!((p.r2 - 1.0).abs() < 1e-9);
            assert!(!p.short);
        }
    }

    #[test]
    fn aligns_by_date_and_flags_short_history() {
        let m = market_path(120);
        let s = levered(&m[60..], 1.5);
        let p = point("NEW", "", &cs(&s, 60), &cs(&m, 0)).unwrap();
        assert!((p.beta - 1.5).abs() < 1e-9);
        assert_eq!(p.days, 59);
        assert!(p.short);
        // 겹치는 날이 너무 적으면 제외
        assert!(point("NEW", "", &cs(&m[110..], 110), &cs(&m, 0)).is_err());
    }

    #[test]
    fn annualizes() {
        assert!((annualize(100.0, 110.0, 252) - 0.10).abs() < 1e-12);
        assert!((annualize(100.0, 121.0, 504) - 0.10).abs() < 1e-12);
        assert_eq!(annualize(0.0, 1.0, 10), 0.0);
    }

    #[test]
    fn zero_market_variance_is_none() {
        assert!(beta(&[(0.01, 0.0), (0.02, 0.0), (-0.01, 0.0)]).is_none());
    }

    #[test]
    fn live_trade_updates_last_close_or_appends_today() {
        let mut k = cs(&[100.0, 101.0, 102.0], 0); // 2026-01-01..03
                                                   // 같은 날: 종가·고가만 고침
        assert!(apply_live(&mut k, 105.0, "2026-01-03T10:00:00+09:00", true));
        assert_eq!((k.len(), k[2].c, k[2].h), (3, 105.0, 105.0));
        // 국내, 새 날: 오늘 봉을 붙이고 가장 오래된 봉을 버려 기간 유지
        assert!(apply_live(&mut k, 99.0, "2026-01-04T09:00:01+09:00", true));
        assert_eq!((k.len(), k[0].c, day(&k[2].ts)), (3, 101.0, "2026-01-04"));
        // 늦게 온 이전 날 체결은 무시
        assert!(!apply_live(&mut k, 1.0, "2026-01-03T15:00:00+09:00", true));
        // 해외: 날짜 경계가 달라 마지막 봉만 고침
        let mut u = cs(&[10.0, 11.0], 0);
        assert!(apply_live(&mut u, 12.0, "2026-01-03T23:40:00+09:00", false));
        assert_eq!((u.len(), u[1].c), (2, 12.0));
        assert!(!apply_live(&mut u, 0.0, "2026-01-03T23:40:00+09:00", false));
    }

    #[test]
    fn live_prices_move_return_alpha_and_market_line() {
        let m = market_path(60);
        let mut g = Group {
            label: "국내",
            mcode: "069500".into(),
            rf: 0.03,
            market: cs(&m, 0),
            stocks: vec![("005930".into(), cs(&levered(&m, 1.5), 0))],
            errors: vec![],
            window: Window { days: 59, trail: 0, trail_step: 20 },
        };
        let names = HashMap::new();
        let before = build(&g, &names, None);
        let last_ts = g.market.last().unwrap().ts.clone();
        let p0 = g.stocks[0].1.last().unwrap().c;
        assert!(g.apply("005930", p0 * 1.10, &last_ts, true));
        assert!(g.apply("069500", g.market.last().unwrap().c * 1.02, &last_ts, true));
        assert!(!g.apply("000660", 1.0, &last_ts, true));
        let after = build(&g, &names, None);
        assert!(after.points[0].ret > before.points[0].ret);
        assert!(after.rm > before.rm);
        assert_eq!(after.days, before.days);
    }

    #[test]
    fn short_but_long_enough_compares_with_own_window_market() {
        // 120거래일: 연율화는 하되 시장수익률은 같은 120일 값(연 30%)을 써서 기대수익률 계산
        let p = pt("NEW", 1.0, 0.30, 0.30, 120);
        let s = sml_with(vec![p.clone()]);
        assert!(!p.periodic && p.short);
        assert!(s.alpha(&p).abs() < 1e-12);
        // 시장수익률을 직접 지정하면 그 값 사용
        let mut s2 = sml_with(vec![p.clone()]);
        s2.rm_given = true;
        assert!((s2.expected_for(&p) - s2.expected(1.0)).abs() < 1e-12);
    }

    #[test]
    fn point_marks_period_returns_for_new_listings() {
        let m = market_path(120);
        let st = levered(&m[100..], 1.0);
        let p = point("ANT", "", &cs(&st, 100), &cs(&m, 0)).unwrap();
        assert!(p.periodic && p.short);
        assert!((p.ret - (st[st.len() - 1] / st[0] - 1.0)).abs() < 1e-12);
        assert!((p.mret - (m[119] / m[100] - 1.0)).abs() < 1e-12);
        let full = point("X", "", &cs(&levered(&m, 1.0), 0), &cs(&m, 0)).unwrap();
        assert!(!full.periodic);
    }

    #[test]
    fn ten_overlapping_days_is_enough() {
        let m = market_path(120);
        let p = point("ANT", "", &cs(&levered(&m[109..], 1.2), 109), &cs(&m, 0)).unwrap();
        assert_eq!(p.days, 10);
        assert!(p.short);
    }

    #[test]
    fn trail_uses_same_length_windows_shifted_back() {
        // 기간 60 + 궤적 3 × 20일 → 121개 봉. 앞 절반은 β 0.5, 뒤 절반은 β 2.0
        let m = market_path(121);
        let mut st = vec![50.0];
        for (i, w) in m.windows(2).enumerate() {
            let k = if i < 60 { 0.5 } else { 2.0 };
            let last = *st.last().unwrap();
            st.push(last * (1.0 + k * (w[1] / w[0] - 1.0)));
        }
        let g = Group {
            label: "국내",
            mcode: "069500".into(),
            rf: 0.03,
            market: cs(&m, 0),
            stocks: vec![("X".into(), cs(&st, 0))],
            errors: vec![],
            window: Window { days: 60, trail: 3, trail_step: 20 },
        };
        let s = build(&g, &HashMap::new(), None);
        assert_eq!(s.days, 60);
        let p = &s.points[0];
        assert!((p.beta - 2.0).abs() < 1e-9);
        assert_eq!(p.trail.len(), 3);
        // 가장 오래된 궤적(60일 전 끝)은 β 0.5 구간 전체, 이후로 β가 커지며 지금 2.0
        assert!((p.trail[0].0 - 0.5).abs() < 1e-9);
        assert!(p.trail[0].0 < p.trail[1].0 && p.trail[1].0 < p.trail[2].0 && p.trail[2].0 < p.beta);
        assert_eq!(Window { days: 60, trail: 3, trail_step: 20 }.fetch_count(), 121);
    }
}

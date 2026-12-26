//! 매매 신호 계산 (네트워크 없음): 이동평균 교차(골든크로스/데드크로스), 볼린저 하단 매수·홀딩과 그 백테스트
//!
//! 신호는 **끝난 봉**의 종가로만 계산한다. 장중의 오늘 봉은 종가가 계속 바뀌어 신호가 생겼다
//! 사라질 수 있으므로 `completed()`로 빼고 쓴다.
//!
//! ## 전략 고치기
//! - 기본값(기간·수수료)은 아래 상수를 바꾸면 `toss-order signal / strategy / backtest`에 모두 반영된다.
//!   명령마다 `--fast`, `--slow`, `--fee`로 덮어쓸 수도 있다.
//! - 이동평균 교차의 매수·매도 규칙은 `ma_cross()`, 볼린저 하단 매수가는 `bol_band()` 한 곳에서 정한다. 백테스트(`backtest_*()`)도 이 함수를
//!   그대로 부르므로, 규칙을 바꾸면 실주문 신호와 백테스트가 함께 바뀐다.
//! - 고친 뒤 `cargo test strategy`로 확인하고 `toss-order backtest ma-cross <종목>`으로 과거 성과를 본다.
//!
//! 이 모듈은 신호만 계산한다. 실제 주문 전송·확인(`y`)은 `src/bin/toss-order/`가 맡는다.

use tossinvest_core::candle::Candle;
use tossinvest_core::date::ymd;

use crate::bollinger::{band, Band};

// ───────────────────────── 편집할 기본값 ─────────────────────────

/// 단기 이동평균 기간(거래일)
pub const DEFAULT_FAST: usize = 20;
/// 장기 이동평균 기간(거래일)
pub const DEFAULT_SLOW: usize = 60;
/// 볼린저 하단 매수·홀딩: 밴드 기간(거래일)
pub const DEFAULT_BOL_PERIOD: usize = 30;
/// 볼린저 하단 매수·홀딩: 표준편차 배수
pub const DEFAULT_BOL_MULT: f64 = 2.0;
/// 백테스트에서 매수·매도 한 번마다 빼는 비용(%) — 수수료·세금·슬리피지 대략치
pub const DEFAULT_FEE_PCT: f64 = 0.1;
/// 백테스트 기본 기간(거래일)
pub const DEFAULT_BACKTEST_DAYS: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// 단기선이 장기선을 아래에서 위로 뚫음 (골든크로스)
    Buy,
    /// 단기선이 장기선을 위에서 아래로 뚫음 (데드크로스)
    Sell,
    /// 교차 없음
    Hold,
}

/// 마지막 봉 기준 이동평균 교차 상태
#[derive(Clone, Debug, PartialEq)]
pub struct MaCross {
    pub fast_now: f64,
    pub slow_now: f64,
    pub fast_prev: f64,
    pub slow_prev: f64,
    pub signal: Signal,
}

impl MaCross {
    /// 교차가 없을 때 지금 어느 쪽에 있는지 (단기선이 위면 상승 추세)
    pub fn fast_above(&self) -> bool {
        self.fast_now > self.slow_now
    }
}

/// 마지막 n개 값의 단순이동평균. 값이 n개보다 적거나 n이 0이면 None
pub fn sma(xs: &[f64], n: usize) -> Option<f64> {
    if n == 0 || xs.len() < n {
        return None;
    }
    Some(xs[xs.len() - n..].iter().sum::<f64>() / n as f64)
}

/// 종가(오래된 것이 먼저)의 마지막 값을 현재가로 바꿔 본 N일 단순 이동평균. 종가가 N개 미만이면 None
pub fn sma_at(closes: &[f64], price: f64, n: usize) -> Option<f64> {
    if n == 0 || closes.len() < n {
        return None;
    }
    let hist = &closes[closes.len() - n..closes.len() - 1];
    Some((hist.iter().sum::<f64>() + price) / n as f64)
}

/// 기간 검사: 1 ≤ fast < slow
pub fn check_periods(fast: usize, slow: usize) -> Result<(), String> {
    if fast == 0 || slow == 0 {
        return Err("이동평균 기간은 1 이상이어야 합니다".into());
    }
    if fast >= slow {
        return Err(format!("단기 기간({fast})은 장기 기간({slow})보다 짧아야 합니다"));
    }
    Ok(())
}

/// 마지막 두 봉에서 단기·장기 이동평균의 교차를 본다. 종가가 slow+1개 이상 있어야 한다.
pub fn ma_cross(closes: &[f64], fast: usize, slow: usize) -> Option<MaCross> {
    if check_periods(fast, slow).is_err() || closes.len() < slow + 1 {
        return None;
    }
    let prev = &closes[..closes.len() - 1];
    let (fast_now, slow_now) = (sma(closes, fast)?, sma(closes, slow)?);
    let (fast_prev, slow_prev) = (sma(prev, fast)?, sma(prev, slow)?);
    let signal = if fast_prev <= slow_prev && fast_now > slow_now {
        Signal::Buy
    } else if fast_prev >= slow_prev && fast_now < slow_now {
        Signal::Sell
    } else {
        Signal::Hold
    };
    Some(MaCross { fast_now, slow_now, fast_prev, slow_prev, signal })
}

/// 끝난 봉 종가 최근 n개의 볼린저 밴드. 하단이 다음 거래일의 지정가 매수가가 된다.
/// 종가가 모자라거나 하단이 0 이하면(살 수 없는 가격) None
pub fn bol_band(closes: &[f64], n: usize, k: f64) -> Option<Band> {
    if n < 2 || closes.len() < n {
        return None;
    }
    band(&closes[closes.len() - n..], k).filter(|b| b.lower > 0.0)
}

/// 봉 시각(`2026-12-15T00:00:00+09:00` 꼴)의 날짜와 UTC 오프셋(초). 오프셋이 없으면 UTC로 본다
fn date_and_offset(ts: &str) -> Option<(&str, i64)> {
    let date = ts.get(..10)?;
    let b = date.as_bytes();
    if !(b[4] == b'-' && b[7] == b'-') {
        return None;
    }
    let rest = &ts[10..];
    let offset = match rest.rfind(['+', '-']) {
        Some(i) if rest.len() - i == 6 && rest.as_bytes()[i + 3] == b':' => {
            let sign = if rest.as_bytes()[i] == b'-' { -1 } else { 1 };
            let h: i64 = rest[i + 1..i + 3].parse().ok()?;
            let m: i64 = rest[i + 4..i + 6].parse().ok()?;
            sign * (h * 3600 + m * 60)
        }
        _ => 0,
    };
    Some((date, offset))
}

/// 오늘(거래소 현지 날짜)의 봉은 아직 끝나지 않았을 수 있으므로 뺀다.
/// 현지 날짜는 봉 시각에 붙은 UTC 오프셋으로 계산한다. `now`는 유닉스 초.
pub fn completed(mut cs: Vec<Candle>, now: i64) -> Vec<Candle> {
    if let Some(last) = cs.last() {
        if let Some((date, offset)) = date_and_offset(&last.ts) {
            if date >= ymd(now + offset).as_str() {
                cs.pop();
            }
        }
    }
    cs
}

/// 체결 한 번 (진입~청산)
#[derive(Clone, Debug, PartialEq)]
pub struct Trade {
    pub entry_ts: String,
    pub entry: f64,
    pub exit_ts: String,
    pub exit: f64,
    /// 수수료를 뺀 수익률 (소수). 아직 보유 중이면 마지막 종가로 평가
    pub ret: f64,
    pub open: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Backtest {
    pub trades: Vec<Trade>,
    /// 전략 누적 수익률 (소수)
    pub total: f64,
    /// 같은 기간(첫 신호 가능일 다음 시가 ~ 마지막 종가) 그냥 보유했을 때 수익률
    pub buy_hold: f64,
    /// 전략 자산곡선의 최대 낙폭 (소수, 양수)
    pub mdd: f64,
    /// 그냥 보유했을 때의 최대 낙폭
    pub buy_hold_mdd: f64,
    /// 검사한 봉 구간 (시작, 끝)
    pub from: String,
    pub to: String,
}

/// 이동평균 교차 백테스트 (매수만, 전액 진입·전량 청산).
/// i번째 봉 종가로 신호가 나면 i+1번째 봉 시가에 체결한다 (그날 종가를 보고 같은 가격에 사는 미래참조를 피함).
/// `fee`는 매수·매도 각각에 붙는 비용 비율(소수, 예: 0.001 = 0.1%).
pub fn backtest_ma_cross(cs: &[Candle], fast: usize, slow: usize, fee: f64) -> Option<Backtest> {
    check_periods(fast, slow).ok()?;
    // 첫 신호는 slow+1번째 종가에서 가능, 체결은 그다음 봉
    if cs.len() < slow + 2 {
        return None;
    }
    let closes: Vec<f64> = cs.iter().map(|c| c.c).collect();
    let start = slow + 1; // 첫 체결 가능 봉
    let mut equity = 1.0_f64;
    let mut peak = 1.0_f64;
    let mut mdd = 0.0_f64;
    let mut pos: Option<(usize, f64)> = None; // (진입 봉, 진입가)
    let mut trades = Vec::new();
    let mut last_value = 1.0_f64;

    for i in start..cs.len() {
        // 어제 종가까지로 낸 신호를 오늘 시가에 체결
        let sig = ma_cross(&closes[..i], fast, slow).map(|m| m.signal).unwrap_or(Signal::Hold);
        match (sig, pos) {
            (Signal::Buy, None) if cs[i].o > 0.0 => {
                equity *= 1.0 - fee;
                pos = Some((i, cs[i].o));
            }
            (Signal::Sell, Some((e, entry))) => {
                let r = cs[i].o / entry;
                equity *= r * (1.0 - fee);
                trades.push(Trade {
                    entry_ts: cs[e].ts.clone(),
                    entry,
                    exit_ts: cs[i].ts.clone(),
                    exit: cs[i].o,
                    ret: (1.0 - fee) * r * (1.0 - fee) - 1.0,
                    open: false,
                });
                pos = None;
            }
            _ => {}
        }
        // 오늘 종가로 평가
        let value = match pos {
            Some((_, entry)) => equity * cs[i].c / entry,
            None => equity,
        };
        last_value = value;
        peak = peak.max(value);
        mdd = mdd.max(1.0 - value / peak);
    }
    if let Some((e, entry)) = pos {
        let last = cs.last()?;
        trades.push(Trade {
            entry_ts: cs[e].ts.clone(),
            entry,
            exit_ts: last.ts.clone(),
            exit: last.c,
            ret: (1.0 - fee) * last.c / entry - 1.0,
            open: true,
        });
    }

    let (buy_hold, buy_hold_mdd) = hold_result(&cs[start..])?;
    Some(Backtest {
        trades,
        total: last_value - 1.0,
        buy_hold,
        mdd,
        buy_hold_mdd,
        from: cs[start].ts.clone(),
        to: cs.last()?.ts.clone(),
    })
}

/// 첫 봉 시가에 사서 마지막 종가까지 그냥 보유했을 때의 (수익률, 최대낙폭)
fn hold_result(cs: &[Candle]) -> Option<(f64, f64)> {
    let base = cs.first()?.o;
    let (mut peak, mut mdd) = (base, 0.0_f64);
    for c in cs {
        peak = peak.max(c.c);
        mdd = mdd.max(1.0 - c.c / peak);
    }
    Some((if base > 0.0 { cs.last()?.c / base - 1.0 } else { 0.0 }, mdd))
}

/// 볼린저 하단 매수·홀딩 백테스트 (전액 한 번 매수, 매도 없음).
/// 날마다 전날 종가까지의 n일 밴드 하단에 지정가를 걸고, 그날 저가가 닿으면 체결로 본다
/// (시가가 이미 하단보다 낮으면 시가에 체결). 산 뒤에는 마지막 봉까지 보유한다.
/// 하단에 닿은 날이 없으면 `trades`가 비고 수익률은 0이다.
pub fn backtest_bol_hold(cs: &[Candle], n: usize, k: f64, fee: f64) -> Option<Backtest> {
    if n < 2 || cs.len() < n + 1 {
        return None;
    }
    let closes: Vec<f64> = cs.iter().map(|c| c.c).collect();
    let last = cs.last()?;
    let fill = (n..cs.len()).find_map(|i| {
        let limit = bol_band(&closes[..i], n, k)?.lower;
        (cs[i].l > 0.0 && cs[i].l <= limit).then(|| (i, cs[i].o.min(limit)))
    });
    let (mut trades, mut total, mut mdd) = (Vec::new(), 0.0, 0.0_f64);
    if let Some((e, entry)) = fill {
        let mut peak = 1.0_f64;
        for c in &cs[e..] {
            let value = (1.0 - fee) * c.c / entry;
            peak = peak.max(value);
            mdd = mdd.max(1.0 - value / peak);
        }
        total = (1.0 - fee) * last.c / entry - 1.0;
        trades.push(Trade {
            entry_ts: cs[e].ts.clone(),
            entry,
            exit_ts: last.ts.clone(),
            exit: last.c,
            ret: total,
            open: true,
        });
    }
    let (buy_hold, buy_hold_mdd) = hold_result(&cs[n..])?;
    Some(Backtest { trades, total, buy_hold, mdd, buy_hold_mdd, from: cs[n].ts.clone(), to: last.ts.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(ts: &str, o: f64, cl: f64) -> Candle {
        Candle { ts: ts.into(), o, h: o.max(cl), l: o.min(cl), c: cl, v: 0.0 }
    }

    /// 종가 목록 → 하루씩 늘어나는 봉 (시가 = 전날 종가)
    fn series(closes: &[f64]) -> Vec<Candle> {
        let day0 = 20_000 * 86_400; // 2024-10-04
        closes
            .iter()
            .enumerate()
            .map(|(i, &cl)| {
                let o = if i == 0 { cl } else { closes[i - 1] };
                c(&format!("{}T00:00:00+09:00", ymd(day0 + i as i64 * 86_400)), o, cl)
            })
            .collect()
    }

    #[test]
    fn sma_basics() {
        assert_eq!(sma(&[1.0, 2.0, 3.0, 4.0], 2), Some(3.5));
        assert_eq!(sma(&[1.0, 2.0], 2), Some(1.5));
        assert_eq!(sma(&[1.0], 2), None);
        assert_eq!(sma(&[1.0], 0), None);
    }

    #[test]
    fn sma_at_replaces_last_close_with_price() {
        let closes = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(sma_at(&closes, 5.0, 5), Some(3.0));
        assert_eq!(sma_at(&closes, 5.0, 2), Some(4.5));
        assert_eq!(sma_at(&closes, 7.0, 3), Some((3.0 + 4.0 + 7.0) / 3.0));
        assert_eq!(sma_at(&closes, 5.0, 6), None);
        assert_eq!(sma_at(&closes, 5.0, 0), None);
    }

    #[test]
    fn periods_must_be_ordered() {
        assert!(check_periods(20, 60).is_ok());
        assert!(check_periods(60, 20).is_err());
        assert!(check_periods(20, 20).is_err());
        assert!(check_periods(0, 5).is_err());
    }

    #[test]
    fn golden_cross_on_last_bar() {
        // 단기(2) vs 장기(3): 하락하다 마지막 날 급등
        let xs = [10.0, 9.0, 8.0, 7.0, 12.0];
        let m = ma_cross(&xs, 2, 3).unwrap();
        // 이전: fast=(8+7)/2=7.5, slow=(9+8+7)/3=8 → 아래, 지금: fast=9.5, slow=9 → 위
        assert_eq!(m.signal, Signal::Buy);
        assert!(m.fast_above());
    }

    #[test]
    fn dead_cross_on_last_bar() {
        let xs = [7.0, 8.0, 9.0, 10.0, 5.0];
        assert_eq!(ma_cross(&xs, 2, 3).unwrap().signal, Signal::Sell);
    }

    #[test]
    fn no_cross_is_hold() {
        let up = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let m = ma_cross(&up, 2, 3).unwrap();
        assert_eq!(m.signal, Signal::Hold);
        assert!(m.fast_above());
    }

    #[test]
    fn touching_then_crossing_counts_once() {
        // 이전 봉에서 두 선이 같고(교차 직전) 지금 위로 벌어지면 매수
        let xs = [5.0, 5.0, 5.0, 5.0, 6.0];
        assert_eq!(ma_cross(&xs, 2, 3).unwrap().signal, Signal::Buy);
        // 한 번 더 올라도 이미 위에 있으므로 관망
        let xs = [5.0, 5.0, 5.0, 5.0, 6.0, 7.0];
        assert_eq!(ma_cross(&xs, 2, 3).unwrap().signal, Signal::Hold);
    }

    #[test]
    fn needs_slow_plus_one_closes() {
        assert!(ma_cross(&[1.0, 2.0, 3.0], 2, 3).is_none());
        assert!(ma_cross(&[1.0, 2.0, 3.0, 4.0], 2, 3).is_some());
    }

    #[test]
    fn completed_drops_today_in_exchange_time() {
        let now = 1_797_292_800 + 3 * 3600; // 2026-12-15 03:00 UTC = 12:00 KST, 12-14 22:00 뉴욕
        let kr = vec![c("2026-12-14T00:00:00+09:00", 1.0, 1.0), c("2026-12-15T00:00:00+09:00", 1.0, 1.0)];
        assert_eq!(completed(kr, now).len(), 1);
        // 뉴욕은 아직 14일 저녁: 14일 봉은 그대로 두지 않고 뺀다(그날 장이 끝났어도 보수적으로)
        let us = vec![c("2026-12-11T00:00:00-05:00", 1.0, 1.0), c("2026-12-14T00:00:00-05:00", 1.0, 1.0)];
        assert_eq!(completed(us, now).len(), 1);
        // 어제 봉으로 끝나면 그대로
        let kr = vec![c("2026-12-12T00:00:00+09:00", 1.0, 1.0), c("2026-12-14T00:00:00+09:00", 1.0, 1.0)];
        assert_eq!(completed(kr, now).len(), 2);
        // 오프셋이 없으면 UTC 날짜로 비교
        let z = vec![c("2026-12-15T00:00:00Z", 1.0, 1.0)];
        assert!(completed(z, now).is_empty());
    }

    #[test]
    fn backtest_buys_next_open_after_cross_and_sells_after_dead_cross() {
        // 하락 → 상승(골든) → 하락(데드)
        let closes = [10.0, 9.0, 8.0, 7.0, 12.0, 13.0, 14.0, 6.0, 5.0, 5.0];
        let cs = series(&closes);
        let bt = backtest_ma_cross(&cs, 2, 3, 0.0).unwrap();
        assert_eq!(bt.trades.len(), 1);
        let t = &bt.trades[0];
        // 신호는 4번째(12) 종가 → 5번째 봉 시가(=12)에 매수
        assert_eq!(t.entry, 12.0);
        // 데드크로스는 7번째(6) 종가 → 8번째 봉 시가(=6)에 매도
        assert_eq!(t.exit, 6.0);
        assert!(!t.open);
        assert!((t.ret - (-0.5)).abs() < 1e-12);
        assert!((bt.total - (-0.5)).abs() < 1e-12);
        // 자산곡선: 12→13→14→(6에 청산) → 고점 14/12 대비 낙폭
        assert!((bt.mdd - (1.0 - 6.0 / 14.0)).abs() < 1e-12);
        // 그냥 보유: 시작 봉(4번 인덱스) 시가 7 → 마지막 종가 5
        assert!((bt.buy_hold - (5.0 / 7.0 - 1.0)).abs() < 1e-12);
    }

    #[test]
    fn backtest_fee_and_open_position() {
        let closes = [10.0, 9.0, 8.0, 7.0, 12.0, 13.0, 15.0];
        let cs = series(&closes);
        let bt = backtest_ma_cross(&cs, 2, 3, 0.01).unwrap();
        assert_eq!(bt.trades.len(), 1);
        let t = &bt.trades[0];
        assert!(t.open);
        assert_eq!(t.exit, 15.0);
        let want = 0.99 * 15.0 / 12.0 - 1.0;
        assert!((t.ret - want).abs() < 1e-12);
        assert!((bt.total - want).abs() < 1e-12);
    }

    #[test]
    fn bol_band_uses_last_n_closes() {
        // 최근 2개 [8, 12]: 중심 10, 모표준편차 2
        let b = bol_band(&[100.0, 8.0, 12.0], 2, 2.0).unwrap();
        assert_eq!((b.lower, b.mid, b.upper), (6.0, 10.0, 14.0));
        assert!(bol_band(&[8.0], 2, 2.0).is_none());
        assert!(bol_band(&[1.0, 100.0], 2, 2.0).is_none()); // 하단이 음수
    }

    #[test]
    fn bol_backtest_fills_at_previous_day_band_and_holds() {
        let bar = |d: u32, o: f64, l: f64, cl: f64| Candle { l, ..c(&format!("2026-01-{d:02}T00:00:00+09:00"), o, cl) };
        let mut cs = vec![
            bar(1, 8.0, 8.0, 8.0),
            bar(2, 12.0, 12.0, 12.0), // 하단 6 (3일의 지정가)
            bar(3, 12.0, 6.5, 12.0),  // 안 닿음. 하단 12 (4일의 지정가)
            bar(4, 13.0, 11.0, 14.0), // 장중에 닿음 → 12에 체결 (그날 종가가 들어간 밴드는 쓰지 않음)
            bar(5, 14.0, 7.0, 7.0),   // 다시 급락해도 더 사지도 팔지도 않음
            bar(6, 7.0, 7.0, 18.0),
        ];
        let bt = backtest_bol_hold(&cs, 2, 2.0, 0.01).unwrap();
        assert_eq!(bt.trades.len(), 1);
        let t = &bt.trades[0];
        assert_eq!((t.entry, t.exit, t.open, &t.entry_ts[..10]), (12.0, 18.0, true, "2026-01-04"));
        assert!((bt.total - (0.99 * 18.0 / 12.0 - 1.0)).abs() < 1e-12);
        assert!((bt.mdd - 0.5).abs() < 1e-12); // 종가 14 → 7
        assert!((bt.buy_hold - 0.5).abs() < 1e-12); // 3일 시가 12 → 18

        // 시가가 하단보다 낮게 출발하면 시가에 체결
        cs[3].o = 11.5;
        assert_eq!(backtest_bol_hold(&cs, 2, 2.0, 0.0).unwrap().trades[0].entry, 11.5);
    }

    #[test]
    fn bol_backtest_without_touch_stays_in_cash() {
        let up: Vec<f64> = (0..10).map(|i| 100.0 + 5.0 * i as f64).collect();
        let bt = backtest_bol_hold(&series(&up), 3, 2.0, 0.001).unwrap();
        assert!(bt.trades.is_empty());
        assert_eq!((bt.total, bt.mdd), (0.0, 0.0));
        assert!(bt.buy_hold > 0.0);
        assert!(backtest_bol_hold(&series(&[1.0, 2.0, 3.0]), 3, 2.0, 0.0).is_none());
    }

    #[test]
    fn backtest_needs_enough_bars() {
        assert!(backtest_ma_cross(&series(&[1.0, 2.0, 3.0, 4.0]), 2, 3, 0.0).is_none());
        assert!(backtest_ma_cross(&series(&[1.0, 2.0, 3.0, 4.0, 5.0]), 2, 3, 0.0).is_some());
    }
}

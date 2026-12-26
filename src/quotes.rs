//! 지수·선물 시세 상자 (`toss-ticker sml kr|us`에서 종목 표 옆에 표시)
//!
//! 토스증권 Open API에는 지수·선물 시세가 없어서 네이버 금융의 공개 시세를 쓴다.
//!   kr: 코스피·코스피200 지수·코스피200 최근월 연결 선물 (거래소 사정으로 지연 시세)·코스닥 지수
//!   us: 나스닥100 E-mini 연결 선물(CME, 10분 지연. 야후 NQ=F를 먼저 보고, 안 되면 네이버.
//!       네이버는 2026-12부터 비로그인에 가격만 준다)·나스닥 종합·S&P 500 지수
//!   us 아래: 원/달러 환율 (토스 Open API `GET /api/v1/exchange-rate`, 1분마다 갱신되는 참고용 환율)
//! 상자마다 체결 시각(KST)과 지연 여부를 함께 적는다.
//!
//! 키움 키(`KIWOOM_APP_KEY`·`KIWOOM_SECRET_KEY`)가 있으면 코스피·코스피200·코스닥 지수는 키움 실시간
//! 업종지수(`0J`)로 받는다. 키움 시세가 한 번이라도 오면 그 상자는 네이버 폴링을 멈추고, 키움 연결이
//! 끊기거나 밀려나면([`Board::kiwoom_off`]) 다시 네이버로 돌아간다. 장이 닫혀 `0J`가 오지 않는 동안은 네이버 값.
//! 선물과 미국 지수는 키움 API에 없어서 계속 네이버·야후.
//!
//! 이 파일은 상자의 상태([`Board`])만 다룬다. 받아 오기는 `fetch`, 그리기는 `render`.

use std::time::{Duration, Instant};

use anyhow::Result;

pub mod fetch;
pub mod render;

pub use fetch::{
    apply_kiwoom, client, parse_fx, refresh, FX_PATH, FX_POLL_SECS, FX_QUERY, KIWOOM_INDEX_TYPE, KR, POLL_SECS, US,
};
pub use render::{beside, render};

/// 상자 하나에 그릴 종목
#[derive(Debug)]
pub struct Item {
    pub title: &'static str,
    pub url: &'static str,
    /// 거래량 뒤에 붙일 단위 (지수는 응답에 "천주"가 붙어 옴)
    pub unit: &'static str,
    /// 응답의 delayTime이 0이어도 지연 시세임을 알릴 때
    pub note: Option<&'static str>,
    /// `url`이 빈 시세를 주면 대신 볼 네이버 종목 기본 정보(`api.stock.naver.com/.../basic`).
    /// CME 선물은 2026년 12월부터 로그인해야 실시간 시세를 주고, 비로그인에는 가격 한 개만 준다
    pub fallback: Option<&'static str>,
    /// 네이버보다 먼저 볼 야후 파이낸스 심볼 (예: "NQ=F"). 실패하면 네이버로 넘어감
    pub yahoo: Option<&'static str>,
    /// 키움 실시간 업종지수(`0J`) 업종코드 (001 코스피, 101 코스닥, 201 코스피200)
    pub kiwoom: Option<&'static str>,
}

/// 출처 표시
pub const KIWOOM_SOURCE: &str = "키움";

#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    pub price: f64,
    pub change: f64,
    pub rate: f64, // %
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub volume: String, // 누적 거래량, 천 단위 쉼표 그대로
    pub at: String,     // 체결 시각 (ISO-8601, 현지 시간대)
    pub open_now: bool, // 장중
    pub delay_min: u64, // 거래소 규정 지연(분)
    /// 가격만 있음 (등락·시고저·거래량 없음, 네이버 비로그인 선물 시세)
    pub limited: bool,
    /// 네이버가 아닌 출처 이름 (시각 줄 끝에 붙임). 네이버면 ""
    pub source: &'static str,
}

/// 상자에 그릴 상태: 마지막으로 받은 시세와 가장 최근 조회 오류
#[derive(Clone, Debug, Default)]
pub struct State {
    pub quote: Option<Quote>,
    pub error: Option<String>,
}

impl State {
    pub fn update(&mut self, r: Result<Quote>) {
        match r {
            Ok(q) => {
                self.quote = Some(q);
                self.error = None;
            }
            Err(e) => self.error = Some(format!("{e:#}")), // 이전 시세는 그대로 둠
        }
    }
}

/// 토스 원/달러 환율 (`GET /api/v1/exchange-rate`의 result)
#[derive(Clone, Debug, PartialEq)]
pub struct Fx {
    pub mid: f64,   // 매매기준율
    pub buy: f64,   // 매수 환율 (토스에서 달러 살 때)
    pub dir: i8,    // 등락 방향 1 상승, -1 하락, 0 보합·모름 (등락폭은 주지 않음)
    pub at: String, // 유효 시작 시각
}

pub const FX_TITLE: &str = "원/달러 환율";

/// 환율 상자 상태: 마지막으로 받은 환율과 가장 최근 조회 오류
#[derive(Clone, Debug, Default)]
pub struct FxState {
    pub fx: Option<Fx>,
    pub error: Option<String>,
}

/// 상자 여러 개 (위아래로 쌓아 그림). `fx`가 있으면 맨 아래에 환율 상자
#[derive(Debug)]
pub struct Board {
    pub items: &'static [Item],
    pub states: Vec<State>,
    pub fx: Option<FxState>,
    /// 상자마다 마지막 키움 실시간 수신 시각. [`KIWOOM_FRESH`] 안이면 네이버 폴링을 건너뜀
    kiwoom_at: Vec<Option<Instant>>,
}

/// 키움 실시간이 이만큼 오지 않으면(장 마감·연결 끊김) 그 상자는 다시 네이버로 받는다
pub const KIWOOM_FRESH: Duration = Duration::from_secs(60);

impl Board {
    pub fn new(items: &'static [Item]) -> Self {
        Board { items, states: vec![State::default(); items.len()], fx: None, kiwoom_at: vec![None; items.len()] }
    }

    /// 키움 실시간 업종지수로 받을 업종코드들
    pub fn kiwoom_codes(&self) -> Vec<&'static str> {
        self.items.iter().filter_map(|it| it.kiwoom).collect()
    }

    /// 키움 실시간 시세를 업종코드 `item`의 상자에 넣는다. 화면이 바뀌면 true
    pub fn set_kiwoom(&mut self, item: &str, q: Quote) -> bool {
        let Some(i) = self.items.iter().position(|it| it.kiwoom == Some(item)) else { return false };
        self.kiwoom_at[i] = Some(Instant::now());
        self.set(i, Ok(q))
    }

    /// `i`번째 상자에 조회 결과를 넣는다 (실패하면 이전 시세는 그대로). 화면이 바뀌면 true
    pub fn set(&mut self, i: usize, r: Result<Quote>) -> bool {
        let st = &mut self.states[i];
        let (before, had_err) = (st.quote.clone(), st.error.is_some());
        st.update(r);
        st.quote != before || st.error.is_some() != had_err
    }

    /// 새로 받아야 할 상자 번호들 (키움 실시간이 살아 있는 상자는 뺌)
    pub fn stale(&self) -> Vec<usize> {
        (0..self.items.len()).filter(|&i| !self.kiwoom_fresh(i)).collect()
    }

    /// 키움 연결이 끊김·밀려남: 모든 상자를 바로 네이버로 되돌림 (다음 폴링부터)
    pub fn kiwoom_off(&mut self) {
        self.kiwoom_at.iter_mut().for_each(|t| *t = None);
    }

    fn kiwoom_fresh(&self, i: usize) -> bool {
        self.kiwoom_at[i].is_some_and(|t| t.elapsed() < KIWOOM_FRESH)
    }

    /// 환율 상자도 그림
    pub fn with_fx(mut self) -> Self {
        self.fx = Some(FxState::default());
        self
    }

    /// 환율 조회 결과 반영 (실패하면 이전 환율은 그대로). 화면이 바뀌면 true
    pub fn set_fx(&mut self, r: Result<Fx>) -> bool {
        let Some(st) = self.fx.as_mut() else { return false };
        let (before, had_err) = (st.fx.clone(), st.error.is_some());
        match r {
            Ok(f) => {
                st.fx = Some(f);
                st.error = None;
            }
            Err(e) => st.error = Some(format!("{e:#}")),
        }
        st.fx != before || st.error.is_some() != had_err
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use anyhow::anyhow;
    use serde_json::Value;

    use super::fetch::{parse, parse_basic, parse_kiwoom_index, parse_yahoo};
    use super::render::kst_time;
    use super::*;
    use crate::text::vis_w;

    fn sample() -> Value {
        serde_json::json!({"pollingInterval":7000,"datas":[{
            "itemCode":"FUT","stockName":"코스피 200 선물",
            "closePrice":"742.55","compareToPreviousClosePrice":"-17.65","fluctuationsRatio":"-2.32",
            "openPrice":"744.75","highPrice":"745.35","lowPrice":"734.35",
            "accumulatedTradingVolume":"20,711","marketStatus":"OPEN",
            "localTradedAt":"2026-12-16T09:14:09+09:00",
            "closePriceRaw":"742.55","compareToPreviousClosePriceRaw":"-17.65","fluctuationsRatioRaw":"-2.32"
        }]})
    }

    #[test]
    fn parses_naver_quote() {
        let q = parse(&sample()).unwrap();
        assert_eq!((q.price, q.change, q.rate), (742.55, -17.65, -2.32));
        assert_eq!((q.open, q.high, q.low), (744.75, 745.35, 734.35));
        assert_eq!(q.volume, "20,711");
        assert!(q.open_now);
        assert!(parse(&serde_json::json!({"datas": []})).is_none());
    }

    fn us_sample(price: &str, open: &str, vol: &str, at: &str, delay: u64) -> Value {
        serde_json::json!({"datas":[{
            "stockExchangeType":{"delayTime":delay},
            "closePriceRaw":price,"compareToPreviousClosePriceRaw":"-202.32","fluctuationsRatioRaw":"-0.87",
            "openPriceRaw":open,"highPriceRaw":open,"lowPriceRaw":price,
            "accumulatedTradingVolume":vol,"marketStatus":"CLOSE","localTradedAt":at
        }]})
    }

    fn board(items: &'static [Item], vals: Vec<Value>) -> Board {
        let mut b = Board::new(items);
        for (st, v) in b.states.iter_mut().zip(vals) {
            st.update(parse(&v).ok_or_else(|| anyhow!("x")));
        }
        b
    }

    #[test]
    fn box_lines_share_one_width() {
        // 위에서부터 코스피 → 코스피200 → 코스피200 선물 → 코스닥
        let kpi = serde_json::json!({"datas":[{
            "stockExchangeType":{"delayTime":0},"closePriceRaw":"771.85","compareToPreviousClosePriceRaw":"5.98",
            "fluctuationsRatioRaw":"0.78","openPriceRaw":"744.82","highPriceRaw":"778.68","lowPriceRaw":"741.70",
            "accumulatedTradingVolume":"91,831천주","marketStatus":"CLOSE","localTradedAt":"2026-12-16T16:15:00+09:00"
        }]});
        let kospi = serde_json::json!({"datas":[{
            "stockExchangeType":{"delayTime":0},"closePriceRaw":"5139.90","compareToPreviousClosePriceRaw":"100.21",
            "fluctuationsRatioRaw":"1.99","openPriceRaw":"5192.30","highPriceRaw":"5192.30","lowPriceRaw":"5103.24",
            "accumulatedTradingVolume":"103,639천주","marketStatus":"OPEN","localTradedAt":"2026-12-17T11:36:27+09:00"
        }]});
        let b = board(KR, vec![kospi, kpi, sample()]);
        let bx = render(&b, false);
        let k = &bx;
        assert!(bx[0].contains("코스피 지수"));
        let pos = |t: &str| k.iter().position(|l| l.contains(t)).unwrap();
        assert!(pos("코스피 지수") < pos("코스피200 지수"));
        assert!(pos("코스피200 지수") < pos("코스피200 선물"));
        assert!(pos("코스피200 선물") < pos("코스닥 지수"));
        assert!(bx.iter().any(|l| l.contains("742.55") && l.contains("▼17.65 -2.32%")));
        assert!(bx.iter().any(|l| l.contains("09:14:09") && l.contains("지연 시세")));
        assert!(bx.iter().any(|l| l.contains("20,711계약")));
        assert!(k.iter().any(|l| l.contains("5139.90") && l.contains("▲100.21 +1.99%")));
        assert!(k.iter().any(|l| l.contains("771.85") && l.contains("▲5.98 +0.78%")));
        assert!(k.iter().any(|l| l.contains("91,831천주")));
        let w = vis_w(&bx[0]);
        assert!(bx.iter().all(|l| vis_w(l) == w), "{bx:#?}");
        // 색을 넣어도 폭은 같음
        assert!(render(&b, true).iter().all(|l| vis_w(l) == w));
        // 아직 시세가 없을 때
        let mut e = Board::new(KR);
        e.states[0].update(Err(anyhow!("timeout")));
        let e = render(&e, false);
        assert!(e.iter().any(|l| l.contains("조회 실패")) && e.iter().all(|l| vis_w(l) == vis_w(&e[0])));
    }

    #[test]
    fn fx_box_from_toss_exchange_rate() {
        let v = serde_json::json!({
            "baseCurrency":"USD","quoteCurrency":"KRW","rate":1371.25,"midRate":"1,350.20",
            "basisPoint":155.8,"rateChangeType":"DOWN",
            "validFrom":"2026-12-16T07:08:00Z","validUntil":"2026-12-16T07:09:00Z"
        });
        let f = parse_fx(&v).unwrap();
        assert_eq!((f.mid, f.buy, f.dir), (1350.20, 1371.25, -1));
        assert!(parse_fx(&serde_json::json!({})).is_none());

        let mut b = board(KR, vec![sample()]).with_fx();
        assert!(b.set_fx(Ok(f.clone())));
        assert!(!b.set_fx(Ok(f)));
        for color in [false, true] {
            let bx = render(&b, color);
            let w = vis_w(&bx[0]);
            assert!(bx.iter().all(|l| vis_w(l) == w), "{bx:#?}");
            assert_eq!(bx.iter().filter(|l| l.contains('┌')).count(), KR.len() + 1);
        }
        let t = render(&b, false).join("\n");
        assert!(t.contains("원/달러 환율") && t.contains("1350.20원") && t.contains("▼ 하락"), "{t}");
        assert!(t.contains("매수 1371.25원") && t.contains("16:08:00 기준"), "{t}");
        // 실패해도 이전 환율은 남김
        assert!(b.set_fx(Err(anyhow!("timeout"))));
        let t = render(&b, false).join("\n");
        assert!(t.contains("1350.20원") && t.contains("갱신 실패"), "{t}");
        // 환율 상자를 켜지 않은 보드는 그대로
        assert!(!Board::new(KR).set_fx(Err(anyhow!("x"))));
    }

    #[test]
    fn us_board_stacks_three_boxes_of_one_width() {
        let b = board(
            US,
            vec![
                us_sample("25650.75", "25800.00", "4,711", "2026-12-15T18:33:57-06:00", 10),
                us_sample("23106.43", "23525.23", "1,557,497천주", "2026-12-15T17:15:59-05:00", 0),
                us_sample("6893.46", "7019.08", "3,542,143천주", "2026-12-15T16:34:59-05:00", 0),
            ],
        );
        for color in [false, true] {
            let bx = render(&b, color);
            let w = vis_w(&bx[0]);
            assert!(bx.iter().all(|l| vis_w(l) == w), "{bx:#?}");
            assert_eq!(bx.iter().filter(|l| l.contains('┌')).count(), 3);
        }
        let t = render(&b, false).join("\n");
        for s in ["나스닥100 선물", "나스닥 종합", "S&P 500", "25650.75", "4,711계약", "1,557,497천주", "6893.46"]
        {
            assert!(t.contains(s), "{s} 없음\n{t}");
        }
        // 선물은 KST로 바꾼 시각과 10분 지연, 지수는 지연 표시 없음
        assert!(t.contains("09:33:57 · 장 마감 · 10분 지연"), "{t}");
        let ixic = t.lines().find(|l| l.contains("07:15:59")).unwrap();
        assert!(ixic.contains("장 마감") && !ixic.contains("지연"), "{t}");
        // 등락은 넓어진 상자 오른쪽 끝에
        assert!(t.lines().any(|l| l.ends_with("-0.87% │")), "{t}");
    }

    #[test]
    fn nasdaq_futures_falls_back_to_price_only_basic() {
        // 2026-12-17 네이버: polling 해외 선물은 datas가 비고, basic은 등락이 빈 문자열인 가격만 줌
        assert!(parse(&serde_json::json!({"pollingInterval":70000,"datas":[],"time":"20261217214417"})).is_none());
        let v = serde_json::json!({
            "stockEndType":"futures","reutersCode":"NQcv1",
            "stockExchangeType":{"code":"CME","delayTime":10},
            "compareToPreviousPrice":null,"closePrice":"26,752.00","compareToPreviousClosePrice":"",
            "fluctuationsRatio":"","localTradedAt":"2026-12-17T06:05:00-06:00","marketStatus":"OPEN"
        });
        let q = parse_basic(&v).unwrap();
        assert!(q.limited && q.open_now);
        assert_eq!((q.price, q.change, q.delay_min), (26752.0, 0.0, 10));
        assert!(parse_basic(&serde_json::json!({"code":"AuthenticationFail"})).is_none());

        let mut b = board(
            US,
            vec![
                serde_json::json!({}),
                us_sample("23106.43", "23525.23", "1,557,497천주", "2026-12-15T17:15:59-05:00", 0),
                us_sample("6893.46", "7019.08", "3,542,143천주", "2026-12-15T16:34:59-05:00", 0),
            ],
        );
        b.states[0].update(Ok(q));
        for color in [false, true] {
            let bx = render(&b, color);
            let w = vis_w(&bx[0]);
            assert!(bx.iter().all(|l| vis_w(l) == w), "{bx:#?}");
        }
        let t = render(&b, false).join("\n");
        assert!(t.contains("26752.00") && t.contains("로그인 전용") && t.contains("21:05:00 가격"), "{t}");
        assert!(!t.contains("시세 조회 실패"), "{t}");
    }

    #[test]
    fn nasdaq_futures_from_yahoo_chart() {
        // query1.finance.yahoo.com/v8/finance/chart/NQ=F?range=1d&interval=1m 꼴 (값은 예시)
        let v = serde_json::json!({"chart":{"result":[{
            "meta":{"currency":"USD","symbol":"NQ=F","exchangeName":"CME","gmtoffset":-21600,
                "exchangeTimezoneName":"America/Chicago","regularMarketPrice":26752.0,
                "regularMarketTime":1797509100_i64,"regularMarketDayHigh":26810.25,"regularMarketDayLow":26480.5,
                "regularMarketVolume":123456,"chartPreviousClose":26500.0,
                "currentTradingPeriod":{"regular":{"start":1797462000_i64,"end":1797544800_i64}}},
            "timestamp":[1797462000_i64,1797462060_i64],
            "indicators":{"quote":[{"open":[null,26510.5],"close":[26511.0,26512.0]}]}
        }],"error":null}});
        let q = parse_yahoo(&v, 1797510000).unwrap();
        assert_eq!((q.price, q.change, q.open, q.high, q.low), (26752.0, 252.0, 26510.5, 26810.25, 26480.5));
        assert!((q.rate - 0.950_943).abs() < 1e-4, "{}", q.rate);
        assert_eq!(q.volume, "123,456");
        assert_eq!(q.at, "2026-12-17T06:05:00-06:00");
        assert!(q.open_now && !q.limited && q.delay_min == 10);
        assert!(!parse_yahoo(&v, 1797544800).unwrap().open_now);
        assert!(parse_yahoo(&serde_json::json!({"chart":{"result":null,"error":{"code":"Not Found"}}}), 0).is_none());

        let mut b = board(US, vec![serde_json::json!({}), serde_json::json!({}), serde_json::json!({})]);
        b.states[0].update(Ok(q));
        let t = render(&b, false).join("\n");
        assert!(t.contains("▲252.00 +0.95%") && t.contains("123,456계약"), "{t}");
        assert!(t.contains("21:05:00 · 장중 · 10분 지연 · 야후"), "{t}");
    }

    fn kw(vals: &[(&str, &str)]) -> BTreeMap<String, String> {
        vals.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn parses_kiwoom_index_realtime() {
        // 2026-12-20 01:04:30 UTC = 10:04:30 KST (유닉스 초)
        let now = 1_797_728_670;
        let v = kw(&[
            ("20", "100430"),
            ("10", "-2412.61"),
            ("11", "-18.51"),
            ("12", "-0.76"),
            ("13", "725277"),
            ("16", "+2431.28"),
            ("17", "+2433.00"),
            ("18", "-2405.13"),
        ]);
        let q = parse_kiwoom_index(&v, now).unwrap();
        assert_eq!((q.price, q.change, q.rate), (2412.61, -18.51, -0.76));
        assert_eq!((q.open, q.high, q.low), (2431.28, 2433.0, 2405.13));
        assert_eq!(q.volume, "725,277천주");
        assert_eq!(q.at, "2026-12-20T10:04:30+09:00");
        assert_eq!(kst_time(&q.at).as_deref(), Some("10:04:30"));
        assert_eq!(q.source, KIWOOM_SOURCE);
        assert!(parse_kiwoom_index(&kw(&[("20", "100430")]), now).is_none());
    }

    #[test]
    fn kiwoom_quote_replaces_naver_box_until_off() {
        let mut b = Board::new(KR);
        assert_eq!(b.kiwoom_codes(), vec!["001", "201", "101"]);
        let v = kw(&[("20", "100430"), ("10", "+2412.61"), ("11", "+1.00"), ("12", "+0.04")]);
        assert!(!apply_kiwoom(&mut b, "0B", "001", &v), "업종지수가 아닌 항목은 무시");
        assert!(!apply_kiwoom(&mut b, "0J", "999", &v), "상자에 없는 업종은 무시");
        assert!(apply_kiwoom(&mut b, "0J", "101", &v));
        assert_eq!(b.states[3].quote.as_ref().unwrap().price, 2412.61, "코스닥 상자");
        assert!(b.kiwoom_fresh(3) && !b.kiwoom_fresh(0));
        assert!(!apply_kiwoom(&mut b, "0J", "101", &v), "같은 값이면 다시 그리지 않음");
        assert!(render(&b, false).iter().any(|l| l.contains("장중 · 키움")));
        b.kiwoom_off();
        assert!(!b.kiwoom_fresh(3), "끊기면 다음 폴링부터 네이버");
    }
}

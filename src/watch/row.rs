//! 워치리스트 한 줄의 값: API 응답(JSON) → 행, 정렬, 체결·REST 결과 합치기. 통신은 하지 않는다

use serde_json::Value;
use toss_ticker::{is_kr, normalize_code};

use super::{Sort, Tech};
use crate::fundamentals;

#[derive(Debug, Clone, Default)]
pub struct Row {
    pub code: String,
    pub name: String,
    pub price: Option<f64>,
    pub base: Option<f64>,
    pub currency: String,
    pub ts: String,
    /// 현재가 API에 없어서 최근 일봉 종가로 대신 표시함
    pub from_close: bool,
    /// 주당순이익 (네이버 증권, 최근 결산)
    pub eps: Option<f64>,
    /// 최근 봉(오늘)을 뺀 일봉으로 계산해 둔 RSI·이동평균 상태. 현재가를 넣어 마무리한다
    pub tech: Option<Tech>,
}

impl Row {
    pub fn krw(&self) -> bool {
        if self.currency.is_empty() {
            is_kr(&self.code)
        } else {
            self.currency == "KRW"
        }
    }
    pub fn change(&self) -> Option<(f64, f64)> {
        let (p, b) = (self.price?, self.base?);
        if b == 0.0 {
            return None;
        }
        Some((p - b, (p - b) / b))
    }
    pub fn per(&self) -> Option<f64> {
        fundamentals::per(self.price, self.eps)
    }
    pub fn rsi(&self) -> Option<f64> {
        self.tech?.rsi(self.price?)
    }
    /// 현재가를 오늘 종가로 본 LONG_RSI_PERIOD일 RSI
    pub fn long_rsi(&self) -> Option<f64> {
        self.tech?.long_rsi(self.price?)
    }
    /// 현재가를 오늘 종가로 본 SHORT_MAS[i]일 이동평균
    pub fn short_ma(&self, i: usize) -> Option<f64> {
        self.tech?.short_ma(i, self.price?)
    }
    /// 현재가가 200일선 위면 1, 아래면 -1, 같으면 0. 일봉이 모자라면 None
    pub fn vs_ma(&self) -> Option<i8> {
        let p = self.price?;
        let ma = self.tech?.ma(p)?;
        Some(if p > ma {
            1
        } else if p < ma {
            -1
        } else {
            0
        })
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64())
}

/// 일봉(최신이 먼저)에서 얻는 값: 최근 종가·시각, 그 직전 거래일 종가, RSI·200일선 상태
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Daily {
    pub last: Option<(f64, String)>,
    pub prev: Option<f64>,
    pub tech: Option<Tech>,
}

pub fn parse_daily(candles_result: &Value) -> Daily {
    let c = &candles_result["candles"];
    // 응답은 최신이 먼저. 종가가 빠진 봉이 끼면 그 앞(과거)까지만 쓴다
    let mut closes: Vec<f64> = c.as_array().into_iter().flatten().map_while(|x| num(&x["closePrice"])).collect();
    closes.reverse();
    Daily {
        last: num(&c[0]["closePrice"]).map(|p| (p, c[0]["timestamp"].as_str().unwrap_or("").to_string())),
        prev: num(&c[1]["closePrice"]),
        tech: Tech::from_closes(&closes),
    }
}

/// 받아 둔 일봉 뒤로 새 거래일이 시작됐는지: 현재가 시각의 날짜가 마지막 봉 날짜보다 뒤.
/// 현재가가 없으면(휴장·조회 실패) 바뀔 일봉도 없다. 날짜를 비교할 수 없으면 다시 받는 쪽으로
pub fn new_session(d: &Daily, price: Option<&Value>) -> bool {
    let Some(ts) = price.and_then(|p| p["timestamp"].as_str()) else { return false };
    let day = |s: &str| s.get(..10).map(str::to_string);
    match (day(ts), d.last.as_ref().and_then(|(_, t)| day(t))) {
        (Some(now), Some(last)) => now > last,
        _ => true,
    }
}

/// 현재가 응답 항목 + 일봉 → 한 줄. 현재가가 없으면(휴장·조회 실패) 최근 종가로 대신 채움
pub fn build_row(code: &str, name: Option<&String>, price: Option<&Value>, daily: Option<&Daily>) -> Row {
    let mut r = Row {
        code: code.to_string(),
        name: name.cloned().unwrap_or_default(),
        price: price.and_then(|p| num(&p["lastPrice"])),
        currency: price.and_then(|p| p["currency"].as_str()).unwrap_or("").to_string(),
        ts: price.and_then(|p| p["timestamp"].as_str()).unwrap_or("").to_string(),
        ..Default::default()
    };
    if let Some(d) = daily {
        r.base = d.prev;
        r.tech = d.tech;
        if r.price.is_none() {
            if let Some((p, ts)) = &d.last {
                r.price = Some(*p);
                r.ts = ts.clone();
                r.from_close = true;
            }
        }
    }
    r
}

pub fn sort_rows(rows: &mut [Row], sort: &Sort) {
    match sort {
        Sort::Saved => {}
        Sort::Code => rows.sort_by(|a, b| a.code.cmp(&b.code)),
        Sort::Name => rows.sort_by(|a, b| {
            let k = |r: &Row| if r.name.is_empty() { r.code.clone() } else { r.name.clone() };
            k(a).cmp(&k(b))
        }),
        Sort::Rate => rows.sort_by(|a, b| {
            let r = |x: &Row| x.change().map(|c| c.1).unwrap_or(f64::NEG_INFINITY);
            r(b).partial_cmp(&r(a)).unwrap_or(std::cmp::Ordering::Equal)
        }),
    }
}

/// 체결 메시지("trade:kr:005930")를 해당 행에 반영. 반영했으면 체결 시각
pub fn apply_trade(rows: &mut [Row], topic: &str, data: &Value) -> Option<String> {
    let mut parts = topic.splitn(3, ':');
    if parts.next()? != "trade" {
        return None;
    }
    let code = normalize_code(parts.nth(1)?);
    let row = rows.iter_mut().find(|r| r.code == code)?;
    let price = num(&data["price"])?;
    let ts = data["timestamp"].as_str().unwrap_or("").to_string();
    row.price = Some(price);
    row.ts = ts.clone();
    row.from_close = false;
    if let Some(c) = data["currency"].as_str().filter(|c| !c.is_empty()) {
        row.currency = c.to_string();
    }
    Some(ts)
}

/// REST 재동기화 결과를 반영하되, 실시간 체결이 REST 값보다 최신이면 체결 가격을 유지
pub fn merge_rest(old: &[Row], fresh: Vec<Row>) -> Vec<Row> {
    fresh
        .into_iter()
        .map(|mut r| {
            if let Some(o) = old.iter().find(|o| o.code == r.code) {
                let newer = !o.from_close && o.price.is_some() && (r.from_close || r.price.is_none() || o.ts > r.ts);
                if newer {
                    r.price = o.price;
                    r.ts = o.ts.clone();
                    r.from_close = false;
                }
            }
            r
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wave(n: usize) -> Vec<f64> {
        (0..n).map(|i| 100.0 + (i as f64 * 0.7).sin() * 5.0 + i as f64 * 0.1).collect()
    }

    fn row(code: &str, price: f64, base: Option<f64>) -> Row {
        Row { code: code.into(), price: Some(price), base, ..Default::default() }
    }

    #[test]
    fn daily_has_last_and_prev_close() {
        let v = serde_json::json!({"candles": [
            {"closePrice": "56500", "timestamp": "2026-12-11T00:00:00+09:00"}, {"closePrice": "55800"}
        ]});
        let d = parse_daily(&v);
        assert_eq!(d.last, Some((56500.0, "2026-12-11T00:00:00+09:00".to_string())));
        assert_eq!(d.prev, Some(55800.0));
        assert_eq!(parse_daily(&serde_json::json!({"candles": [{"closePrice": "1"}]})).prev, None);
    }

    #[test]
    fn rate_sort_puts_unknown_last() {
        let mut rows = vec![row("A", 100.0, Some(100.0)), row("B", 90.0, None), row("C", 110.0, Some(100.0))];
        sort_rows(&mut rows, &Sort::Rate);
        let order: Vec<&str> = rows.iter().map(|r| r.code.as_str()).collect();
        assert_eq!(order, ["C", "A", "B"]);
    }

    #[test]
    fn parse_daily_builds_tech_from_newest_first() {
        let closes = wave(200);
        let candles: Vec<Value> = closes
            .iter()
            .rev()
            .map(|c| json!({"timestamp": "2026-12-11T00:00:00+09:00", "closePrice": c.to_string()}))
            .collect();
        let d = parse_daily(&json!({ "candles": candles }));
        assert_eq!(d.prev, Some(closes[198]));
        assert_eq!(d.tech, Tech::from_closes(&closes));
        let r = build_row("NVDA", None, Some(&json!({"lastPrice": "120"})), Some(&d));
        assert!(r.rsi().is_some() && r.vs_ma().is_some());
    }

    #[test]
    fn trades_update_price_and_clear_close_mark() {
        let d = Daily {
            last: Some((56500.0, "2026-12-11T00:00:00+09:00".into())),
            prev: Some(55800.0),
            ..Default::default()
        };
        let mut rows = vec![build_row("005930", None, None, Some(&d)), row("AAPL", 190.0, Some(195.0))];
        let data = serde_json::json!({"price": "57000", "timestamp": "2026-12-14T09:00:01+09:00", "currency": "KRW"});
        assert_eq!(apply_trade(&mut rows, "trade:kr:005930", &data).as_deref(), Some("2026-12-14T09:00:01+09:00"));
        assert_eq!(rows[0].price, Some(57000.0));
        assert!(!rows[0].from_close);
        assert_eq!(rows[0].base, Some(55800.0)); // 등락 기준은 그대로
        assert!(apply_trade(&mut rows, "orderbook:kr:005930", &data).is_none());
        assert!(apply_trade(&mut rows, "trade:us:MSFT", &data).is_none());
        assert!(apply_trade(&mut rows, "trade:us:aapl", &serde_json::json!({"price": "191.2"})).is_some());
        assert_eq!(rows[1].price, Some(191.2));
    }

    #[test]
    fn rest_resync_keeps_newer_trade() {
        let mut live = row("005930", 57100.0, Some(55800.0));
        live.ts = "2026-12-14T09:00:05+09:00".into();
        let mut rest = row("005930", 57000.0, Some(55800.0));
        rest.ts = "2026-12-14T09:00:01+09:00".into();
        let merged = merge_rest(&[live.clone()], vec![rest.clone()]);
        assert_eq!(merged[0].price, Some(57100.0));
        rest.ts = "2026-12-14T09:01:00+09:00".into();
        rest.price = Some(57200.0);
        assert_eq!(merge_rest(&[live], vec![rest])[0].price, Some(57200.0));
    }

    #[test]
    fn daily_bars_are_refetched_only_after_a_new_session_starts() {
        let d = Daily { last: Some((100.0, "2026-12-18T00:00:00+09:00".into())), prev: Some(99.0), tech: None };
        let p = |ts: &str| json!({"lastPrice": "101", "timestamp": ts});
        assert!(!new_session(&d, Some(&p("2026-12-18T14:30:00+09:00"))), "같은 거래일");
        assert!(new_session(&d, Some(&p("2026-12-21T09:00:01+09:00"))), "다음 거래일 장 시작");
        assert!(!new_session(&d, None), "현재가 없음(휴장·조회 실패)");
        assert!(new_session(&d, Some(&p("?"))), "날짜를 모르면 다시 받음");
    }
}

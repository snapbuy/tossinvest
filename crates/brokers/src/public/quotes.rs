//! 시세 상자에 넣을 값 받아 오기와 응답 해석 (네이버·야후 조회, 키움 실시간 업종지수, 토스 환율 응답)

use std::collections::BTreeMap;

use anyhow::{anyhow, Context, Result};
use futures_util::future::join_all;
use serde_json::Value;

use tossinvest_core::date::ymd;
use tossinvest_core::http::{self, get_public, Provider, Retry};
use tossinvest_core::quotes::{Board, Fx, Item, Quote, KIWOOM_SOURCE};
use tossinvest_core::value::{num, parse_num};

pub const POLL_SECS: u64 = 10; // 네이버가 권하는 폴링 간격이 선물 7초
/// 키움 업종지수 실시간 항목
pub const KIWOOM_INDEX_TYPE: &str = "0J";

pub const KR: &[Item] = &[
    Item {
        title: "코스피 지수",
        url: "https://polling.finance.naver.com/api/realtime/domestic/index/KOSPI",
        unit: "",
        note: None,
        fallback: None,
        kiwoom: Some("001"),
        yahoo: None,
    },
    Item {
        title: "코스피200 지수",
        url: "https://polling.finance.naver.com/api/realtime/domestic/index/KPI200",
        unit: "",
        note: None,
        fallback: None,
        kiwoom: Some("201"),
        yahoo: None,
    },
    Item {
        title: "코스피200 선물",
        url: "https://polling.finance.naver.com/api/realtime/domestic/index/FUT",
        unit: "계약",
        note: Some("지연 시세"),
        fallback: None,
        kiwoom: None,
        yahoo: None,
    },
    Item {
        title: "코스닥 지수",
        url: "https://polling.finance.naver.com/api/realtime/domestic/index/KOSDAQ",
        unit: "",
        note: None,
        fallback: None,
        kiwoom: Some("101"),
        yahoo: None,
    },
];

pub const US: &[Item] = &[
    Item {
        title: "나스닥100 선물",
        url: "https://polling.finance.naver.com/api/realtime/worldstock/futures/NQcv1",
        unit: "계약",
        note: None,
        fallback: Some("https://api.stock.naver.com/futures/NQcv1/basic"),
        kiwoom: None,
        yahoo: Some("NQ=F"),
    },
    Item {
        title: "나스닥 종합",
        url: "https://polling.finance.naver.com/api/realtime/worldstock/index/.IXIC",
        unit: "",
        note: None,
        fallback: None,
        kiwoom: None,
        yahoo: None,
    },
    Item {
        title: "S&P 500",
        url: "https://polling.finance.naver.com/api/realtime/worldstock/index/.INX",
        unit: "",
        note: None,
        fallback: None,
        kiwoom: None,
        yahoo: None,
    },
];

pub const FX_PATH: &str = "/api/v1/exchange-rate";
pub const FX_QUERY: &[(&str, &str)] = &[("baseCurrency", "USD"), ("quoteCurrency", "KRW")];
/// 토스 환율은 1분마다 바뀌므로 이보다 자주 받지 않는다
pub const FX_POLL_SECS: u64 = 30;

/// 토스 환율 응답의 result → 환율
pub fn parse_fx(v: &Value) -> Option<Fx> {
    let mid = num(&v["midRate"]).or_else(|| num(&v["rate"]))?;
    let t = v["rateChangeType"].as_str().unwrap_or("").to_ascii_uppercase();
    let dir = if ["UP", "RIS", "INC", "상승"].iter().any(|k| t.contains(k)) {
        1
    } else if ["DOWN", "FALL", "DEC", "하락"].iter().any(|k| t.contains(k)) {
        -1
    } else {
        0
    };
    Some(Fx { mid, buy: num(&v["rate"]).unwrap_or(mid), dir, at: v["validFrom"].as_str().unwrap_or("").to_string() })
}

/// 키움 실시간 한 건 반영. 업종지수이고 그 상자가 있으면 시세를 바꾼다. 화면이 바뀌면 true
pub fn apply_kiwoom(b: &mut Board, kind: &str, item: &str, values: &BTreeMap<String, String>) -> bool {
    kind == KIWOOM_INDEX_TYPE && parse_kiwoom_index(values, unix_now()).is_some_and(|q| b.set_kiwoom(item, q))
}

/// 모두 한꺼번에 다시 받기. 키움 실시간이 살아 있는 상자는 건너뛴다. 화면이 바뀌면 true
pub async fn refresh(b: &mut Board, http: &reqwest::Client) -> bool {
    let (todo, items) = (b.stale(), b.items);
    let got = join_all(todo.iter().map(|&i| fetch(http, &items[i]))).await;
    let mut changed = false;
    for (i, r) in todo.into_iter().zip(got) {
        changed |= b.set(i, r);
    }
    changed
}

/// 네이버 시세 항목. 쉼표 없는 `…Raw` 값이 있으면 그것을 쓴다
fn field(d: &Value, key: &str) -> Option<f64> {
    let raw = format!("{key}Raw");
    parse_num(d[raw.as_str()].as_str().or_else(|| d[key].as_str())?)
}

/// 네이버 실시간 응답(국내 선물·해외 선물·해외 지수 모두 같은 꼴) → 시세
pub fn parse(v: &Value) -> Option<Quote> {
    let d = v["datas"].as_array()?.first()?;
    Some(Quote {
        price: field(d, "closePrice")?,
        change: field(d, "compareToPreviousClosePrice").unwrap_or(0.0),
        rate: field(d, "fluctuationsRatio").unwrap_or(0.0),
        open: field(d, "openPrice").unwrap_or(0.0),
        high: field(d, "highPrice").unwrap_or(0.0),
        low: field(d, "lowPrice").unwrap_or(0.0),
        volume: d["accumulatedTradingVolume"].as_str().unwrap_or("").to_string(),
        at: d["localTradedAt"].as_str().unwrap_or("").to_string(),
        open_now: d["marketStatus"].as_str() == Some("OPEN"),
        delay_min: d["stockExchangeType"]["delayTime"].as_u64().unwrap_or(0),
        limited: false,
        source: "",
    })
}

/// 네이버 종목 기본 정보(`/futures/{code}/basic`) → 가격만 있는 시세.
/// 비로그인 응답은 등락이 빈 문자열이고 시고저는 며칠 전 값이라 가격과 시각만 쓴다
pub fn parse_basic(v: &Value) -> Option<Quote> {
    Some(Quote {
        price: field(v, "closePrice")?,
        change: 0.0,
        rate: 0.0,
        open: 0.0,
        high: 0.0,
        low: 0.0,
        volume: String::new(),
        at: v["localTradedAt"].as_str().unwrap_or("").to_string(),
        open_now: v["marketStatus"].as_str() == Some("OPEN"),
        delay_min: v["stockExchangeType"]["delayTime"].as_u64().unwrap_or(0),
        limited: true,
        source: "",
    })
}

/// 키움 실시간 업종지수(`0J`) 값 → 시세. 가격·시고저는 부호가 방향을 뜻하므로 절댓값,
/// 대비·등락률은 부호 그대로. 체결시간(20, HHmmss)에 오늘 한국 날짜를 붙임. 누적거래량(13)은 천주
pub fn parse_kiwoom_index(v: &BTreeMap<String, String>, now: i64) -> Option<Quote> {
    let f = |k: &str| v.get(k)?.trim().trim_start_matches('+').parse::<f64>().ok();
    let price = f("10")?.abs();
    let t = v.get("20").map(|s| s.trim()).filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit()));
    let today = iso_local(now, 9 * 3600);
    let at = match t {
        Some(t) => format!("{}T{}:{}:{}+09:00", &today[..10], &t[..2], &t[2..4], &t[4..]),
        None => today,
    };
    let volume = v
        .get("13")
        .and_then(|s| s.trim().trim_start_matches(['+', '-']).parse::<u64>().ok())
        .and_then(|n| tossinvest_core::symbol::with_commas(&n.to_string()))
        .map(|n| format!("{n}천주"))
        .unwrap_or_default();
    Some(Quote {
        price,
        change: f("11").unwrap_or(0.0),
        rate: f("12").unwrap_or(0.0),
        open: f("16").unwrap_or(0.0).abs(),
        high: f("17").unwrap_or(0.0).abs(),
        low: f("18").unwrap_or(0.0).abs(),
        volume,
        at,
        open_now: true, // 실시간이 오는 동안은 장중
        delay_min: 0,
        limited: false,
        source: KIWOOM_SOURCE,
    })
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn client() -> Result<reqwest::Client> {
    http::client(http::QUOTE_TIMEOUT)
}

/// 유닉스 초 + UTC 오프셋(초) → "2026-12-17T06:05:00-06:00"
fn iso_local(ts: i64, off: i64) -> String {
    let t = ts + off;
    let secs = t.rem_euclid(86400);
    let (sign, a) = if off < 0 { ('-', -off) } else { ('+', off) };
    format!(
        "{}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        ymd(t),
        secs / 3600,
        secs / 60 % 60,
        secs % 60,
        a / 3600,
        a / 60 % 60
    )
}

/// 야후 파이낸스 차트 응답(`/v8/finance/chart/{sym}?range=1d&interval=1m`) → 시세.
/// 가격·고저·거래량은 meta, 시가는 1분봉 첫 값, 등락은 전 정산가(chartPreviousClose) 대비.
/// `now`(유닉스 초)가 currentTradingPeriod.regular 안이면 장중
pub fn parse_yahoo(v: &Value, now: i64) -> Option<Quote> {
    let r = v["chart"]["result"].as_array()?.first()?;
    let m = &r["meta"];
    let price = m["regularMarketPrice"].as_f64()?;
    let prev = m["chartPreviousClose"].as_f64().or_else(|| m["previousClose"].as_f64());
    let change = prev.map_or(0.0, |p| price - p);
    let rate = prev.filter(|p| *p != 0.0).map_or(0.0, |p| change / p * 100.0);
    let open =
        r["indicators"]["quote"][0]["open"].as_array().and_then(|a| a.iter().find_map(Value::as_f64)).unwrap_or(0.0);
    let vol = m["regularMarketVolume"].as_u64().map(|n| {
        let s = n.to_string();
        let mut out = String::new();
        for (i, ch) in s.chars().enumerate() {
            if i > 0 && (s.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(ch);
        }
        out
    });
    let reg = &m["currentTradingPeriod"]["regular"];
    let open_now = match (reg["start"].as_i64(), reg["end"].as_i64()) {
        (Some(a), Some(b)) => (a..b).contains(&now),
        _ => false,
    };
    let at = m["regularMarketTime"].as_i64().map(|t| iso_local(t, m["gmtoffset"].as_i64().unwrap_or(0)));
    Some(Quote {
        price,
        change,
        rate,
        open,
        high: m["regularMarketDayHigh"].as_f64().unwrap_or(0.0),
        low: m["regularMarketDayLow"].as_f64().unwrap_or(0.0),
        volume: vol.unwrap_or_default(),
        at: at.unwrap_or_default(),
        open_now,
        delay_min: 10, // CME 선물은 비전문가에게 10분 지연 (야후도 같음)
        limited: false,
        source: "야후",
    })
}

async fn fetch_yahoo(http: &reqwest::Client, sym: &str) -> Result<Quote> {
    let url = format!("https://query1.finance.yahoo.com/v8/finance/chart/{sym}");
    let v = get_public(http, Provider::Yahoo, &url, &[("range", "1d"), ("interval", "1m")], Retry::NONE).await?;
    parse_yahoo(&v, unix_now()).ok_or_else(|| anyhow!("야후 응답 형식이 바뀜"))
}

/// 야후 심볼이 있으면 야후 먼저, 안 되면 네이버. 둘 다 안 되면 두 오류를 함께
pub async fn fetch(http: &reqwest::Client, it: &Item) -> Result<Quote> {
    let Some(sym) = it.yahoo else { return fetch_naver(http, it).await };
    match fetch_yahoo(http, sym).await {
        Ok(q) => Ok(q),
        Err(ey) => fetch_naver(http, it).await.map_err(|en| anyhow!("{ey:#} / {en:#}")),
    }
}

async fn fetch_naver(http: &reqwest::Client, it: &Item) -> Result<Quote> {
    // 실패하면 다른 출처로 대신하거나 POLL_SECS 뒤 다시 받으므로 여기서 재시도하지 않는다
    let v = get_public(http, Provider::Naver, it.url, &[], Retry::NONE).await?;
    if let Some(q) = parse(&v) {
        return Ok(q);
    }
    let empty = v["datas"].as_array().is_some_and(|a| a.is_empty());
    match it.fallback {
        Some(url) if empty => {
            let v = get_public(http, Provider::Naver, url, &[], Retry::NONE).await.context("네이버 기본 정보")?;
            parse_basic(&v).ok_or_else(|| anyhow!("네이버 기본 정보 응답 형식이 바뀜"))
        }
        _ if empty => Err(anyhow!("네이버 시세가 비어 있음 (로그인 전용?)")),
        _ => Err(anyhow!("네이버 시세 응답 형식이 바뀜")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_iso_time() {
        assert_eq!(iso_local(0, 32400), "1970-01-01T09:00:00+09:00");
        assert_eq!(iso_local(951_782_400, 0), "2000-02-29T00:00:00+00:00");
    }
}

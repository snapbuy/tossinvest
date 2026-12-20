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

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use futures_util::future::join_all;
use serde_json::Value;

pub const POLL_SECS: u64 = 10; // 네이버가 권하는 폴링 간격이 선물 7초
const MIN_INNER: usize = 32; // 상자 안쪽 최소 폭(칸). 값이 길면 넓힘

const RED: &str = "\x1b[31m";
const BLUE: &str = "\x1b[34m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RST: &str = "\x1b[0m";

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

/// 키움 업종지수 실시간 항목
pub const KIWOOM_INDEX_TYPE: &str = "0J";
/// 출처 표시
pub const KIWOOM_SOURCE: &str = "키움";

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
pub const FX_PATH: &str = "/api/v1/exchange-rate";
pub const FX_QUERY: &[(&str, &str)] = &[("baseCurrency", "USD"), ("quoteCurrency", "KRW")];
/// 토스 환율은 1분마다 바뀌므로 이보다 자주 받지 않는다
pub const FX_POLL_SECS: u64 = 30;

fn dec(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.replace(',', "").parse().ok(),
        _ => None,
    }
}

/// 토스 환율 응답의 result → 환율
pub fn parse_fx(v: &Value) -> Option<Fx> {
    let mid = dec(&v["midRate"]).or_else(|| dec(&v["rate"]))?;
    let t = v["rateChangeType"].as_str().unwrap_or("").to_ascii_uppercase();
    let dir = if ["UP", "RIS", "INC", "상승"].iter().any(|k| t.contains(k)) {
        1
    } else if ["DOWN", "FALL", "DEC", "하락"].iter().any(|k| t.contains(k)) {
        -1
    } else {
        0
    };
    Some(Fx { mid, buy: dec(&v["rate"]).unwrap_or(mid), dir, at: v["validFrom"].as_str().unwrap_or("").to_string() })
}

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

    /// 키움 실시간 한 건 반영. 이 상자의 업종지수면 시세를 바꾸고 화면이 바뀌면 true
    pub fn apply_kiwoom(&mut self, kind: &str, item: &str, values: &BTreeMap<String, String>) -> bool {
        if kind != KIWOOM_INDEX_TYPE {
            return false;
        }
        let Some(i) = self.items.iter().position(|it| it.kiwoom == Some(item)) else { return false };
        let Some(q) = parse_kiwoom_index(values, unix_now()) else { return false };
        self.kiwoom_at[i] = Some(Instant::now());
        let st = &mut self.states[i];
        let changed = st.quote.as_ref() != Some(&q) || st.error.is_some();
        st.update(Ok(q));
        changed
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

    /// 모두 한꺼번에 다시 받기. 화면이 바뀌면 true
    /// 키움 실시간이 살아 있는 상자는 건너뜀
    pub async fn refresh(&mut self, http: &reqwest::Client) -> bool {
        let todo: Vec<usize> = (0..self.items.len()).filter(|&i| !self.kiwoom_fresh(i)).collect();
        let items = self.items;
        let got = join_all(todo.iter().map(|&i| fetch(http, &items[i]))).await;
        let mut changed = false;
        for (&i, r) in todo.iter().zip(got) {
            let st = &mut self.states[i];
            let (before, had_err) = (st.quote.clone(), st.error.is_some());
            st.update(r);
            changed |= st.quote != before || st.error.is_some() != had_err;
        }
        changed
    }

    /// 상자 줄들. 모든 상자가 같은 폭
    pub fn render(&self, color: bool) -> Vec<String> {
        let bodies = |inner: usize| -> Vec<(&str, Vec<String>)> {
            let mut v: Vec<(&str, Vec<String>)> =
                self.items.iter().zip(&self.states).map(|(it, st)| (it.title, body(it, st, inner, color))).collect();
            if let Some(st) = &self.fx {
                v.push((FX_TITLE, fx_body(st, inner, color)));
            }
            v
        };
        let inner = bodies(MIN_INNER)
            .iter()
            .flat_map(|(t, ls)| ls.iter().map(|l| vis_w(l) + 2).chain(std::iter::once(vis_w(t) + 5)))
            .fold(MIN_INNER, usize::max);
        let mut out = Vec::new();
        for (title, lines) in &bodies(inner) {
            out.extend(frame(title, lines, inner, color));
        }
        out
    }
}

fn num(d: &Value, key: &str) -> Option<f64> {
    let raw = format!("{key}Raw");
    d[raw.as_str()].as_str().or_else(|| d[key].as_str())?.replace(',', "").parse().ok()
}

/// 네이버 실시간 응답(국내 선물·해외 선물·해외 지수 모두 같은 꼴) → 시세
pub fn parse(v: &Value) -> Option<Quote> {
    let d = v["datas"].as_array()?.first()?;
    Some(Quote {
        price: num(d, "closePrice")?,
        change: num(d, "compareToPreviousClosePrice").unwrap_or(0.0),
        rate: num(d, "fluctuationsRatio").unwrap_or(0.0),
        open: num(d, "openPrice").unwrap_or(0.0),
        high: num(d, "highPrice").unwrap_or(0.0),
        low: num(d, "lowPrice").unwrap_or(0.0),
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
        price: num(v, "closePrice")?,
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
        .and_then(|n| toss_ticker::symbol::with_commas(&n.to_string()))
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
    Ok(reqwest::Client::builder().timeout(Duration::from_secs(5)).user_agent("toss-ticker").build()?)
}

/// 유닉스 초 + UTC 오프셋(초) → "2026-12-17T06:05:00-06:00"
fn iso_local(ts: i64, off: i64) -> String {
    let t = ts + off;
    let (days, secs) = (t.div_euclid(86400), t.rem_euclid(86400));
    // Howard Hinnant의 civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (sign, a) = if off < 0 { ('-', -off) } else { ('+', off) };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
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
    // 야후는 낯선 User-Agent에 429를 주곤 해서 브라우저 UA를 씀
    let resp = http
        .get(url)
        .query(&[("range", "1d"), ("interval", "1m")])
        .header(reqwest::header::USER_AGENT, "Mozilla/5.0")
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("야후 HTTP {status}"));
    }
    let v: Value = resp.json().await?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    parse_yahoo(&v, now).ok_or_else(|| anyhow!("야후 응답 형식이 바뀜"))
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
    let resp = http.get(it.url).send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("네이버 시세 HTTP {status}"));
    }
    let v: Value = resp.json().await?;
    if let Some(q) = parse(&v) {
        return Ok(q);
    }
    let empty = v["datas"].as_array().is_some_and(|a| a.is_empty());
    match it.fallback {
        Some(url) if empty => {
            let resp = http.get(url).send().await?;
            let status = resp.status();
            if !status.is_success() {
                return Err(anyhow!("네이버 기본 정보 HTTP {status}"));
            }
            let v: Value = resp.json().await?;
            parse_basic(&v).ok_or_else(|| anyhow!("네이버 기본 정보 응답 형식이 바뀜"))
        }
        _ if empty => Err(anyhow!("네이버 시세가 비어 있음 (로그인 전용?)")),
        _ => Err(anyhow!("네이버 시세 응답 형식이 바뀜")),
    }
}

/// "2026-12-15T18:33:57-06:00" → 한국 시각 "09:33:57". 형식이 다르면 None
pub fn kst_time(at: &str) -> Option<String> {
    let n = |r: std::ops::Range<usize>| at.get(r)?.parse::<i64>().ok();
    let secs = n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?;
    let tz = at.get(19..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let off = match tz {
        "Z" => 0,
        _ => {
            let sign = match tz.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            sign * (tz.get(1..3)?.parse::<i64>().ok()? * 3600 + tz.get(4..6)?.parse::<i64>().ok()? * 60)
        }
    };
    let k = (secs - off + 9 * 3600).rem_euclid(86400);
    Some(format!("{:02}:{:02}:{:02}", k / 3600, k / 60 % 60, k % 60))
}

// ───────────────────────── 그리기 ─────────────────────────

/// 터미널 표시 폭: ANSI 색 코드는 0, 한글·CJK는 2, 나머지(선 그리기 문자 포함)는 1
pub fn vis_w(s: &str) -> usize {
    let mut w = 0;
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            if ch.is_ascii_alphabetic() {
                esc = false;
            }
            continue;
        }
        if ch == '\x1b' {
            esc = true;
            continue;
        }
        let c = ch as u32;
        let wide = (0x1100..=0x115F).contains(&c)
            || (0x2E80..=0xA4CF).contains(&c)
            || (0xAC00..=0xD7A3).contains(&c)
            || (0xF900..=0xFAFF).contains(&c)
            || (0xFF00..=0xFF60).contains(&c);
        w += if wide { 2 } else { 1 };
    }
    w
}

/// 실시간 화면 한 프레임을 터미널 크기에 맞춤: 각 줄을 `cols - 1` 표시 폭까지 자르고(색 코드는 유지, 잘랐으면
/// 색 초기화) `rows`줄까지만 남긴다. 줄 끝마다 남은 칸을 지우고(`ESC[K`), 마지막 줄 뒤에는 줄바꿈을 넣지 않는다.
/// 줄이 넘쳐 자동 줄바꿈되거나 마지막 줄의 개행으로 화면이 한 줄 스크롤되면, 매 프레임 위로 밀렸다가
/// `ESC[H`로 다시 그려져 화면 전체가 깜박이기 때문이다.
pub fn fit_screen(s: &str, cols: usize, rows: usize) -> String {
    let max_w = cols.saturating_sub(1).max(1);
    let mut out = String::with_capacity(s.len() + rows * 8);
    for (i, line) in s.trim_end_matches('\n').split('\n').take(rows.max(1)).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let mut w = 0;
        let mut esc = false;
        let mut cut = false;
        for ch in line.chars() {
            if esc {
                out.push(ch);
                if ch.is_ascii_alphabetic() {
                    esc = false;
                }
                continue;
            }
            if ch == '\x1b' {
                esc = true;
                out.push(ch);
                continue;
            }
            let mut buf = [0u8; 4];
            let cw = vis_w(ch.encode_utf8(&mut buf));
            if w + cw > max_w {
                cut = true;
                break;
            }
            w += cw;
            out.push(ch);
        }
        if cut && line.contains('\x1b') {
            out.push_str(RST);
        }
        out.push_str("\x1b[K");
    }
    out
}

/// 표시 폭 w까지 자르기 (색 코드 없는 글자만)
fn clip(s: &str, w: usize) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        let mut buf = [0u8; 4];
        if vis_w(&out) + vis_w(ch.encode_utf8(&mut buf)) > w {
            break;
        }
        out.push(ch);
    }
    out
}

fn pad(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(vis_w(s))))
}

/// 상자 안쪽 줄들 (테두리 없이). 등락은 안쪽 폭 `inner`의 오른쪽에 붙임
fn body(it: &Item, st: &State, inner: usize, color: bool) -> Vec<String> {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let mut out = Vec::new();
    match &st.quote {
        Some(q) => {
            let c = match (color, q.change.partial_cmp(&0.0)) {
                (true, Some(std::cmp::Ordering::Greater)) => RED,
                (true, Some(std::cmp::Ordering::Less)) => BLUE,
                _ => "",
            };
            let sign = if q.change > 0.0 {
                '▲'
            } else if q.change < 0.0 {
                '▼'
            } else {
                '-'
            };
            let px = format!("{:.2}", q.price);
            if q.limited {
                let t = kst_time(&q.at).unwrap_or_else(|| q.at.get(11..19).unwrap_or(&q.at).to_string());
                out.push(format!("{b}{px}{r}"));
                out.push(format!("{d}등락·시고저는 네이버 로그인 전용{r}"));
                out.push(format!("{d}{t} 가격 · 갱신이 드묾{r}"));
                if st.error.is_some() {
                    out.push(format!("{d}갱신 실패 — 이전 시세{r}"));
                }
                return out;
            }
            let chg = format!("{sign}{:.2} {:+.2}%", q.change.abs(), q.rate);
            let gap = (inner - 2).saturating_sub(px.chars().count() + vis_w(&chg)).max(1);
            out.push(format!("{b}{c}{px}{r}{}{c}{chg}{r}", " ".repeat(gap)));
            out.push(format!("{d}시{r} {:.2} {d}고{r} {:.2} {d}저{r} {:.2}", q.open, q.high, q.low));
            let vol = if q.volume.is_empty() || q.volume == "-" {
                "-".to_string()
            } else {
                format!("{}{}", q.volume, it.unit)
            };
            out.push(format!("{d}거래량{r} {vol}"));
            let t = kst_time(&q.at).unwrap_or_else(|| q.at.get(11..19).unwrap_or(&q.at).to_string());
            let state = if q.open_now { "장중" } else { "장 마감" };
            let delay =
                if q.delay_min > 0 { Some(format!("{}분 지연", q.delay_min)) } else { it.note.map(str::to_string) };
            let src = if q.source.is_empty() { String::new() } else { format!(" · {}", q.source) };
            out.push(match delay {
                Some(dl) => format!("{d}{t} · {state} · {dl}{src}{r}"),
                None => format!("{d}{t} · {state}{src}{r}"),
            });
            if st.error.is_some() {
                out.push(format!("{d}갱신 실패 — 이전 시세{r}"));
            }
        }
        None => {
            out.push(match &st.error {
                Some(_) => "시세 조회 실패".into(),
                None => "시세 받는 중…".into(),
            });
            if let Some(e) = &st.error {
                out.push(format!("{d}{}{r}", clip(e, MIN_INNER - 2)));
            }
        }
    }
    out
}

/// 환율 상자 안쪽 줄들. 토스는 등락 방향만 주므로 화살표만 붙임
fn fx_body(st: &FxState, inner: usize, color: bool) -> Vec<String> {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let mut out = Vec::new();
    match &st.fx {
        Some(f) => {
            let (c, dir) = match f.dir {
                1 => (if color { RED } else { "" }, "▲ 상승"),
                -1 => (if color { BLUE } else { "" }, "▼ 하락"),
                _ => ("", "-"),
            };
            let px = format!("{:.2}원", f.mid);
            let gap = (inner - 2).saturating_sub(vis_w(&px) + vis_w(dir)).max(1);
            out.push(format!("{b}{c}{px}{r}{}{c}{dir}{r}", " ".repeat(gap)));
            out.push(format!("{d}매수{r} {:.2}원 {d}· 위는 매매기준율{r}", f.buy));
            let t = kst_time(&f.at).unwrap_or_else(|| f.at.get(11..19).unwrap_or(&f.at).to_string());
            out.push(format!("{d}{t} 기준 · 1분마다 갱신{r}"));
            if st.error.is_some() {
                out.push(format!("{d}갱신 실패 — 이전 환율{r}"));
            }
        }
        None => {
            out.push(match &st.error {
                Some(_) => "환율 조회 실패".into(),
                None => "환율 받는 중…".into(),
            });
            if let Some(e) = &st.error {
                out.push(format!("{d}{}{r}", clip(e, MIN_INNER - 2)));
            }
        }
    }
    out
}

/// 테두리 두르기. 안쪽 폭 `inner`
fn frame(title: &str, lines: &[String], inner: usize, color: bool) -> Vec<String> {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let title = format!(" {title} ");
    let mut out = vec![format!("{d}┌─{r}{b}{title}{r}{d}{}┐{r}", "─".repeat(inner - 1 - vis_w(&title)))];
    out.extend(lines.iter().map(|s| format!("{d}│{r} {} {d}│{r}", pad(s, inner - 2))));
    out.push(format!("{d}└{}┘{r}", "─".repeat(inner)));
    out
}

/// 표 옆에 상자 붙이기. 표의 앞 `pair`줄(머리줄·종목 행)과 상자를 머리줄 높이부터 나란히 두고, 상자가 더 길면
/// 빈 줄을 끼운 뒤 나머지(각주)를 잇는다. 상자는 자기와 같은 줄에 있는 표 줄 바로 뒤(보통 알파 열 뒤)에 붙어,
/// 상자 아래 행의 긴 꼬리말(짧은 기간 표시 등) 때문에 오른쪽으로 밀리지 않는다.
/// 가로로는 머리줄(표의 마지막 열 끝)에서 `gap`칸 띄운다. 상자 옆 행에 꼬리말이 있어 그보다 길면
/// 그 끝에서 3칸 띄운다. 폭 `max_w`에 안 들어가면 상자를 표 위에 둔다.
pub fn beside(table: &str, pair: usize, bx: &[String], max_w: usize, gap: usize) -> String {
    const MIN_GAP: usize = 3;
    let lines: Vec<&str> = table.lines().collect();
    let pair = pair.min(lines.len());
    let head_w = lines.first().map(|l| vis_w(l)).unwrap_or(0);
    let rows_w = lines[..pair.min(bx.len())].iter().map(|l| vis_w(l)).max().unwrap_or(0);
    let box_w = bx.iter().map(|l| vis_w(l)).max().unwrap_or(0);
    // 폭이 모자라면 간격을 최소 3칸까지 줄여서라도 표 옆(머리줄 높이)에 둔다
    let min_col = head_w.max(rows_w) + MIN_GAP;
    let col = (head_w + gap).max(rows_w + MIN_GAP).min(max_w.saturating_sub(box_w)).max(min_col);
    let mut out = String::new();
    if col + box_w > max_w {
        for l in bx {
            out += l;
            out.push('\n');
        }
        out += table;
        return out;
    }
    for i in 0..pair.max(bx.len()) {
        let left = lines.get(i).filter(|_| i < pair).copied().unwrap_or("");
        match bx.get(i) {
            Some(b) => out += &format!("{left}{}{b}\n", " ".repeat(col - vis_w(left))),
            None => out += &format!("{left}\n"),
        }
    }
    for l in &lines[pair..] {
        out += l;
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_screen_clips_width_and_height_without_trailing_newline() {
        // 폭 10 → 한 줄 최대 9칸. 한글은 2칸, 색 코드는 0칸
        let s = "가나다라마바\n\x1b[31mabcdefghijkl\x1b[0m\nshort\nfourth\n";
        let out = fit_screen(s, 10, 3);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines.len(), 3, "rows까지만");
        assert!(!out.ends_with('\n'), "마지막 줄 뒤 개행이 있으면 화면이 스크롤됨");
        assert_eq!(lines[0], "가나다라\x1b[K");
        assert_eq!(lines[1], "\x1b[31mabcdefghi\x1b[0m\x1b[K", "잘린 색 줄은 색 초기화");
        assert_eq!(lines[2], "short\x1b[K");
        assert!(lines.iter().all(|l| vis_w(l) <= 9));
    }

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
        let bx = b.render(false);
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
        assert!(b.render(true).iter().all(|l| vis_w(l) == w));
        // 아직 시세가 없을 때
        let mut e = Board::new(KR);
        e.states[0].update(Err(anyhow!("timeout")));
        let e = e.render(false);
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
            let bx = b.render(color);
            let w = vis_w(&bx[0]);
            assert!(bx.iter().all(|l| vis_w(l) == w), "{bx:#?}");
            assert_eq!(bx.iter().filter(|l| l.contains('┌')).count(), KR.len() + 1);
        }
        let t = b.render(false).join("\n");
        assert!(t.contains("원/달러 환율") && t.contains("1350.20원") && t.contains("▼ 하락"), "{t}");
        assert!(t.contains("매수 1371.25원") && t.contains("16:08:00 기준"), "{t}");
        // 실패해도 이전 환율은 남김
        assert!(b.set_fx(Err(anyhow!("timeout"))));
        let t = b.render(false).join("\n");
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
            let bx = b.render(color);
            let w = vis_w(&bx[0]);
            assert!(bx.iter().all(|l| vis_w(l) == w), "{bx:#?}");
            assert_eq!(bx.iter().filter(|l| l.contains('┌')).count(), 3);
        }
        let t = b.render(false).join("\n");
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
            let bx = b.render(color);
            let w = vis_w(&bx[0]);
            assert!(bx.iter().all(|l| vis_w(l) == w), "{bx:#?}");
        }
        let t = b.render(false).join("\n");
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
        let t = b.render(false).join("\n");
        assert!(t.contains("▲252.00 +0.95%") && t.contains("123,456계약"), "{t}");
        assert!(t.contains("21:05:00 · 장중 · 10분 지연 · 야후"), "{t}");
        assert_eq!(iso_local(0, 32400), "1970-01-01T09:00:00+09:00");
        assert_eq!(iso_local(951_782_400, 0), "2000-02-29T00:00:00+00:00");
    }

    #[test]
    fn converts_trade_time_to_kst() {
        assert_eq!(kst_time("2026-12-16T09:14:09+09:00").as_deref(), Some("09:14:09"));
        assert_eq!(kst_time("2026-12-15T18:33:57-06:00").as_deref(), Some("09:33:57"));
        assert_eq!(kst_time("2026-12-15T23:00:00.000Z").as_deref(), Some("08:00:00"));
        assert_eq!(kst_time("bogus"), None);
    }

    #[test]
    fn places_box_beside_or_above_table() {
        let bx: Vec<String> = vec!["[a]".into(), "[b]".into(), "[c]".into()];
        let t = "head\n1 x\n* note that is long\n";
        let out = beside(t, 2, &bx, 80, 3);
        assert_eq!(out, "head   [a]\n1 x    [b]\n       [c]\n* note that is long\n");
        // 머리줄 끝에서 8칸
        assert_eq!(
            beside(t, 2, &bx, 80, 8),
            "head        [a]\n1 x         [b]\n            [c]\n* note that is long\n"
        );
        // 상자 아래 행의 긴 꼬리말은 상자 위치에 영향 없음
        let t = "head\n1 x\n2 y\n3 z\n4 w *짧은 기간\n* note\n";
        assert_eq!(beside(t, 5, &bx, 80, 3), "head   [a]\n1 x    [b]\n2 y    [c]\n3 z\n4 w *짧은 기간\n* note\n");
        // 폭이 모자라면 위에
        assert_eq!(beside(t, 2, &bx, 8, 3), format!("[a]\n[b]\n[c]\n{t}"));
        // 8칸 간격이 안 들어가면 간격을 줄여 머리줄 높이에 그대로 둠
        let t2 = "head\n1 x\n* note that is long\n";
        assert_eq!(beside(t2, 2, &bx, 13, 8), "head      [a]\n1 x       [b]\n          [c]\n* note that is long\n");
        assert_eq!(vis_w("\x1b[31m삼성\x1b[0m│"), 5);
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
        assert!(!b.apply_kiwoom("0B", "001", &v), "업종지수가 아닌 항목은 무시");
        assert!(!b.apply_kiwoom("0J", "999", &v), "상자에 없는 업종은 무시");
        assert!(b.apply_kiwoom("0J", "101", &v));
        assert_eq!(b.states[3].quote.as_ref().unwrap().price, 2412.61, "코스닥 상자");
        assert!(b.kiwoom_fresh(3) && !b.kiwoom_fresh(0));
        assert!(!b.apply_kiwoom("0J", "101", &v), "같은 값이면 다시 그리지 않음");
        assert!(b.render(false).iter().any(|l| l.contains("장중 · 키움")));
        b.kiwoom_off();
        assert!(!b.kiwoom_fresh(3), "끊기면 다음 폴링부터 네이버");
    }
}

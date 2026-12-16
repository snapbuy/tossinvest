//! 지수·선물 시세 상자 (`toss-ticker sml kr|us`에서 종목 표 옆에 표시)
//!
//! 토스증권 Open API에는 지수·선물 시세가 없어서 네이버 금융의 공개 시세를 쓴다.
//!   kr: 코스피200 최근월 연결 선물 (거래소 사정으로 지연 시세)
//!   us: 나스닥100 E-mini 연결 선물(CME, 10분 지연)·나스닥 종합·S&P 500 지수
//! 상자마다 체결 시각(KST)과 지연 여부를 함께 적는다.

use std::time::Duration;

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
}

pub const KR: &[Item] = &[Item {
    title: "코스피200 선물",
    url: "https://polling.finance.naver.com/api/realtime/domestic/index/FUT",
    unit: "계약",
    note: Some("지연 시세"),
}];

pub const US: &[Item] = &[
    Item {
        title: "나스닥100 선물",
        url: "https://polling.finance.naver.com/api/realtime/worldstock/futures/NQcv1",
        unit: "계약",
        note: None,
    },
    Item {
        title: "나스닥 종합",
        url: "https://polling.finance.naver.com/api/realtime/worldstock/index/.IXIC",
        unit: "",
        note: None,
    },
    Item {
        title: "S&P 500",
        url: "https://polling.finance.naver.com/api/realtime/worldstock/index/.INX",
        unit: "",
        note: None,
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

/// 상자 여러 개 (위아래로 쌓아 그림)
#[derive(Debug)]
pub struct Board {
    pub items: &'static [Item],
    pub states: Vec<State>,
}

impl Board {
    pub fn new(items: &'static [Item]) -> Self {
        Board { items, states: vec![State::default(); items.len()] }
    }

    /// 모두 한꺼번에 다시 받기. 화면이 바뀌면 true
    pub async fn refresh(&mut self, http: &reqwest::Client) -> bool {
        let got = join_all(self.items.iter().map(|it| fetch(http, it))).await;
        let mut changed = false;
        for (st, r) in self.states.iter_mut().zip(got) {
            let (before, had_err) = (st.quote.clone(), st.error.is_some());
            st.update(r);
            changed |= st.quote != before || st.error.is_some() != had_err;
        }
        changed
    }

    /// 상자 줄들. 모든 상자가 같은 폭
    pub fn render(&self, color: bool) -> Vec<String> {
        let bodies = |inner: usize| -> Vec<Vec<String>> {
            self.items.iter().zip(&self.states).map(|(it, st)| body(it, st, inner, color)).collect()
        };
        let inner = bodies(MIN_INNER)
            .iter()
            .flatten()
            .map(|l| vis_w(l) + 2)
            .chain(self.items.iter().map(|it| vis_w(it.title) + 5))
            .fold(MIN_INNER, usize::max);
        let mut out = Vec::new();
        for (it, lines) in self.items.iter().zip(&bodies(inner)) {
            out.extend(frame(it.title, lines, inner, color));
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
    })
}

pub fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().timeout(Duration::from_secs(5)).user_agent("toss-ticker").build()?)
}

pub async fn fetch(http: &reqwest::Client, it: &Item) -> Result<Quote> {
    let resp = http.get(it.url).send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("네이버 시세 HTTP {status}"));
    }
    let v: Value = resp.json().await?;
    parse(&v).ok_or_else(|| anyhow!("네이버 시세 응답 형식이 바뀜"))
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
            out.push(match delay {
                Some(dl) => format!("{d}{t} · {state} · {dl}{r}"),
                None => format!("{d}{t} · {state}{r}"),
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

/// 테두리 두르기. 안쪽 폭 `inner`
fn frame(title: &str, lines: &[String], inner: usize, color: bool) -> Vec<String> {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let title = format!(" {title} ");
    let mut out = vec![format!("{d}┌─{r}{b}{title}{r}{d}{}┐{r}", "─".repeat(inner - 1 - vis_w(&title)))];
    out.extend(lines.iter().map(|s| format!("{d}│{r} {} {d}│{r}", pad(s, inner - 2))));
    out.push(format!("{d}└{}┘{r}", "─".repeat(inner)));
    out
}

/// 표 옆에 상자 붙이기. 표의 앞 `pair`줄(머리줄·종목 행)과 상자를 나란히 두되, 상자의 마지막 줄을 표의
/// 마지막 종목 행에 맞춘다. 상자가 더 길면 머리줄부터 두고 빈 줄을 끼운 뒤 나머지(각주)를 잇는다.
/// 상자의 오른쪽 끝은 `right`(그래프 β축 끝)에 맞추되, 표와 겹치면 표 바로 옆에 둔다.
/// 폭 `max_w`에 안 들어가면 상자를 표 위에 둔다.
pub fn beside(table: &str, pair: usize, bx: &[String], max_w: usize, right: usize) -> String {
    const GAP: usize = 3;
    let lines: Vec<&str> = table.lines().collect();
    let pair = pair.min(lines.len());
    let left_w = lines[..pair].iter().map(|l| vis_w(l)).max().unwrap_or(0);
    let box_w = bx.iter().map(|l| vis_w(l)).max().unwrap_or(0);
    let mut out = String::new();
    if left_w + GAP + box_w > max_w {
        for l in bx {
            out += l;
            out.push('\n');
        }
        out += table;
        return out;
    }
    let top = pair.saturating_sub(bx.len());
    let col = (left_w + GAP).max(right.saturating_sub(box_w)).min(max_w - box_w);
    for i in 0..pair.max(bx.len()) {
        let left = lines.get(i).filter(|_| i < pair).copied().unwrap_or("");
        match i.checked_sub(top).and_then(|j| bx.get(j)) {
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
        let b = board(KR, vec![sample()]);
        let bx = b.render(false);
        assert!(bx[0].contains("코스피200 선물"));
        assert!(bx.iter().any(|l| l.contains("742.55") && l.contains("▼17.65 -2.32%")));
        assert!(bx.iter().any(|l| l.contains("09:14:09") && l.contains("지연 시세")));
        assert!(bx.iter().any(|l| l.contains("20,711계약")));
        let w = vis_w(&bx[0]);
        assert!(bx.iter().all(|l| vis_w(l) == w), "{bx:#?}");
        // 색을 넣어도 폭은 같음
        assert!(b.render(true).iter().all(|l| vis_w(l) == w));
        // 아직 시세가 없을 때
        let mut e = Board::new(KR);
        e.states[0].update(Err(anyhow!("timeout")));
        let e = e.render(false);
        assert!(e.iter().any(|l| l.contains("조회 실패")) && e.iter().all(|l| vis_w(l) == w));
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
        let out = beside(t, 2, &bx, 80, 0);
        assert_eq!(out, "head   [a]\n1 x    [b]\n       [c]\n* note that is long\n");
        // 표가 더 길면 상자 끝을 표의 마지막 종목 행에 맞춤
        let t = "head\n1 x\n2 y\n3 z\n4 w\n* note\n";
        assert_eq!(beside(t, 5, &bx, 80, 0), "head\n1 x\n2 y    [a]\n3 z    [b]\n4 w    [c]\n* note\n");
        // 오른쪽 끝을 그래프 β축 끝(15칸)에 맞춤. 폭을 넘으면 폭 안에서
        assert_eq!(beside(t, 5, &bx, 80, 15), "head\n1 x\n2 y         [a]\n3 z         [b]\n4 w         [c]\n* note\n");
        assert_eq!(beside(t, 5, &bx, 13, 15), "head\n1 x\n2 y       [a]\n3 z       [b]\n4 w       [c]\n* note\n");
        // 폭이 모자라면 위에
        assert_eq!(beside(t, 2, &bx, 8, 0), format!("[a]\n[b]\n[c]\n{t}"));
        assert_eq!(vis_w("\x1b[31m삼성\x1b[0m│"), 5);
    }
}

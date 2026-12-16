//! KOSPI200 지수 선물 시세 상자 (`toss-ticker sml kr`에서 종목 표 옆에 표시)
//!
//! 토스증권 Open API에는 지수·선물 시세가 없어서 네이버 금융의 공개 시세(최근월 연결 선물 "FUT")를 쓴다.
//! 거래소 사정으로 선물 시세는 지연되어(보통 20분) 오므로 상자에 체결 시각과 "지연"을 함께 적는다.

use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::Value;

pub const URL: &str = "https://polling.finance.naver.com/api/realtime/domestic/index/FUT";
pub const POLL_SECS: u64 = 10; // 네이버가 권하는 폴링 간격이 7초
const INNER: usize = 32; // 상자 안쪽 폭(칸)

const RED: &str = "\x1b[31m";
const BLUE: &str = "\x1b[34m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RST: &str = "\x1b[0m";

#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    pub name: String,
    pub price: f64,
    pub change: f64,
    pub rate: f64, // %
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub volume: String, // 누적 거래량(계약), 천 단위 쉼표 그대로
    pub at: String,     // 체결 시각 (ISO-8601, KST)
    pub open_now: bool, // 장중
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

fn num(d: &Value, key: &str) -> Option<f64> {
    let raw = format!("{key}Raw");
    d[raw.as_str()].as_str().or_else(|| d[key].as_str())?.replace(',', "").parse().ok()
}

/// 네이버 실시간 응답 → 시세
pub fn parse(v: &Value) -> Option<Quote> {
    let d = v["datas"].as_array()?.first()?;
    Some(Quote {
        name: d["stockName"].as_str().unwrap_or("코스피 200 선물").to_string(),
        price: num(d, "closePrice")?,
        change: num(d, "compareToPreviousClosePrice").unwrap_or(0.0),
        rate: num(d, "fluctuationsRatio").unwrap_or(0.0),
        open: num(d, "openPrice").unwrap_or(0.0),
        high: num(d, "highPrice").unwrap_or(0.0),
        low: num(d, "lowPrice").unwrap_or(0.0),
        volume: d["accumulatedTradingVolume"].as_str().unwrap_or("").to_string(),
        at: d["localTradedAt"].as_str().unwrap_or("").to_string(),
        open_now: d["marketStatus"].as_str() == Some("OPEN"),
    })
}

pub fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().timeout(Duration::from_secs(5)).user_agent("toss-ticker").build()?)
}

pub async fn fetch(http: &reqwest::Client) -> Result<Quote> {
    let resp = http.get(URL).send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("네이버 선물 시세 HTTP {status}"));
    }
    let v: Value = resp.json().await?;
    parse(&v).ok_or_else(|| anyhow!("네이버 선물 시세 응답 형식이 바뀜"))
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

/// 시세 상자 줄들 (모두 같은 표시 폭)
pub fn render_box(st: &State, color: bool) -> Vec<String> {
    let (b, d, r) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let title = " 코스피200 선물 ";
    let mut out = vec![format!("{d}┌─{r}{b}{title}{r}{d}{}┐{r}", "─".repeat(INNER - 1 - vis_w(title)))];
    let line = |s: String| format!("{d}│{r} {} {d}│{r}", pad(&s, INNER - 2));
    match &st.quote {
        Some(q) => {
            let c = if !color {
                ""
            } else if q.change > 0.0 {
                RED
            } else if q.change < 0.0 {
                BLUE
            } else {
                ""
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
            let gap = (INNER - 2).saturating_sub(px.chars().count() + vis_w(&chg)).max(1);
            out.push(line(format!("{b}{c}{px}{r}{}{c}{chg}{r}", " ".repeat(gap))));
            out.push(line(format!("{d}시{r} {:.2} {d}고{r} {:.2} {d}저{r} {:.2}", q.open, q.high, q.low)));
            out.push(line(format!("{d}거래량{r} {}계약", if q.volume.is_empty() { "-" } else { &q.volume })));
            let t = q.at.get(11..19).unwrap_or(&q.at);
            let state = if q.open_now { "장중" } else { "장 마감" };
            out.push(line(format!("{d}{t} · {state} · 지연 시세{r}")));
            if st.error.is_some() {
                out.push(line(format!("{d}갱신 실패 — 이전 시세{r}")));
            }
        }
        None => {
            out.push(line(match &st.error {
                Some(_) => "시세 조회 실패".into(),
                None => "시세 받는 중…".into(),
            }));
            if let Some(e) = &st.error {
                out.push(line(format!("{d}{}{r}", clip(e, INNER - 2))));
            }
        }
    }
    out.push(format!("{d}└{}┘{r}", "─".repeat(INNER)));
    out
}

/// 표 옆에 상자 붙이기. 표의 앞 `pair`줄(머리줄·종목 행)과 상자를 나란히 두고, 상자가 더 길면 빈 줄을 끼운 뒤
/// 나머지(각주)를 잇는다. 폭 `max_w`에 안 들어가면 상자를 표 위에 둔다.
pub fn beside(table: &str, pair: usize, bx: &[String], max_w: usize) -> String {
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
    for i in 0..pair.max(bx.len()) {
        let left = lines.get(i).filter(|_| i < pair).copied().unwrap_or("");
        match bx.get(i) {
            Some(b) => out += &format!("{left}{}{b}\n", " ".repeat(left_w - vis_w(left) + GAP)),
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

    #[test]
    fn box_lines_share_one_width() {
        let st = State { quote: parse(&sample()), error: None };
        let bx = render_box(&st, false);
        assert!(bx.iter().any(|l| l.contains("742.55") && l.contains("▼17.65 -2.32%")));
        assert!(bx.iter().any(|l| l.contains("09:14:09") && l.contains("지연")));
        let w = vis_w(&bx[0]);
        assert!(bx.iter().all(|l| vis_w(l) == w), "{bx:#?}");
        // 색을 넣어도 폭은 같음
        let c = render_box(&st, true);
        assert!(c.iter().all(|l| vis_w(l) == w));
        // 아직 시세가 없을 때
        let e = render_box(&State { quote: None, error: Some("timeout".into()) }, false);
        assert!(e.iter().any(|l| l.contains("조회 실패")) && e.iter().all(|l| vis_w(l) == w));
    }

    #[test]
    fn places_box_beside_or_above_table() {
        let bx: Vec<String> = vec!["[a]".into(), "[b]".into(), "[c]".into()];
        let t = "head\n1 x\n* note that is long\n";
        let out = beside(t, 2, &bx, 80);
        assert_eq!(out, "head   [a]\n1 x    [b]\n       [c]\n* note that is long\n");
        // 폭이 모자라면 위에
        assert_eq!(beside(t, 2, &bx, 8), format!("[a]\n[b]\n[c]\n{t}"));
        assert_eq!(vis_w("\x1b[31m삼성\x1b[0m│"), 5);
    }
}

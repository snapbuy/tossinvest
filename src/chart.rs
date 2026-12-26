//! `toss-ticker chart`: 캔들(OHLCV)을 받아 터미널에 캔들차트·선차트로 그린다
//!
//! 데이터는 REST GET /api/v1/candles (일봉 1d, 분봉 1m — 분봉은 국내만). 한 번에 최대 200개라
//! 더 많이 요청하면 응답의 nextBefore로 이어서 받는다. 화면보다 봉이 많으면 여러 봉을 한 칸으로 묶는다.

use std::{
    collections::HashSet,
    io::{IsTerminal, Write},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use tokio::time::interval;
use toss_ticker::live::{Background, Event, Live};
use toss_ticker::value::num;
use toss_ticker::{is_kr, normalize_code, trade_declaration, TokenCache};

use toss_ticker::api_get;

mod render;
pub use render::{render, View};
use render::{DIM, RST, VOL_ROWS};

const MAX_COUNT: usize = 1000;
use toss_ticker::candles::PAGE;
const MIN_EVERY_SECS: u64 = 5;
const RESYNC_SECS: u64 = 60;
const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만

pub const USAGE: &str = "\
사용법: toss-ticker chart <종목> [옵션]

  종목      국내 6자리 코드(005930) 또는 해외 티커(NVDA)

  봉 단위:
    -d, --daily      일봉 (기본)
    -m, --minute     분봉 (국내 종목만 — 토스 Open API 제한)
    -i, --interval I 1d 또는 1m 으로 지정 (종목 뒤에 1d / 1m 만 써도 됨)

  옵션:
    -n, --count N    봉 개수 (기본: 화면 폭에 맞춤, 최대 1000)
                     화면보다 많으면 여러 봉을 한 칸으로 묶어서 그림
    -l, --line       선 차트 (종가). 기본은 캔들차트
    -H, --height N   차트 높이(줄) (기본: 터미널 높이에 맞춤)
    --once           한 번만 그리고 끝냄 (기본은 실시간 갱신)
    -e, --every S    실시간 모드에서 REST로 봉 전체를 다시 맞추는 주기(초, 기본 60, 최소 5)
    --before T       이 시각 이전 봉만 (예: 2026-06-30 또는 2026-06-30T15:30:00+09:00)
    --no-volume      거래량 막대 숨김
    --raw            수정주가 미적용

  실시간: 터미널에서 실행하면 웹소켓 체결을 받아 마지막 봉(가격·고저·거래량)을 바로 고치고,
          분봉은 분이 바뀌면 새 봉을 붙입니다. 주기적으로 REST로 다시 맞춰 빠진 체결을 보정.
          파이프로 출력하거나 --once면 한 번만 그림.
  색: 상승 빨강, 하락 파랑 (NO_COLOR 환경변수나 파이프 출력이면 색 없음)

  예: toss-ticker chart NVDA
      toss-ticker chart 005930 -m
      toss-ticker chart AAPL -n 500 --line";

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug, Clone)]
pub struct Opts {
    symbol: String,
    minute: bool,
    count: Option<usize>,
    line: bool,
    height: Option<usize>,
    every: Option<u64>,
    once: bool,
    before: Option<String>,
    volume: bool,
    adjusted: bool,
}

pub fn parse_args(args: &[String]) -> Result<Opts> {
    let mut o = Opts {
        symbol: String::new(),
        minute: false,
        count: None,
        line: false,
        height: None,
        every: None,
        once: false,
        before: None,
        volume: true,
        adjusted: true,
    };
    let mut positional = Vec::new();
    let mut interval: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-n" | "--count" => {
                let n: usize = value(a)?.parse().map_err(|_| anyhow!("--count는 숫자"))?;
                o.count = Some(n.clamp(1, MAX_COUNT));
            }
            "-d" | "--daily" => interval = Some("1d".into()),
            "-m" | "--minute" => interval = Some("1m".into()),
            "-i" | "--interval" => interval = Some(value(a)?),
            "-l" | "--line" => o.line = true,
            "-H" | "--height" => {
                let h: usize = value(a)?.parse().map_err(|_| anyhow!("--height는 숫자"))?;
                o.height = Some(h.clamp(4, 100));
            }
            "-e" | "--every" => {
                let s: u64 = value(a)?.parse().map_err(|_| anyhow!("--every는 숫자(초)"))?;
                o.every = Some(s.max(MIN_EVERY_SECS));
            }
            "--before" => o.before = Some(before_arg(&value(a)?)),
            "--once" => o.once = true,
            "--no-volume" => o.volume = false,
            "--raw" => o.adjusted = false,
            s if s.starts_with('-') => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            s => positional.push(s.to_string()),
        }
    }
    let mut pos = positional.into_iter();
    o.symbol = normalize_code(&pos.next().ok_or_else(|| anyhow!("종목이 필요합니다\n\n{USAGE}"))?);
    let pos_iv = pos.next();
    if let (Some(_), Some(p)) = (&interval, &pos_iv) {
        bail!("봉 단위를 두 번 지정했습니다: {p} (옵션과 함께 쓰지 마세요)");
    }
    if let Some(iv) = interval.or(pos_iv) {
        o.minute = match iv.to_lowercase().as_str() {
            "1d" | "d" | "day" | "daily" | "일" | "일봉" => false,
            "1m" | "m" | "min" | "minute" | "분" | "분봉" => true,
            _ => bail!("봉 단위는 1d(일봉) 또는 1m(분봉)입니다: {iv}"),
        };
    }
    if let Some(extra) = pos.next() {
        bail!("인자가 너무 많습니다: {extra}\n\n{USAGE}");
    }
    if o.minute && !is_kr(&o.symbol) {
        bail!("분봉(1m)은 국내 종목(KOSPI·KOSDAQ)만 지원합니다 (토스 Open API 제한). 해외 종목은 1d로 보세요.");
    }
    Ok(o)
}

/// "2026-06-30" → 그날 장 마감까지 포함되도록 "2026-06-30T23:59:59+09:00"
fn before_arg(s: &str) -> String {
    let b = s.as_bytes();
    if s.len() == 10 && b[4] == b'-' && b[7] == b'-' {
        format!("{s}T23:59:59+09:00")
    } else {
        s.to_string()
    }
}

// ───────────────────────── 데이터 ─────────────────────────

pub use toss_ticker::candles::{parse_candles, Candle};
pub use toss_ticker::symbol::fmt_price;

/// count개까지 페이지를 넘기며 받는다. 반환은 오래된 봉이 먼저. (봉, 통화)
async fn fetch(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    o: &Opts,
    count: usize,
) -> Result<(Vec<Candle>, Option<String>)> {
    let interval = if o.minute { "1m" } else { "1d" };
    let adjusted = o.adjusted.to_string();
    let mut before = o.before.clone();
    let mut out: Vec<Candle> = Vec::new();
    let mut seen = HashSet::new();
    let mut currency = None;
    while out.len() < count {
        let n = (count - out.len()).min(PAGE).to_string();
        let mut q = vec![
            ("symbol", o.symbol.as_str()),
            ("interval", interval),
            ("count", n.as_str()),
            ("adjusted", adjusted.as_str()),
        ];
        if let Some(b) = &before {
            q.push(("before", b.as_str()));
        }
        let result = api_get(http, auth, "/api/v1/candles", &q).await?;
        if currency.is_none() {
            currency = result["candles"][0]["currency"].as_str().map(String::from);
        }
        let page = parse_candles(&result);
        let before_len = out.len();
        for c in page {
            if seen.insert(c.ts.clone()) {
                out.push(c);
            }
        }
        before = result["nextBefore"].as_str().map(String::from);
        if before.is_none() || out.len() == before_len {
            break;
        }
    }
    out.truncate(count);
    out.reverse();
    Ok((out, currency))
}

async fn fetch_name(http: &reqwest::Client, auth: &mut TokenCache, symbol: &str) -> Option<String> {
    let list = api_get(http, auth, "/api/v1/stocks", &[("symbols", symbol)]).await.ok()?;
    list.as_array()?
        .iter()
        .find(|s| s["symbol"].as_str() == Some(symbol))
        .and_then(|s| s["name"].as_str())
        .map(String::from)
}

// ───────────────────────── 실행 ─────────────────────────

/// 터미널 (열, 행). COLUMNS/LINES 환경변수 → `stty size`(창 크기가 바뀔 때만 다시 읽음) → 기본 100×30
pub(crate) fn term_size() -> (usize, usize) {
    toss_ticker::book_box::term_size_or((100, 30))
}

/// 체결 1건을 봉에 반영. 분봉은 분이 바뀌면 새 봉을 붙이고(가장 오래된 봉은 버림), 일봉은 마지막 봉만 고친다.
/// (해외 일봉은 날짜 경계가 KST와 달라 새 일봉은 REST 재동기화 때 붙인다.) 반영했으면 true.
pub fn apply_trade(cs: &mut Vec<Candle>, price: f64, vol: f64, ts: &str, minute: bool, keep: usize) -> bool {
    let key = |t: &str| t.get(0..16).map(String::from);
    if minute {
        let (Some(k), last) = (key(ts), cs.last().and_then(|c| key(&c.ts))) else { return false };
        match last {
            Some(l) if k < l => return false, // 늦게 온 이전 분 체결
            Some(l) if k == l => {}
            _ => {
                cs.push(Candle {
                    ts: format!("{k}{}", ts.get(16..19).map_or("", |_| ":00")),
                    o: price,
                    h: price,
                    l: price,
                    c: price,
                    v: 0.0,
                });
                if cs.len() > keep.max(1) {
                    cs.remove(0);
                }
            }
        }
    }
    let Some(c) = cs.last_mut() else { return false };
    c.c = price;
    c.h = c.h.max(price);
    c.l = c.l.min(price);
    c.v += vol;
    true
}

struct Layout {
    width: usize,
    height: usize,
    count: usize,
}

fn layout(o: &Opts) -> Layout {
    let (cols, rows) = term_size();
    let width = cols.clamp(30, 400);
    let pw_guess = width.saturating_sub(14);
    let count = o.count.unwrap_or(if o.line { (pw_guess * 2).min(400) } else { (pw_guess / 2).clamp(20, PAGE) });
    let height = o.height.unwrap_or_else(|| {
        let reserved = 9 + if o.volume { VOL_ROWS } else { 0 };
        rows.saturating_sub(reserved).clamp(6, 40)
    });
    Layout { width, height, count }
}

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = toss_ticker::http::client(toss_ticker::http::READ_TIMEOUT)?;
    let name = fetch_name(&http, &mut auth, &o.symbol).await;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let title = format!(
        "{}{} · {}{}",
        name.map(|n| format!("{n} ")).unwrap_or_default(),
        o.symbol,
        if o.minute { "분봉" } else { "일봉" },
        if o.line { " (선)" } else { "" }
    );
    let view = |lay: &Layout, krw: bool| View {
        width: lay.width,
        height: lay.height,
        line: o.line,
        volume: o.volume,
        color,
        minute: o.minute,
        krw,
    };

    let mut lay = layout(&o);
    let (mut cs, currency) = fetch(&http, &mut auth, &o, lay.count).await?;
    let krw = currency.map_or(is_kr(&o.symbol), |c| c == "KRW");
    if o.once || !tty {
        print!("{}", render(&title, &cs, &view(&lay, krw)));
        return Ok(());
    }

    // ── 실시간: 웹소켓 체결로 마지막 봉 갱신 + 주기적 REST 재동기화 ──
    let (d, r) = if color { (DIM, RST) } else { ("", "") };
    let every = o.every.unwrap_or(RESYNC_SECS);
    let mut rest = Background::new(auth);
    let mut live = Live::new(trade_declaration("chart-1", std::slice::from_ref(&o.symbol)))
        .waiting_text("실시간 연결됨 · 체결 대기 중 (장 시간이 아니면 체결이 오지 않음)")
        .fallback(format!(" (차트는 {every}초마다 REST로 갱신)"));
    let mut rest_status = String::new();
    let mut last_trade: Option<String> = None;
    let mut dirty = true;
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut resync = interval(Duration::from_secs(every));
    resync.tick().await;
    let mut size_checked = Instant::now();
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    loop {
        // REST 재동기화가 토큰 캐시를 빌려 간 동안에는 재연결을 미룬다 (조회가 끝나면 곧바로)
        if let Some(auth) = rest.state() {
            if live.ensure(auth).await.is_some() {
                dirty = true;
            }
        }

        tokio::select! {
            _ = frame.tick() => {
                if size_checked.elapsed() > Duration::from_secs(1) {
                    let new = layout(&o);
                    if (new.width, new.height) != (lay.width, lay.height) {
                        print!("\x1b[2J");
                        dirty = true;
                    }
                    lay = Layout { count: lay.count, ..new };
                    size_checked = Instant::now();
                }
                if dirty {
                    let status = live.status();
                    let mut screen = render(&title, &cs, &view(&lay, krw));
                    let live_s = match &last_trade {
                        Some(t) => format!("● 실시간 · 마지막 체결 {}", t.get(11..19).unwrap_or(t)),
                        None => format!("○ {status}"),
                    };
                    screen += &format!("{d}{live_s} · REST 재동기화 {every}초 · Ctrl+C 종료{r}");
                    if last_trade.is_some() && !status.starts_with("실시간") {
                        screen += &format!("\n{d}{status}{r}");
                    }
                    if !rest_status.is_empty() {
                        screen += &format!("\n{d}{rest_status}{r}");
                    }
                    // 지우고 다시 그리면 깜빡이므로 덮어쓰고 줄 끝만 지운다
                    let body = screen.replace('\n', "\x1b[K\n");
                    let mut out = std::io::stdout().lock();
                    let _ = write!(out, "\x1b[H{body}\x1b[K\x1b[J");
                    let _ = out.flush();
                    dirty = false;
                }
            }
            _ = resync.tick() => {
                // 별도 태스크에서 (그동안 체결 반영·화면 갱신은 계속)
                let (http, o, count) = (http.clone(), o.clone(), lay.count);
                rest.start(move |mut auth| async move {
                    let r = fetch(&http, &mut auth, &o, count).await;
                    (auth, r)
                });
            }
            r = rest.done() => {
                match r {
                    Ok((fresh, _)) => {
                        if !fresh.is_empty() {
                            cs = fresh;
                        }
                        rest_status.clear();
                    }
                    Err(e) => rest_status = format!("REST 갱신 실패: {e:#}"),
                }
                dirty = true;
            }
            ev = live.next() => {
                match ev {
                    Event::Message { topic, data } if topic.starts_with("trade:") => {
                        if let (Some(p), Some(ts)) = (num(&data["price"]), data["timestamp"].as_str()) {
                            let v = num(&data["volume"]).unwrap_or(0.0);
                            if apply_trade(&mut cs, p, v, ts, o.minute, lay.count) {
                                last_trade = Some(ts.to_string());
                            }
                        }
                    }
                    Event::Rejected(rej) => {
                        rest_status = format!("실시간 구독 거부: {} — REST {every}초 갱신만 동작", Value::Array(rej));
                    }
                    Event::Idle => continue,
                    _ => {}
                }
                dirty = true;
            }
        }
    }
}

// ───────────────────────── 테스트 ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(s: &str) -> Result<Opts> {
        parse_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    fn c(ts: &str, o: f64, h: f64, l: f64, cl: f64, v: f64) -> Candle {
        Candle { ts: ts.into(), o, h, l, c: cl, v }
    }

    #[test]
    fn parses_api_candles_in_response_order() {
        let r = json!({"candles": [
            {"timestamp": "2026-12-10T00:00:00+09:00", "openPrice": "71000", "highPrice": "72000",
             "lowPrice": "70500", "closePrice": "71800", "volume": "1234", "currency": "KRW"},
            {"timestamp": "2026-12-09T00:00:00+09:00", "openPrice": "70000", "highPrice": "71200",
             "lowPrice": "69900", "closePrice": "71000", "volume": "999", "currency": "KRW"},
            {"timestamp": "bad"}
        ], "nextBefore": null});
        let cs = parse_candles(&r);
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[0], c("2026-12-10T00:00:00+09:00", 71000.0, 72000.0, 70500.0, 71800.0, 1234.0));
    }

    #[test]
    fn trades_update_last_minute_and_roll_over() {
        let mut cs = vec![
            c("2026-12-11T09:00:00+09:00", 100.0, 101.0, 99.0, 100.0, 10.0),
            c("2026-12-11T09:01:00+09:00", 100.0, 102.0, 100.0, 101.0, 5.0),
        ];
        // 같은 분: 종가·고가·거래량만 갱신
        assert!(apply_trade(&mut cs, 103.0, 2.0, "2026-12-11T09:01:30.120+09:00", true, 2));
        assert_eq!((cs[1].c, cs[1].h, cs[1].l, cs[1].v), (103.0, 103.0, 100.0, 7.0));
        // 다음 분: 새 봉, 개수 유지 위해 가장 오래된 봉 버림
        assert!(apply_trade(&mut cs, 98.0, 1.0, "2026-12-11T09:02:05.000+09:00", true, 2));
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[0].ts, "2026-12-11T09:01:00+09:00");
        assert_eq!(cs[1], c("2026-12-11T09:02:00", 98.0, 98.0, 98.0, 98.0, 1.0));
        // 늦게 온 이전 분 체결은 무시
        assert!(!apply_trade(&mut cs, 50.0, 1.0, "2026-12-11T09:01:59.000+09:00", true, 2));
        assert_eq!(cs[1].l, 98.0);
    }

    #[test]
    fn trades_update_daily_last_bar_only() {
        let mut cs = vec![c("2026-12-10T00:00:00+09:00", 10.0, 11.0, 9.5, 10.5, 100.0)];
        assert!(apply_trade(&mut cs, 9.0, 3.0, "2026-12-11T00:30:00.000+09:00", false, 50));
        assert_eq!(cs.len(), 1);
        assert_eq!((cs[0].c, cs[0].l, cs[0].v), (9.0, 9.0, 103.0));
        assert!(!apply_trade(&mut Vec::new(), 1.0, 1.0, "2026-12-11T00:30:00+09:00", false, 5));
    }

    #[test]
    fn prices_format_by_currency() {
        assert_eq!(fmt_price(71234.4, true), "71,234");
        assert_eq!(fmt_price(1234.567, false), "1,234.57");
        assert_eq!(fmt_price(0.12345, false), "0.1235");
    }

    #[test]
    fn args_validate_interval_and_market() {
        let o = args("nvda --line -n 50").unwrap();
        assert_eq!(o.symbol, "NVDA");
        assert!(o.line && !o.minute);
        assert_eq!(o.count, Some(50));
        assert!(args("005930 1m -e 1").unwrap().every == Some(MIN_EVERY_SECS));
        assert!(args("005930 --once").unwrap().once);
        assert!(format!("{:#}", args("NVDA 1m").unwrap_err()).contains("국내"));
        assert!(args("NVDA 5m").is_err());
        assert!(args("005930 -m").unwrap().minute);
        assert!(args("005930 --interval 1m").unwrap().minute);
        assert!(!args("005930 -m --daily").unwrap().minute); // 마지막 지정이 이김
        assert!(format!("{:#}", args("NVDA --minute").unwrap_err()).contains("국내"));
        assert!(args("005930 1m -d").is_err());
        assert!(args("").is_err());
        assert_eq!(args("AAPL --before 2026-06-30").unwrap().before.as_deref(), Some("2026-06-30T23:59:59+09:00"));
    }
}

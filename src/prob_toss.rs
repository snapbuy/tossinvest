//! `toss-ticker prob`: 토스 일봉으로 [`tossinvest_tui::prob`] 계산·화면을 돌린다
//!
//! 터미널이면 웹소켓 체결(`trade:kr`·`trade:us`)로 오늘 봉의 종가·고가·저가를 실시간으로 바꾸고, 그 봉의 종가를
//! 현재가로 확률·지정가를 계속 다시 계산한다. 정규장 중이고 체결이 들어오고 있으면 '장마감까지' 열(남은 장 시간 동안
//! 닿을 확률)도 보인다. 오늘 봉은 60초마다 REST로 다시 받아 맞춘다. 파이프 출력이나 `--once`면 한 번만 그린다.

use std::{
    io::{IsTerminal, Write},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, Result};
use serde_json::Value;
use tokio::time::interval;
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::candles::{fetch_daily_many, Candle};
use tossinvest_brokers::live::{Background, Event, Live};
use tossinvest_brokers::ws::trade_declaration;
use tossinvest_core::date;
use tossinvest_core::symbol::{is_kr, normalize_code};
use tossinvest_core::value::num;
use tossinvest_tui::prob::{self, View};
use tossinvest_tui::text::fit_screen;

use crate::chart::term_size;

const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만
const RESYNC_SECS: u64 = 60;
const FETCH_CONCURRENCY: usize = 8;
/// 마지막 체결이 이보다 오래되면 '장마감까지' 열을 숨김 (휴장일·거래정지 등)
const LIVE_STALE: Duration = Duration::from_secs(300);

pub fn parse_args(args: &[String]) -> Result<prob::Opts> {
    let mut o = prob::parse_args(args, "toss-ticker prob")?;
    let mut syms: Vec<String> = Vec::new();
    for s in o.symbols.drain(..).map(|s| normalize_code(&s)) {
        if !syms.contains(&s) {
            syms.push(s);
        }
    }
    o.symbols = syms;
    Ok(o)
}

// ───────────────────────── 실행 ─────────────────────────

struct Item {
    sym: String,
    title: String,
    krw: bool,
    fee: f64,
    cs: Vec<Candle>,
    /// 마지막 체결 시각(화면 표시용)과 받은 때
    last_trade: Option<(String, Instant)>,
}

/// 체결가로 마지막 봉(오늘 봉)의 종가·고가·저가를 바꾼다. 새 날 봉은 REST 재동기화가 붙인다
fn apply_trade(cs: &mut [Candle], price: f64) -> bool {
    let Some(c) = cs.last_mut() else { return false };
    if !(price.is_finite() && price > 0.0) {
        return false;
    }
    c.c = price;
    c.h = c.h.max(price);
    c.l = c.l.min(price);
    true
}

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// live: 실시간 화면(제목에 지금 시각, 장중이면 '장마감까지' 열)
fn screen(items: &[Item], o: &prob::Opts, color: bool, live: bool) -> String {
    let mut out = String::new();
    for (i, it) in items.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let fresh = it.last_trade.as_ref().is_some_and(|(_, at)| at.elapsed() < LIVE_STALE);
        let session_left = if live && fresh { date::session_left(it.krw, now_unix()) } else { None };
        // 실시간 화면이면 지금 시각만: 국내는 KST, 미국은 미국 동부 현지시간
        let title =
            if live { format!("{} · {}", it.title, date::market_hms(it.krw, now_unix())) } else { it.title.clone() };
        out += &prob::render(
            &title,
            &it.cs,
            &o.targets,
            &o.stops,
            o.hold,
            it.fee,
            &View { krw: it.krw, color, session_left },
        );
    }
    out
}

pub async fn run(o: prob::Opts, mut auth: TokenCache) -> Result<()> {
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    // 이름은 한 번에, 일봉은 종목별로, 둘은 서로 기다리지 않게 동시에 받는다
    let _ = auth.get().await;
    let mut auth_names = auth.fork();
    let (names, daily) = tokio::join!(
        tossinvest_brokers::toss::fetch_names(&http, &mut auth_names, &o.symbols),
        fetch_daily_many(&http, &mut auth, &o.symbols, o.days, FETCH_CONCURRENCY),
    );
    let mut items = Vec::new();
    for (sym, result) in daily {
        let krw = is_kr(&sym);
        let cs = result.map_err(|e| anyhow!("{sym} 일봉 조회 실패: {e}"))?;
        let title = format!("{}{sym}", names.get(&sym).map(|n| format!("{n} ")).unwrap_or_default());
        items.push(Item { sym, title, krw, fee: o.fee.unwrap_or(prob::default_fee(krw)), cs, last_trade: None });
    }
    if o.once || !tty {
        print!("{}", screen(&items, &o, color, false));
        return Ok(());
    }

    // ── 실시간: 웹소켓 체결로 오늘 봉 갱신 + 주기적 REST 재동기화 ──
    let (d, r) = if color { ("\x1b[2m", "\x1b[0m") } else { ("", "") };
    let mut rest = Background::new(auth);
    let mut live = Live::new(trade_declaration("prob-1", &o.symbols))
        .waiting_text("실시간 연결됨 · 체결 대기 중 (장 시간이 아니면 체결이 오지 않음)")
        .fallback(format!(" ({RESYNC_SECS}초마다 REST로 갱신)"));
    let mut rest_status = String::new();
    let mut dirty = true;
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut resync = interval(Duration::from_secs(RESYNC_SECS));
    resync.tick().await;
    let mut tick_sec = interval(Duration::from_secs(1)); // 제목 시각·'장마감까지'는 시간이 흐르면 바뀜
                                                         // 터미널 크기는 stty를 띄워 읽으므로 1초마다만 확인. 바뀌면 한 번 지우고 다시 그림
    let mut size = term_size();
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
                if dirty {
                    let mut s = screen(&items, &o, color, true);
                    // 정상일 때는 아무것도 안 붙이고, 연결 중·오류일 때만 한 줄
                    let status = live.status();
                    if status != "실시간" && !status.starts_with("실시간 연결됨") {
                        s += &format!("\n{d}{status}{r}");
                    }
                    if !rest_status.is_empty() {
                        s += &format!("\n{d}{rest_status}{r}");
                    }
                    // 덮어쓰기로 다시 그리되, 터미널보다 넓거나 긴 줄은 잘라 자동 줄바꿈·스크롤이 없게 한다.
                    // 동기화 출력(?2026)을 지원하는 터미널은 한 프레임을 다 받은 뒤 한 번에 그림 (모르면 무시)
                    let body = fit_screen(&s, size.0, size.1);
                    let mut out = std::io::stdout().lock();
                    let _ = write!(out, "\x1b[?2026h\x1b[H{body}\x1b[J\x1b[?2026l");
                    let _ = out.flush();
                    dirty = false;
                }
            }
            _ = tick_sec.tick() => {
                let new = term_size();
                if new != size {
                    size = new;
                    print!("\x1b[2J");
                }
                dirty = true;
            }
            _ = resync.tick() => {
                // 별도 태스크에서 (그동안 체결 반영·화면 갱신은 계속)
                let syms: Vec<String> = items.iter().map(|it| it.sym.clone()).collect();
                let (http, days) = (http.clone(), o.days);
                rest.start(move |mut auth| async move {
                    let r = fetch_daily_many(&http, &mut auth, &syms, days, FETCH_CONCURRENCY).await;
                    (auth, r)
                });
            }
            fresh = rest.done() => {
                rest_status.clear();
                for (it, (_, result)) in items.iter_mut().zip(fresh) {
                    match result {
                        Ok(cs) if !cs.is_empty() => it.cs = cs,
                        Ok(_) => {}
                        Err(e) => rest_status = format!("REST 갱신 실패: {e:#}"),
                    }
                }
                dirty = true;
            }
            ev = live.next() => {
                match ev {
                    Event::Message { topic, data } if topic.starts_with("trade:") => {
                        // topic 예: "trade:kr:005930"
                        let code = topic.rsplit(':').next().unwrap_or("");
                        let (Some(p), Some(ts)) = (num(&data["price"]), data["timestamp"].as_str()) else { continue };
                        if let Some(it) = items.iter_mut().find(|it| it.sym == code) {
                            if apply_trade(&mut it.cs, p) {
                                it.last_trade = Some((ts.to_string(), Instant::now()));
                            }
                        }
                    }
                    Event::Rejected(rej) => {
                        rest_status = format!("실시간 구독 거부: {} — REST {RESYNC_SECS}초 갱신만 동작", Value::Array(rej));
                    }
                    Event::Idle => continue,
                    _ => {}
                }
                dirty = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trade_updates_last_candle() {
        let mut cs = vec![Candle { ts: "2026-12-17".into(), o: 100.0, h: 101.0, l: 99.0, c: 100.0, v: 0.0 }];
        assert!(apply_trade(&mut cs, 102.0));
        assert_eq!((cs[0].c, cs[0].h, cs[0].l), (102.0, 102.0, 99.0));
        assert!(apply_trade(&mut cs, 98.5));
        assert_eq!((cs[0].c, cs[0].h, cs[0].l), (98.5, 102.0, 98.5));
        assert!(!apply_trade(&mut cs, 0.0));
        assert!(!apply_trade(&mut [], 1.0));
    }
}

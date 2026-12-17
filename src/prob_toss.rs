//! `toss-ticker prob`: 토스 일봉으로 [`toss_ticker::prob`] 계산·화면을 돌린다
//!
//! 터미널이면 웹소켓 체결(`trade:kr`·`trade:us`)로 오늘 봉의 종가·고가·저가를 실시간으로 바꾸고, 그 봉의 종가를
//! 현재가로 확률·지정가를 계속 다시 계산한다. 정규장 중이고 체결이 들어오고 있으면 '장마감까지' 열(남은 장 시간 동안
//! 닿을 확률)도 보인다. 오늘 봉은 60초마다 REST로 다시 받아 맞춘다. 파이프 출력이나 `--once`면 한 번만 그린다.

use std::{
    io::{IsTerminal, Write},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::{chart::term_size, quotes::fit_screen};
use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::time::interval;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use toss_ticker::{
    candles::{num, Candle},
    hub::Ws,
    is_kr, normalize_code,
    prob::{self, View},
    ws_error_is_auth, ws_error_is_benign, TokenCache,
};

const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만
const RESYNC_SECS: u64 = 60;
const PING_SECS: u64 = 60;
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

async fn fetch_name(http: &reqwest::Client, auth: &mut TokenCache, symbol: &str) -> Option<String> {
    let list = toss_ticker::api_get(http, auth, "/api/v1/stocks", &[("symbols", symbol)]).await.ok()?;
    list.as_array()?
        .iter()
        .find(|s| s["symbol"].as_str() == Some(symbol))
        .and_then(|s| s["name"].as_str())
        .map(String::from)
}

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
        let session_left = if live && fresh { prob::session_left(it.krw, now_unix()) } else { None };
        // 실시간 화면이면 지금 시각만: 국내는 KST, 미국은 미국 동부 현지시간
        let title =
            if live { format!("{} · {}", it.title, prob::market_hms(it.krw, now_unix())) } else { it.title.clone() };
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

async fn connect_ws(auth: &mut TokenCache, syms: &[String]) -> Result<Ws> {
    // 로컬 허브를 거쳐 다른 toss 프로그램과 연결 하나를 같이 씀 (계정당 웹소켓 2개 제한)
    let mut ws = toss_ticker::hub::connect(auth).await?;
    let kr: Vec<&String> = syms.iter().filter(|s| is_kr(s)).collect();
    let us: Vec<&String> = syms.iter().filter(|s| !is_kr(s)).collect();
    let mut decl = vec![json!({"id": "prob-1"})];
    if !kr.is_empty() {
        decl.push(json!({"type": "trade:kr", "codes": kr}));
    }
    if !us.is_empty() {
        decl.push(json!({"type": "trade:us", "codes": us}));
    }
    ws.send(Message::Text(Value::Array(decl).to_string().into())).await?;
    Ok(ws)
}

async fn next_msg(ws: &mut Option<Ws>) -> Option<Result<Message, WsError>> {
    match ws {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

pub async fn run(o: prob::Opts, mut auth: TokenCache) -> Result<()> {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let mut items = Vec::new();
    for sym in &o.symbols {
        let krw = is_kr(sym);
        let name = fetch_name(&http, &mut auth, sym).await;
        let cs = toss_ticker::candles::fetch_daily(&http, &mut auth, sym, o.days)
            .await
            .map_err(|e| anyhow!("{sym} 일봉 조회 실패: {e}"))?;
        let title = format!("{}{sym}", name.map(|n| format!("{n} ")).unwrap_or_default());
        items.push(Item {
            sym: sym.clone(),
            title,
            krw,
            fee: o.fee.unwrap_or(prob::default_fee(krw)),
            cs,
            last_trade: None,
        });
    }
    if o.once || !tty {
        print!("{}", screen(&items, &o, color, false));
        return Ok(());
    }

    // ── 실시간: 웹소켓 체결로 오늘 봉 갱신 + 주기적 REST 재동기화 ──
    let (d, r) = if color { ("\x1b[2m", "\x1b[0m") } else { ("", "") };
    let mut ws: Option<Ws> = None;
    let mut status = String::from("웹소켓 연결 중");
    let mut backoff = 1u64;
    let mut retry_at = Instant::now();
    let mut dirty = true;
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut resync = interval(Duration::from_secs(RESYNC_SECS));
    resync.tick().await;
    let mut ping = interval(Duration::from_secs(PING_SECS));
    ping.tick().await;
    let mut tick_sec = interval(Duration::from_secs(1)); // 제목 시각·'장마감까지'는 시간이 흐르면 바뀜
                                                         // 터미널 크기는 stty를 띄워 읽으므로 1초마다만 확인. 바뀌면 한 번 지우고 다시 그림
    let mut size = term_size();
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    loop {
        if ws.is_none() && Instant::now() >= retry_at {
            match connect_ws(&mut auth, &o.symbols).await {
                Ok(s) => {
                    ws = Some(s);
                    status = "실시간 연결됨 · 체결 대기 중 (장 시간이 아니면 체결이 오지 않음)".into();
                    backoff = 1;
                }
                Err(e) => {
                    status =
                        format!("웹소켓 연결 실패: {e:#} — {backoff}초 후 재시도 ({RESYNC_SECS}초마다 REST로 갱신)");
                    retry_at = Instant::now() + Duration::from_secs(backoff);
                    backoff = (backoff * 2).min(60);
                }
            }
            dirty = true;
        }

        tokio::select! {
            _ = frame.tick() => {
                if dirty {
                    let mut s = screen(&items, &o, color, true);
                    // 정상일 때는 아무것도 안 붙이고, 연결 중·오류일 때만 한 줄
                    if status != "실시간" && !status.starts_with("실시간 연결됨") {
                        s += &format!("\n{d}{status}{r}");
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
                for it in items.iter_mut() {
                    match toss_ticker::candles::fetch_daily(&http, &mut auth, &it.sym, o.days).await {
                        Ok(fresh) if !fresh.is_empty() => it.cs = fresh,
                        Ok(_) => {}
                        Err(e) => status = format!("REST 갱신 실패: {e:#}"),
                    }
                }
                dirty = true;
            }
            _ = ping.tick(), if ws.is_some() => {
                if let Some(s) = ws.as_mut() {
                    if s.send(Message::Text("PING".into())).await.is_err() {
                        ws = None;
                    }
                }
            }
            msg = next_msg(&mut ws) => {
                let text = match msg {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(_))) | None => {
                        ws = None;
                        status = "웹소켓이 닫힘 — 재연결".into();
                        dirty = true;
                        continue;
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => {
                        ws = None;
                        status = format!("웹소켓 끊김: {e} — 재연결");
                        retry_at = Instant::now() + Duration::from_secs(backoff);
                        dirty = true;
                        continue;
                    }
                };
                let Ok(f) = serde_json::from_str::<Value>(&text) else { continue };
                match f["type"].as_str().unwrap_or("") {
                    "message" if f["topic"].as_str().is_some_and(|t| t.starts_with("trade:")) => {
                        let data = &f["data"];
                        // topic 예: "trade:kr:005930"
                        let code = f["topic"].as_str().and_then(|t| t.rsplit(':').next()).unwrap_or("");
                        let (Some(p), Some(ts)) = (num(&data["price"]), data["timestamp"].as_str()) else { continue };
                        if let Some(it) = items.iter_mut().find(|it| it.sym == code) {
                            if apply_trade(&mut it.cs, p) {
                                it.last_trade = Some((ts.to_string(), Instant::now()));
                                status = "실시간".into();
                                dirty = true;
                            }
                        }
                    }
                    "subscriptions" => {
                        if let Some(rej) = f["rejected"].as_array().filter(|a| !a.is_empty()) {
                            status = format!("실시간 구독 거부: {} — REST {RESYNC_SECS}초 갱신만 동작", Value::Array(rej.clone()));
                            dirty = true;
                        }
                    }
                    "error" if ws_error_is_benign(&f["error"]) => {
                        status = format!("웹소켓 오류(연결 유지): {}", f["error"]);
                        dirty = true;
                    }
                    "error" if ws_error_is_auth(&f["error"]) => {
                        auth.invalidate();
                        ws = None;
                        status = "토큰이 무효가 됨 (다른 프로그램이 재발급) — 공유 토큰으로 재연결".to_string();
                        retry_at = Instant::now() + Duration::from_secs(1);
                        dirty = true;
                    }
                    "error" => {
                        ws = None;
                        status = format!("웹소켓 오류: {} — 재연결", f["error"]);
                        retry_at = Instant::now() + Duration::from_secs(backoff);
                        backoff = (backoff * 2).min(60);
                        dirty = true;
                    }
                    _ => {} // pong 등
                }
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

//! `watch pick` 표의 현재가와 여력을 실시간으로 갱신: 토스 웹소켓 체결 + REST 현재가 재동기화

use std::collections::HashMap;
use std::io::Write;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;
use tokio::time::interval;
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::live::{Background, Event, Live};
use tossinvest_brokers::toss::api_get;
use tossinvest_brokers::ws::trade_declaration;
use tossinvest_core::http;
use tossinvest_core::picks::Pick;
use tossinvest_core::symbol::normalize_code;
use tossinvest_core::value::num;
use tossinvest_tui::text::fit_screen;

use super::picks::Section;
use super::{fit_height, DEFAULT_EVERY_SECS, FRAME_MS};
use crate::chart::term_size;

/// 시세 하나 → 해당 추천 종목의 현재가. 반영했으면 true.
/// `field`는 가격이 든 이름, `seen`은 종목별로 마지막에 반영한 시각이고 그보다 오래된 시세는 버린다
fn apply(sections: &mut [Section], seen: &mut HashMap<String, String>, code: &str, v: &Value, field: &str) -> bool {
    let code = normalize_code(code);
    let Some(price) = num(&v[field]).filter(|p| *p > 0.0) else { return false };
    let ts = v["timestamp"].as_str().unwrap_or("");
    if seen.get(&code).is_some_and(|t| t.as_str() > ts) {
        return false;
    }
    // 목표가와 통화가 다르면 여력이 엉터리가 된다
    let same_currency = |p: &Pick| v["currency"].as_str().is_none_or(|c| c.is_empty() || (c == "KRW") == p.krw());
    let mut hit = false;
    for p in sections.iter_mut().flat_map(|s| s.picks.iter_mut()).filter(|p| p.code == code && same_currency(p)) {
        p.price = price;
        hit = true;
    }
    if hit {
        seen.insert(code, ts.to_string());
    }
    hit
}

/// 화면을 닫을 때까지(Ctrl-C) 갱신한다. `errors`는 조회하지 못한 목록의 안내
pub async fn run(mut sections: Vec<Section>, errors: Vec<String>, auth: TokenCache) -> Result<()> {
    let codes: Vec<String> = sections.iter().flat_map(|s| s.picks.iter().map(|p| p.code.clone())).collect();
    let joined = codes.join(",");
    let every = DEFAULT_EVERY_SECS;
    let color = std::env::var_os("NO_COLOR").is_none();
    let (dim, rst) = if color { ("\x1b[2m", "\x1b[0m") } else { ("", "") };
    let mut live = Live::new(trade_declaration("pick-1", &codes))
        .waiting_text("실시간 연결됨 · 체결 대기 중 (장 시간이 아니면 체결이 오지 않음)")
        .fallback(format!(" (REST {every}초 갱신은 계속)"));
    let mut rest = Background::new((http::client(http::READ_TIMEOUT)?, auth));
    let mut resync = interval(Duration::from_secs(every)); // 첫 tick 즉시
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut seen = HashMap::new();
    let (mut last_trade, mut rest_status, mut sub_status) = (None::<String>, String::new(), String::new());
    let mut size = term_size();
    let mut dirty = true;
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    loop {
        // REST 조회가 토큰 캐시를 빌려 간 동안에는 재연결을 미룬다
        if let Some((_, auth)) = rest.state() {
            if live.ensure(auth).await.is_some() {
                dirty = true;
            }
        }
        tokio::select! {
            _ = frame.tick(), if dirty => {
                let status = live.status();
                let head = match &last_trade {
                    Some(t) => format!("● 실시간 · 마지막 체결 {}", t.get(11..19).unwrap_or(t)),
                    None => format!("○ {status}"),
                };
                let mut screen = format!("{dim}{head} · REST 재동기화 {every}초 · Ctrl+C 종료{rst}\n");
                if last_trade.is_some() && !status.starts_with("실시간") {
                    screen += &format!("{dim}{status}{rst}\n");
                }
                for s in errors.iter().chain([&sub_status, &rest_status]).filter(|s| !s.is_empty()) {
                    screen += &format!("{dim}{s}{rst}\n");
                }
                for s in &sections {
                    screen += &format!("\n{}", s.text(color));
                }
                let new_size = term_size();
                if new_size != size {
                    size = new_size;
                    print!("\x1b[2J");
                }
                let body = fit_screen(&fit_height(&screen, size.1, dim, rst), size.0, size.1);
                let mut out = std::io::stdout().lock();
                let _ = write!(out, "\x1b[?2026h\x1b[H{body}\x1b[J\x1b[?2026l");
                let _ = out.flush();
                dirty = false;
            }
            _ = resync.tick() => {
                let joined = joined.clone();
                rest.start(move |(client, mut auth)| async move {
                    let r = api_get(&client, &mut auth, "/api/v1/prices", &[("symbols", &joined)]).await;
                    ((client, auth), r)
                });
            }
            r = rest.done() => {
                match r {
                    Ok(v) => {
                        for item in v.as_array().into_iter().flatten() {
                            apply(&mut sections, &mut seen, item["symbol"].as_str().unwrap_or(""), item, "lastPrice");
                        }
                        rest_status.clear();
                    }
                    Err(e) => rest_status = format!("REST 갱신 실패: {e:#}"),
                }
                dirty = true;
            }
            ev = live.next() => {
                match ev {
                    Event::Message { topic, data } => {
                        // "trade:kr:005930"
                        let Some(code) = topic.strip_prefix("trade:").and_then(|t| t.split_once(':')) else { continue };
                        if apply(&mut sections, &mut seen, code.1, &data, "price") {
                            last_trade = data["timestamp"].as_str().map(String::from);
                        }
                    }
                    Event::Rejected(rej) => {
                        sub_status = format!("일부 실시간 구독 거부: {} — 해당 종목은 REST로만 갱신", Value::Array(rej));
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
    use serde_json::json;

    fn section(code: &str, price: f64) -> Section {
        let p = Pick {
            code: code.into(),
            name: "이름".into(),
            basis: "매수 3곳".into(),
            price,
            target: 120.0,
            sources: vec![],
        };
        Section { picks: vec![p], ..Default::default() }
    }

    #[test]
    fn trades_and_rest_update_price_and_upside() {
        let mut s = vec![section("005930", 100.0), section("NVDA", 100.0)];
        let mut seen = HashMap::new();
        let trade = json!({"price": "96", "currency": "USD", "timestamp": "2026-12-28T10:00:02"});
        assert!(apply(&mut s, &mut seen, "NVDA", &trade, "price"));
        assert_eq!((s[1].picks[0].price, s[0].picks[0].price), (96.0, 100.0));
        assert!(s[1].text(false).contains("+25.0%"), "{}", s[1].text(false));
        // 체결보다 오래된 REST 값은 버린다
        let old = json!({"lastPrice": "90", "timestamp": "2026-12-28T10:00:01"});
        assert!(!apply(&mut s, &mut seen, "NVDA", &old, "lastPrice"));
        let new = json!({"lastPrice": "80", "timestamp": "2026-12-28T10:00:03"});
        assert!(apply(&mut s, &mut seen, "NVDA", &new, "lastPrice"));
        assert_eq!(s[1].picks[0].price, 80.0);
    }

    #[test]
    fn ignores_missing_price_other_currency_and_unknown_code() {
        let mut s = vec![section("NVDA", 100.0)];
        let mut seen = HashMap::new();
        assert!(!apply(&mut s, &mut seen, "NVDA", &json!({"lastPrice": null}), "lastPrice"));
        assert!(!apply(&mut s, &mut seen, "NVDA", &json!({"price": "150000", "currency": "KRW"}), "price"));
        assert!(!apply(&mut s, &mut seen, "AAPL", &json!({"price": "1"}), "price"));
        assert_eq!(s[0].picks[0].price, 100.0);
    }
}

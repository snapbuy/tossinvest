//! 키움 REST 조회 공용 코드: 일봉(연속조회), 종목 확인·현재가, 호출 한도 재시도
//!
//! `kiwoom-ticker`(prob·sd·ma)와 `kiwoom-order`가 함께 쓴다. 조회 전용이라 한도에 걸리면 다시 보내도 된다
//! (주문은 `kiwoom-order`가 따로 한 번만 보낸다).

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::kiwoom::{is_kr_code, is_no_symbol, num, split_us, us_snapshot_found, TokenManager, US_EXCHANGES};
use tossinvest_core::candle::Candle;
use tossinvest_core::date::{kst_ymd, market_offset, ymd};
use tossinvest_core::http::{with_retry, Retry};

/// 조회가 실패했을 때: 초당 한도면 1·2·4초, 502~504면 0.5초 쉬고 다시. 호출 간격은 [`TokenManager`]가 지킨다
const RETRY: Retry = Retry { rate_limited: 3, ..Retry::READ };
/// 일봉 연속조회 최대 페이지 (무한 반복 방지)
const MAX_PAGES: usize = 20;

/// 키움 오류 메시지의 `[코드:설명]`만 (없으면 앞부분)
pub fn short_err(msg: &str) -> String {
    match (msg.rfind('['), msg.rfind(']')) {
        (Some(a), Some(b)) if a < b => msg[a + 1..b].to_string(),
        _ => msg.chars().take(60).collect(),
    }
}

/// 종목 하나의 이름·현재가
#[derive(Debug, Clone)]
pub struct Quote {
    pub name: String,
    pub last: Option<f64>,
    /// 국내 상한가
    pub upper: Option<f64>,
    /// 미국: (거래소, 티커)
    pub us: Option<(String, String)>,
}

/// 종목을 확인하고 이름·현재가를 받는다. 미국은 상장 거래소도 찾는다.
/// 확실하지 않은 채로 주문하지 않도록, 조회에 실패하면 멈춘다
pub async fn quote(t: &TokenManager, symbol: &str) -> Result<Quote> {
    let price = |v: &Value| v.as_str().and_then(num).map(f64::abs).filter(|p| *p > 0.0);
    let name = |v: &Value| v["stk_nm"].as_str().unwrap_or("").trim().to_string();
    if is_kr_code(symbol) {
        let v = read(t, "ka10001", "/api/dostk/stkinfo", &json!({ "stk_cd": symbol })).await?;
        if name(&v).is_empty() {
            bail!("종목을 찾지 못했습니다: {symbol}");
        }
        return Ok(Quote { name: name(&v), last: price(&v["cur_prc"]), upper: price(&v["upl_pric"]), us: None });
    }
    let (fixed, sym) = split_us(symbol).ok_or_else(|| anyhow!("종목 형식 오류: {symbol}"))?;
    for x in fixed.map_or(US_EXCHANGES.to_vec(), |x| vec![x]) {
        let body = json!({ "stex_tp": x, "stk_cd": sym });
        match read(t, "usa20101", "/api/us/mrkcond", &body).await {
            Ok(v) if us_snapshot_found(&v) => {
                return Ok(Quote {
                    name: name(&v),
                    last: price(&v["cur_prc"]),
                    upper: None,
                    us: Some((x.to_string(), sym.to_string())),
                })
            }
            Ok(_) => {}
            Err(e) if is_no_symbol(&format!("{e:#}")) => {}
            Err(e) => return Err(e.context(format!("{sym} 거래소({x}) 확인 실패"))),
        }
    }
    bail!("미국 종목을 찾지 못했습니다: {symbol}")
}

/// 오늘(거래소 현지 날짜)의 봉은 아직 끝나지 않았을 수 있으므로 뺀다.
/// 키움 일봉은 날짜에 시간대가 없어 `strategy::completed` 대신 시장별 현지 날짜로 판단한다
fn completed(mut cs: Vec<Candle>, kr: bool, now: i64) -> Vec<Candle> {
    let today = ymd(now + market_offset(kr, now));
    cs.retain(|c| c.ts < today);
    cs
}

/// 최근 count개 일봉 (오래된 봉이 먼저, 장중이면 오늘 봉 포함). 미국은 `quote`가 찾은 거래소를 쓴다
pub async fn daily(t: &TokenManager, symbol: &str, q: &Quote, count: usize) -> Result<Vec<Candle>> {
    match &q.us {
        None => kr_daily(t, symbol, count).await,
        Some((x, sym)) => us_daily(t, x, sym, count).await,
    }
}

/// σ 계산용: 끝난 일봉만 최근 count개 (오래된 봉이 먼저). 미국은 `quote`가 찾은 거래소를 쓴다
pub async fn completed_daily(t: &TokenManager, symbol: &str, q: &Quote, count: usize) -> Result<Vec<Candle>> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    // 오늘 봉이 섞여 있으면 하나 빠지므로 하나 더 받는다
    let cs = completed(daily(t, symbol, q, count + 1).await?, q.us.is_none(), now);
    Ok(cs[cs.len().saturating_sub(count)..].to_vec())
}

async fn kr_daily(tokens: &TokenManager, code: &str, count: usize) -> Result<Vec<Candle>> {
    let body = json!({ "stk_cd": code, "base_dt": kst_ymd(0), "upd_stkpc_tp": "1" });
    fetch_pages(tokens, "ka10081", "/api/dostk/chart", &body, "stk_dt_pole_chart_qry", count).await
}

async fn us_daily(tokens: &TokenManager, exchange: &str, sym: &str, count: usize) -> Result<Vec<Candle>> {
    // 거래일 count개 ≈ 달력일 count × 7/5, 휴장일 여유를 더 둔다 (한 해 9~10일)
    let start = kst_ymd(count as i64 * 7 / 5 + count as i64 / 15 + 20);
    let body =
        json!({ "stex_tp": exchange, "stk_cd": sym, "strt_dt": start, "upd_stkpc_tp": "1", "exrt_appl_tp": "0" });
    fetch_pages(tokens, "usa06012", "/api/us/chart", &body, "result_list", count).await
}

/// 키움 일봉 목록 (`ka10081`의 stk_dt_pole_chart_qry, `usa06012`의 result_list) → 봉 (응답 순서 그대로).
/// 가격 앞의 +/- 부호는 등락 표시라 떼어 낸다
fn kiwoom_candles(rows: &Value) -> Vec<Candle> {
    let f = |r: &Value, k: &str| r[k].as_str().and_then(num).map(f64::abs).filter(|v| *v > 0.0);
    rows.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let dt = r["dt"].as_str()?.trim();
            if dt.len() != 8 {
                return None;
            }
            let c = f(r, "cur_prc")?;
            Some(Candle {
                ts: format!("{}-{}-{}", &dt[0..4], &dt[4..6], &dt[6..8]),
                o: f(r, "open_pric").unwrap_or(c),
                h: f(r, "high_pric").unwrap_or(c),
                l: f(r, "low_pric").unwrap_or(c),
                c,
                v: 0.0,
            })
        })
        .collect()
}

/// 받은 페이지들 → 날짜 순(오래된 것 먼저), 날짜 중복 제거, 최근 count개
fn tidy_candles(mut cs: Vec<Candle>, count: usize) -> Vec<Candle> {
    cs.sort_by(|a, b| a.ts.cmp(&b.ts));
    cs.dedup_by(|a, b| a.ts == b.ts);
    let n = cs.len();
    cs.drain(..n.saturating_sub(count));
    cs
}

/// 조회 TR 한 번. 일시적 실패는 다시 시도하므로 주문에는 쓰지 않는다 (주문은 [`TokenManager::request`])
pub async fn read(tokens: &TokenManager, api_id: &str, path: &str, body: &Value) -> Result<Value> {
    Ok(read_page(tokens, api_id, path, body, None).await?.0)
}

/// [`read`]의 연속조회: [`TokenManager::request_page`]처럼 다음 페이지 키를 함께 돌려준다
pub async fn read_page(
    tokens: &TokenManager,
    api_id: &str,
    path: &str,
    body: &Value,
    next: Option<&str>,
) -> Result<(Value, Option<String>)> {
    with_retry(RETRY, || tokens.request_page(api_id, path, body, next)).await
}

/// 연속조회로 일봉을 count개 이상 모을 때까지 받는다
async fn fetch_pages(
    tokens: &TokenManager,
    api_id: &str,
    path: &str,
    body: &Value,
    list: &str,
    count: usize,
) -> Result<Vec<Candle>> {
    let mut out = Vec::new();
    let mut next: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let (v, more) = read_page(tokens, api_id, path, body, next.as_deref()).await?;
        let page = kiwoom_candles(&v[list]);
        let empty = page.is_empty();
        out.extend(page);
        if empty || out.len() >= count || more.is_none() {
            break;
        }
        next = more;
    }
    Ok(tidy_candles(out, count))
}

/// 종목 하나의 이름과 일봉. 미국주식은 거래소를 모르면 나스닥 → 뉴욕 → 아멕스 순서로 찾는다
pub async fn daily_named(tokens: &TokenManager, arg: &str, count: usize) -> Result<(String, Vec<Candle>)> {
    if is_kr_code(arg) {
        let name = match read(tokens, "ka10001", "/api/dostk/stkinfo", &json!({ "stk_cd": arg })).await {
            Ok(v) => v["stk_nm"].as_str().unwrap_or("").trim().to_string(),
            Err(_) => String::new(),
        };
        return Ok((name, kr_daily(tokens, arg, count).await?));
    }
    let (fixed, sym) = split_us(arg).ok_or_else(|| anyhow!("미국 티커가 아님: {arg}"))?;
    let mut why = Vec::new();
    for x in fixed.map_or(US_EXCHANGES.to_vec(), |x| vec![x]) {
        match us_daily(tokens, x, sym, count).await {
            Ok(cs) if !cs.is_empty() => return Ok((format!("{x}:{sym}"), cs)),
            Ok(_) => why.push(format!("{x} 없음")),
            Err(e) => {
                let msg = format!("{e:#}");
                why.push(if is_no_symbol(&msg) { format!("{x} 없음") } else { format!("{x} {}", short_err(&msg)) });
            }
        }
    }
    bail!("{sym} 미국 일봉 조회 실패: {}", why.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kiwoom_daily_rows() {
        let kr = json!([
            {"cur_prc": "+70100", "dt": "20250908", "open_pric": "+69800", "high_pric": "+70500", "low_pric": "-69600"},
            {"cur_prc": "69500", "dt": "20250905", "open_pric": "70300", "high_pric": "70400", "low_pric": "69500"},
            {"cur_prc": "", "dt": "20250904"}
        ]);
        let cs = kiwoom_candles(&kr);
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[0].ts, "2025-09-08");
        assert_eq!((cs[0].o, cs[0].h, cs[0].l, cs[0].c), (69800.0, 70500.0, 69600.0, 70100.0));
        let us = json!([{"cur_prc": "201.3612", "dt": "20260624", "open_pric": "200.0400", "high_pric": "202.5", "low_pric": "199.1"}]);
        let mut all = kiwoom_candles(&us);
        all.extend(cs);
        all.push(all[1].clone());
        let t = tidy_candles(all, 2);
        assert_eq!(t.iter().map(|c| c.ts.as_str()).collect::<Vec<_>>(), ["2025-09-08", "2026-06-24"]);
    }

    #[test]
    fn todays_bar_is_dropped_in_market_time() {
        let bars = |ds: &[&str]| {
            ds.iter().map(|d| Candle { ts: d.to_string(), o: 1.0, h: 1.0, l: 1.0, c: 1.0, v: 0.0 }).collect::<Vec<_>>()
        };
        let last = |kr, now| completed(bars(&["2026-12-21", "2026-12-22"]), kr, now).last().map(|c| c.ts.clone());
        // 2026-12-22 23:00 UTC = 한국 23일 08:00 (22일 봉은 끝남), 뉴욕 22일 18:00 (아직 오늘)
        let now = 1_797_980_400;
        assert_eq!(ymd(now), "2026-12-22");
        assert_eq!(last(true, now).as_deref(), Some("2026-12-22"));
        assert_eq!(last(false, now).as_deref(), Some("2026-12-21"));
    }

    /// TR은 늘 초당 한도(1700)로 거절하는 서버. (관리자, TR 요청 수)
    async fn rate_limited_server() -> (TokenManager, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _ = rustls::crypto::ring::default_provider().install_default();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = vec![0; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let body = if buf[..n].starts_with(b"POST /oauth2/token") {
                    r#"{"token":"t","return_code":0}"#
                } else {
                    seen.fetch_add(1, Ordering::SeqCst);
                    r#"{"return_code":5,"return_msg":"[1700:허용된 요청 개수를 초과하였습니다]"}"#
                };
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(format!("{head}{body}").as_bytes()).await;
            }
        });
        let cfg =
            crate::kiwoom::Config { app_key: "k".into(), secret_key: "s".into(), mock: true, detect_server: false };
        (TokenManager::with_base(cfg, &base), hits)
    }

    #[tokio::test]
    async fn reads_retry_rate_limit_but_plain_requests_do_not() {
        use std::sync::atomic::Ordering;
        // 주문이 쓰는 request는 한도 초과여도 한 번만 보낸다
        let (t, hits) = rate_limited_server().await;
        assert!(t.request("kt10000", "/api/dostk/ordr", &json!({})).await.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        // 조회는 1초 쉬고 다시 보낸다
        let body = json!({});
        let r = read(&t, "ka10001", "/api/dostk/stkinfo", &body);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(2000), r).await.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }
}

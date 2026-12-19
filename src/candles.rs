//! 일봉·분봉(OHLCV) 데이터: REST GET /api/v1/candles
//!
//! 한 번에 최대 200개라 더 많이 요청하면 응답의 nextBefore로 이어서 받는다.
//! `toss-ticker`(chart, sml)와 `toss-order`(strategy, backtest)가 함께 쓴다.

use std::collections::HashSet;

use anyhow::Result;
use serde_json::Value;

use crate::{api_get_token_with, is_not_found, is_unauthorized, GetOpts, TokenCache};

/// 한 번 요청에 받을 수 있는 최대 봉 수
pub const PAGE: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub struct Candle {
    pub ts: String,
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
    pub v: f64,
}

/// 문자열("123.4") 또는 숫자 JSON 값 → f64
pub fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64())
}

/// 응답 `result.candles`(최신이 먼저) → 봉 목록 (응답 순서 그대로). 값이 빠진 봉은 건너뜀
pub fn parse_candles(result: &Value) -> Vec<Candle> {
    result["candles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some(Candle {
                ts: c["timestamp"].as_str()?.to_string(),
                o: num(&c["openPrice"])?,
                h: num(&c["highPrice"])?,
                l: num(&c["lowPrice"])?,
                c: num(&c["closePrice"])?,
                v: num(&c["volume"]).unwrap_or(0.0),
            })
        })
        .collect()
}

/// 일봉 count개 (오래된 봉이 먼저). 401이면 토큰을 새로 받아 한 번 더.
pub async fn fetch_daily(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    symbol: &str,
    count: usize,
) -> Result<Vec<Candle>> {
    let token = auth.get().await?;
    match fetch_daily_token(http, &token, symbol, count).await {
        Err(e) if is_unauthorized(&e) => {
            auth.invalidate();
            let token = auth.get().await?;
            fetch_daily_token(http, &token, symbol, count).await
        }
        r => r,
    }
}

/// 여러 종목의 일봉 count개를 동시에(최대 `concurrency`개) 받는다. 결과는 `symbols` 순서 그대로.
/// 도중에 토큰이 만료된 종목은 새 토큰으로 한 번 더 받는다.
pub async fn fetch_daily_many(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    symbols: &[String],
    count: usize,
    concurrency: usize,
) -> Vec<(String, Result<Vec<Candle>>)> {
    crate::fetch_all(auth, symbols.to_vec(), concurrency, |sym, token| async move {
        fetch_daily_token(http, &token, &sym, count).await
    })
    .await
}

/// 일봉 count개를 주어진 토큰으로 페이지를 넘기며 받는다 (오래된 봉이 먼저)
pub async fn fetch_daily_token(http: &reqwest::Client, token: &str, symbol: &str, count: usize) -> Result<Vec<Candle>> {
    let mut before: Option<String> = None;
    let mut out: Vec<Candle> = Vec::new();
    let mut seen = HashSet::new();
    while out.len() < count {
        let n = (count - out.len()).min(PAGE).to_string();
        let mut q = vec![("symbol", symbol), ("interval", "1d"), ("count", n.as_str()), ("adjusted", "true")];
        if let Some(b) = &before {
            q.push(("before", b.as_str()));
        }
        // 이어받는 페이지의 404는 대개 "더 이전 이력 없음"이라 0.5초 기다려 다시 묻지 않는다
        let opts = GetOpts { retry_404: before.is_none(), ..Default::default() };
        let result = match api_get_token_with(http, token, "/api/v1/candles", &q, opts).await {
            Ok(r) => r,
            // 갓 상장한 종목은 상장일 이전 페이지를 404로 답하기도 한다: 받은 데까지가 전체 이력
            Err(e) if before.is_some() && !out.is_empty() && is_not_found(&e) => break,
            Err(e) => return Err(e),
        };
        let before_len = out.len();
        for c in parse_candles(&result) {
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
    Ok(out)
}

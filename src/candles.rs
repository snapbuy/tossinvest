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

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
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

/// 일봉 count개 (오래된 봉이 먼저). 디스크 캐시([`fetch_daily_cached`])를 쓴다. 401이면 토큰을 새로 받아 한 번 더.
pub async fn fetch_daily(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    symbol: &str,
    count: usize,
) -> Result<Vec<Candle>> {
    let token = auth.get().await?;
    match fetch_daily_cached(http, &token, symbol, count).await {
        Err(e) if is_unauthorized(&e) => {
            auth.invalidate();
            let token = auth.get().await?;
            fetch_daily_cached(http, &token, symbol, count).await
        }
        r => r,
    }
}

/// 여러 종목의 일봉 count개를 동시에(최대 `concurrency`개) 디스크 캐시를 써서 받는다. 결과는 `symbols` 순서 그대로.
/// 도중에 토큰이 만료된 종목은 새 토큰으로 한 번 더 받는다.
pub async fn fetch_daily_many(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    symbols: &[String],
    count: usize,
    concurrency: usize,
) -> Vec<(String, Result<Vec<Candle>>)> {
    crate::fetch_all(auth, symbols.to_vec(), concurrency, |sym, token| async move {
        fetch_daily_cached(http, &token, &sym, count).await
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

// ───────────────────────── 일봉 캐시 ─────────────────────────
//
// sml·alpha·prob·histo·sd·backtest는 종목마다 일봉 250~750개(요청 2~4번)를 받는데, 지난 봉은 바뀌지 않으므로 디스크에 두고
// 다음 실행부터는 최근 봉 몇 개(요청 1번)만 받아 뒤에 붙인다. 수정주가(분할·배당 반영)로 과거 종가가
// 바뀌었으면 겹치는 봉의 종가가 달라지므로 그때는 전부 다시 받는다.

/// 캐시가 있을 때 새로 받는 최근 봉 수 (며칠 쉬었다 실행해도 겹치는 봉이 남도록)
const TAIL: usize = 10;
/// 캐시에 둘 최대 봉 수
const CACHE_MAX: usize = 1200;

/// 캐시 폴더: `$TOSS_CANDLE_CACHE`, 없으면 `~/.cache/tossinvest/daily`. `TOSS_CANDLE_CACHE=off`면 쓰지 않음
fn cache_dir() -> Option<std::path::PathBuf> {
    match std::env::var("TOSS_CANDLE_CACHE") {
        Ok(v) if matches!(v.trim(), "off" | "0" | "false") => None,
        Ok(v) if !v.trim().is_empty() => Some(v.trim().into()),
        _ => std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".cache/tossinvest/daily")),
    }
}

fn cache_file(symbol: &str) -> Option<std::path::PathBuf> {
    let safe: String = symbol.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '_' }).collect();
    Some(cache_dir()?.join(format!("{safe}.json")))
}

fn read_cache(symbol: &str) -> Vec<Candle> {
    cache_file(symbol)
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_cache(symbol: &str, cs: &[Candle]) {
    let Some(path) = cache_file(symbol) else { return };
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let cs = &cs[cs.len().saturating_sub(CACHE_MAX)..];
    let Ok(body) = serde_json::to_vec(cs) else { return };
    // 다른 창이 동시에 읽어도 반쯤 쓴 파일을 보지 않게 임시 파일에 쓰고 바꿔 넣는다
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    if std::fs::write(&tmp, body).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// 캐시(오래된 봉이 먼저) 뒤에 새로 받은 최근 봉(`tail`, 오래된 봉이 먼저)을 붙인다.
/// `tail`의 첫 봉이 캐시에 없거나(공백), 겹치는 봉의 종가가 다르면(수정주가 변경) None.
/// 캐시의 마지막 봉은 장중에 받은 미완성 봉일 수 있어 비교하지 않고 새 값으로 바꾼다.
pub fn merge_tail(cache: &[Candle], tail: &[Candle]) -> Option<Vec<Candle>> {
    let first = tail.first()?;
    let pos = cache.iter().rposition(|c| c.ts == first.ts)?;
    let done = &cache[..cache.len() - 1]; // 완성된 봉
    let mut checked = 0;
    for (c, t) in done.iter().skip(pos).zip(tail) {
        if c.ts != t.ts || (c.c - t.c).abs() > 1e-9 * c.c.abs().max(1.0) {
            return None;
        }
        checked += 1;
    }
    if checked == 0 {
        return None;
    }
    let mut out = cache[..pos].to_vec();
    out.extend_from_slice(tail);
    Some(out)
}

/// [`fetch_daily_token`]과 같지만 디스크 캐시를 써서, 캐시가 충분하면 요청 한 번(최근 봉 몇 개)으로 끝낸다
pub async fn fetch_daily_cached(
    http: &reqwest::Client,
    token: &str,
    symbol: &str,
    count: usize,
) -> Result<Vec<Candle>> {
    let cache = read_cache(symbol);
    if cache.len() >= count {
        let tail = fetch_daily_token(http, token, symbol, TAIL).await?;
        if let Some(merged) = merge_tail(&cache, &tail) {
            write_cache(symbol, &merged);
            return Ok(merged[merged.len().saturating_sub(count)..].to_vec());
        }
    }
    let full = fetch_daily_token(http, token, symbol, count).await?;
    // 캐시가 더 길고 앞부분이 그대로면(이번에 요청한 기간이 짧을 때) 앞쪽 이력을 남긴다
    let keep = merge_tail(&cache, &full).filter(|m| m.len() > full.len()).unwrap_or_else(|| full.clone());
    write_cache(symbol, &keep);
    Ok(full)
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    fn cs(v: &[(u32, f64)]) -> Vec<Candle> {
        v.iter().map(|&(d, c)| Candle { ts: format!("2026-12-{d:02}"), o: c, h: c, l: c, c, v: 0.0 }).collect()
    }

    #[test]
    fn appends_new_days_and_replaces_partial_last_bar() {
        let cache = cs(&[(1, 10.0), (2, 11.0), (3, 12.0), (4, 13.5)]); // 4일은 장중 값
        let tail = cs(&[(2, 11.0), (3, 12.0), (4, 13.0), (5, 14.0)]);
        let m = merge_tail(&cache, &tail).unwrap();
        assert_eq!(m, cs(&[(1, 10.0), (2, 11.0), (3, 12.0), (4, 13.0), (5, 14.0)]));
    }

    #[test]
    fn refetches_when_adjusted_prices_changed_or_gap() {
        let cache = cs(&[(1, 10.0), (2, 11.0), (3, 12.0), (4, 13.0)]);
        // 분할 등으로 과거 종가가 바뀜
        assert!(merge_tail(&cache, &cs(&[(2, 5.5), (3, 6.0), (4, 6.5), (5, 7.0)])).is_none());
        // 캐시가 너무 오래돼 겹치는 봉이 없음
        assert!(merge_tail(&cache, &cs(&[(8, 15.0), (9, 16.0)])).is_none());
        // 캐시 마지막(미완성일 수 있는) 봉하고만 겹치면 확인할 수 없어 다시 받음
        assert!(merge_tail(&cache, &cs(&[(4, 13.0), (5, 14.0)])).is_none());
        assert!(merge_tail(&cache, &[]).is_none());
    }
}

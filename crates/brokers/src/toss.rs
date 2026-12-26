//! 토스증권 REST 조회: 토큰을 붙여 GET하고, 401이면 새 토큰으로 한 번 더 시도한다

use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::auth::TokenCache;
use tossinvest_core::http::{is_unauthorized, read_body, redact, with_retry, ApiError, Pacer, Provider, Retry};

pub const API_BASE: &str = "https://openapi.tossinvest.com";

/// 일봉·분봉(`/api/v1/candles`, MARKET_DATA_CHART 그룹). 문서 한도는 20/s인데
/// 다른 창(watch 등) 몫과 시계 오차를 남겨 초당 18번으로 조금 낮게 잡는다.
static CHART_PACER: Pacer = Pacer::new(Duration::from_nanos(1_000_000_000 / 18));

async fn pace(path: &str) {
    if path == "/api/v1/candles" {
        CHART_PACER.wait().await;
    }
}

/// [`api_get_token_with`] 옵션
#[derive(Debug, Clone, Copy)]
pub struct GetOpts {
    /// 계좌 컨텍스트 API용 `X-Tossinvest-Account` 헤더
    pub account: Option<i64>,
    /// 404를 0.5초 뒤 한 번 더 시도할지. 404가 정상 응답인 경우(갓 상장한 종목의 과거 페이지 등)는 끈다
    pub retry_404: bool,
}

impl Default for GetOpts {
    fn default() -> Self {
        Self { account: None, retry_404: true }
    }
}

/// 주어진 토큰으로 GET 한 번 (429는 잠깐 쉬고 최대 2번 더, 404·502~504는 장 시작 직후 등에 일시적으로
/// 나는 경우가 있어 0.5초 뒤 1번 더 시도). 성공하면 본문의 `result`.
/// 401은 [`ApiError`]로 돌려주므로 토큰 갱신은 호출하는 쪽([`with_token`], [`fetch_all`])이 맡는다.
pub async fn api_get_token(http: &reqwest::Client, token: &str, path: &str, query: &[(&str, &str)]) -> Result<Value> {
    api_get_token_with(http, token, path, query, GetOpts::default()).await
}

/// [`api_get_token`]에 계좌 헤더·404 재시도 여부를 지정
pub async fn api_get_token_with(
    http: &reqwest::Client,
    token: &str,
    path: &str,
    query: &[(&str, &str)],
    opts: GetOpts,
) -> Result<Value> {
    with_retry(Retry { not_found: opts.retry_404, ..Retry::READ }, || async {
        pace(path).await;
        let mut req = http.get(format!("{API_BASE}{path}")).query(query).bearer_auth(token);
        if let Some(seq) = opts.account {
            req = req.header("X-Tossinvest-Account", seq.to_string());
        }
        let resp = req.send().await.with_context(|| format!("{path} 요청 실패"))?;
        if !resp.status().is_success() {
            let mut e = ApiError::from_response(Provider::Toss, path, resp).await;
            e.body = redact(&e.body, &[token]);
            return Err(e.into());
        }
        let v: Value =
            serde_json::from_str(&read_body(resp).await).with_context(|| format!("{path} 응답 파싱 실패"))?;
        Ok(v["result"].clone())
    })
    .await
}

/// 유효한 토큰으로 `f`를 실행한다. 401이면 토큰을 새로 받아 한 번 더 실행한다.
pub async fn with_token<T, F, Fut>(auth: &mut TokenCache, f: F) -> Result<T>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    match f(auth.get().await?).await {
        Err(e) if is_unauthorized(&e) => {
            auth.invalidate();
            f(auth.get().await?).await
        }
        r => r,
    }
}

/// GET 한 번. 401이면 토큰을 새로 받아 한 번 더 시도한다.
pub async fn api_get(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    path: &str,
    query: &[(&str, &str)],
) -> Result<Value> {
    with_token(auth, |tok| async move { api_get_token(http, &tok, path, query).await }).await
}

/// 여러 종목을 동시에(최대 `concurrency`개) 조회한다. 결과는 `keys` 순서 그대로.
/// 토큰이 도중에 만료돼 401이 난 종목은 토큰을 새로 받아 한 번 더 조회한다.
pub async fn fetch_all<T, F, Fut>(
    auth: &mut TokenCache,
    keys: Vec<String>,
    concurrency: usize,
    f: F,
) -> Vec<(String, Result<T>)>
where
    F: Fn(String, String) -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    use futures_util::StreamExt;
    let run = |keys: Vec<String>, token: String| {
        let f = &f;
        futures_util::stream::iter(keys.into_iter().map(move |k| {
            let token = token.clone();
            async move {
                let r = f(k.clone(), token).await;
                (k, r)
            }
        }))
        .buffered(concurrency.max(1))
        .collect::<Vec<_>>()
    };
    let token = match auth.get().await {
        Ok(t) => t,
        Err(e) => {
            let msg = format!("{e:#}");
            return keys.into_iter().map(|k| (k, Err(anyhow::anyhow!("{msg}")))).collect();
        }
    };
    let mut results = run(keys, token).await;
    let retry = unauthorized_keys(&results);
    if retry.is_empty() {
        return results;
    }
    auth.invalidate();
    let Ok(token) = auth.get().await else { return results };
    merge_retried(&mut results, run(retry, token).await);
    results
}

/// `/api/v1/stocks` 다건 조회 한도보다 넉넉히 작게 나눠 보내는 묶음 크기
const NAMES_CHUNK: usize = 50;

/// 종목명 (코드 → 이름). 조회에 실패한 묶음은 빠진다 (이름은 없어도 화면은 그릴 수 있으므로)
pub async fn fetch_names(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    codes: &[String],
) -> std::collections::HashMap<String, String> {
    let mut m = std::collections::HashMap::new();
    for chunk in codes.chunks(NAMES_CHUNK) {
        let joined = chunk.join(",");
        if let Ok(list) = api_get(http, auth, "/api/v1/stocks", &[("symbols", &joined)]).await {
            for s in list.as_array().into_iter().flatten() {
                if let (Some(sym), Some(name)) = (s["symbol"].as_str(), s["name"].as_str()) {
                    m.insert(tossinvest_core::symbol::normalize_code(sym), name.to_string());
                }
            }
        }
    }
    m
}

/// 401로 실패한 키들
fn unauthorized_keys<T>(results: &[(String, Result<T>)]) -> Vec<String> {
    results.iter().filter(|(_, r)| r.as_ref().err().is_some_and(is_unauthorized)).map(|(k, _)| k.clone()).collect()
}

/// 다시 조회한 결과로 원래 자리를 바꾼다 (순서 유지)
fn merge_retried<T>(results: &mut [(String, Result<T>)], again: Vec<(String, Result<T>)>) {
    let mut again: std::collections::HashMap<String, Result<T>> = again.into_iter().collect();
    for (k, r) in results.iter_mut() {
        if let Some(new) = again.remove(k) {
            *r = new;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api_err(status: u16) -> anyhow::Error {
        ApiError::toss(status, "/api/v1/candles", "{}").into()
    }

    #[test]
    fn only_401_failures_are_retried_and_order_is_kept() {
        let mut results: Vec<(String, Result<u32>)> = vec![
            ("A".into(), Ok(1)),
            ("B".into(), Err(api_err(401))),
            ("C".into(), Err(api_err(500))),
            ("D".into(), Err(api_err(401))),
        ];
        assert_eq!(unauthorized_keys(&results), vec!["B", "D"]);
        merge_retried(&mut results, vec![("D".into(), Ok(4)), ("B".into(), Ok(2))]);
        let got: Vec<_> = results.iter().map(|(k, r)| (k.as_str(), r.as_ref().ok().copied())).collect();
        assert_eq!(got, vec![("A", Some(1)), ("B", Some(2)), ("C", None), ("D", Some(4))]);
    }

    #[tokio::test]
    async fn fetch_all_keeps_key_order_with_cached_token() {
        let mut auth = TokenCache::new("id".into(), "secret".into());
        auth.set_cached("tok", std::time::Instant::now() + Duration::from_secs(60));
        let keys: Vec<String> = (0..20).map(|i| format!("K{i}")).collect();
        let out = fetch_all(&mut auth, keys.clone(), 4, |k, tok| async move {
            // 뒤 키일수록 빨리 끝나게 해도 결과 순서는 입력 순서
            let n: u64 = k[1..].parse().unwrap();
            tokio::time::sleep(Duration::from_millis(20 - n)).await;
            Ok(format!("{k}:{tok}"))
        })
        .await;
        let got: Vec<String> = out.into_iter().map(|(_, r)| r.unwrap()).collect();
        let want: Vec<String> = keys.iter().map(|k| format!("{k}:tok")).collect();
        assert_eq!(got, want);
    }
}

#[cfg(test)]
mod pace_tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn candle_requests_are_spaced_under_the_chart_limit() {
        let t0 = tokio::time::Instant::now();
        for _ in 0..19 {
            pace("/api/v1/candles").await;
        }
        // 18/s: 19번째 요청은 1초 뒤에야 나간다
        assert!(t0.elapsed() >= Duration::from_secs(1), "{:?}", t0.elapsed());
        let t1 = tokio::time::Instant::now();
        pace("/api/v1/prices").await;
        assert_eq!(t1.elapsed(), Duration::ZERO);
    }
}

//! REST 호출 공통: 응답 본문 해석, HTTP 에러 판별, 429·404 재시도, 401 시 토큰 갱신 후 재시도

use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::auth::TokenCache;

pub const API_BASE: &str = "https://openapi.tossinvest.com";

// ───────────────────────── 응답 본문 ─────────────────────────

/// HTTP 응답을 사람이 읽을 수 있는 텍스트로 읽는다.
/// reqwest가 Content-Encoding(gzip/br/deflate/zstd)은 자동으로 풀지만, 헤더 없이 gzip으로 온
/// 본문도 풀어 주고, 그래도 텍스트가 아니면 바이트를 그대로 터미널에 찍지 않고 요약만 돌려준다.
pub async fn read_body(resp: reqwest::Response) -> String {
    let header = |k: reqwest::header::HeaderName| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(String::from);
    let ctype = header(reqwest::header::CONTENT_TYPE);
    let cenc = header(reqwest::header::CONTENT_ENCODING);
    match resp.bytes().await {
        Ok(b) => decode_body(&b, ctype.as_deref(), cenc.as_deref()),
        Err(e) => format!("(응답 본문을 읽지 못함: {e})"),
    }
}

/// 바이트 → 읽을 수 있는 텍스트 ([`read_body`] 참고)
pub fn decode_body(bytes: &[u8], content_type: Option<&str>, content_encoding: Option<&str>) -> String {
    use std::io::Read;
    let mut owned = Vec::new();
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        match flate2::read::MultiGzDecoder::new(bytes).read_to_end(&mut owned) {
            Ok(_) => &owned[..],
            Err(_) => bytes,
        }
    } else {
        bytes
    };
    match std::str::from_utf8(bytes) {
        Ok(t) if !t.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) => t.to_string(),
        _ => format!(
            "(텍스트가 아닌 응답 {}바이트, Content-Type: {}, Content-Encoding: {})",
            bytes.len(),
            content_type.unwrap_or("-"),
            content_encoding.unwrap_or("-")
        ),
    }
}

/// 화면·로그에 내보낼 글에서 비밀값(시크릿 키, 토큰)을 `***`로 가린다.
/// 서버가 요청 내용을 오류 본문에 그대로 돌려줄 수 있어, 본문을 오류 메시지에 넣기 전에 거친다.
/// 8자 미만은 실제 키일 수 없고 엉뚱한 글자까지 가리므로 건너뛴다
pub fn redact(text: &str, secrets: &[&str]) -> String {
    secrets.iter().filter(|s| s.len() >= 8).fold(text.to_string(), |t, s| t.replace(s, "***"))
}

// ───────────────────────── REST 조회 ─────────────────────────

/// REST 조회가 HTTP 상태 코드로 실패했을 때의 에러. 문자열 비교 대신 [`is_unauthorized`]로 판별한다.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub path: String,
    pub body: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            403 => write!(f, "403: 허용 IP 미등록 (WTS > Open API > 허용 IP 관리 확인)"),
            429 => write!(f, "429: 요청 한도 초과 (갱신 간격을 늘리거나 잠시 뒤 다시 시도)"),
            s => write!(f, "{}: HTTP {s} {}", self.path, self.body),
        }
    }
}

impl std::error::Error for ApiError {}

/// 토큰 만료·무효(401)로 실패했는지
pub fn is_unauthorized(e: &anyhow::Error) -> bool {
    e.downcast_ref::<ApiError>().is_some_and(|a| a.status == 401)
}

/// 없는 자원(404)으로 실패했는지 — 종목·기간 단위 실패이므로 화면 전체를 멈출 이유가 아니다
pub fn is_not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<ApiError>().is_some_and(|a| a.status == 404)
}

pub const MAX_429_RETRIES: u32 = 2;

/// 일봉·분봉(`/api/v1/candles`, MARKET_DATA_CHART 그룹)의 초당 요청 수. 문서 한도는 20/s인데
/// 다른 창(watch 등) 몫과 시계 오차를 남겨 조금 낮게 잡는다.
const CHART_PER_SEC: f64 = 18.0;

/// 다음 요청을 보낼 수 있는 시각까지 기다린다. 한도를 넘겨 429를 받으면 1~2초씩 쉬고 3번째에는
/// 실패하므로, 여러 종목을 동시에 받을 때 요청 시작 간격을 미리 벌려 한도 아래로 보낸다.
/// 같은 프로세스 안에서만 맞춘다 (다른 프로세스와 겹쳐 난 429는 아래 재시도가 받는다).
async fn pace(path: &str) {
    use std::sync::Mutex;
    use tokio::time::Instant;
    static CHART_NEXT: Mutex<Option<Instant>> = Mutex::new(None);
    if path != "/api/v1/candles" {
        return;
    }
    let at = {
        let mut next = CHART_NEXT.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let at = next.map_or(now, |n| n.max(now));
        *next = Some(at + Duration::from_secs_f64(1.0 / CHART_PER_SEC));
        at
    };
    tokio::time::sleep_until(at).await;
}
/// 게이트웨이가 가끔 내는 일시적 404에 대비해 한 번 더 시도하기 전 쉬는 시간
const NOT_FOUND_RETRY_DELAY: Duration = Duration::from_millis(500);

/// 429면 기다릴 시간: Retry-After(초, 최대 5초) 또는 1초, 2초
pub fn retry_after(resp: &reqwest::Response, attempt: u32) -> Duration {
    let hinted = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    Duration::from_secs(hinted.unwrap_or(1 << attempt).clamp(1, 5))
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

/// 주어진 토큰으로 GET 한 번 (429는 잠깐 쉬고 최대 2번 더, 404는 장 시작 직후 등에 일시적으로
/// 나는 경우가 있어 0.5초 뒤 1번 더 시도). 성공하면 본문의 `result`.
/// 401은 [`ApiError`]로 돌려주므로 토큰 갱신은 호출하는 쪽([`api_get`], [`fetch_all`])이 맡는다.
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
    let mut attempt = 0;
    let mut retried_404 = !opts.retry_404;
    loop {
        pace(path).await;
        let mut req = http.get(format!("{API_BASE}{path}")).query(query).bearer_auth(token);
        if let Some(seq) = opts.account {
            req = req.header("X-Tossinvest-Account", seq.to_string());
        }
        let resp = req.send().await.with_context(|| format!("{path} 요청 실패"))?;
        let status = resp.status().as_u16();
        if status == 429 && attempt < MAX_429_RETRIES {
            tokio::time::sleep(retry_after(&resp, attempt)).await;
            attempt += 1;
            continue;
        }
        if status == 404 && !retried_404 {
            retried_404 = true;
            tokio::time::sleep(NOT_FOUND_RETRY_DELAY).await;
            continue;
        }
        let body = read_body(resp).await;
        if !(200..300).contains(&status) {
            return Err(ApiError { status, path: path.to_string(), body: redact(&body, &[token]) }.into());
        }
        let v: Value = serde_json::from_str(&body).with_context(|| format!("{path} 응답 파싱 실패"))?;
        return Ok(v["result"].clone());
    }
}

/// GET 한 번. 401이면 토큰을 새로 받아 한 번 더 시도한다.
pub async fn api_get(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    path: &str,
    query: &[(&str, &str)],
) -> Result<Value> {
    let tok = auth.get().await?;
    match api_get_token(http, &tok, path, query).await {
        Err(e) if is_unauthorized(&e) => {
            auth.invalidate();
            let tok = auth.get().await?;
            api_get_token(http, &tok, path, query).await
        }
        r => r,
    }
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
                    m.insert(crate::normalize_code(sym), name.to_string());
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
mod body_tests {
    use super::decode_body;
    use std::io::Write;

    #[test]
    fn plain_json_passes_through() {
        let j = r#"{"error":{"code":"invalid-request","message":"x"}}"#;
        assert_eq!(decode_body(j.as_bytes(), None, None), j);
    }

    #[test]
    fn unlabeled_gzip_is_decompressed() {
        let j = r#"{"error":{"code":"invalid-request","message":"수량 오류"}}"#;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(j.as_bytes()).unwrap();
        let gz = enc.finish().unwrap();
        assert_eq!(decode_body(&gz, Some("application/json"), None), j);
    }

    #[test]
    fn binary_is_summarized_not_printed() {
        let junk = [0x8bu8, 0x55, 0x00, 0xff, 0x1b, 0x5b, 0x32, 0x4a];
        let out = decode_body(&junk, Some("application/json"), Some("br"));
        assert!(out.starts_with("(텍스트가 아닌 응답 8바이트"), "{out}");
        assert!(out.contains("Content-Encoding: br"));
        // 텍스트처럼 보여도 터미널 제어문자(ESC)가 섞이면 그대로 찍지 않는다
        assert!(decode_body(b"ok\x1b[2J", None, None).starts_with("(텍스트가 아닌"));
    }
}

#[cfg(test)]
mod api_tests {
    use std::time::Instant;

    use super::*;

    fn api_err(status: u16) -> anyhow::Error {
        ApiError { status, path: "/api/v1/candles".into(), body: "{}".into() }.into()
    }

    #[test]
    fn unauthorized_is_detected_by_type_not_text() {
        assert!(is_unauthorized(&api_err(401)));
        assert!(!is_unauthorized(&api_err(500)));
        assert!(!is_unauthorized(&anyhow::anyhow!("HTTP 401")));
        // context를 덧붙여도 판별됨
        assert!(is_unauthorized(&api_err(401).context("일봉 조회")));
    }

    #[test]
    fn not_found_is_detected() {
        assert!(is_not_found(&api_err(404)));
        assert!(!is_not_found(&api_err(401)));
        assert!(is_not_found(&api_err(404).context("일봉 조회")));
    }

    #[test]
    fn api_error_messages() {
        assert!(api_err(403).to_string().contains("허용 IP"));
        assert!(api_err(429).to_string().contains("요청 한도"));
        assert_eq!(api_err(500).to_string(), "/api/v1/candles: HTTP 500 {}");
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
        auth.set_cached("tok", Instant::now() + Duration::from_secs(60));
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
mod redact_tests {
    use super::*;

    #[test]
    fn hides_every_secret_but_keeps_the_message() {
        let body = r#"{"msg":"bad key SECRET-456","token":"TOKEN-789","again":"SECRET-456"}"#;
        let out = redact(body, &["SECRET-456", "TOKEN-789"]);
        assert_eq!(out, r#"{"msg":"bad key ***","token":"***","again":"***"}"#);
        // 비었거나 너무 짧은 값으로 본문을 망가뜨리지 않음
        assert_eq!(redact("status ok", &["", "s"]), "status ok");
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

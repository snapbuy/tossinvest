//! 모든 제공자(토스·키움·네이버·야후)의 HTTP 공통 계층
//!
//! - 시간 제한: [`client`]와 `*_TIMEOUT` 상수. 다른 모듈은 `reqwest::Client`를 직접 만들지 않는다
//! - 오류 분류: [`ApiError`]와 [`kind`] ([`ErrorKind`]). 오류 문구가 아니라 종류로 판별한다
//! - 재시도: [`with_retry`]와 [`Retry`]. **조회 전용**이다. 주문·취소처럼 서버 상태를 바꾸는 요청은
//!   접수됐는지 모른 채 다시 보내면 중복 주문이 되므로 이 함수로 감싸지 않는다
//! - 요청 간격: [`Pacer`]
//! - 조회: 토스는 [`api_get`]·[`fetch_all`]·[`with_token`], 네이버·야후는 [`get_public`],
//!   키움은 [`crate::kiwoom_rest::read`]

use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;
use tokio::time::Instant;

use crate::auth::TokenCache;

pub const API_BASE: &str = "https://openapi.tossinvest.com";

// ───────────────────────── 클라이언트 ─────────────────────────

/// 몇 초마다 다시 받는 시세 상자. 늦은 응답을 기다리기보다 다음 차례에 다시 받는다
pub const QUOTE_TIMEOUT: Duration = Duration::from_secs(5);
/// 일반 조회
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// 토큰 발급, 키움, 여러 종목의 일봉을 한꺼번에 받는 화면
pub const LONG_TIMEOUT: Duration = Duration::from_secs(15);

/// 요청 하나(연결부터 본문 수신까지)에 시간 제한을 둔 클라이언트
pub fn client(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder().timeout(timeout).build().context("HTTP 클라이언트를 만들지 못함")
}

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

// ───────────────────────── 오류 분류 ─────────────────────────

/// 응답을 보낸 곳
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Toss,
    Kiwoom,
    Naver,
    Yahoo,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Provider::Toss => "토스",
            Provider::Kiwoom => "키움",
            Provider::Naver => "네이버",
            Provider::Yahoo => "야후",
        }
    }

    /// 공개 시세 요청에 쓰는 User-Agent. 야후는 낯선 User-Agent에 429를 주곤 해서 브라우저 UA를 쓴다
    fn user_agent(self) -> &'static str {
        match self {
            Provider::Yahoo => "Mozilla/5.0",
            _ => "toss-ticker",
        }
    }
}

/// HTTP 상태 코드로 실패했을 때의 에러. 문자열 비교 대신 [`kind`]로 판별한다.
#[derive(Debug)]
pub struct ApiError {
    pub provider: Provider,
    pub status: u16,
    /// 토스는 경로, 키움은 api-id, 네이버·야후는 주소
    pub path: String,
    pub body: String,
    /// 서버가 알려 준 대기 시간 (`Retry-After`)
    pub retry_after: Option<Duration>,
}

impl ApiError {
    pub fn toss(status: u16, path: impl Into<String>, body: impl Into<String>) -> Self {
        Self { provider: Provider::Toss, status, path: path.into(), body: body.into(), retry_after: None }
    }

    /// 실패 응답 → 에러 (본문까지 읽는다)
    async fn from_response(provider: Provider, path: &str, resp: reqwest::Response) -> Self {
        let (status, retry_after) = (resp.status().as_u16(), retry_after_hint(&resp));
        Self { provider, status, path: path.to_string(), body: read_body(resp).await, retry_after }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.provider, self.status) {
            (Provider::Toss, 403) => write!(f, "403: 허용 IP 미등록 (WTS > Open API > 허용 IP 관리 확인)"),
            (Provider::Toss, 429) => write!(f, "429: 요청 한도 초과 (갱신 간격을 늘리거나 잠시 뒤 다시 시도)"),
            (Provider::Toss, s) => write!(f, "{}: HTTP {s} {}", self.path, self.body),
            (Provider::Kiwoom, s) => write!(f, "키움 {} 실패: HTTP {s} {}", self.path, self.body),
            (p, 429) => write!(f, "{} 429: 요청 한도 초과 (잠시 뒤 다시 시도)", p.name()),
            // 본문은 대개 HTML 오류 페이지라 붙이지 않는다
            (p, s) => write!(f, "{} HTTP {s}", p.name()),
        }
    }
}

impl std::error::Error for ApiError {}

/// 제공자와 상관없는 실패 종류
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// 토큰 만료·무효 (HTTP 401, 키움 8005)
    Unauthorized,
    /// 403. 토스는 허용 IP 미등록이라 다시 시도해도 소용없다
    Forbidden,
    /// 없는 자원 (404)
    NotFound,
    /// 요청 한도 초과 (HTTP 429, 키움 1700~1702)
    RateLimited,
    /// 502·503·504: 대개 잠깐 뒤 풀리는 게이트웨이 오류
    Unavailable,
    /// 시간 제한을 넘김
    Timeout,
    /// 연결하지 못했거나 도중에 끊김
    Network,
    /// 응답은 받았지만 해석하지 못함
    BadResponse,
    /// 그 밖의 거절·서버 오류
    Other,
}

/// 실패 종류 (context가 덧붙어 있어도 판별됨)
pub fn kind(e: &anyhow::Error) -> ErrorKind {
    if let Some(a) = e.downcast_ref::<ApiError>() {
        return match a.status {
            401 => ErrorKind::Unauthorized,
            403 => ErrorKind::Forbidden,
            404 => ErrorKind::NotFound,
            429 => ErrorKind::RateLimited,
            502..=504 => ErrorKind::Unavailable,
            _ => ErrorKind::Other,
        };
    }
    if let Some(r) = e.downcast_ref::<crate::kiwoom::Rejected>() {
        return r.kind();
    }
    if let Some(r) = e.downcast_ref::<reqwest::Error>() {
        return match r {
            r if r.is_timeout() => ErrorKind::Timeout,
            r if r.is_decode() => ErrorKind::BadResponse,
            _ => ErrorKind::Network,
        };
    }
    if e.downcast_ref::<serde_json::Error>().is_some() {
        return ErrorKind::BadResponse;
    }
    ErrorKind::Other
}

/// 토큰 만료·무효(401)로 실패했는지
pub fn is_unauthorized(e: &anyhow::Error) -> bool {
    kind(e) == ErrorKind::Unauthorized
}

/// 없는 자원(404)으로 실패했는지 — 종목·기간 단위 실패이므로 화면 전체를 멈출 이유가 아니다
pub fn is_not_found(e: &anyhow::Error) -> bool {
    kind(e) == ErrorKind::NotFound
}

// ───────────────────────── 재시도 (조회 전용) ─────────────────────────

pub const MAX_429_RETRIES: u32 = 2;
/// 게이트웨이가 가끔 내는 일시적 404·502~504에 대비해 한 번 더 시도하기 전 쉬는 시간
const BLIP_DELAY: Duration = Duration::from_millis(500);

/// 조회가 실패했을 때 다시 시도하는 규칙. 시간 초과·연결 실패는 이미 오래 기다린 뒤라 다시 시도하지 않는다.
#[derive(Debug, Clone, Copy)]
pub struct Retry {
    /// 한도 초과일 때 최대 재시도 횟수. 서버가 알려 준 시간(1~5초)만큼, 없으면 1·2·4초 쉰다
    pub rate_limited: u32,
    /// 502~504를 0.5초 뒤 한 번 더 시도할지
    pub unavailable: bool,
    /// 404를 0.5초 뒤 한 번 더 시도할지
    pub not_found: bool,
}

impl Retry {
    /// 일반 조회
    pub const READ: Retry = Retry { rate_limited: MAX_429_RETRIES, unavailable: true, not_found: false };
    /// 다시 시도하지 않음: 다른 제공자로 대신하거나 곧 다시 받는 시세
    pub const NONE: Retry = Retry { rate_limited: 0, unavailable: false, not_found: false };

    /// 다시 시도하기 전 쉴 시간. 그만둘 때면 None. 쓴 몫은 줄인다 (`waited`: 한도 초과로 쉰 횟수)
    fn next(&mut self, e: &anyhow::Error, waited: &mut u32) -> Option<Duration> {
        match kind(e) {
            ErrorKind::RateLimited if *waited < self.rate_limited => {
                let hint = e.downcast_ref::<ApiError>().and_then(|a| a.retry_after);
                *waited += 1;
                Some(rate_limit_wait(hint, *waited - 1))
            }
            ErrorKind::Unavailable if self.unavailable => {
                self.unavailable = false;
                Some(BLIP_DELAY)
            }
            ErrorKind::NotFound if self.not_found => {
                self.not_found = false;
                Some(BLIP_DELAY)
            }
            _ => None,
        }
    }
}

/// `f`를 실행하고, 실패하면 `retry` 규칙대로 다시 실행한다.
/// 같은 요청을 다시 보내므로 **조회에만** 쓴다 (주문·취소에는 쓰지 않는다).
pub async fn with_retry<T, F, Fut>(mut retry: Retry, f: F) -> Result<T>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let mut waited = 0;
    loop {
        match f().await {
            Ok(v) => return Ok(v),
            Err(e) => match retry.next(&e, &mut waited) {
                Some(d) => tokio::time::sleep(d).await,
                None => return Err(e),
            },
        }
    }
}

fn retry_after_hint(resp: &reqwest::Response) -> Option<Duration> {
    let v = resp.headers().get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    v.trim().parse().ok().map(Duration::from_secs)
}

fn rate_limit_wait(hint: Option<Duration>, attempt: u32) -> Duration {
    hint.unwrap_or(Duration::from_secs(1 << attempt.min(3))).clamp(Duration::from_secs(1), Duration::from_secs(5))
}

/// 429면 기다릴 시간: Retry-After(초, 최대 5초) 또는 1초, 2초
pub fn retry_after(resp: &reqwest::Response, attempt: u32) -> Duration {
    rate_limit_wait(retry_after_hint(resp), attempt)
}

// ───────────────────────── 요청 간격 ─────────────────────────

/// 요청 시작 시각을 `gap`만큼 벌린다. 한도를 넘겨 거절되면 1초 넘게 쉬어야 하므로 미리 한도 아래로 보낸다.
/// 같은 프로세스 안에서만 맞춘다 (다른 프로세스와 겹쳐 난 한도 초과는 재시도가 받는다).
#[derive(Debug)]
pub struct Pacer {
    gap: Duration,
    next: Mutex<Option<Instant>>,
}

impl Pacer {
    pub const fn new(gap: Duration) -> Self {
        Self { gap, next: Mutex::new(None) }
    }

    /// 다음 요청을 보내도 되는 시각까지 기다린다
    pub async fn wait(&self) {
        let at = {
            let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let at = next.map_or(now, |n| n.max(now));
            *next = Some(at + self.gap);
            at
        };
        tokio::time::sleep_until(at).await;
    }

    /// 응답을 받은 뒤 부르면 다음 요청이 지금부터 `gap` 뒤에 나간다
    pub fn done(&self) {
        let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
        let at = Instant::now() + self.gap;
        *next = Some(next.map_or(at, |n| n.max(at)));
    }
}

/// 일봉·분봉(`/api/v1/candles`, MARKET_DATA_CHART 그룹). 문서 한도는 20/s인데
/// 다른 창(watch 등) 몫과 시계 오차를 남겨 초당 18번으로 조금 낮게 잡는다.
static CHART_PACER: Pacer = Pacer::new(Duration::from_nanos(1_000_000_000 / 18));

async fn pace(path: &str) {
    if path == "/api/v1/candles" {
        CHART_PACER.wait().await;
    }
}

// ───────────────────────── 공개 시세 조회 (네이버·야후) ─────────────────────────

/// 인증 없는 공개 JSON 조회. 실패하면 [`ApiError`]나 어느 제공자인지 적힌 네트워크 오류를 돌려준다
pub async fn get_public(
    http: &reqwest::Client,
    provider: Provider,
    url: &str,
    query: &[(&str, &str)],
    retry: Retry,
) -> Result<Value> {
    with_retry(retry, || async {
        let resp = http
            .get(url)
            .query(query)
            .header(reqwest::header::USER_AGENT, provider.user_agent())
            .send()
            .await
            .with_context(|| format!("{} 요청 실패", provider.name()))?;
        if !resp.status().is_success() {
            return Err(ApiError::from_response(provider, url, resp).await.into());
        }
        resp.json().await.with_context(|| format!("{} 응답 해석 실패", provider.name()))
    })
    .await
}

// ───────────────────────── 토스 조회 ─────────────────────────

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
    use super::*;

    fn api_err(status: u16) -> anyhow::Error {
        ApiError::toss(status, "/api/v1/candles", "{}").into()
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

#[cfg(test)]
mod retry_tests {
    use std::cell::Cell;

    use super::*;
    use crate::kiwoom::Rejected;

    fn err(provider: Provider, status: u16, retry_after: Option<u64>) -> anyhow::Error {
        let retry_after = retry_after.map(Duration::from_secs);
        ApiError { provider, status, path: "p".into(), body: "<html>".into(), retry_after }.into()
    }

    fn rejected(code: i64, msg: &str) -> anyhow::Error {
        Rejected { api_id: "ka10001".into(), code, msg: msg.into() }.into()
    }

    /// 계속 실패하는 조회의 (보낸 횟수, 쉰 시간)
    async fn failing(retry: Retry, e: impl Fn() -> anyhow::Error) -> (u32, Duration) {
        let (n, t0) = (Cell::new(0), Instant::now());
        let r: Result<()> = with_retry(retry, || {
            n.set(n.get() + 1);
            let e = e();
            async move { Err(e) }
        })
        .await;
        assert!(r.is_err());
        (n.get(), t0.elapsed())
    }

    #[test]
    fn kinds_are_the_same_for_every_provider() {
        for p in [Provider::Toss, Provider::Kiwoom, Provider::Naver, Provider::Yahoo] {
            assert_eq!(kind(&err(p, 429, None).context("시세")), ErrorKind::RateLimited);
            assert_eq!(kind(&err(p, 503, None)), ErrorKind::Unavailable);
            assert_eq!(kind(&err(p, 500, None)), ErrorKind::Other);
            assert_eq!(kind(&err(p, 403, None)), ErrorKind::Forbidden);
        }
        assert_eq!(kind(&rejected(5, "[1700:허용된 요청 개수를 초과하였습니다]")), ErrorKind::RateLimited);
        assert_eq!(kind(&rejected(8005, "Token이 유효하지 않습니다")), ErrorKind::Unauthorized);
        assert_eq!(kind(&rejected(3, "주문번호 1700")), ErrorKind::Other);
        assert_eq!(kind(&rejected(3, "주문가능금액을 초과")), ErrorKind::Other);
        let bad = serde_json::from_str::<Value>("<html>").unwrap_err();
        assert_eq!(kind(&anyhow::Error::from(bad).context("파싱")), ErrorKind::BadResponse);
    }

    #[test]
    fn toss_ip_hint_is_only_for_toss() {
        assert!(err(Provider::Toss, 403, None).to_string().contains("허용 IP"));
        assert_eq!(err(Provider::Naver, 403, None).to_string(), "네이버 HTTP 403");
        assert!(err(Provider::Yahoo, 429, None).to_string().starts_with("야후 429"));
    }

    #[tokio::test(start_paused = true)]
    async fn retries_are_bounded() {
        let secs = Duration::from_secs;
        assert_eq!(failing(Retry::READ, || err(Provider::Toss, 429, None)).await, (3, secs(3)));
        // Retry-After를 따르되 5초를 넘기지 않는다
        assert_eq!(failing(Retry::READ, || err(Provider::Toss, 429, Some(60))).await, (3, secs(10)));
        assert_eq!(failing(Retry::READ, || err(Provider::Naver, 503, None)).await, (2, BLIP_DELAY));
        assert_eq!(failing(Retry::READ, || err(Provider::Toss, 404, None)).await.0, 1);
        let with_404 = Retry { not_found: true, ..Retry::READ };
        assert_eq!(failing(with_404, || err(Provider::Toss, 404, None)).await, (2, BLIP_DELAY));
        for status in [400, 401, 403, 500] {
            assert_eq!(failing(with_404, || err(Provider::Toss, status, None)).await.0, 1, "{status}");
        }
        assert_eq!(failing(Retry::NONE, || err(Provider::Yahoo, 429, None)).await.0, 1);
        assert_eq!(failing(Retry::NONE, || err(Provider::Yahoo, 503, None)).await.0, 1);
    }

    /// 연결마다 정해 둔 응답을 차례로 주는 서버. 받은 요청들을 돌려준다
    async fn serve(replies: Vec<&'static str>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/x", l.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut got = Vec::new();
            for r in replies {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0; 4096];
                let n = s.read(&mut buf).await.unwrap();
                got.push(String::from_utf8_lossy(&buf[..n]).to_lowercase());
                s.write_all(r.as_bytes()).await.unwrap();
            }
            got
        });
        (url, task)
    }

    fn local_client(timeout: Duration) -> reqwest::Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder().no_proxy().timeout(timeout).build().unwrap()
    }

    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n{\"a\":1}";
    const UNAVAILABLE: &str = "HTTP/1.1 503 x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const HTML: &str = "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n<html>";

    #[tokio::test]
    async fn public_get_retries_and_sends_provider_user_agent() {
        let http = local_client(READ_TIMEOUT);
        let (url, task) = serve(vec![UNAVAILABLE, OK]).await;
        let v = get_public(&http, Provider::Yahoo, &url, &[("range", "1d")], Retry::READ).await.unwrap();
        assert_eq!(v["a"], 1);
        let got = task.await.unwrap();
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|r| r.starts_with("get /x?range=1d ") && r.contains("user-agent: mozilla/5.0")));
    }

    #[tokio::test]
    async fn public_get_failures_are_classified() {
        let http = local_client(Duration::from_millis(300));
        let (url, _task) = serve(vec![HTML]).await;
        let e = get_public(&http, Provider::Naver, &url, &[], Retry::READ).await.unwrap_err();
        assert_eq!(kind(&e), ErrorKind::BadResponse, "{e:#}");

        // 연결은 받지만 답하지 않는 서버
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        let e = get_public(&http, Provider::Naver, &url, &[], Retry::READ).await.unwrap_err();
        assert_eq!(kind(&e), ErrorKind::Timeout, "{e:#}");
        drop(l);
        let e = get_public(&http, Provider::Naver, &url, &[], Retry::READ).await.unwrap_err();
        assert_eq!(kind(&e), ErrorKind::Network, "{e:#}");
        assert!(e.to_string().contains("네이버"));
    }

    #[tokio::test(start_paused = true)]
    async fn pacer_counts_from_the_last_response() {
        let p = Pacer::new(Duration::from_millis(250));
        let t0 = Instant::now();
        p.wait().await;
        assert_eq!(t0.elapsed(), Duration::ZERO);
        tokio::time::sleep(Duration::from_secs(1)).await; // 응답까지 1초
        p.done();
        p.wait().await;
        assert_eq!(t0.elapsed(), Duration::from_millis(1250));
    }
}

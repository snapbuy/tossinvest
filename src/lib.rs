//! 토스증권 Open API 공용 코드 (터미널 뷰어 `toss-ticker`와 MCP 서버 `toss-mcp`가 공유)

use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

pub const TOKEN_URL: &str = "https://openapi.tossinvest.com/oauth2/token";
pub const WS_URL: &str = "wss://openapi-ws.tossinvest.com/ws/v1";
pub const API_BASE: &str = "https://openapi.tossinvest.com";
pub const MAX_SUBS_PER_CONN: usize = 100; // 연결당 구독 100건 (trade + orderbook = 종목당 2건)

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

// ───────────────────────── 자격증명 ─────────────────────────

/// 자격증명 파일 경로: $TOSS_CREDENTIALS_FILE, 없으면 ~/.config/toss/credentials
pub fn credentials_path() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("TOSS_CREDENTIALS_FILE") {
        return Some(p.into());
    }
    std::env::var("HOME").ok().map(|h| std::path::Path::new(&h).join(".config/toss/credentials"))
}

/// (client_id, client_secret) 로드. 우선순위: 환경변수 → 자격증명 파일.
///
/// 파일 형식 (KEY=VALUE, `#` 주석, 따옴표·`export ` 접두어 허용):
///   TOSS_CLIENT_ID=...
///   TOSS_CLIENT_SECRET=...
pub fn load_credentials() -> Result<(String, String)> {
    let mut id = std::env::var("TOSS_CLIENT_ID").ok().filter(|s| !s.is_empty());
    let mut secret = std::env::var("TOSS_CLIENT_SECRET").ok().filter(|s| !s.is_empty());

    if id.is_none() || secret.is_none() {
        let path = credentials_path().context("HOME을 알 수 없어 자격증명 파일 경로를 정할 수 없습니다")?;
        let text = std::fs::read_to_string(&path).with_context(|| {
            format!("TOSS_CLIENT_ID / TOSS_CLIENT_SECRET 환경변수도, 자격증명 파일({})도 없습니다", path.display())
        })?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(m) = std::fs::metadata(&path) {
                if m.permissions().mode() & 0o077 != 0 {
                    eprintln!("경고: {} 권한이 너무 넓습니다. `chmod 600 {}` 권장", path.display(), path.display());
                }
            }
        }

        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
            match k.trim() {
                "TOSS_CLIENT_ID" if id.is_none() => id = Some(v),
                "TOSS_CLIENT_SECRET" if secret.is_none() => secret = Some(v),
                _ => {}
            }
        }
    }

    match (id, secret) {
        (Some(i), Some(s)) if !i.is_empty() && !s.is_empty() => Ok((i, s)),
        _ => bail!("TOSS_CLIENT_ID / TOSS_CLIENT_SECRET를 찾지 못했습니다 (환경변수 또는 자격증명 파일)"),
    }
}

// ───────────────────────── 인증 ─────────────────────────

#[derive(Deserialize)]
struct TokenResp {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

pub struct TokenCache {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    token: Option<(String, Instant)>,
}

impl TokenCache {
    pub fn new(client_id: String, client_secret: String) -> Self {
        Self { http: reqwest::Client::new(), client_id, client_secret, token: None }
    }

    /// 웹소켓 인증은 handshake 때 1회뿐 → 재연결할 때마다 호출. 유효하면 캐시 재사용.
    pub async fn get(&mut self) -> Result<String> {
        if let Some((tok, exp)) = &self.token {
            if Instant::now() < *exp {
                return Ok(tok.clone());
            }
        }
        let resp = self
            .http
            .post(TOKEN_URL)
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
            ])
            .send()
            .await
            .context("토큰 요청 실패")?;
        if !resp.status().is_success() {
            bail!("토큰 발급 실패: {} {}", resp.status(), read_body(resp).await);
        }
        let t: TokenResp = resp.json().await.context("토큰 응답 파싱 실패")?;
        let ttl = t.expires_in.unwrap_or(3600).saturating_sub(60); // 여유 60초
        self.token = Some((t.access_token.clone(), Instant::now() + Duration::from_secs(ttl)));
        Ok(t.access_token)
    }

    pub fn invalidate(&mut self) {
        self.token = None;
    }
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

/// 웹소켓 `"error"` 프레임(`{"type":"error","error":{...}}`의 `error`)이 종목 단위로 끝나는
/// 오류인지: 404·not-found(없는 종목 등)와 요청 한도 초과. 이런 오류로는 연결을 끊지 않는다.
/// 그 밖의 오류(server-shutdown 등)는 다시 연결해야 한다.
pub fn ws_error_is_benign(err: &Value) -> bool {
    let code = err["code"].as_str().unwrap_or("").to_ascii_lowercase();
    let status = err["status"].as_u64().or_else(|| err["code"].as_u64());
    status == Some(404)
        || status == Some(429)
        || code == "404"
        || code.contains("not-found")
        || code.contains("not_found")
        || code.contains("rate-limit")
}

const MAX_429_RETRIES: u32 = 2;
/// 게이트웨이가 가끔 내는 일시적 404에 대비해 한 번 더 시도하기 전 쉬는 시간
const NOT_FOUND_RETRY_DELAY: Duration = Duration::from_millis(500);

/// 429면 기다릴 시간: Retry-After(초, 최대 5초) 또는 1초, 2초
fn retry_after(resp: &reqwest::Response, attempt: u32) -> Duration {
    let hinted = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    Duration::from_secs(hinted.unwrap_or(1 << attempt).clamp(1, 5))
}

/// 주어진 토큰으로 GET 한 번 (429는 잠깐 쉬고 최대 2번 더, 404는 장 시작 직후 등에 일시적으로
/// 나는 경우가 있어 0.5초 뒤 1번 더 시도). 성공하면 본문의 `result`.
/// 401은 [`ApiError`]로 돌려주므로 토큰 갱신은 호출하는 쪽([`api_get`], [`fetch_all`])이 맡는다.
pub async fn api_get_token(http: &reqwest::Client, token: &str, path: &str, query: &[(&str, &str)]) -> Result<Value> {
    let mut attempt = 0;
    let mut retried_404 = false;
    loop {
        let resp = http
            .get(format!("{API_BASE}{path}"))
            .query(query)
            .bearer_auth(token)
            .send()
            .await
            .with_context(|| format!("{path} 요청 실패"))?;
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
            return Err(ApiError { status, path: path.to_string(), body }.into());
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

// ───────────────────────── 구독 ─────────────────────────

/// 6자리 숫자면 국내(kr), 그 외는 해외(us).
pub fn is_kr(code: &str) -> bool {
    code.len() == 6 && code.chars().all(|c| c.is_ascii_digit())
}

/// "1234567.5" → "1,234,567.5". 숫자 문자열이 아니면 None
pub fn with_commas(s: &str) -> Option<String> {
    let (sign, rest) = s.strip_prefix('-').map_or(("", s), |r| ("-", r));
    let (int, frac) = rest.split_once('.').map_or((rest, None), |(i, f)| (i, Some(f)));
    if int.is_empty()
        || !int.bytes().all(|b| b.is_ascii_digit())
        || !frac.is_none_or(|f| f.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let mut out = String::from(sign);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    Some(out)
}

/// 국내 코드는 그대로, 해외 티커는 대문자로 정규화.
pub fn normalize_code(code: &str) -> String {
    let c = code.trim();
    if is_kr(c) {
        c.to_string()
    } else {
        c.to_uppercase()
    }
}

/// 구독 선언: 보낸 배열 1개가 곧 "현재 구독 전체"(full-replace).
pub fn declaration(codes: &[String]) -> String {
    let kr: Vec<&String> = codes.iter().filter(|c| is_kr(c)).collect();
    let us: Vec<&String> = codes.iter().filter(|c| !is_kr(c)).collect();

    let mut body = vec![json!({"id": "req-1"})];
    if !kr.is_empty() {
        body.push(json!({"type": "trade:kr", "codes": kr}));
        body.push(json!({"type": "orderbook:kr", "codes": kr}));
    }
    if !us.is_empty() {
        body.push(json!({"type": "trade:us", "codes": us}));
        body.push(json!({"type": "orderbook:us", "codes": us}));
    }
    Value::Array(body).to_string()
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
    fn benign_ws_errors_keep_connection() {
        assert!(ws_error_is_benign(&json!({"code": "not-found", "message": "ANT"})));
        assert!(ws_error_is_benign(&json!({"code": 404})));
        assert!(ws_error_is_benign(&json!({"status": 404, "code": "x"})));
        assert!(ws_error_is_benign(&json!({"code": "rate-limit-exceeded"})));
        assert!(!ws_error_is_benign(&json!({"code": "server-shutdown"})));
        assert!(!ws_error_is_benign(&json!({"code": "unauthorized"})));
        assert!(!ws_error_is_benign(&Value::Null));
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
        auth.token = Some(("tok".into(), Instant::now() + Duration::from_secs(60)));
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

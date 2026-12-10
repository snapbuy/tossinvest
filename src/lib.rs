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
    let header = |k: reqwest::header::HeaderName| {
        resp.headers().get(k).and_then(|v| v.to_str().ok()).map(String::from)
    };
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
    std::env::var("HOME")
        .ok()
        .map(|h| std::path::Path::new(&h).join(".config/toss/credentials"))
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
            format!(
                "TOSS_CLIENT_ID / TOSS_CLIENT_SECRET 환경변수도, 자격증명 파일({})도 없습니다",
                path.display()
            )
        })?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(m) = std::fs::metadata(&path) {
                if m.permissions().mode() & 0o077 != 0 {
                    eprintln!(
                        "경고: {} 권한이 너무 넓습니다. `chmod 600 {}` 권장",
                        path.display(),
                        path.display()
                    );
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
        Self {
            http: reqwest::Client::new(),
            client_id,
            client_secret,
            token: None,
        }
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
            bail!(
                "토큰 발급 실패: {} {}",
                resp.status(),
                read_body(resp).await
            );
        }
        let t: TokenResp = resp.json().await.context("토큰 응답 파싱 실패")?;
        let ttl = t.expires_in.unwrap_or(3600).saturating_sub(60); // 여유 60초
        self.token = Some((
            t.access_token.clone(),
            Instant::now() + Duration::from_secs(ttl),
        ));
        Ok(t.access_token)
    }

    pub fn invalidate(&mut self) {
        self.token = None;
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
        || !frac.map_or(true, |f| f.bytes().all(|b| b.is_ascii_digit()))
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

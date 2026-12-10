//! 토스증권 Open API 공용 코드 (터미널 뷰어 `toss-ticker`와 MCP 서버 `toss-mcp`가 공유)

use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

pub const TOKEN_URL: &str = "https://openapi.tossinvest.com/oauth2/token";
pub const WS_URL: &str = "wss://openapi-ws.tossinvest.com/ws/v1";
pub const API_BASE: &str = "https://openapi.tossinvest.com";
pub const MAX_SUBS_PER_CONN: usize = 100; // 연결당 구독 100건 (trade + orderbook = 종목당 2건)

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
                resp.text().await.unwrap_or_default()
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

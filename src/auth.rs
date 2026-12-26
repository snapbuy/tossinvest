//! 인증: 자격증명 로드, 프로세스 간 공유 토큰 파일([`TokenStore`]), 토큰 캐시·재발급([`TokenCache`])

use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::http::{read_body, redact};

pub const TOKEN_URL: &str = "https://openapi.tossinvest.com/oauth2/token";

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
        if let Some(w) = permission_warning(&path) {
            eprintln!("{w}");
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

/// 자격증명 파일을 소유자 말고도 읽거나 쓸 수 있으면 경고문. 파일 내용은 넣지 않는다.
/// Docker에서 다른 UID로 마운트하면 600으로는 읽을 수 없어, 실행을 막지 않고 경고만 한다
#[cfg(unix)]
fn permission_warning(path: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).ok()?.permissions().mode() & 0o777;
    let p = path.display();
    (mode & 0o077 != 0)
        .then(|| format!("경고: {p} 권한이 너무 넓습니다 ({mode:o}). `chmod 600 {p}`로 소유자만 읽게 하세요"))
}

// ───────────────────────── 인증 ─────────────────────────

#[derive(Deserialize)]
struct TokenResp {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

/// 토큰 재발급 여유: 만료 이만큼 전부터는 쓰지 않는다
const TOKEN_MARGIN_SECS: u64 = 60;

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// 디스크에 저장된 토큰
#[derive(Clone, PartialEq)]
pub struct StoredToken {
    pub token: String,
    /// 만료 시각 (유닉스 초)
    pub expires_at: u64,
}

impl std::fmt::Debug for StoredToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredToken").field("token", &"***").field("expires_at", &self.expires_at).finish()
    }
}

/// 여러 프로세스(toss-ticker 여러 개, toss-order, toss-mcp, py/ 스크립트)가 토큰 하나를 같이 쓰게 하는 파일 저장소.
///
/// 토스 토큰은 새로 발급하면 이전 토큰이 무효가 된다 (auth-revoked). 프로세스마다 따로 발급하면
/// 서로의 토큰을 끊으며 재연결을 반복하므로, 유효한 토큰은 파일에서 재사용하고 만료됐을 때만
/// 잠금(`token.lock`, flock)을 잡고 한 프로세스만 새로 발급한다.
///
/// 파일 형식은 `py/token_manager.py`·`py/refresh_token.py`와 같다:
///   `access_token`(토큰 한 줄), `token_meta.json`(`expires_at` 유닉스 초), `token.lock`
/// 위치: `$TOSS_TOKEN_DIR`, 없으면 `~/.config/tossinvest`. `TOSS_TOKEN_DIR=off`면 공유하지 않음.
#[derive(Debug, Clone)]
pub struct TokenStore {
    dir: std::path::PathBuf,
}

impl TokenStore {
    pub fn new(dir: impl Into<std::path::PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// 환경변수·HOME으로 정한 기본 저장소 (공유를 끄면 None)
    pub fn from_env() -> Option<Self> {
        match std::env::var("TOSS_TOKEN_DIR") {
            Ok(d) if d.is_empty() || d.eq_ignore_ascii_case("off") => None,
            Ok(d) => Some(Self::new(d)),
            Err(_) => {
                std::env::var("HOME").ok().map(|h| Self::new(std::path::Path::new(&h).join(".config/tossinvest")))
            }
        }
    }

    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.join(name)
    }

    /// 다른 프로세스와 겹치지 않게 잠근다 (파일을 닫으면 풀림)
    pub fn lock(&self) -> Result<std::fs::File> {
        self.ensure_dir()?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path("token.lock"))
            .with_context(|| format!("{} 열기 실패", self.path("token.lock").display()))?;
        f.lock().context("토큰 잠금 실패")?;
        Ok(f)
    }

    fn ensure_dir(&self) -> Result<()> {
        std::fs::create_dir_all(&self.dir).with_context(|| format!("{} 만들기 실패", self.dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    /// 저장된 토큰. 파일이 없거나 깨졌거나 다른 client_id로 발급된 것이면 None
    pub fn read(&self, client_id: &str) -> Option<StoredToken> {
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(self.path("token_meta.json")).ok()?).ok()?;
        if meta["client_id"].as_str().is_some_and(|c| c != client_id) {
            return None;
        }
        let expires_at = meta["expires_at"].as_u64().or_else(|| meta["expires_at"].as_f64().map(|f| f as u64))?;
        let token = std::fs::read_to_string(self.path("access_token")).ok()?.trim().to_string();
        (!token.is_empty()).then_some(StoredToken { token, expires_at })
    }

    pub fn write(&self, client_id: &str, token: &str, expires_in: u64, now: u64) -> Result<()> {
        self.ensure_dir()?;
        let meta = json!({
            "token_type": "Bearer",
            "expires_in": expires_in,
            "issued_at": now,
            "expires_at": now + expires_in,
            "client_id": client_id,
        });
        // 메타를 먼저 쓰면 잠깐 "새 만료시각 + 옛 토큰"이 보일 수 있어 토큰을 먼저 쓴다 (어차피 읽기·쓰기는 잠금 안에서)
        self.write_atomic("access_token", &format!("{token}\n"))?;
        self.write_atomic("token_meta.json", &format!("{}\n", serde_json::to_string_pretty(&meta)?))
    }

    fn write_atomic(&self, name: &str, content: &str) -> Result<()> {
        use std::io::Write;
        let path = self.path(name);
        let tmp = self.path(&format!(".{name}.{}.tmp", std::process::id()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp).with_context(|| format!("{} 쓰기 실패", tmp.display()))?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path).with_context(|| format!("{} 저장 실패", path.display()))
    }
}

/// 토큰 캐시. 메모리 캐시 + (가능하면) 프로세스 간 공유 파일 [`TokenStore`].
pub struct TokenCache {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    token_url: String,
    token: Option<(String, Instant)>,
    store: Option<TokenStore>,
    /// 401·auth-revoked로 무효가 확인된 토큰. 파일에 같은 토큰이 있어도 다시 쓰지 않는다
    revoked: Option<String>,
    store_warned: bool,
}

impl TokenCache {
    pub fn new(client_id: String, client_secret: String) -> Self {
        Self::with_store(client_id, client_secret, TokenStore::from_env())
    }

    pub fn with_store(client_id: String, client_secret: String, store: Option<TokenStore>) -> Self {
        Self {
            http: crate::http::client(crate::http::LONG_TIMEOUT).expect("reqwest 클라이언트 생성"),
            client_id,
            client_secret,
            token_url: TOKEN_URL.to_string(),
            token: None,
            store,
            revoked: None,
            store_warned: false,
        }
    }

    /// 토큰 발급 주소를 직접 정한다 (테스트용 모의 서버)
    pub fn with_token_url(mut self, url: impl Into<String>) -> Self {
        self.token_url = url.into();
        self
    }

    /// 같은 자격증명·같은 공유 파일을 쓰는 새 캐시 (웹소켓 허브 등 다른 작업용).
    /// 지금 가진 유효 토큰과 무효 표시도 넘겨, 새 캐시가 파일을 다시 읽거나 무효 토큰을 다시 쓰지 않게 한다
    pub fn fork(&self) -> Self {
        let mut c = Self::with_store(self.client_id.clone(), self.client_secret.clone(), self.store.clone());
        c.token_url = self.token_url.clone();
        c.token = self.token.clone();
        c.revoked = self.revoked.clone();
        c
    }

    /// 웹소켓 인증은 handshake 때 1회뿐 → 재연결할 때마다 호출. 유효하면 캐시 재사용.
    pub async fn get(&mut self) -> Result<String> {
        if let Some((tok, exp)) = &self.token {
            if Instant::now() < *exp {
                return Ok(tok.clone());
            }
        }
        let Some(store) = self.store.clone() else { return self.issue(None).await };
        // 잠금 대기와 파일 읽기는 블로킹 스레드에서 한다 (다른 프로세스가 잠금을 오래 쥐어도 비동기 스레드는 막히지 않음)
        let locked = tokio::task::spawn_blocking({
            let (store, client_id) = (store.clone(), self.client_id.clone());
            move || store.lock().map(|f| (f, store.read(&client_id)))
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r);
        let (lock, stored) = match locked {
            Ok(v) => v,
            Err(e) => {
                self.warn_store(&e);
                return self.issue(None).await;
            }
        };
        // 잠금 안: 다른 프로세스가 이미 새로 받아 뒀으면 그걸 쓴다
        let now = unix_now();
        if let Some(t) = stored.filter(|t| self.usable(t, now)) {
            self.remember(&t.token, t.expires_at - now);
            return Ok(t.token);
        }
        self.issue(Some((store, lock))).await
    }

    /// 파일 토큰을 써도 되는지: 만료 여유가 있고, 무효로 확인된 토큰이 아님
    fn usable(&self, t: &StoredToken, now: u64) -> bool {
        t.expires_at > now + TOKEN_MARGIN_SECS && self.revoked.as_deref() != Some(t.token.as_str())
    }

    fn remember(&mut self, token: &str, ttl: u64) {
        let ttl = ttl.saturating_sub(TOKEN_MARGIN_SECS);
        self.token = Some((token.to_string(), Instant::now() + Duration::from_secs(ttl)));
    }

    fn warn_store(&mut self, e: &anyhow::Error) {
        if !self.store_warned {
            eprintln!("경고: 토큰 공유 파일을 쓸 수 없어 이 프로세스만 따로 발급합니다 ({e:#}). 다른 toss 프로그램의 토큰이 끊길 수 있습니다");
            self.store_warned = true;
        }
    }

    /// 새 토큰 발급. 발급은 이전 토큰을 무효로 만들므로, 부른 쪽이 도중에 취소돼도(MCP 요청 취소 등)
    /// 받은 토큰을 공유 파일에 저장하는 데까지 마치도록 별도 태스크에서 한다. 잠금도 그때까지 쥔다
    async fn issue(&mut self, store: Option<(TokenStore, std::fs::File)>) -> Result<String> {
        let (http, url) = (self.http.clone(), self.token_url.clone());
        let (id, secret) = (self.client_id.clone(), self.client_secret.clone());
        let (token, expires_in, saved) = tokio::spawn(async move {
            let t = request_token(&http, &url, &id, &secret).await?;
            let expires_in = t.expires_in.unwrap_or(3600);
            let token = t.access_token;
            let saved = match store {
                None => Ok(()),
                Some((store, lock)) => {
                    let token = token.clone();
                    let write = move || {
                        let _lock = lock;
                        store.write(&id, &token, expires_in, unix_now())
                    };
                    tokio::task::spawn_blocking(write).await.map_err(anyhow::Error::from).and_then(|r| r)
                }
            };
            anyhow::Ok((token, expires_in, saved))
        })
        .await
        .context("토큰 발급 작업이 중단됨")??;
        if let Err(e) = saved {
            self.warn_store(&e);
        }
        self.remember(&token, expires_in);
        self.revoked = None;
        Ok(token)
    }

    /// 테스트용: 발급 없이 메모리 캐시에 토큰을 넣는다
    #[cfg(test)]
    pub(crate) fn set_cached(&mut self, token: &str, until: Instant) {
        self.token = Some((token.to_string(), until));
    }

    /// 401·auth-revoked를 받았을 때. 다음 [`get`](Self::get)은 공유 파일을 다시 읽고,
    /// 거기 있는 토큰도 이 무효 토큰과 같을 때만 새로 발급한다.
    pub fn invalidate(&mut self) {
        if let Some((tok, _)) = self.token.take() {
            self.revoked = Some(tok);
        }
    }

    /// `failed` 토큰으로 401·auth-revoked를 받았을 때. 여러 요청이 같은 캐시를 같이 쓰면, 늦게 도착한 401이
    /// 그 사이 다른 요청이 새로 받아 둔 토큰을 무효로 만들어 연쇄 재발급(다른 프로그램 토큰까지 끊김)을 일으킨다.
    /// 그래서 캐시의 토큰이 실패한 토큰과 같을 때만 버리고, 무효 표시는 실패한 토큰에만 한다.
    pub fn invalidate_token(&mut self, failed: &str) {
        if self.token.as_ref().is_some_and(|(t, _)| t == failed) {
            self.token = None;
        }
        self.revoked = Some(failed.to_string());
    }
}

async fn request_token(http: &reqwest::Client, url: &str, id: &str, secret: &str) -> Result<TokenResp> {
    let resp = http
        .post(url)
        .form(&[("grant_type", "client_credentials"), ("client_id", id), ("client_secret", secret)])
        .send()
        .await
        .context("토큰 요청 실패")?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = redact(&read_body(resp).await, &[id, secret]);
        bail!("토큰 발급 실패: {status} {body}");
    }
    resp.json().await.context("토큰 응답 파싱 실패")
}

#[cfg(test)]
mod token_tests {
    use super::*;

    fn temp_store(name: &str) -> TokenStore {
        let dir = std::env::temp_dir().join(format!("toss-token-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        TokenStore::new(dir)
    }

    fn cache(store: &TokenStore) -> TokenCache {
        TokenCache::with_store("cid".into(), "secret".into(), Some(store.clone()))
    }

    #[test]
    fn write_then_read_roundtrip_with_private_permissions() {
        let st = temp_store("rw");
        st.write("cid", "tok-1", 3600, 1_000).unwrap();
        assert_eq!(st.read("cid"), Some(StoredToken { token: "tok-1".into(), expires_at: 4_600 }));
        // 다른 client_id로 발급된 토큰은 쓰지 않음
        assert_eq!(st.read("other"), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &str| std::fs::metadata(st.path(p)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode("access_token"), 0o600);
            assert_eq!(mode("token_meta.json"), 0o600);
        }
        // 임시 파일이 남지 않음
        let leftovers: Vec<_> = std::fs::read_dir(&st.dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    /// 발급하면 이전 토큰이 끊기므로, 기다리던 쪽이 취소돼도 새 토큰은 공유 파일에 남아야 한다
    #[tokio::test]
    async fn token_issued_for_a_cancelled_caller_is_still_saved() {
        use crate::mock_http::{MockServer, Reply};
        let (s, st) = (MockServer::start().await, temp_store("cancel"));
        let reply = Reply::json(200, json!({"access_token": "new", "expires_in": 3600}));
        s.on("POST /oauth2/token", [reply.delayed(Duration::from_millis(200))]);
        let mut c = cache(&st).with_token_url(format!("{}/oauth2/token", s.base));
        let caller = tokio::spawn(async move { c.get().await });
        while s.count("POST /oauth2/token") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        // 다음 요청은 발급이 끝나기를 잠금에서 기다렸다가 그 토큰을 쓴다
        assert_eq!(cache(&st).get().await.unwrap(), "new");
        assert_eq!(s.count("POST /oauth2/token"), 1);
    }

    #[test]
    fn debug_hides_token() {
        let s = format!("{:?}", StoredToken { token: "tok-secret".into(), expires_at: 1 });
        assert!(!s.contains("tok-secret"), "{s}");
    }

    #[cfg(unix)]
    #[test]
    fn warns_only_when_others_can_access_the_credentials_file() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("toss-cred-test-{}", std::process::id()));
        std::fs::write(&path, "TOSS_CLIENT_SECRET=hunter2\n").unwrap();
        let warn = |mode: u32| {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            permission_warning(&path)
        };
        assert_eq!(warn(0o600), None);
        assert_eq!(warn(0o400), None);
        for mode in [0o644, 0o640, 0o602] {
            let w = warn(mode).expect("넓은 권한은 경고");
            assert!(w.contains("chmod 600") && !w.contains("hunter2"), "{w}");
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(permission_warning(&path), None, "없는 파일은 여기서 경고하지 않음");
    }

    #[test]
    fn reads_files_written_by_python_scripts() {
        // py/token_manager.py 형식: client_id 없음, expires_at이 실수일 수도 있음
        let st = temp_store("py");
        std::fs::create_dir_all(&st.dir).unwrap();
        std::fs::write(st.path("access_token"), "py-token\n").unwrap();
        std::fs::write(st.path("token_meta.json"), r#"{"expires_at": 1999999999.5, "expires_in": 86400}"#).unwrap();
        assert_eq!(st.read("any"), Some(StoredToken { token: "py-token".into(), expires_at: 1_999_999_999 }));
        std::fs::write(st.path("token_meta.json"), "깨진 파일").unwrap();
        assert_eq!(st.read("any"), None);
    }

    #[tokio::test]
    async fn valid_shared_token_is_reused_without_issuing() {
        let st = temp_store("reuse");
        st.write("cid", "shared", 3600, unix_now()).unwrap();
        // 두 프로세스(캐시 두 개)가 같은 토큰을 받는다. 네트워크를 타면 이 테스트는 실패한다
        let (mut a, mut b) = (cache(&st), cache(&st));
        assert_eq!(a.get().await.unwrap(), "shared");
        assert_eq!(b.get().await.unwrap(), "shared");
    }

    #[tokio::test]
    async fn after_revocation_a_token_refreshed_by_another_process_is_picked_up() {
        let st = temp_store("revoked");
        st.write("cid", "old", 3600, unix_now()).unwrap();
        let mut a = cache(&st);
        assert_eq!(a.get().await.unwrap(), "old");
        // 다른 프로세스가 재발급 → a의 토큰이 끊김(401 / auth-revoked)
        st.write("cid", "new", 3600, unix_now()).unwrap();
        a.invalidate();
        assert_eq!(a.get().await.unwrap(), "new");
    }

    #[tokio::test]
    async fn late_401_for_an_old_token_keeps_the_newer_token() {
        let st = temp_store("late401");
        st.write("cid", "old", 3600, unix_now()).unwrap();
        let mut c = cache(&st);
        assert_eq!(c.get().await.unwrap(), "old");
        // 요청 B가 401 → 다른 곳에서 새 토큰이 발급돼 캐시가 "new"를 가짐
        c.invalidate_token("old");
        st.write("cid", "new", 3600, unix_now()).unwrap();
        assert_eq!(c.get().await.unwrap(), "new");
        // 늦게 도착한 요청 A의 401("old")은 새 토큰을 버리지 않는다 (재발급하면 네트워크를 타서 실패)
        c.invalidate_token("old");
        assert_eq!(c.get().await.unwrap(), "new");
        // 지금 토큰이 실패하면 버리고, 파일의 같은 토큰도 다시 쓰지 않음
        c.invalidate_token("new");
        let now = unix_now();
        assert!(!c.usable(&StoredToken { token: "new".into(), expires_at: now + 3600 }, now));
    }

    #[test]
    fn fork_carries_cached_token_and_revocation() {
        let st = temp_store("fork");
        let mut c = cache(&st);
        c.set_cached("tok", Instant::now() + Duration::from_secs(60));
        let f = c.fork();
        assert_eq!(f.token.as_ref().map(|(t, _)| t.as_str()), Some("tok"));
        c.invalidate_token("tok");
        let f = c.fork();
        assert!(f.token.is_none());
        let now = unix_now();
        assert!(!f.usable(&StoredToken { token: "tok".into(), expires_at: now + 3600 }, now));
    }

    #[test]
    fn revoked_or_nearly_expired_file_tokens_are_not_used() {
        let st = temp_store("usable");
        let mut c = cache(&st);
        let now = 10_000;
        let t = |tok: &str, exp: u64| StoredToken { token: tok.into(), expires_at: exp };
        assert!(c.usable(&t("a", now + 3600), now));
        assert!(!c.usable(&t("a", now + TOKEN_MARGIN_SECS), now), "만료 직전은 재발급");
        c.token = Some(("a".into(), Instant::now() + Duration::from_secs(60)));
        c.invalidate();
        assert!(!c.usable(&t("a", now + 3600), now), "무효로 확인된 토큰은 파일에 있어도 다시 쓰지 않음");
        assert!(c.usable(&t("b", now + 3600), now));
    }
}

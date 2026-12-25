//! 키움증권 REST API: 토큰 관리([`TokenManager`])와 실시간 웹소켓 클라이언트([`Realtime`])
//!
//! 자격증명은 환경변수에서 읽는다 ([`Config::from_env`]):
//!   - `KIWOOM_APP_KEY` (또는 `KIWOOM_APPKEY`)
//!   - `KIWOOM_SECRET_KEY` (또는 `KIWOOM_SECRETKEY`)
//!   - `KIWOOM_MOCK=1`이면 모의투자 서버(`mockapi.kiwoom.com`)
//!   - 실계좌 조회(`kiwoom-order`)는 [`Config::real_from_env`]: 항상 실전 서버
//!
//! 실시간 흐름: 접속 → `{"trnm":"LOGIN","token":..}` → 응답 확인 → `REG` 재등록 → 수신.
//! 서버가 보내는 `PING`은 받은 그대로 돌려보낸다. 연결이 끊기면(오류·close·무수신) 지수 백오프로
//! 다시 접속하고, 등록해 둔 종목을 모두 다시 `REG`한다 (서버는 끊기면 등록을 잊는다).
//! 토큰은 만료 [`TOKEN_REFRESH_MARGIN`] 전에 미리 다시 받고, 로그인이 8005(토큰 무효)로 실패하면
//! 버리고 새로 받는다.
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use toss_ticker::kiwoom::{Config, Event, Realtime, TokenManager};
//! let _ = rustls::crypto::ring::default_provider().install_default();
//! let cfg = Config::from_env()?;
//! let tokens = TokenManager::new(cfg.clone());
//! let (rt, mut rx) = Realtime::spawn(tokens, cfg.ws_url());
//! rt.register("1", &["001", "101"], &["0J"]); // 코스피·코스닥 업종지수
//! while let Some(ev) = rx.recv().await {
//!     if let Event::Real(r) = ev {
//!         println!("{} {} {:?}", r.kind, r.item, r.values.get("10"));
//!     }
//! }
//! # Ok(()) }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex};
use tokio::time::{timeout, Instant};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::auth::unix_now;
use crate::http::{read_body, redact, ApiError, ErrorKind, Pacer, Provider};

pub const REST_BASE: &str = "https://api.kiwoom.com";
pub const MOCK_REST_BASE: &str = "https://mockapi.kiwoom.com";
pub const WS_URL: &str = "wss://api.kiwoom.com:10000/api/dostk/websocket";
pub const MOCK_WS_URL: &str = "wss://mockapi.kiwoom.com:10000/api/dostk/websocket";
/// 미국주식 실시간 (`FE` 체결, `FT` 10호가). 종목은 [`us_item`]으로 만든다
pub const US_WS_URL: &str = "wss://api.kiwoom.com:10000/api/us/websocket";
pub const MOCK_US_WS_URL: &str = "wss://mockapi.kiwoom.com:10000/api/us/websocket";

/// 만료 이만큼 전에 토큰을 새로 받는다
pub const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(10 * 60);
/// 이 시간 동안 아무것도(REAL·PING 포함) 오지 않으면 끊긴 것으로 보고 다시 접속
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// 이만큼 버틴 연결 뒤의 재접속은 백오프를 처음부터
const STABLE_AFTER: Duration = Duration::from_secs(60);
/// REG/REMOVE 한 번에 보내는 종목 수
const ITEMS_PER_REQUEST: usize = 100;
/// 토큰 무효 (만료·폐기)
const RC_TOKEN_INVALID: i64 = 8005;

// ───────────────────────── 설정 ─────────────────────────

#[derive(Clone)]
pub struct Config {
    pub app_key: String,
    pub secret_key: String,
    /// 모의투자 서버 사용
    pub mock: bool,
    /// `KIWOOM_MOCK`이 없어서 서버를 정하지 않음: [`TokenManager::start`]가 키에 맞는 서버를 찾는다
    pub detect_server: bool,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config").field("app_key", &"***").field("secret_key", &"***").field("mock", &self.mock).finish()
    }
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let var = |names: &[&str]| names.iter().find_map(|n| std::env::var(n).ok().filter(|s| !s.trim().is_empty()));
        let app_key = var(&["KIWOOM_APP_KEY", "KIWOOM_APPKEY"]).context("KIWOOM_APP_KEY 환경변수가 없습니다")?;
        let secret_key =
            var(&["KIWOOM_SECRET_KEY", "KIWOOM_SECRETKEY"]).context("KIWOOM_SECRET_KEY 환경변수가 없습니다")?;
        let mock_var = var(&["KIWOOM_MOCK"]);
        let mock = mock_var.as_deref().is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "on"));
        Ok(Self {
            app_key: app_key.trim().to_string(),
            secret_key: secret_key.trim().to_string(),
            mock,
            detect_server: mock_var.is_none(),
        })
    }

    /// 실계좌 전용 설정 (`kiwoom-order`). `KIWOOM_MOCK`과 관계없이 항상 실전 서버만 쓴다.
    ///
    /// 시세용 `KIWOOM_APP_KEY`가 모의투자 키여도 같이 둘 수 있게 `KIWOOM_REAL_APP_KEY`·
    /// `KIWOOM_REAL_SECRET_KEY`를 먼저 보고, 둘 다 없을 때만 기본 키를 쓴다
    pub fn real_from_env() -> Result<Self> {
        Self::real_from(|n| std::env::var(n).ok())
    }

    fn real_from(var: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let get = |n: &str| var(n).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let (app_key, secret_key) = match (get("KIWOOM_REAL_APP_KEY"), get("KIWOOM_REAL_SECRET_KEY")) {
            (Some(a), Some(s)) => (a, s),
            // 한쪽만 있을 때 다른 키와 섞어 쓰지 않는다
            (Some(_), None) => bail!("KIWOOM_REAL_SECRET_KEY 환경변수가 없습니다"),
            (None, Some(_)) => bail!("KIWOOM_REAL_APP_KEY 환경변수가 없습니다"),
            (None, None) => (
                get("KIWOOM_APP_KEY")
                    .or_else(|| get("KIWOOM_APPKEY"))
                    .context("KIWOOM_REAL_APP_KEY(실전투자 앱키) 환경변수가 없습니다")?,
                get("KIWOOM_SECRET_KEY")
                    .or_else(|| get("KIWOOM_SECRETKEY"))
                    .context("KIWOOM_REAL_SECRET_KEY(실전투자 시크릿키) 환경변수가 없습니다")?,
            ),
        };
        Ok(Self { app_key, secret_key, mock: false, detect_server: false })
    }

    pub fn rest_base(&self) -> &'static str {
        if self.mock {
            MOCK_REST_BASE
        } else {
            REST_BASE
        }
    }

    /// 미국주식 실시간 웹소켓 주소
    pub fn us_ws_url(&self) -> &'static str {
        if self.mock {
            MOCK_US_WS_URL
        } else {
            US_WS_URL
        }
    }

    pub fn ws_url(&self) -> &'static str {
        if self.mock {
            MOCK_WS_URL
        } else {
            WS_URL
        }
    }
}

// ───────────────────────── 웹소켓 자리 ─────────────────────────
//
// 키움은 앱키당 웹소켓을 하나만 둔다. 같은 키로 두 번째 접속이 오면 서버가 먼저 붙은 쪽을 닫는다.
// 그래서 kiwoom-ticker가 실행 중이면 다른 프로그램(toss-ticker sml kr의 지수 상자)은 접속하지 않는다:
//   - `ws.lock`: kiwoom-ticker가 실행 내내 잡는다 ([`hold_ticker_lock`]).
//     다른 프로그램은 [`ticker_running`]으로 잠깐 확인만 하고 잡지 않는다.
//   - `index.lock`: 지수 상자를 키움으로 받는 프로그램 하나만 잡는다 (sml kr 창 두 개가 서로 밀어내지 않게).
// 위치: `$KIWOOM_LOCK_DIR`, 없으면 `~/.config/kiwoom`.

fn lock_path(name: &str) -> Option<std::path::PathBuf> {
    let dir = match std::env::var_os("KIWOOM_LOCK_DIR") {
        Some(d) => std::path::PathBuf::from(d),
        None => std::path::Path::new(&std::env::var_os("HOME")?).join(".config/kiwoom"),
    };
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(name))
}

fn open_lock(name: &str) -> Option<std::fs::File> {
    std::fs::OpenOptions::new().create(true).append(true).open(lock_path(name)?).ok()
}

/// kiwoom-ticker 시작 때 부름: 프로세스가 끝날 때까지 `ws.lock`을 잡는다.
/// 다른 프로그램이 확인하느라 잠깐 잡고 있을 수 있어서 별도 스레드에서 기다려 잡는다
pub fn hold_ticker_lock() {
    let Some(f) = open_lock("ws.lock") else { return };
    std::thread::spawn(move || {
        if f.lock().is_ok() {
            loop {
                std::thread::park(); // 잠금을 쥔 채로 프로세스 끝까지
            }
        }
    });
}

/// kiwoom-ticker가 실행 중인지 (`ws.lock`이 잡혀 있는지). 확인한 뒤 곧바로 놓는다
pub fn ticker_running() -> bool {
    let Some(f) = open_lock("ws.lock") else { return false };
    match f.try_lock() {
        Ok(()) => {
            let _ = f.unlock();
            false
        }
        Err(_) => true,
    }
}

/// 지수 상자용 자리 (`index.lock`). 얻으면 파일을 쥐고 있는 동안 내 차지, 다른 프로세스가 쥐고 있으면 None
pub fn try_index_lock() -> Option<std::fs::File> {
    let f = open_lock("index.lock")?;
    f.try_lock().ok()?;
    Some(f)
}

// ───────────────────────── 종목·값 ─────────────────────────

/// 미국주식 거래소 (나스닥 → 뉴욕 → 아멕스 순서로 찾는다)
pub const US_EXCHANGES: [&str; 3] = ["ND", "NY", "NA"];

/// 국내 종목코드 (6자리, 뒤에 _NX/_AL)
pub fn is_kr_code(code: &str) -> bool {
    let (base, suffix) = code.split_once('_').map_or((code, ""), |(b, x)| (b, x));
    base.len() == 6
        && base.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && base.bytes().all(|b| b.is_ascii_alphanumeric())
        && ["", "NX", "AL"].contains(&suffix)
}

/// "NVDA" → (None, "NVDA"), "NY:IBM" → (Some("NY"), "IBM")
pub fn split_us(arg: &str) -> Option<(Option<&str>, &str)> {
    let (exch, sym) = match arg.split_once(':') {
        Some((x, s)) if US_EXCHANGES.contains(&x) => (Some(x), s),
        Some(_) => return None,
        None => (None, arg),
    };
    let ok = !sym.is_empty()
        && sym.len() <= 12
        && sym.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && sym.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    ok.then_some((exch, sym))
}

/// `usa20101` 응답에 종목이 들어 있나 (없는 거래소로 물으면 빈 값이 온다)
pub fn us_snapshot_found(v: &Value) -> bool {
    let has = |k: &str| v[k].as_str().is_some_and(|s| !s.trim().is_empty());
    has("stk_nm") || v["cur_prc"].as_str().and_then(num).is_some_and(|p| p != 0.0)
}

/// 1903: 종목 정보 없음 (그 거래소에 없는 종목)
pub fn is_no_symbol(msg: &str) -> bool {
    msg.contains("1903")
}

/// 키움 숫자 문자열 ("+70000", "-1,234", "+187.25", " 0") → 부호 있는 수
pub fn num(s: &str) -> Option<f64> {
    let s: String = s.trim().chars().filter(|c| *c != ',').collect();
    s.strip_prefix('+').unwrap_or(&s).parse::<f64>().ok().filter(|v| v.is_finite())
}

// ───────────────────────── 토큰 ─────────────────────────

#[derive(Clone, PartialEq)]
pub struct Token {
    pub token: String,
    /// 만료 시각 (유닉스 초)
    pub expires_at: u64,
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Token").field("token", &"***").field("expires_at", &self.expires_at).finish()
    }
}

/// 키움 응답의 `return_code` (숫자 또는 문자열). 없으면 0(정상)으로 본다
fn return_code(v: &Value) -> i64 {
    match &v["return_code"] {
        Value::Number(n) => n.as_i64().unwrap_or(-1),
        Value::String(s) => s.trim().parse().unwrap_or(-1),
        _ => 0,
    }
}

/// 토큰 무효 응답인지. 실제 서버는 `return_code: 3`과 함께 진짜 코드를 메시지에 넣어 준다:
/// REST는 `인증에 실패했습니다[8005:Token이 유효하지 않습니다]`, 웹소켓은 `[CODE=8005, MESSAGE=...]`
fn token_invalid(v: &Value) -> bool {
    let (rc, msg) = (return_code(v), return_msg(v));
    rc == RC_TOKEN_INVALID || (rc != 0 && (msg.contains("[8005:") || msg.contains("CODE=8005")))
}

fn return_msg(v: &Value) -> &str {
    v["return_msg"].as_str().unwrap_or("").trim()
}

/// 1970-01-01부터 지난 날 수 (그레고리력)
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 유닉스 일수 → (년, 월, 일) (그레고리력, Howard Hinnant의 civil_from_days)
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

/// 한국 시간 기준 오늘에서 back일 전 날짜 "YYYYMMDD"
pub fn kst_ymd(back: i64) -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (y, m, d) = civil((secs + 9 * 3600).div_euclid(86_400) - back);
    format!("{y:04}{m:02}{d:02}")
}

/// `expires_dt`(`YYYYMMDDhhmmss`, 한국시간) → 유닉스 초
pub fn parse_expires_dt(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.len() != 14 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s[r].parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(4..6)?, n(6..8)?, n(8..10)?, n(10..12)?, n(12..14)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let kst = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se;
    u64::try_from(kst - 9 * 3600).ok()
}

/// 토큰 발급 응답 해석
fn parse_token_response(v: &Value, now: u64) -> Result<Token> {
    let rc = return_code(v);
    if rc != 0 {
        let msg = return_msg(v);
        if is_wrong_server(msg) {
            bail!("키움 토큰 발급 실패 ({rc}): {msg} (모의투자 키면 KIWOOM_MOCK=1, 실전 키면 KIWOOM_MOCK=0)");
        }
        bail!("키움 토큰 발급 실패 ({rc}): {msg}");
    }
    let token = v["token"].as_str().filter(|t| !t.is_empty()).context("토큰 응답에 token이 없습니다")?;
    // 만료시각을 못 읽으면 보수적으로 6시간짜리로 본다
    let expires_at = v["expires_dt"].as_str().and_then(parse_expires_dt).unwrap_or(now + 6 * 3600);
    Ok(Token { token: token.to_string(), expires_at })
}

/// 서버가 받아서 거절한 요청 (`return_code`가 0이 아님). 응답을 못 받은 오류와 구별해야 하는
/// 주문에서 `downcast_ref`로 확인한다
#[derive(Debug)]
pub struct Rejected {
    pub api_id: String,
    pub code: i64,
    pub msg: String,
}

impl Rejected {
    /// 제공자 공통 실패 종류 ([`crate::http::kind`]가 쓴다)
    pub fn kind(&self) -> ErrorKind {
        // 초당 한도는 return_code가 5라, 문구 안쪽 번호로 본다: `[1700:허용된 요청 개수를 초과하였습니다]`
        let limited = ["[1700:", "[1701:", "[1702:"].iter().any(|c| self.msg.contains(c))
            || (self.msg.contains("허용된") && self.msg.contains("초과"));
        match self.code {
            RC_TOKEN_INVALID => ErrorKind::Unauthorized,
            _ if limited => ErrorKind::RateLimited,
            _ => ErrorKind::Other,
        }
    }
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "키움 {} 실패 ({}): {}", self.api_id, self.code, self.msg)
    }
}

impl std::error::Error for Rejected {}

/// 8030: 키의 투자구분(실전/모의)과 접속한 서버가 다름
pub fn is_wrong_server(msg: &str) -> bool {
    msg.contains("8030")
}

/// REST 요청 사이 간격 (키움은 초당 호출 수 제한이 있음)
const REST_GAP: Duration = Duration::from_millis(250);

/// 토큰 관리자. 복제해서 여러 작업이 같이 쓴다 (발급은 한 번에 하나만, 요청 간격도 함께 지킨다).
///
/// [`get`](Self::get)은 만료 [`TOKEN_REFRESH_MARGIN`] 전까지 캐시된 토큰을 주고, 그 뒤엔 새로 받는다.
#[derive(Clone)]
pub struct TokenManager {
    cfg: Config,
    base: String,
    http: reqwest::Client,
    cur: Arc<Mutex<Option<Token>>>,
    pacer: Arc<Pacer>,
}

impl TokenManager {
    pub fn new(cfg: Config) -> Self {
        let base = cfg.rest_base();
        Self::with_base(cfg, base)
    }

    /// REST 주소를 직접 정한다 (테스트용 가짜 서버)
    pub fn with_base(cfg: Config, base: &str) -> Self {
        Self::with_base_timeout(cfg, base, crate::http::LONG_TIMEOUT)
    }

    /// [`with_base`](Self::with_base)에 요청 시간 제한까지 정한다 (테스트용)
    pub fn with_base_timeout(cfg: Config, base: &str, timeout: Duration) -> Self {
        let http = crate::http::client(timeout).expect("reqwest 클라이언트 생성");
        Self {
            cfg,
            base: base.to_string(),
            http,
            cur: Arc::new(Mutex::new(None)),
            pacer: Arc::new(Pacer::new(REST_GAP)),
        }
    }

    /// 토큰을 하나 받아 키를 확인하고 시작한다. `KIWOOM_MOCK`을 정하지 않았으면(`detect_server`)
    /// 실전 서버에서 8030(실전/모의 불일치)이 오면 모의투자 서버로 바꿔서 다시 받는다.
    /// 웹소켓 주소는 돌려받은 관리자의 `config().ws_url()`을 쓸 것
    pub async fn start(cfg: Config) -> Result<Self> {
        let m = Self::new(cfg.clone());
        match m.get().await {
            Ok(_) => Ok(m),
            Err(e) if cfg.detect_server && is_wrong_server(&format!("{e:#}")) => {
                let m = Self::new(Config { mock: !cfg.mock, detect_server: false, ..cfg });
                m.get().await?;
                Ok(m)
            }
            Err(e) => Err(e),
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// 유효한 토큰. 필요하면 발급한다
    pub async fn get(&self) -> Result<Token> {
        let mut cur = self.cur.lock().await;
        if let Some(t) = cur.as_ref().filter(|t| fresh(t, unix_now())) {
            return Ok(t.clone());
        }
        let t = self.issue().await?;
        *cur = Some(t.clone());
        Ok(t)
    }

    /// 지금 가진 토큰 (발급하지 않음)
    pub async fn current(&self) -> Option<Token> {
        self.cur.lock().await.clone()
    }

    /// 서버가 무효라고 한 토큰을 버린다. 그사이 다른 작업이 새로 받았으면 그대로 둔다
    pub async fn invalidate(&self, token: &str) {
        let mut cur = self.cur.lock().await;
        if cur.as_ref().is_some_and(|t| t.token == token) {
            *cur = None;
        }
    }

    async fn issue(&self) -> Result<Token> {
        let resp = self
            .http
            .post(format!("{}/oauth2/token", self.base))
            .header("Content-Type", "application/json;charset=UTF-8")
            .json(&json!({
                "grant_type": "client_credentials",
                "appkey": self.cfg.app_key,
                "secretkey": self.cfg.secret_key,
            }))
            .send()
            .await
            .context("키움 토큰 요청 실패")?;
        let status = resp.status();
        let body = redact(&read_body(resp).await, &[&self.cfg.app_key, &self.cfg.secret_key]);
        if !status.is_success() {
            bail!("키움 토큰 발급 실패: {status} {body}");
        }
        // 성공 응답에는 새 토큰이 들어 있을 수 있으므로 본문을 오류에 넣지 않는다
        let v: Value = serde_json::from_str(&body).with_context(|| {
            format!("키움 토큰 응답 파싱 실패 ({}바이트, 토큰이 있을 수 있어 본문 생략)", body.len())
        })?;
        parse_token_response(&v, unix_now())
    }

    /// REST TR 한 번 호출 (`api-id` 헤더 + JSON 본문). `return_code`가 0이 아니면 오류.
    /// 토큰 무효(8005)면 토큰을 버리고 한 번 더 시도한다. 그 밖의 재시도는 하지 않으므로 주문에도 쓴다
    /// (조회는 한도 초과 때 다시 시도하는 [`crate::kiwoom_rest::read`]를 쓸 것)
    pub async fn request(&self, api_id: &str, path: &str, body: &Value) -> Result<Value> {
        Ok(self.request_page(api_id, path, body, None).await?.0)
    }

    /// 연속조회: `next`가 있으면 `cont-yn: Y`·`next-key`를 붙여 다음 페이지를 받는다.
    /// 응답 헤더가 `cont-yn: Y`면 다음 페이지 키를 함께 돌려준다
    pub async fn request_page(
        &self,
        api_id: &str,
        path: &str,
        body: &Value,
        next: Option<&str>,
    ) -> Result<(Value, Option<String>)> {
        for attempt in 0..2 {
            let t = self.get().await?;
            let mut req = self
                .http
                .post(format!("{}{path}", self.base))
                .header("Content-Type", "application/json;charset=UTF-8")
                .header("authorization", format!("Bearer {}", t.token))
                .header("api-id", api_id);
            if let Some(k) = next {
                req = req.header("cont-yn", "Y").header("next-key", k);
            }
            self.pacer.wait().await;
            let sent = req.json(body).send().await;
            self.pacer.done();
            let resp = sent.with_context(|| format!("키움 {api_id} 요청 실패"))?;
            let status = resp.status();
            let header =
                |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::trim).map(String::from);
            let more = header("cont-yn").is_some_and(|v| v.eq_ignore_ascii_case("Y"));
            let next_key = header("next-key").filter(|k| more && !k.is_empty());
            let text = redact(&read_body(resp).await, &[&self.cfg.app_key, &self.cfg.secret_key, &t.token]);
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let rc = return_code(&v);
            if token_invalid(&v) && attempt == 0 {
                self.invalidate(&t.token).await;
                continue;
            }
            // 5xx는 처리 도중 오류일 수 있어 '거절'로 보지 않는다
            if rc != 0 && !status.is_server_error() {
                return Err(Rejected { api_id: api_id.into(), code: rc, msg: return_msg(&v).into() }.into());
            }
            if !status.is_success() {
                let (provider, status, path) = (Provider::Kiwoom, status.as_u16(), api_id.to_string());
                return Err(ApiError { provider, status, path, body: text, retry_after: None }.into());
            }
            if v.is_null() {
                bail!("키움 {api_id} 실패: {status} {text}");
            }
            return Ok((v, next_key));
        }
        bail!("키움 {api_id} 실패: 토큰 재발급 후에도 무효")
    }

    /// 지금 토큰을 폐기한다 (프로그램 종료 때 등)
    pub async fn revoke(&self) -> Result<()> {
        let Some(t) = self.cur.lock().await.take() else { return Ok(()) };
        let resp = self
            .http
            .post(format!("{}/oauth2/revoke", self.base))
            .header("Content-Type", "application/json;charset=UTF-8")
            .json(&json!({"appkey": self.cfg.app_key, "secretkey": self.cfg.secret_key, "token": t.token}))
            .send()
            .await
            .context("키움 토큰 폐기 요청 실패")?;
        let status = resp.status();
        let body = redact(&read_body(resp).await, &[&self.cfg.app_key, &self.cfg.secret_key, &t.token]);
        if !status.is_success() {
            bail!("키움 토큰 폐기 실패: {status} {body}");
        }
        let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        match return_code(&v) {
            0 => Ok(()),
            rc => bail!("키움 토큰 폐기 실패 ({rc}): {}", return_msg(&v)),
        }
    }
}

fn fresh(t: &Token, now: u64) -> bool {
    t.expires_at > now + TOKEN_REFRESH_MARGIN.as_secs()
}

/// 이 토큰을 미리 갱신할 시각까지 남은 시간
fn until_refresh(t: &Token, now: u64) -> Duration {
    Duration::from_secs(t.expires_at.saturating_sub(now + TOKEN_REFRESH_MARGIN.as_secs()))
}

// ───────────────────────── 실시간 ─────────────────────────

/// 실시간 데이터 한 건 (`REAL` 메시지의 `data[]` 한 줄)
#[derive(Debug, Clone, PartialEq)]
pub struct RealData {
    /// 실시간 항목 (`0J` 업종지수, `0B` 주식체결 등)
    pub kind: String,
    /// 항목 이름 (`업종지수` 등)
    pub name: String,
    /// 종목·업종 코드
    pub item: String,
    /// FID → 값 (`"10"`: 현재가 등, 부호 포함 문자열 그대로)
    pub values: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub enum Event {
    /// 로그인과 재등록까지 끝남 (재접속 때마다 옴)
    Connected,
    /// 연결이 끊김. 알아서 다시 접속한다
    Disconnected(String),
    /// 서버가 거절한 요청 등 알려둘 일 (연결은 유지)
    Notice(String),
    Real(RealData),
    /// 같은 키로 다른 곳(다른 프로그램)이 접속해서 서버가 이 연결을 닫음.
    /// 서로 밀어내지 않도록 다시 접속하지 않는다. [`Realtime::reconnect`]로 다시 접속
    Replaced(String),
}

enum Cmd {
    Reconnect,
    Register { grp: String, items: Vec<String>, types: Vec<String> },
    Remove { grp: String, items: Vec<String>, types: Vec<String> },
    Shutdown,
}

/// 등록 상태: 그룹 → 실시간 항목 → 종목들. 재접속 때 이걸 다시 보낸다
type Subs = BTreeMap<String, BTreeMap<String, BTreeSet<String>>>;

fn subs_add(subs: &mut Subs, grp: &str, items: &[String], types: &[String]) {
    let g = subs.entry(grp.to_string()).or_default();
    for t in types {
        g.entry(t.clone()).or_default().extend(items.iter().cloned());
    }
}

fn subs_remove(subs: &mut Subs, grp: &str, items: &[String], types: &[String]) {
    let Some(g) = subs.get_mut(grp) else { return };
    for t in types {
        if let Some(set) = g.get_mut(t) {
            for i in items {
                set.remove(i);
            }
        }
    }
    g.retain(|_, set| !set.is_empty());
    if g.is_empty() {
        subs.remove(grp);
    }
}

/// 미국주식 실시간 등록 종목 (`{"jmcode":"NVDA","stex_tp":"ND"}`). [`Realtime::register`]에 문자열로 넘긴다.
/// 거래소: `ND` 나스닥, `NY` 뉴욕, `NA` 아멕스
pub fn us_item(stex_tp: &str, code: &str) -> String {
    json!({"jmcode": code, "stex_tp": stex_tp}).to_string()
}

/// 등록 종목 문자열 → REG 메시지의 item 값. JSON 객체 문자열([`us_item`])은 객체로 보낸다
fn item_value(s: &str) -> Value {
    if s.starts_with('{') {
        if let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(s) {
            return v;
        }
    }
    Value::String(s.to_string())
}

/// REG/REMOVE 메시지들 (종목이 많으면 나눠서)
fn requests(trnm: &str, grp: &str, items: &[String], types: &[String]) -> Vec<String> {
    items
        .chunks(ITEMS_PER_REQUEST)
        .map(|chunk| {
            let chunk: Vec<Value> = chunk.iter().map(|s| item_value(s)).collect();
            let mut m = json!({"trnm": trnm, "grp_no": grp, "data": [{"item": chunk, "type": types}]});
            if trnm == "REG" {
                m["refresh"] = json!("1"); // 기존 등록 유지
            }
            m.to_string()
        })
        .collect()
}

/// 지금 등록 상태 전체를 다시 등록하는 메시지들
fn reregister_requests(subs: &Subs) -> Vec<String> {
    let mut out = Vec::new();
    for (grp, by_type) in subs {
        for (t, items) in by_type {
            let items: Vec<String> = items.iter().cloned().collect();
            out.extend(requests("REG", grp, &items, std::slice::from_ref(t)));
        }
    }
    out
}

fn parse_real(v: &Value) -> Vec<RealData> {
    let Some(rows) = v["data"].as_array() else { return Vec::new() };
    rows.iter()
        .map(|r| RealData {
            kind: r["type"].as_str().unwrap_or("").to_string(),
            name: r["name"].as_str().unwrap_or("").to_string(),
            // 미국주식은 객체로 올 수도 있다 ({"jmcode": ..})
            item: match &r["item"] {
                Value::String(s) => s.clone(),
                Value::Object(o) => o.get("jmcode").and_then(Value::as_str).unwrap_or("").to_string(),
                _ => String::new(),
            },
            values: r["values"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())))
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect()
}

/// 실시간 클라이언트 핸들. 등록·해제는 연결이 끊긴 사이에도 받아 두었다가 다시 접속하면 반영된다.
/// 핸들을 모두 버리면 백그라운드 작업도 끝난다.
#[derive(Clone)]
pub struct Realtime {
    cmd: mpsc::UnboundedSender<Cmd>,
}

impl Realtime {
    /// 백그라운드 작업을 띄우고 이벤트 수신기를 돌려준다
    pub fn spawn(tokens: TokenManager, url: &str) -> (Self, mpsc::UnboundedReceiver<Event>) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        tokio::spawn(run(tokens, url.to_string(), cmd_rx, ev_tx));
        (Self { cmd: cmd_tx }, ev_rx)
    }

    /// 실시간 등록. `grp`는 그룹 번호(4자 이내), `types`는 `0J`·`0B` 같은 실시간 항목
    /// [`Event::Replaced`]로 멈춘 뒤 다시 접속 (연결 중이면 끊고 다시)
    pub fn reconnect(&self) {
        let _ = self.cmd.send(Cmd::Reconnect);
    }

    pub fn register<S: AsRef<str>, T: AsRef<str>>(&self, grp: &str, items: &[S], types: &[T]) {
        let _ = self.cmd.send(Cmd::Register { grp: grp.to_string(), items: owned(items), types: owned(types) });
    }

    pub fn remove<S: AsRef<str>, T: AsRef<str>>(&self, grp: &str, items: &[S], types: &[T]) {
        let _ = self.cmd.send(Cmd::Remove { grp: grp.to_string(), items: owned(items), types: owned(types) });
    }

    /// 연결을 닫고 작업을 끝낸다 (토큰 폐기는 [`TokenManager::revoke`])
    pub fn shutdown(&self) {
        let _ = self.cmd.send(Cmd::Shutdown);
    }
}

fn owned<S: AsRef<str>>(v: &[S]) -> Vec<String> {
    v.iter().map(|s| s.as_ref().trim().to_string()).filter(|s| !s.is_empty()).collect()
}

enum End {
    Shutdown,
    Dropped(String),
    /// 다른 접속에 밀려남 (서버 `SYSTEM` 알림이나 close 사유 "Bye")
    Replaced(String),
}

/// 서버가 닫은 이유가 "다른 접속에 밀려남"인가: 직전에 `SYSTEM` 알림이 왔거나 close 사유가 "Bye"
fn replaced_reason(close_reason: &str, system: Option<&str>) -> Option<String> {
    match system {
        Some(m) => Some(m.to_string()),
        None if close_reason.trim().eq_ignore_ascii_case("bye") => {
            Some("서버가 연결을 닫음(Bye): 같은 키로 다른 프로그램이 접속한 것으로 보임".into())
        }
        None => None,
    }
}

async fn run(
    tokens: TokenManager,
    url: String,
    mut cmd_rx: mpsc::UnboundedReceiver<Cmd>,
    ev: mpsc::UnboundedSender<Event>,
) {
    let mut subs = Subs::new();
    let mut backoff = BACKOFF_MIN;
    loop {
        let started = Instant::now();
        let reason = match session(&tokens, &url, &mut subs, &mut cmd_rx, &ev).await {
            Ok(End::Shutdown) => return,
            Ok(End::Dropped(r)) => r,
            Ok(End::Replaced(r)) => {
                // 다시 접속하면 상대를 밀어내고, 상대도 다시 밀어내 서로 끊기를 반복한다. 요청이 올 때까지 쉰다
                if ev.send(Event::Replaced(r)).is_err() {
                    return;
                }
                loop {
                    match cmd_rx.recv().await {
                        None | Some(Cmd::Shutdown) => return,
                        Some(Cmd::Reconnect) => break,
                        Some(Cmd::Register { grp, items, types }) => subs_add(&mut subs, &grp, &items, &types),
                        Some(Cmd::Remove { grp, items, types }) => subs_remove(&mut subs, &grp, &items, &types),
                    }
                }
                backoff = BACKOFF_MIN;
                continue;
            }
            Err(e) => format!("{e:#}"),
        };
        if ev.send(Event::Disconnected(reason)).is_err() {
            return; // 받는 쪽이 없음
        }
        if started.elapsed() >= STABLE_AFTER {
            backoff = BACKOFF_MIN;
        }
        // 기다리는 동안 들어온 등록·해제는 상태에만 반영 (다음 접속 때 한꺼번에 보냄)
        let wake = Instant::now() + backoff;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(wake) => break,
                c = cmd_rx.recv() => match c {
                    None | Some(Cmd::Shutdown) => return,
                    Some(Cmd::Reconnect) => break,
                    Some(Cmd::Register { grp, items, types }) => subs_add(&mut subs, &grp, &items, &types),
                    Some(Cmd::Remove { grp, items, types }) => subs_remove(&mut subs, &grp, &items, &types),
                },
            }
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

async fn session(
    tokens: &TokenManager,
    url: &str,
    subs: &mut Subs,
    cmd_rx: &mut mpsc::UnboundedReceiver<Cmd>,
    ev: &mpsc::UnboundedSender<Event>,
) -> Result<End> {
    let token = tokens.get().await?;
    let (mut ws, _) = timeout(CONNECT_TIMEOUT, connect_async(url))
        .await
        .map_err(|_| anyhow!("웹소켓 접속 시간 초과"))?
        .context("웹소켓 접속 실패")?;

    // 로그인
    ws.send(Message::Text(json!({"trnm": "LOGIN", "token": token.token}).to_string().into())).await?;
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    loop {
        let msg = timeout(deadline.saturating_duration_since(Instant::now()), ws.next())
            .await
            .map_err(|_| anyhow!("로그인 응답 시간 초과"))?;
        let txt = match msg {
            Some(Ok(Message::Text(t))) => t,
            Some(Ok(Message::Close(f))) => bail!("로그인 중 연결 닫힘: {f:?}"),
            Some(Ok(_)) => continue,
            Some(Err(e)) => return Err(e).context("로그인 중 수신 오류"),
            None => bail!("로그인 중 연결 끊김"),
        };
        let v: Value = serde_json::from_str(txt.as_str()).unwrap_or(Value::Null);
        match v["trnm"].as_str().unwrap_or("") {
            "PING" => ws.send(Message::Text(txt)).await?,
            "LOGIN" => {
                let rc = return_code(&v);
                if rc == 0 {
                    break;
                }
                if token_invalid(&v) {
                    tokens.invalidate(&token.token).await;
                }
                bail!("로그인 실패 ({rc}): {}", return_msg(&v));
            }
            _ => {}
        }
    }

    // 끊기기 전 등록을 모두 복구
    for m in reregister_requests(subs) {
        ws.send(Message::Text(m.into())).await?;
    }
    let _ = ev.send(Event::Connected);

    // 토큰 미리 갱신 (갱신은 따로 돌려 수신이 멈추지 않게)
    let mut refresh_at = Instant::now() + until_refresh(&token, unix_now());
    let mut refreshing: Option<tokio::task::JoinHandle<Result<Token>>> = None;
    // 서버 SYSTEM 알림 (보통 연결을 닫기 직전에 옴)
    let mut system: Option<String> = None;

    loop {
        tokio::select! {
            msg = timeout(IDLE_TIMEOUT, ws.next()) => {
                let txt = match msg {
                    Err(_) => return Ok(End::Dropped(format!("{}초 동안 수신 없음", IDLE_TIMEOUT.as_secs()))),
                    Ok(None) => return Ok(End::Dropped("연결 끊김".into())),
                    Ok(Some(Err(e))) => return Ok(End::Dropped(format!("수신 오류: {e}"))),
                    Ok(Some(Ok(Message::Close(f)))) => {
                        let why = f.as_ref().map(|f| f.reason.to_string()).unwrap_or_default();
                        return Ok(match replaced_reason(&why, system.as_deref()) {
                            Some(r) => End::Replaced(r),
                            None => End::Dropped(format!("서버가 연결을 닫음: {f:?}")),
                        });
                    }
                    Ok(Some(Ok(Message::Text(t)))) => t,
                    Ok(Some(Ok(_))) => continue, // 프로토콜 Ping/Pong은 tungstenite가 처리
                };
                let v: Value = match serde_json::from_str(txt.as_str()) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                match v["trnm"].as_str().unwrap_or("") {
                    "REAL" => {
                        for r in parse_real(&v) {
                            if ev.send(Event::Real(r)).is_err() {
                                let _ = ws.close(None).await;
                                return Ok(End::Shutdown);
                            }
                        }
                    }
                    "PING" => ws.send(Message::Text(txt)).await.context("PING 응답 실패")?,
                    "SYSTEM" => {
                        let code = v["code"].as_str().unwrap_or("");
                        let msg = v["message"].as_str().map(str::trim).filter(|m| !m.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| return_msg(&v).to_string());
                        let m = if code.is_empty() { msg } else { format!("[{code}] {msg}") };
                        let _ = ev.send(Event::Notice(format!("서버 알림: {m}")));
                        system = Some(m);
                    }
                    trnm => {
                        let rc = return_code(&v);
                        if token_invalid(&v) {
                            tokens.invalidate(&token.token).await;
                            return Ok(End::Dropped(format!("토큰 무효 ({trnm}): {}", return_msg(&v))));
                        }
                        if rc != 0 {
                            let _ = ev.send(Event::Notice(format!("{trnm} 실패 ({rc}): {}", return_msg(&v))));
                        }
                    }
                }
            }
            c = cmd_rx.recv() => match c {
                None | Some(Cmd::Shutdown) => {
                    let _ = ws.close(None).await;
                    return Ok(End::Shutdown);
                }
                Some(Cmd::Reconnect) => {
                    let _ = ws.close(None).await;
                    return Ok(End::Dropped("다시 접속 요청".into()));
                }
                Some(Cmd::Register { grp, items, types }) => {
                    subs_add(subs, &grp, &items, &types);
                    for m in requests("REG", &grp, &items, &types) {
                        ws.send(Message::Text(m.into())).await?;
                    }
                }
                Some(Cmd::Remove { grp, items, types }) => {
                    subs_remove(subs, &grp, &items, &types);
                    for m in requests("REMOVE", &grp, &items, &types) {
                        ws.send(Message::Text(m.into())).await?;
                    }
                }
            },
            _ = tokio::time::sleep_until(refresh_at), if refreshing.is_none() => {
                let t = tokens.clone();
                refreshing = Some(tokio::spawn(async move { t.get().await }));
            }
            r = async { refreshing.as_mut().unwrap().await }, if refreshing.is_some() => {
                refreshing = None;
                refresh_at = match r {
                    // 연결은 그대로 두고, 다음 재접속부터 새 토큰을 쓴다
                    Ok(Ok(t)) => Instant::now() + until_refresh(&t, unix_now()).max(Duration::from_secs(30)),
                    Ok(Err(e)) => {
                        let _ = ev.send(Event::Notice(format!("토큰 갱신 실패, 30초 뒤 다시: {e:#}")));
                        Instant::now() + Duration::from_secs(30)
                    }
                    Err(e) => {
                        let _ = ev.send(Event::Notice(format!("토큰 갱신 작업 실패: {e}")));
                        Instant::now() + Duration::from_secs(30)
                    }
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_server_error_gets_hint() {
        let v = json!({"return_code": 2, "return_msg": "입력 값 오류입니다[8030:투자구분(실전/모의)이 달라서 Appkey를 사용할수가 없습니다]"});
        let e = format!("{:#}", parse_token_response(&v, 0).unwrap_err());
        assert!(is_wrong_server(&e) && e.contains("KIWOOM_MOCK=1"), "{e}");
    }

    #[test]
    fn invalid_token_is_found_in_code_or_message() {
        let v = |rc: i64, m: &str| json!({"return_code": rc, "return_msg": m});
        assert!(token_invalid(&v(8005, "")));
        assert!(token_invalid(&v(3, "인증에 실패했습니다[8005:Token이 유효하지 않습니다]")));
        assert!(token_invalid(&v(3, "인증에 실패했습니다. [CODE=8005, MESSAGE=Token이 유효하지 않습니다]")));
        assert!(!token_invalid(&v(3, "인증에 실패했습니다[8030:투자구분이 달라서]")));
        assert!(!token_invalid(&v(20, "[2000](주문번호 8005: 증거금 부족)")));
        assert!(!token_invalid(&v(0, "[8005:]")));
    }

    #[test]
    fn real_config_never_uses_mock_server() {
        let cfg = |vars: &[(&str, &str)]| {
            Config::real_from(|n| vars.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string()))
        };
        let base = [("KIWOOM_APP_KEY", "a"), ("KIWOOM_SECRET_KEY", "s"), ("KIWOOM_MOCK", "1")];
        let c = cfg(&base).unwrap();
        assert_eq!((c.app_key.as_str(), c.rest_base(), c.detect_server), ("a", REST_BASE, false));
        // 실전 키가 따로 있으면 그쪽 먼저
        let both = [&base[..], &[("KIWOOM_REAL_APP_KEY", " ra "), ("KIWOOM_REAL_SECRET_KEY", "rs")]].concat();
        let c = cfg(&both).unwrap();
        assert_eq!((c.app_key.as_str(), c.secret_key.as_str()), ("ra", "rs"));
        // 한쪽만 있으면 모의 키와 섞지 않고 오류
        let half = [&base[..], &[("KIWOOM_REAL_APP_KEY", "ra")]].concat();
        assert!(cfg(&half).unwrap_err().to_string().contains("KIWOOM_REAL_SECRET_KEY"));
        assert!(cfg(&[]).is_err());
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_804), (2026, 12, 17));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }

    #[test]
    fn expires_dt_is_kst() {
        // 2024-11-07 08:37:13 KST = 2024-11-06 23:37:13 UTC
        assert_eq!(parse_expires_dt("20241107083713"), Some(1_730_936_233));
        assert_eq!(parse_expires_dt("19700101090000"), Some(0));
        assert_eq!(parse_expires_dt("2024110708371"), None);
        assert_eq!(parse_expires_dt("2024131708371x"), None);
        assert_eq!(parse_expires_dt("20241307083713"), None);
    }

    #[test]
    fn token_response() {
        let v = json!({"expires_dt": "20241107083713", "token_type": "bearer", "token": "abc", "return_code": 0, "return_msg": "정상"});
        assert_eq!(parse_token_response(&v, 0).unwrap(), Token { token: "abc".into(), expires_at: 1_730_936_233 });
        let bad = json!({"return_code": 3, "return_msg": "앱키 오류"});
        assert!(parse_token_response(&bad, 0).unwrap_err().to_string().contains("앱키 오류"));
        // 만료시각이 없으면 6시간으로
        let no_exp = json!({"token": "x", "return_code": "0"});
        assert_eq!(parse_token_response(&no_exp, 100).unwrap().expires_at, 100 + 6 * 3600);
    }

    #[test]
    fn refresh_timing() {
        let t = Token { token: "x".into(), expires_at: 10_000 };
        let m = TOKEN_REFRESH_MARGIN.as_secs();
        assert!(fresh(&t, 10_000 - m - 1));
        assert!(!fresh(&t, 10_000 - m));
        assert_eq!(until_refresh(&t, 10_000 - m - 5), Duration::from_secs(5));
        assert_eq!(until_refresh(&t, 20_000), Duration::ZERO);
    }

    #[tokio::test]
    async fn invalidate_only_drops_the_matching_token() {
        let m =
            TokenManager::new(Config { app_key: "k".into(), secret_key: "s".into(), mock: true, detect_server: false });
        *m.cur.lock().await = Some(Token { token: "new".into(), expires_at: unix_now() + 3600 });
        m.invalidate("old").await;
        assert_eq!(m.get().await.unwrap().token, "new", "다른 작업이 받은 새 토큰은 유지, 네트워크 안 탐");
        m.invalidate("new").await;
        assert!(m.current().await.is_none());
    }

    #[test]
    fn subscriptions_survive_reconnect() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let mut subs = Subs::new();
        subs_add(&mut subs, "1", &s(&["001", "101"]), &s(&["0J"]));
        subs_add(&mut subs, "2", &s(&["005930"]), &s(&["0B", "0D"]));
        subs_remove(&mut subs, "2", &s(&["005930"]), &s(&["0D"]));
        let msgs: Vec<Value> = reregister_requests(&subs).iter().map(|m| serde_json::from_str(m).unwrap()).collect();
        assert_eq!(
            msgs,
            vec![
                json!({"trnm": "REG", "grp_no": "1", "refresh": "1", "data": [{"item": ["001", "101"], "type": ["0J"]}]}),
                json!({"trnm": "REG", "grp_no": "2", "refresh": "1", "data": [{"item": ["005930"], "type": ["0B"]}]}),
            ]
        );
        subs_remove(&mut subs, "2", &s(&["005930"]), &s(&["0B"]));
        assert!(!subs.contains_key("2"));
    }

    #[test]
    fn large_registrations_are_split() {
        let items: Vec<String> = (0..250).map(|i| format!("{i:06}")).collect();
        let msgs = requests("REG", "1", &items, &["0B".to_string()]);
        assert_eq!(msgs.len(), 3);
        let rm = requests("REMOVE", "1", &items[..1], &["0B".to_string()]);
        let us: Value =
            serde_json::from_str(&requests("REG", "2", &[us_item("ND", "NVDA")], &["FT".to_string()])[0]).unwrap();
        assert_eq!(us["data"][0]["item"], json!([{"jmcode": "NVDA", "stex_tp": "ND"}]));
        assert!(!rm[0].contains("refresh"));
    }

    #[test]
    fn real_messages() {
        let v = json!({"trnm": "REAL", "data": [
            {"type": "0J", "name": "업종지수", "item": "001", "values": {"10": "-2450.12", "11": "-12.30", "20": "101500"}}
        ]});
        let r = parse_real(&v);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].kind.as_str(), r[0].item.as_str()), ("0J", "001"));
        assert_eq!(r[0].values["10"], "-2450.12");
        assert!(parse_real(&json!({"trnm": "REAL"})).is_empty());
    }

    /// 가짜 키움 서버: 로그인 확인 → PING 에코 확인 → REG 확인 → REAL 전송 → 첫 연결은 끊음.
    /// 재접속 때 같은 등록이 다시 오는지 본다.
    #[tokio::test]
    async fn reconnects_and_reregisters_against_fake_server() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            for round in 0..2 {
                let (sock, _) = listener.accept().await.unwrap();
                let mut ws = accept_async(sock).await.unwrap();
                let login: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(login, json!({"trnm": "LOGIN", "token": "tok"}));
                ws.send(Message::Text(json!({"trnm": "LOGIN", "return_code": 0, "return_msg": ""}).to_string().into()))
                    .await
                    .unwrap();
                let ping = json!({"trnm": "PING", "n": round}).to_string();
                ws.send(Message::Text(ping.clone().into())).await.unwrap();
                // PING 에코와 REG가 온다 (순서는 상관없음)
                for _ in 0..2 {
                    let m = ws.next().await.unwrap().unwrap().to_text().unwrap().to_string();
                    let v: Value = serde_json::from_str(&m).unwrap();
                    if v["trnm"] == "PING" {
                        assert_eq!(m, ping, "PING은 받은 그대로 돌려보낸다");
                    }
                    seen_tx.send(v["trnm"].as_str().unwrap().to_string()).unwrap();
                    if v["trnm"] == "REG" {
                        seen_tx.send(v["data"][0]["item"].to_string()).unwrap();
                    }
                }
                let real = json!({"trnm": "REAL", "data": [{"type": "0J", "name": "업종지수", "item": "001", "values": {"10": format!("{round}")}}]});
                ws.send(Message::Text(real.to_string().into())).await.unwrap();
                if round == 0 {
                    drop(ws); // 강제로 끊음
                } else {
                    let _ = ws.next().await; // 클라이언트가 닫을 때까지
                }
            }
        });

        let m =
            TokenManager::new(Config { app_key: "k".into(), secret_key: "s".into(), mock: true, detect_server: false });
        *m.cur.lock().await = Some(Token { token: "tok".into(), expires_at: unix_now() + 3600 });
        let (rt, mut rx) = Realtime::spawn(m, &url);
        rt.register("1", &["001", "101"], &["0J"]);

        let mut reals = Vec::new();
        let mut connects = 0;
        while reals.len() < 2 {
            match timeout(Duration::from_secs(10), rx.recv()).await.expect("시간 초과").unwrap() {
                Event::Connected => connects += 1,
                Event::Real(r) => reals.push(r.values["10"].clone()),
                Event::Disconnected(_) | Event::Notice(_) | Event::Replaced(_) => {}
            }
        }
        rt.shutdown();
        assert_eq!(reals, ["0", "1"]);
        assert_eq!(connects, 2);
        let mut seen = Vec::new();
        while let Ok(s) = seen_rx.try_recv() {
            seen.push(s);
        }
        assert_eq!(seen.iter().filter(|s| *s == "PING").count(), 2);
        assert_eq!(seen.iter().filter(|s| *s == r#"["001","101"]"#).count(), 2, "재접속 때 다시 등록: {seen:?}");
    }

    /// 서버가 "Bye"로 닫으면(같은 키로 다른 접속) 다시 접속하지 않고 멈췄다가, reconnect()로만 다시 접속
    #[tokio::test]
    async fn stops_when_replaced_until_reconnect() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;
        use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (acc_tx, mut acc_rx) = mpsc::unbounded_channel::<u32>();
        tokio::spawn(async move {
            for round in 0..2u32 {
                let (sock, _) = listener.accept().await.unwrap();
                acc_tx.send(round).unwrap();
                let mut ws = accept_async(sock).await.unwrap();
                let _login = ws.next().await;
                ws.send(Message::Text(json!({"trnm": "LOGIN", "return_code": 0}).to_string().into())).await.unwrap();
                if round == 0 {
                    let sys =
                        json!({"trnm": "SYSTEM", "code": "R10001", "message": "동일한 App key로 접속이 되었습니다"});
                    ws.send(Message::Text(sys.to_string().into())).await.unwrap();
                    let bye = CloseFrame { code: CloseCode::Normal, reason: "Bye".into() };
                    ws.send(Message::Close(Some(bye))).await.unwrap();
                    let _ = ws.next().await;
                } else {
                    let _ = ws.next().await;
                }
            }
        });

        let m =
            TokenManager::new(Config { app_key: "k".into(), secret_key: "s".into(), mock: true, detect_server: false });
        *m.cur.lock().await = Some(Token { token: "tok".into(), expires_at: unix_now() + 3600 });
        let (rt, mut rx) = Realtime::spawn(m, &url);

        assert!(matches!(
            timeout(Duration::from_secs(10), rx.recv()).await.expect("시간 초과").unwrap(),
            Event::Connected
        ));
        assert!(
            matches!(timeout(Duration::from_secs(10), rx.recv()).await.expect("시간 초과").unwrap(), Event::Notice(n) if n.contains("R10001"))
        );
        match timeout(Duration::from_secs(10), rx.recv()).await.expect("시간 초과").unwrap() {
            Event::Replaced(r) => assert!(r.contains("동일한 App key"), "{r}"),
            e => panic!("Replaced가 와야 함: {e:?}"),
        }
        // 멈춘 동안은 다시 접속하지 않는다
        assert!(timeout(Duration::from_millis(1500), rx.recv()).await.is_err());
        assert_eq!(acc_rx.try_recv(), Ok(0));
        assert!(acc_rx.try_recv().is_err());
        rt.reconnect();
        assert!(matches!(
            timeout(Duration::from_secs(10), rx.recv()).await.expect("시간 초과").unwrap(),
            Event::Connected
        ));
        rt.shutdown();
        assert!(replaced_reason("Bye", None).is_some());
        assert!(replaced_reason("", None).is_none());
    }

    /// 서버가 키·토큰을 응답에 그대로 돌려줘도 오류 메시지에는 나오지 않는다
    #[tokio::test]
    async fn errors_never_show_keys_or_tokens() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _ = rustls::crypto::ring::default_provider().install_default();
        let rejected = json!({"return_code": 3, "return_msg": "APPKEY-123 SECRET-456"}).to_string();
        let cases = [
            // 발급이 거절된 응답에는 아직 토큰이 없으므로 키만 돌려준다
            ("400 Bad Request", "APPKEY-123 SECRET-456".to_string()),
            ("200 OK", "APPKEY-123 SECRET-456 TOKEN-789".to_string()), // JSON이 아닌 성공 응답
            ("200 OK", rejected),
        ];
        for (status, body) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let reply =
                format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            tokio::spawn(async move {
                while let Ok((mut s, _)) = listener.accept().await {
                    let _ = s.read(&mut [0u8; 8192]).await;
                    let _ = s.write_all(reply.as_bytes()).await;
                }
            });
            let cfg = Config {
                app_key: "APPKEY-123".into(),
                secret_key: "SECRET-456".into(),
                mock: false,
                detect_server: false,
            };
            let m = TokenManager::with_base(cfg, &base);
            let mut errs = vec![m.get().await.unwrap_err()];
            let tok = Token { token: "TOKEN-789".into(), expires_at: unix_now() + 3600 };
            *m.cur.lock().await = Some(tok);
            errs.push(m.request("ka10001", "/x", &json!({})).await.unwrap_err());
            // 폐기는 해석 못 한 200 응답을 성공으로 볼 수 있어 오류일 때만 확인
            errs.extend(m.revoke().await.err());
            for e in errs {
                let s = format!("{e:#} {e:?}");
                for secret in ["APPKEY-123", "SECRET-456", "TOKEN-789"] {
                    assert!(!s.contains(secret), "{status}: {s}");
                }
            }
        }
    }

    #[test]
    fn config_debug_hides_secrets() {
        let c =
            Config { app_key: "APPKEY123".into(), secret_key: "SECRET456".into(), mock: false, detect_server: false };
        let s = format!("{c:?}");
        assert!(!s.contains("APPKEY123") && !s.contains("SECRET456"));
    }
}

//! 토스증권 Open API 웹소켓 실시간 시세 터미널 뷰어
//!
//! 사용법:
//!   export TOSS_CLIENT_ID=...
//!   export TOSS_CLIENT_SECRET=...
//!   cargo run --release -- 005930 000660 AAPL TSLA NVDA   (국내+해외 혼합 가능)
//!
//! 종목코드를 생략하면 삼성전자(005930)만 구독합니다.

use std::{
    collections::BTreeMap,
    env,
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::{interval, sleep};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http::HeaderValue, Error as WsError, Message},
};

const TOKEN_URL: &str = "https://openapi.tossinvest.com/oauth2/token";
const WS_URL: &str = "wss://openapi-ws.tossinvest.com/ws/v1";
const PING_SECS: u64 = 60; // 서버는 클라이언트로부터 180초간 수신이 없으면 끊음 (권장 60초)
const MAX_SUBS_PER_CONN: usize = 100; // 연결당 구독 100건 (trade + orderbook = 종목당 2건)

// ───────────────────────── 인증 ─────────────────────────

#[derive(Deserialize)]
struct TokenResp {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

struct TokenCache {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    token: Option<(String, Instant)>,
}

impl TokenCache {
    fn new(client_id: String, client_secret: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            client_id,
            client_secret,
            token: None,
        }
    }

    /// 웹소켓 인증은 handshake 때 1회뿐 → 재연결할 때마다 호출. 유효하면 캐시 재사용.
    async fn get(&mut self) -> Result<String> {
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

    fn invalidate(&mut self) {
        self.token = None;
    }
}

// ───────────────────────── 시세 상태 ─────────────────────────

#[derive(Default)]
struct Quote {
    price: String,
    prev: Option<f64>,
    dir: i8, // 1 상승, -1 하락, 0 보합
    volume: String,
    ts: String,
    currency: String,
    ticks: u64,
    asks: Vec<(String, String)>,
    bids: Vec<(String, String)>,
}

fn parse_levels(v: Option<&Value>) -> Vec<(String, String)> {
    v.and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .map(|x| {
                    (
                        x["price"].as_str().unwrap_or("-").to_string(),
                        x["volume"].as_str().unwrap_or("-").to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn apply_message(quotes: &mut BTreeMap<String, Quote>, topic: &str, data: &Value) {
    // topic 예: "trade:kr:005930", "orderbook:kr:005930"
    let mut parts = topic.splitn(3, ':');
    let (Some(kind), Some(_market), Some(code)) = (parts.next(), parts.next(), parts.next()) else {
        return;
    };
    let q = quotes.entry(code.to_string()).or_default();
    match kind {
        "trade" => {
            // 숫자는 전부 문자열(decimal)로 옴
            let price = data["price"].as_str().unwrap_or("").to_string();
            let p = price.parse::<f64>().ok();
            if let (Some(p), Some(prev)) = (p, q.prev) {
                q.dir = if p > prev {
                    1
                } else if p < prev {
                    -1
                } else {
                    0
                };
            }
            q.prev = p.or(q.prev);
            q.price = price;
            q.volume = data["volume"].as_str().unwrap_or("").to_string();
            q.ts = data["timestamp"].as_str().unwrap_or("").to_string();
            q.currency = data["currency"].as_str().unwrap_or("").to_string();
            q.ticks += 1;
        }
        "orderbook" => {
            q.asks = parse_levels(data.get("asks"));
            q.bids = parse_levels(data.get("bids"));
        }
        _ => {} // 모르는 타입은 무시
    }
}

// ───────────────────────── 화면 ─────────────────────────

fn render(quotes: &BTreeMap<String, Quote>, status: &str) {
    const RED: &str = "\x1b[31m"; // 한국식: 상승 빨강
    const BLUE: &str = "\x1b[34m"; // 하락 파랑
    const DIM: &str = "\x1b[2m";
    const RST: &str = "\x1b[0m";

    let mut out = String::from("\x1b[2J\x1b[H");
    out += &format!("토스증권 실시간 시세  {DIM}[{status}]  Ctrl+C 종료{RST}\n\n");
    out += &format!(
        "{:<10}{:>14}{:>10}  {:<30}{:>8}\n",
        "종목", "현재가", "체결량", "체결시각", "틱수"
    );
    out += &"-".repeat(76);
    out += "\n";

    for (code, q) in quotes {
        let color = match q.dir {
            1 => RED,
            -1 => BLUE,
            _ => "",
        };
        let arrow = match q.dir {
            1 => "▲",
            -1 => "▼",
            _ => " ",
        };
        let price = if q.price.is_empty() { "-" } else { &q.price };
        out += &format!(
            "{:<10}{color}{:>12} {arrow}{RST}{:>10}  {:<30}{:>8}\n",
            code, price, q.volume, q.ts, q.ticks
        );
    }

    // 호가 (매도 5호가 → 매수 5호가)
    for (code, q) in quotes {
        if q.asks.is_empty() && q.bids.is_empty() {
            continue;
        }
        out += &format!("\n[{code} 호가]\n");
        for (p, v) in q.asks.iter().take(5).rev() {
            out += &format!("  {BLUE}매도 {:>12} {:>10}{RST}\n", p, v);
        }
        for (p, v) in q.bids.iter().take(5) {
            out += &format!("  {RED}매수 {:>12} {:>10}{RST}\n", p, v);
        }
    }
    print!("{out}");
}

// ───────────────────────── 웹소켓 세션 ─────────────────────────

/// 6자리 숫자면 국내(kr), 그 외는 해외(us). 해외 티커는 대문자로 정규화.
fn is_kr(code: &str) -> bool {
    code.len() == 6 && code.chars().all(|c| c.is_ascii_digit())
}

/// 구독 선언: 보낸 배열 1개가 곧 "현재 구독 전체"(full-replace).
fn declaration(codes: &[String]) -> String {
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

async fn run_session(
    token: &str,
    codes: &mut Vec<String>,
    quotes: &mut BTreeMap<String, Quote>,
) -> Result<()> {
    let mut req = WS_URL.into_client_request()?;
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {token}"))?,
    );

    let (mut ws, _) = connect_async(req).await?; // 401/403/503은 Err(WsError::Http)로 옴
    ws.send(Message::Text(declaration(codes).into())).await?;
    render(quotes, "연결됨");

    let mut ping = interval(Duration::from_secs(PING_SECS));
    ping.tick().await; // 첫 tick은 즉시 완료되므로 소비

    loop {
        tokio::select! {
            _ = ping.tick() => {
                // JSON이 아니라 따옴표 없는 텍스트 PING
                ws.send(Message::Text("PING".into())).await?;
            }
            msg = ws.next() => {
                let Some(msg) = msg else { bail!("서버가 연결을 닫음"); };
                match msg? {
                    Message::Text(txt) => {
                        let Ok(f) = serde_json::from_str::<Value>(&txt) else { continue };
                        match f["type"].as_str().unwrap_or("") {
                            "message" => {
                                let topic = f["topic"].as_str().unwrap_or("");
                                apply_message(quotes, topic, &f["data"]);
                                render(quotes, "실시간 수신 중");
                            }
                            "subscriptions" => {
                                // 거부된 항목은 다음 선언에서도 또 거부되므로 목록에서 제거
                                if let Some(rej) = f["rejected"].as_array() {
                                    for r in rej {
                                        if let Some(target) = r["target"].as_str() {
                                            if let Some(code) = target.rsplit(':').next() {
                                                codes.retain(|c| c != code);
                                                quotes.remove(code);
                                            }
                                        }
                                    }
                                }
                            }
                            "error" => {
                                let code = f["error"]["code"].as_str().unwrap_or("unknown");
                                match code {
                                    "server-shutdown" => bail!("서버 배포로 종료 (server-shutdown)"),
                                    "rate-limit-exceeded" => {
                                        sleep(Duration::from_secs(1)).await;
                                        ws.send(Message::Text(declaration(codes).into())).await?;
                                    }
                                    _ => bail!("서버 에러: {}", f["error"]),
                                }
                            }
                            _ => {} // "pong" 등
                        }
                    }
                    Message::Close(_) => bail!("close 프레임 수신"),
                    _ => {} // 표준 ping/pong은 라이브러리가 처리
                }
            }
        }
    }
}

// ───────────────────────── main ─────────────────────────

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let client_id = env::var("TOSS_CLIENT_ID").context("TOSS_CLIENT_ID 환경변수가 필요합니다")?;
    let client_secret =
        env::var("TOSS_CLIENT_SECRET").context("TOSS_CLIENT_SECRET 환경변수가 필요합니다")?;

    let mut codes: Vec<String> = env::args()
        .skip(1)
        .map(|c| if is_kr(&c) { c } else { c.to_uppercase() })
        .collect();
    if codes.is_empty() {
        codes.push("005930".into());
    }
    if codes.len() * 2 > MAX_SUBS_PER_CONN {
        bail!("연결당 구독 한도 {MAX_SUBS_PER_CONN}건 초과 (종목당 체결+호가 2건)");
    }

    let mut auth = TokenCache::new(client_id, client_secret);
    let mut quotes: BTreeMap<String, Quote> = BTreeMap::new();
    let mut backoff = 1u64;

    let work = async {
        loop {
            let started = Instant::now();
            let result = match auth.get().await {
                Ok(token) => run_session(&token, &mut codes, &mut quotes).await,
                Err(e) => Err(e),
            };
            let Err(e) = result else { continue };

            if let Some(WsError::Http(resp)) = e.downcast_ref::<WsError>() {
                match resp.status().as_u16() {
                    401 => auth.invalidate(), // 토큰 재발급 후 재시도
                    403 => bail!("403: 허용 IP 미등록 (WTS > Open API > 허용 IP 관리 확인)"),
                    _ => {}
                }
            }
            if started.elapsed() > Duration::from_secs(30) {
                backoff = 1; // 한동안 정상 동작했다면 백오프 초기화
            }
            render(&quotes, &format!("끊김: {e:#} — {backoff}초 후 재연결"));
            sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(60);
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };

    tokio::select! {
        r = work => r,
        _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
    }
}

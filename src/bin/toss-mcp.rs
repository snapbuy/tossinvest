//! 토스증권 실시간 시세 MCP 서버 (stdio 전송)
//!
//! Claude 같은 MCP 클라이언트가 이 바이너리를 자식 프로세스로 실행하고,
//! stdin/stdout으로 줄 단위 JSON-RPC 2.0 메시지를 주고받는다.
//! ⚠ stdout은 프로토콜 전용 채널이므로 로그는 반드시 stderr로만 출력할 것.
//!
//! 제공 도구:
//!   get_quotes { codes: ["005930", "AAPL", ...], wait_secs?: 1~30 }
//!     → 웹소켓으로 잠깐 구독해서 종목별 최신 체결/호가를 받아 돌려준다.
//!
//! 자격증명: TOSS_CLIENT_ID / TOSS_CLIENT_SECRET 환경변수, 없으면 ~/.config/toss/credentials
//! (또는 $TOSS_CREDENTIALS_FILE) 파일에서 읽음. Claude 데스크톱 앱처럼 셸 환경을 물려주지 않는
//! 클라이언트에서도 동작하도록.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::{anyhow, bail, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, Mutex},
    time::{timeout_at, Instant},
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http::HeaderValue, Error as WsError, Message},
};
use toss_ticker::{
    declaration, load_credentials, normalize_code, TokenCache, MAX_SUBS_PER_CONN, WS_URL,
};

const SERVER_NAME: &str = "toss-invest";
const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_WAIT_SECS: u64 = 5;
const MAX_WAIT_SECS: u64 = 30;

/// 토큰 캐시는 도구 호출 사이에 공유 (환경변수가 없으면 None → 호출 시 에러 안내)
type SharedAuth = Arc<Mutex<Option<TokenCache>>>;

// ───────────────────────── 도구: get_quotes ─────────────────────────

fn tool_list() -> Value {
    json!({
        "tools": [{
            "name": "get_quotes",
            "title": "토스증권 실시간 시세 조회",
            "description": "토스증권 Open API 웹소켓으로 종목의 최신 체결가(price, volume, timestamp, currency)와 \
                            호가(asks/bids)를 조회합니다. 국내 종목은 6자리 코드(예: 005930 삼성전자), \
                            해외 종목은 티커(예: AAPL)를 사용합니다. 국내·해외 혼합 가능. \
                            장이 닫혀 있으면 체결 데이터가 오지 않아 해당 필드가 비어 있을 수 있습니다.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "codes": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": MAX_SUBS_PER_CONN / 2,
                        "description": "종목코드 목록. 국내 6자리 숫자 또는 해외 티커"
                    },
                    "wait_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_WAIT_SECS,
                        "description": format!("데이터를 기다릴 최대 시간(초). 기본 {DEFAULT_WAIT_SECS}")
                    }
                },
                "required": ["codes"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        }]
    })
}

#[derive(Default)]
struct Snapshot {
    trade: Option<Value>,
    orderbook: Option<Value>,
}

async fn get_quotes(auth: &SharedAuth, args: &Value) -> Result<Value> {
    let mut codes: Vec<String> = args["codes"]
        .as_array()
        .ok_or_else(|| anyhow!("`codes`(문자열 배열)가 필요합니다"))?
        .iter()
        .filter_map(|c| c.as_str())
        .map(normalize_code)
        .filter(|c| !c.is_empty())
        .collect();
    codes.sort();
    codes.dedup();
    if codes.is_empty() {
        bail!("`codes`가 비어 있습니다");
    }
    if codes.len() * 2 > MAX_SUBS_PER_CONN {
        bail!("한 번에 최대 {}종목까지 조회할 수 있습니다", MAX_SUBS_PER_CONN / 2);
    }
    let wait = args["wait_secs"]
        .as_u64()
        .unwrap_or(DEFAULT_WAIT_SECS)
        .clamp(1, MAX_WAIT_SECS);

    // 401이면 토큰을 버리고 한 번만 재시도
    let mut ws = None;
    for attempt in 0..2 {
        let token = {
            let mut guard = auth.lock().await;
            if guard.is_none() {
                // 시작 시 없었더라도 그 사이 파일이 생겼을 수 있으니 매번 재시도
                let (id, secret) = load_credentials()?;
                *guard = Some(TokenCache::new(id, secret));
            }
            guard.as_mut().expect("방금 채움").get().await?
        };
        let mut req = WS_URL.into_client_request()?;
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {token}"))?,
        );
        match connect_async(req).await {
            Ok((s, _)) => {
                ws = Some(s);
                break;
            }
            Err(WsError::Http(resp)) => match resp.status().as_u16() {
                401 if attempt == 0 => {
                    if let Some(c) = auth.lock().await.as_mut() {
                        c.invalidate();
                    }
                }
                403 => bail!("403: 허용 IP 미등록 (WTS > Open API > 허용 IP 관리 확인)"),
                s => bail!("웹소켓 연결 실패: HTTP {s}"),
            },
            Err(e) => bail!("웹소켓 연결 실패: {e}"),
        }
    }
    let mut ws = ws.ok_or_else(|| anyhow!("인증 실패 (401)"))?;
    ws.send(Message::Text(declaration(&codes).into())).await?;

    let mut snaps: BTreeMap<String, Snapshot> =
        codes.iter().map(|c| (c.clone(), Snapshot::default())).collect();
    let mut rejected: Vec<Value> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(wait);

    // 모든 종목이 체결+호가를 받거나, 거부되거나, 시간이 다 될 때까지 수신
    while snaps.values().any(|s| s.trade.is_none() || s.orderbook.is_none()) {
        let msg = match timeout_at(deadline, ws.next()).await {
            Err(_) => break, // 시간 초과 → 받은 만큼만 반환
            Ok(None) => break,
            Ok(Some(m)) => m?,
        };
        let Message::Text(txt) = msg else { continue };
        let Ok(f) = serde_json::from_str::<Value>(&txt) else { continue };
        match f["type"].as_str().unwrap_or("") {
            "message" => {
                // topic 예: "trade:kr:005930"
                let topic = f["topic"].as_str().unwrap_or("");
                let mut parts = topic.splitn(3, ':');
                let (Some(kind), Some(_), Some(code)) = (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                if let Some(s) = snaps.get_mut(code) {
                    match kind {
                        "trade" => s.trade = Some(f["data"].clone()),
                        "orderbook" => s.orderbook = Some(f["data"].clone()),
                        _ => {}
                    }
                }
            }
            "subscriptions" => {
                if let Some(rej) = f["rejected"].as_array() {
                    for r in rej {
                        if let Some(code) = r["target"].as_str().and_then(|t| t.rsplit(':').next()) {
                            snaps.remove(code);
                        }
                        rejected.push(r.clone());
                    }
                }
            }
            "error" => bail!("서버 에러: {}", f["error"]),
            _ => {} // pong 등
        }
    }
    let _ = ws.close(None).await;

    let mut incomplete = Vec::new();
    let quotes: serde_json::Map<String, Value> = snaps
        .into_iter()
        .map(|(code, s)| {
            if s.trade.is_none() || s.orderbook.is_none() {
                incomplete.push(code.clone());
            }
            (code, json!({ "trade": s.trade, "orderbook": s.orderbook }))
        })
        .collect();

    let mut out = json!({ "quotes": quotes });
    if !rejected.is_empty() {
        out["rejected"] = Value::Array(rejected);
    }
    if !incomplete.is_empty() {
        out["note"] = json!(format!(
            "{wait}초 안에 체결 또는 호가가 오지 않은 종목: {} (장 마감/거래 없음일 수 있음, null로 표시)",
            incomplete.join(", ")
        ));
    }
    Ok(out)
}

// ───────────────────────── JSON-RPC / MCP ─────────────────────────

fn ok(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn err(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message.into() } })
}

async fn handle_request(auth: SharedAuth, id: Value, method: &str, params: Value) -> Value {
    match method {
        "initialize" => {
            let requested = params["protocolVersion"].as_str().unwrap_or("");
            let version = if SUPPORTED_VERSIONS.contains(&requested) {
                requested
            } else {
                SUPPORTED_VERSIONS[0]
            };
            ok(
                &id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "토스증권 실시간 시세 조회 서버. get_quotes 도구로 국내(6자리 코드)·해외(티커) 종목의 체결가와 호가를 조회."
                }),
            )
        }
        "ping" => ok(&id, json!({})),
        "tools/list" => ok(&id, tool_list()),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            if name != "get_quotes" {
                return err(&id, -32602, format!("알 수 없는 도구: {name}"));
            }
            // 도구 실행 실패는 프로토콜 에러가 아니라 isError 결과로 돌려줘야 모델이 읽을 수 있음
            let (text, is_error) = match get_quotes(&auth, &params["arguments"]).await {
                Ok(v) => (serde_json::to_string_pretty(&v).unwrap_or_default(), false),
                Err(e) => (format!("{e:#}"), true),
            };
            ok(
                &id,
                json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }),
            )
        }
        _ => err(&id, -32601, format!("Method not found: {method}")),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let auth: SharedAuth = Arc::new(Mutex::new(match load_credentials() {
        Ok((id, secret)) => Some(TokenCache::new(id, secret)),
        Err(e) => {
            eprintln!("[{SERVER_NAME}] 경고: {e:#} — 도구 호출 시 다시 시도합니다");
            None
        }
    }));

    // stdout 쓰기는 한 태스크로 직렬화 (동시에 끝난 응답이 섞이지 않도록)
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(v) = rx.recv().await {
            let mut line = v.to_string();
            line.push('\n');
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });

    eprintln!("[{SERVER_NAME}] stdio MCP 서버 시작");
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send(err(&Value::Null, -32700, format!("Parse error: {e}")));
                continue;
            }
        };
        let Some(method) = msg["method"].as_str().map(str::to_owned) else {
            continue; // 클라이언트가 보낸 응답 — 이 서버는 요청을 보내지 않으므로 무시
        };
        let Some(id) = msg.get("id").cloned() else {
            continue; // 알림(notifications/initialized, notifications/cancelled 등) — 응답 없음
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let (auth, tx) = (auth.clone(), tx.clone());
        // 도구 호출은 수 초 걸리므로 요청마다 별도 태스크로 처리
        tokio::spawn(async move {
            let resp = handle_request(auth, id, &method, params).await;
            let _ = tx.send(resp);
        });
    }

    // stdin이 닫히면(클라이언트 종료) 남은 응답을 내보내고 종료
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(MAX_WAIT_SECS + 5), writer).await;
    Ok(())
}

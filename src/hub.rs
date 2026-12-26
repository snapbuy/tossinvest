//! 웹소켓 공유 허브: 여러 toss 프로그램이 토스 웹소켓 연결 하나를 같이 쓴다.
//!
//! 토스 Open API 웹소켓은 **계정당 동시 연결 2개**까지이고, 3번째 연결이 들어오면 가장 오래된 연결을
//! 끊는다. 시세·watch·chart·sml을 같이 띄우면 서로를 밀어내며 끊김과 재연결을 반복한다.
//!
//! 그래서 처음 연결하는 프로그램이 허브가 된다. 허브는 `127.0.0.1`의 임의 포트에서 로컬 웹소켓을 열고,
//! 토스 연결 하나만 유지한다. 다른 프로그램(그리고 허브 프로그램 자신)은 로컬 허브에 붙는다.
//! 클라이언트는 토스 서버와 똑같이 말하면 된다: 구독 선언 배열을 보내고, `PING`을 보내고,
//! `{"type":"message","topic":...}` 프레임을 받는다. 허브는 모든 클라이언트의 구독을 합쳐 토스에 선언하고,
//! 받은 체결·호가를 구독한 클라이언트에게만 나눠 준다.
//!
//! - 허브 선출: `ws.lock`에 대한 flock. 허브 프로그램이 끝나면 잠금이 풀리고, 남은 프로그램 중 하나가
//!   재연결하면서 새 허브가 된다.
//! - 로컬 인증: 허브가 만든 임의 비밀값을 `ws_hub.json`(0600)에 적고, 클라이언트는 그 값을
//!   `Authorization: Bearer`로 보낸다. 같은 사용자만 읽을 수 있다.
//! - 끄기: `TOSS_WS_HUB=off`면 이전처럼 각자 토스에 직접 연결한다.
//! - 토스 연결 상태 알림: 클라이언트의 `PING`에는 허브가 바로 답하므로, 토스 연결이 끊긴 것을 클라이언트가
//!   알 수 없다. 그래서 끊기면 `{"type":"hub","upstream":"down"}`, 다시 붙으면 `"up"`을 보낸다
//!   (모르는 타입은 무시하므로 이전 클라이언트와도 호환).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::{sleep_until, Instant},
};
use tokio_tungstenite::{
    accept_hdr_async, connect_async,
    tungstenite::{
        client::IntoClientRequest,
        handshake::server::{ErrorResponse, Request, Response},
        http::{HeaderValue, StatusCode},
        Error as WsError, Message,
    },
    MaybeTlsStream, WebSocketStream,
};

use crate::{ws_error_is_auth, ws_error_is_benign, ApiError, TokenCache, TokenStore, MAX_SUBS_PER_CONN, WS_URL};

/// 토스 웹소켓 또는 로컬 허브 연결 (둘 다 같은 타입)
pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = crate::live::PING_EVERY;
/// 토스 연결에서 이 시간 동안 아무것도 받지 못하면 죽은 연결로 보고 다시 연결
const STALL_AFTER: Duration = crate::live::STALL_AFTER;
/// 선언은 초당 5번까지 → 여러 클라이언트의 변경을 모아 250ms에 한 번
const DECLARE_GAP: Duration = Duration::from_millis(250);
const MAX_BACKOFF_SECS: u64 = 30;
/// 클라이언트마다 보내지 못하고 쌓아 둘 수 있는 프레임 수. 넘치면(멈춘 클라이언트) 그 클라이언트를 끊는다 —
/// 한 클라이언트 때문에 허브 메모리가 끝없이 늘지 않게. 끊긴 클라이언트는 다시 연결해 구독을 선언한다
const CLIENT_QUEUE: usize = 4096;

#[derive(Clone, PartialEq)]
struct HubInfo {
    port: u16,
    secret: String,
}

impl std::fmt::Debug for HubInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubInfo").field("port", &self.port).field("secret", &"***").finish()
    }
}

/// 허브 파일이 놓일 곳 (토큰 공유 디렉터리와 같음). 허브를 끄면 None
fn hub_dir() -> Option<PathBuf> {
    if std::env::var("TOSS_WS_HUB").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v == "0") {
        return None;
    }
    TokenStore::from_env().map(|s| s.dir().to_path_buf())
}

fn read_info(dir: &Path) -> Option<HubInfo> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("ws_hub.json")).ok()?).ok()?;
    Some(HubInfo { port: u16::try_from(v["port"].as_u64()?).ok()?, secret: v["secret"].as_str()?.to_string() })
}

/// 프로세스마다 다른 임의 비밀값 (RandomState는 프로세스별 임의 키로 시드됨)
fn random_secret() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for i in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        h.write_u32(std::process::id());
        out += &format!("{:016x}", h.finish());
    }
    out
}

/// 토스 웹소켓에 직접 연결 (handshake만). 401이면 토큰을 버리고 [`ApiError`] 401을 돌려준다.
pub async fn connect_direct(auth: &mut TokenCache) -> Result<Ws> {
    connect_url(WS_URL, auth).await
}

pub(crate) async fn connect_url(url: &str, auth: &mut TokenCache) -> Result<Ws> {
    let token = auth.get().await?;
    let mut req = url.into_client_request()?;
    req.headers_mut().insert("Authorization", HeaderValue::from_str(&format!("Bearer {token}"))?);
    let conn = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(req))
        .await
        .map_err(|_| anyhow!("웹소켓 연결 시간 초과 ({}초)", CONNECT_TIMEOUT.as_secs()))?;
    match conn {
        Ok((ws, _)) => Ok(ws),
        Err(WsError::Http(r)) => {
            let status = r.status().as_u16();
            if status == 401 {
                auth.invalidate();
            }
            Err(ApiError::toss(status, "웹소켓", "").into())
        }
        Err(e) => Err(anyhow!("웹소켓 연결 실패: {e}")),
    }
}

async fn connect_local(info: &HubInfo) -> Result<Ws> {
    let mut req = format!("ws://127.0.0.1:{}/", info.port).into_client_request()?;
    req.headers_mut().insert("Authorization", HeaderValue::from_str(&format!("Bearer {}", info.secret))?);
    let (ws, _) = tokio::time::timeout(Duration::from_secs(3), connect_async(req))
        .await
        .map_err(|_| anyhow!("로컬 허브 연결 시간 초과"))??;
    Ok(ws)
}

/// 토스 웹소켓 연결. 가능하면 로컬 허브를 거쳐 계정당 연결 수(2개)를 아낀다.
/// 허브가 없으면 이 프로세스가 허브가 되고, 허브를 쓸 수 없으면 토스에 직접 연결한다.
pub async fn connect(auth: &mut TokenCache) -> Result<Ws> {
    let Some(dir) = hub_dir() else { return connect_direct(auth).await };
    for _ in 0..3 {
        let path = dir.clone();
        if let Some(info) = blocking(move || Ok(read_info(&path))).await? {
            if let Ok(ws) = connect_local(&info).await {
                return Ok(ws);
            }
        }
        match try_become_hub(&dir, auth.fork()).await {
            Ok(Some(info)) => {
                if let Ok(ws) = connect_local(&info).await {
                    return Ok(ws);
                }
            }
            // 다른 프로세스가 허브를 띄우는 중일 수 있음 → 잠깐 뒤 다시
            Ok(None) => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(_) => break,
        }
    }
    connect_direct(auth).await
}

/// 허브 잠금을 얻으면 허브를 띄우고 접속 정보를 돌려준다. 이미 다른 프로세스가 허브면 None
async fn try_become_hub(dir: &Path, auth: TokenCache) -> Result<Option<HubInfo>> {
    let path = dir.to_path_buf();
    let lock = blocking(move || {
        std::fs::create_dir_all(&path)?;
        let lock = std::fs::OpenOptions::new().create(true).append(true).open(path.join("ws.lock"))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(lock)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    })
    .await?;
    let Some(lock) = lock else { return Ok(None) };
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let info = HubInfo { port: listener.local_addr()?.port(), secret: random_secret() };
    let (path, written) = (dir.to_path_buf(), info.clone());
    let read_back = blocking(move || {
        write_info(&path, &written)?;
        read_info(&path).context("허브 정보 파일을 다시 읽지 못함")
    })
    .await?;
    tokio::spawn(async move {
        let _lock = lock; // 프로세스가 끝날 때까지 허브 자리를 잡고 있음
        Hub::new(auth).run(listener, info.secret).await;
    });
    Ok(Some(read_back))
}

/// 파일 작업은 블로킹 스레드에서 한다 (느린 디스크가 다른 요청과 화면 갱신을 막지 않게)
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
}

fn write_info(dir: &Path, info: &HubInfo) -> Result<()> {
    use std::io::Write;
    let tmp = dir.join(format!(".ws_hub.json.{}.tmp", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(json!({ "port": info.port, "secret": info.secret, "pid": std::process::id() }).to_string().as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, dir.join("ws_hub.json"))?;
    Ok(())
}

// ───────────────────────── 구독 합치기 (순수 로직) ─────────────────────────

/// 선언 배열 → 토픽 집합 ("trade:kr:005930"). 형식이 틀리면 None
pub fn parse_declaration(text: &str) -> Option<BTreeSet<String>> {
    let arr: Vec<Value> = serde_json::from_str(text).ok()?;
    let mut topics = BTreeSet::new();
    for item in &arr {
        let Some(kind) = item["type"].as_str() else { continue }; // {"id": ...} 등
        for code in item["codes"].as_array()? {
            topics.insert(format!("{kind}:{}", code.as_str()?));
        }
    }
    Some(topics)
}

/// 토픽 집합 → 토스에 보낼 선언 (type별로 묶음)
pub fn union_declaration(topics: &BTreeSet<String>) -> String {
    let mut by_type: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for t in topics {
        if let Some((kind, code)) = t.rsplit_once(':') {
            by_type.entry(kind).or_default().push(code);
        }
    }
    let mut body = vec![json!({"id": "toss-hub"})];
    body.extend(by_type.into_iter().map(|(kind, codes)| json!({"type": kind, "codes": codes})));
    Value::Array(body).to_string()
}

#[derive(Default)]
struct Subs {
    by_client: HashMap<u64, BTreeSet<String>>,
}

impl Subs {
    fn union(&self) -> BTreeSet<String> {
        self.by_client.values().flatten().cloned().collect()
    }

    /// 클라이언트의 구독을 통째로 바꾼다 (토스와 같은 full-replace). 합쳐서 한도를 넘으면 거절
    fn replace(&mut self, client: u64, topics: BTreeSet<String>) -> Result<bool, ()> {
        let mut next: BTreeSet<String> =
            self.by_client.iter().filter(|(id, _)| **id != client).flat_map(|(_, t)| t.iter().cloned()).collect();
        next.extend(topics.iter().cloned());
        if next.len() > MAX_SUBS_PER_CONN {
            return Err(());
        }
        let before = self.union();
        self.by_client.insert(client, topics);
        Ok(self.union() != before)
    }

    fn remove(&mut self, client: u64) -> bool {
        let before = self.union();
        self.by_client.remove(&client);
        self.union() != before
    }

    fn subscribers<'a>(&'a self, topic: &'a str) -> impl Iterator<Item = u64> + 'a {
        self.by_client.iter().filter(move |(_, t)| t.contains(topic)).map(|(id, _)| *id)
    }
}

// ───────────────────────── 허브 ─────────────────────────

enum Event {
    Joined(u64, mpsc::Sender<Message>),
    Text(u64, String),
    Left(u64),
}

struct Hub {
    upstream_url: String,
    auth: TokenCache,
    subs: Subs,
    clients: HashMap<u64, mpsc::Sender<Message>>,
    upstream: Option<Ws>,
    /// 토스 연결에서 마지막으로 프레임을 받은 시각 (무응답 감지)
    upstream_rx: Instant,
    stall_after: Duration,
    ping_every: Duration,
    /// 클라이언트에게 "down"을 알렸는지 (다시 붙으면 "up")
    announced_down: bool,
    backoff: u64,
    retry_at: Instant,
    declare_due: Option<Instant>,
    last_declare: Instant,
}

impl Hub {
    fn new(auth: TokenCache) -> Self {
        Self {
            upstream_url: WS_URL.to_string(),
            auth,
            subs: Subs::default(),
            clients: HashMap::new(),
            upstream: None,
            upstream_rx: Instant::now(),
            stall_after: STALL_AFTER,
            ping_every: PING_EVERY,
            announced_down: false,
            backoff: 1,
            retry_at: Instant::now(),
            declare_due: None,
            last_declare: Instant::now() - DECLARE_GAP,
        }
    }

    async fn run(mut self, listener: TcpListener, secret: String) {
        let (tx, mut events) = mpsc::unbounded_channel::<Event>();
        let expected = format!("Bearer {secret}");
        tokio::spawn(async move {
            let mut next_id = 0u64;
            while let Ok((sock, _)) = listener.accept().await {
                next_id += 1;
                tokio::spawn(serve_client(sock, next_id, expected.clone(), tx.clone()));
            }
        });
        let mut ping = tokio::time::interval(self.ping_every);
        loop {
            // 구독할 게 있는데 끊겨 있으면 다시 연결
            if self.upstream.is_none() && !self.subs.union().is_empty() && Instant::now() >= self.retry_at {
                self.reconnect().await;
            }
            let reconnect_at = (self.upstream.is_none() && !self.subs.union().is_empty()).then_some(self.retry_at);
            tokio::select! {
                ev = events.recv() => match ev {
                    Some(ev) => self.on_event(ev),
                    None => return,
                },
                msg = next_upstream(&mut self.upstream) => self.on_upstream(msg),
                _ = ping.tick() => {
                    if self.upstream.is_some() && self.upstream_rx.elapsed() >= self.stall_after {
                        self.drop_upstream(); // 반쯤 열린 연결: 닫힘도 오류도 없이 조용함
                    } else if let Some(ws) = self.upstream.as_mut() {
                        // 텍스트 PING은 토스 규약, Ping 프레임은 웹소켓 표준(서버가 반드시 Pong으로 답함)
                        if ws.send(Message::Text("PING".into())).await.is_err()
                            || ws.send(Message::Ping(Default::default())).await.is_err()
                        {
                            self.drop_upstream();
                        }
                    }
                }
                _ = sleep_until(self.declare_due.unwrap_or_else(far_future)), if self.declare_due.is_some() => {
                    self.declare().await;
                }
                _ = sleep_until(reconnect_at.unwrap_or_else(far_future)), if reconnect_at.is_some() => {}
            }
        }
    }

    fn on_event(&mut self, ev: Event) {
        match ev {
            Event::Joined(id, tx) => {
                self.clients.insert(id, tx);
            }
            Event::Left(id) => {
                self.clients.remove(&id);
                if self.subs.remove(id) {
                    self.schedule_declare();
                }
            }
            Event::Text(id, text) => {
                if text.trim() == "PING" {
                    self.send_to(id, json!({"type": "pong"}));
                    return;
                }
                let Some(topics) = parse_declaration(&text) else {
                    self.send_to(
                        id,
                        json!({"type": "error", "error": {"code": "wrong-format", "message": "허브: 선언 형식 오류"}}),
                    );
                    return;
                };
                match self.subs.replace(id, topics.clone()) {
                    Err(()) => self.send_to(
                        id,
                        json!({"type": "error", "error": {"code": "too-many-topics",
                            "message": format!("허브: 모든 프로그램의 구독 합계가 연결당 한도 {MAX_SUBS_PER_CONN}건을 넘습니다")}}),
                    ),
                    Ok(changed) => {
                        if self.upstream.is_none() && Instant::now() < self.retry_at {
                            // 토스 연결이 끊겨 재시도를 기다리는 중: 새 클라이언트에게도 알림
                            self.send_to(id, json!({"type": "hub", "upstream": "down"}));
                            self.announced_down = true;
                        }
                        if changed {
                            self.schedule_declare();
                        } else if self.upstream.is_some() {
                            // 이미 구독 중인 토픽뿐이면 바로 응답 (토스 응답을 기다릴 필요 없음)
                            self.send_to(id, json!({"type": "subscriptions", "rejected": []}));
                        }
                    }
                }
            }
        }
    }

    fn on_upstream(&mut self, msg: Option<Result<Message, WsError>>) {
        if matches!(msg, Some(Ok(_))) {
            self.upstream_rx = Instant::now();
        }
        let txt = match msg {
            Some(Ok(Message::Text(t))) => t,
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                self.drop_upstream();
                return;
            }
            Some(Ok(_)) => return,
        };
        let Ok(f) = serde_json::from_str::<Value>(&txt) else { return };
        match f["type"].as_str().unwrap_or("") {
            "message" => {
                let topic = f["topic"].as_str().unwrap_or("");
                let ids: Vec<u64> = self.subs.subscribers(topic).collect();
                for id in ids {
                    self.deliver(id, Message::Text(txt.clone()));
                }
            }
            "subscriptions" => {
                // 거부 목록은 그 토픽을 구독한 클라이언트에게만
                let rejected = f["rejected"].as_array().cloned().unwrap_or_default();
                let ids: Vec<u64> = self.clients.keys().copied().collect();
                for id in ids {
                    let mine: Vec<Value> = rejected
                        .iter()
                        .filter(|r| {
                            r["target"]
                                .as_str()
                                .is_some_and(|t| self.subs.by_client.get(&id).is_some_and(|s| s.contains(t)))
                        })
                        .cloned()
                        .collect();
                    self.send_to(id, json!({"type": "subscriptions", "rejected": mine}));
                }
            }
            "error" => {
                let err = &f["error"];
                if err["code"].as_str() == Some("rate-limit-exceeded") {
                    self.declare_due = Some(Instant::now() + Duration::from_secs(1));
                } else if ws_error_is_benign(err) {
                    // 종목 단위 오류: 클라이언트에 알리기만 (연결 유지)
                    let ids: Vec<u64> = self.clients.keys().copied().collect();
                    for id in ids {
                        self.deliver(id, Message::Text(txt.clone()));
                    }
                } else {
                    if ws_error_is_auth(err) {
                        self.auth.invalidate();
                    }
                    self.drop_upstream(); // server-shutdown 등: 허브가 다시 연결하고 다시 선언
                }
            }
            _ => {} // pong
        }
    }

    fn send_to(&mut self, id: u64, v: Value) {
        self.deliver(id, Message::Text(v.to_string().into()));
    }

    /// 클라이언트 큐에 넣는다. 큐가 가득 차면(읽지 않는 클라이언트) 끊는다: 보내는 쪽을 버리면 그 클라이언트의
    /// 쓰기 태스크가 Close를 보내고 끝나며, 클라이언트는 다시 연결한다
    fn deliver(&mut self, id: u64, m: Message) {
        let Some(tx) = self.clients.get(&id) else { return };
        if let Err(mpsc::error::TrySendError::Full(_)) = tx.try_send(m) {
            self.clients.remove(&id);
            if self.subs.remove(id) {
                self.schedule_declare();
            }
        }
    }

    fn schedule_declare(&mut self) {
        if self.declare_due.is_none() {
            self.declare_due = Some(Instant::now().max(self.last_declare + DECLARE_GAP));
        }
    }

    async fn declare(&mut self) {
        self.declare_due = None;
        let Some(ws) = self.upstream.as_mut() else { return }; // 연결되면 reconnect()가 선언함
        let union = self.subs.union();
        if union.is_empty() {
            // 구독이 하나도 없으면 연결을 닫아 계정당 연결 자리를 비워 둔다
            let _ = ws.close(None).await;
            self.upstream = None;
            return;
        }
        self.last_declare = Instant::now();
        if ws.send(Message::Text(union_declaration(&union).into())).await.is_err() {
            self.drop_upstream();
        }
    }

    fn broadcast(&mut self, v: Value) {
        let ids: Vec<u64> = self.clients.keys().copied().collect();
        for id in ids {
            self.send_to(id, v.clone());
        }
    }

    fn drop_upstream(&mut self) {
        if self.upstream.take().is_some() && !self.clients.is_empty() {
            self.broadcast(json!({"type": "hub", "upstream": "down"}));
            self.announced_down = true;
        }
        self.retry_at = Instant::now() + Duration::from_secs(self.backoff) + jitter();
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF_SECS);
    }

    async fn reconnect(&mut self) {
        match connect_url(&self.upstream_url, &mut self.auth).await {
            Ok(ws) => {
                self.upstream = Some(ws);
                self.upstream_rx = Instant::now();
                if std::mem::take(&mut self.announced_down) {
                    self.broadcast(json!({"type": "hub", "upstream": "up"}));
                }
                self.backoff = 1;
                self.declare_due = None;
                self.declare().await;
            }
            Err(_) => self.drop_upstream(),
        }
    }
}

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(86_400)
}

/// 0~500ms 지터 (여러 허브·클라이언트가 동시에 재연결하지 않도록)
pub(crate) fn jitter() -> Duration {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    Duration::from_millis(h.finish() % 500)
}

async fn next_upstream(ws: &mut Option<Ws>) -> Option<Result<Message, WsError>> {
    match ws {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

async fn serve_client(sock: TcpStream, id: u64, expected: String, events: mpsc::UnboundedSender<Event>) {
    let check = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        if req.headers().get("Authorization").and_then(|v| v.to_str().ok()) == Some(expected.as_str()) {
            Ok(resp)
        } else {
            let mut e = ErrorResponse::new(None);
            *e.status_mut() = StatusCode::UNAUTHORIZED;
            Err(e)
        }
    };
    let Ok(ws) = accept_hdr_async(MaybeTlsStream::Plain(sock), check).await else { return };
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::channel::<Message>(CLIENT_QUEUE);
    if events.send(Event::Joined(id, tx)).is_err() {
        return;
    }
    let writer = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(m).await.is_err() {
                return;
            }
        }
        // 허브가 이 클라이언트를 버림(큐 넘침) → 닫아서 클라이언트가 다시 연결하게
        let _ = sink.close().await;
    });
    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(t) => {
                if events.send(Event::Text(id, t.to_string())).is_err() {
                    break;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    let _ = events.send(Event::Left(id));
    writer.abort();
}

/// 허브를 쓰는지 (상태 표시용)
pub fn enabled() -> bool {
    hub_dir().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn declarations_parse_to_topics_and_back() {
        let t = parse_declaration(
            r#"[{"id":"req-1"},{"type":"trade:kr","codes":["005930","000660"]},{"type":"orderbook:us","codes":["AAPL"]}]"#,
        )
        .unwrap();
        assert_eq!(t, set(&["orderbook:us:AAPL", "trade:kr:000660", "trade:kr:005930"]));
        let back: Value = serde_json::from_str(&union_declaration(&t)).unwrap();
        assert_eq!(
            back,
            json!([{"id":"toss-hub"},{"type":"orderbook:us","codes":["AAPL"]},{"type":"trade:kr","codes":["000660","005930"]}])
        );
        // 계좌 주문 채널: code가 accountSeq 문자열, 토픽은 personal:order:3
        let p = parse_declaration(r#"[{"type":"personal:order","codes":["3"]}]"#).unwrap();
        assert_eq!(p, set(&["personal:order:3"]));
        let back: Value = serde_json::from_str(&union_declaration(&p)).unwrap();
        assert_eq!(back, json!([{"id":"toss-hub"},{"type":"personal:order","codes":["3"]}]));
        assert_eq!(parse_declaration("PING"), None);
        assert_eq!(parse_declaration(r#"[{"id":"x"}]"#), Some(BTreeSet::new()));
    }

    #[test]
    fn subscriptions_are_merged_per_client_with_full_replace() {
        let mut s = Subs::default();
        assert_eq!(s.replace(1, set(&["trade:kr:005930", "trade:us:AAPL"])), Ok(true));
        assert_eq!(s.replace(2, set(&["trade:us:AAPL"])), Ok(false), "이미 구독 중이면 다시 선언할 필요 없음");
        assert_eq!(s.subscribers("trade:us:AAPL").count(), 2);
        assert_eq!(s.subscribers("trade:kr:005930").collect::<Vec<_>>(), vec![1]);
        // 1번이 AAPL을 빼도 2번이 구독 중이라 합계에 남음
        assert_eq!(s.replace(1, set(&["trade:kr:005930"])), Ok(false));
        assert!(s.union().contains("trade:us:AAPL"));
        assert!(s.remove(2));
        assert_eq!(s.union(), set(&["trade:kr:005930"]));
    }

    #[test]
    fn merged_subscriptions_respect_the_per_connection_limit() {
        let mut s = Subs::default();
        let many = |p: &str, n: usize| (0..n).map(|i| format!("trade:us:{p}{i}")).collect::<BTreeSet<_>>();
        assert!(s.replace(1, many("A", 60)).is_ok());
        assert!(s.replace(2, many("B", 41)).is_err(), "60 + 41 > 100");
        assert_eq!(s.union().len(), 60, "거절된 선언은 반영하지 않음");
        assert!(s.replace(2, many("B", 40)).is_ok());
    }

    #[test]
    fn hub_info_roundtrip() {
        let dir = std::env::temp_dir().join(format!("toss-hub-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let info = HubInfo { port: 40123, secret: random_secret() };
        write_info(&dir, &info).unwrap();
        assert_eq!(read_info(&dir), Some(info));
        assert_ne!(random_secret(), random_secret());
    }

    /// 실제 로컬 허브에 클라이언트 둘이 붙어 PING·선언·잘못된 비밀값을 확인 (토스 서버에는 연결하지 않음:
    /// 토큰이 없으므로 업스트림 연결은 실패하고 허브는 재시도만 한다)
    #[tokio::test]
    async fn local_hub_answers_ping_and_rejects_wrong_secret() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let info = HubInfo { port: listener.local_addr().unwrap().port(), secret: random_secret() };
        let store = TokenStore::new(std::env::temp_dir().join(format!("toss-hub-tok-{}", std::process::id())));
        let auth = TokenCache::with_store("cid".into(), "secret".into(), Some(store));
        let secret = info.secret.clone();
        tokio::spawn(async move { Hub::new(auth).run(listener, secret).await });

        let mut a = connect_local(&info).await.unwrap();
        a.send(Message::Text("PING".into())).await.unwrap();
        let pong = tokio::time::timeout(Duration::from_secs(2), a.next()).await.unwrap().unwrap().unwrap();
        assert_eq!(pong.to_text().unwrap(), r#"{"type":"pong"}"#);

        a.send(Message::Text("not json".into())).await.unwrap();
        let err = tokio::time::timeout(Duration::from_secs(2), a.next()).await.unwrap().unwrap().unwrap();
        assert!(err.to_text().unwrap().contains("wrong-format"));

        let bad = HubInfo { port: info.port, secret: "wrong".into() };
        assert!(connect_local(&bad).await.is_err(), "비밀값이 틀리면 거절");
    }

    #[test]
    fn client_that_stops_reading_is_dropped_not_buffered_forever() {
        let store = TokenStore::new(std::env::temp_dir().join(format!("toss-hub-slow-{}", std::process::id())));
        let mut hub = Hub::new(TokenCache::with_store("cid".into(), "secret".into(), Some(store)));
        let (tx, mut rx) = mpsc::channel(2);
        hub.on_event(Event::Joined(7, tx));
        hub.on_event(Event::Text(7, r#"[{"type":"trade:kr","codes":["005930"]}]"#.into()));
        let frame = r#"{"type":"message","topic":"trade:kr:005930","data":{}}"#;
        hub.on_upstream(Some(Ok(Message::Text(frame.into()))));
        hub.on_upstream(Some(Ok(Message::Text(frame.into()))));
        assert!(hub.clients.contains_key(&7), "큐 안에서는 그대로");
        hub.on_upstream(Some(Ok(Message::Text(frame.into()))));
        assert!(!hub.clients.contains_key(&7), "큐가 넘치면 끊음");
        assert!(hub.subs.union().is_empty(), "끊긴 클라이언트의 구독도 뺌");
        // 이미 쌓인 것은 받고, 그다음 채널이 닫혀 쓰기 태스크가 끝남
        assert!(rx.try_recv().is_ok() && rx.try_recv().is_ok());
        assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Disconnected)));
    }

    /// 토스 연결이 조용히 죽으면(핸드셰이크 뒤 아무 응답 없음) 허브가 끊고 클라이언트에게 "down"을 알림
    #[tokio::test]
    async fn hub_announces_silent_upstream_as_down() {
        let up = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let up_port = up.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut keep = Vec::new();
            while let Ok((sock, _)) = up.accept().await {
                // 핸드셰이크만 하고 읽지 않음 (Ping에 Pong도 안 함)
                keep.push(tokio_tungstenite::accept_async(MaybeTlsStream::Plain(sock)).await.unwrap());
            }
        });
        let store = TokenStore::new(std::env::temp_dir().join(format!("toss-hub-stall-{}", std::process::id())));
        store.write("cid", "tok", 3600, crate::auth::unix_now()).unwrap();
        let mut hub = Hub::new(TokenCache::with_store("cid".into(), "secret".into(), Some(store)));
        hub.upstream_url = format!("ws://127.0.0.1:{up_port}/");
        hub.stall_after = Duration::from_millis(300);
        hub.ping_every = Duration::from_millis(100);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let info = HubInfo { port: listener.local_addr().unwrap().port(), secret: random_secret() };
        let secret = info.secret.clone();
        tokio::spawn(async move { hub.run(listener, secret).await });

        let mut a = connect_local(&info).await.unwrap();
        a.send(Message::Text(r#"[{"type":"trade:kr","codes":["005930"]}]"#.into())).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let m = tokio::time::timeout_at(deadline, a.next()).await.expect("down 알림이 와야 함").unwrap().unwrap();
            if m.to_text().unwrap().contains(r#""upstream":"down""#) {
                break;
            }
        }
        // 다시 붙으면 "up"
        loop {
            let m = tokio::time::timeout_at(deadline, a.next()).await.expect("up 알림이 와야 함").unwrap().unwrap();
            if m.to_text().unwrap().contains(r#""upstream":"up""#) {
                break;
            }
        }
    }

    /// 가짜 토스 서버를 띄워 허브가 구독을 합쳐 선언하고, 체결을 구독한 클라이언트에게만 보내는지 확인
    #[tokio::test]
    async fn hub_merges_declarations_and_routes_messages() {
        // 가짜 업스트림: 받은 선언을 채널로 넘기고, 시키는 프레임을 보낸다
        let up = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let up_port = up.local_addr().unwrap().port();
        let (decl_tx, mut decls) = mpsc::unbounded_channel::<String>();
        let (push_tx, mut push) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            let (sock, _) = up.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(MaybeTlsStream::Plain(sock)).await.unwrap();
            let (mut sink, mut stream) = ws.split();
            loop {
                tokio::select! {
                    m = stream.next() => match m {
                        Some(Ok(Message::Text(t))) if t.as_str() != "PING" => { let _ = decl_tx.send(t.to_string()); }
                        Some(Ok(_)) => {}
                        _ => return,
                    },
                    Some(p) = push.recv() => { sink.send(Message::Text(p.into())).await.unwrap(); }
                }
            }
        });

        // 토큰은 공유 파일에서 (네트워크 없이)
        let store = TokenStore::new(std::env::temp_dir().join(format!("toss-hub-e2e-{}", std::process::id())));
        store.write("cid", "tok", 3600, crate::auth::unix_now()).unwrap();
        let mut hub = Hub::new(TokenCache::with_store("cid".into(), "secret".into(), Some(store)));
        hub.upstream_url = format!("ws://127.0.0.1:{up_port}/");
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let info = HubInfo { port: listener.local_addr().unwrap().port(), secret: random_secret() };
        let secret = info.secret.clone();
        tokio::spawn(async move { hub.run(listener, secret).await });

        let wait = Duration::from_secs(3);
        let mut a = connect_local(&info).await.unwrap();
        let mut b = connect_local(&info).await.unwrap();
        a.send(Message::Text(r#"[{"id":"a"},{"type":"trade:kr","codes":["005930"]}]"#.into())).await.unwrap();
        let first = tokio::time::timeout(wait, decls.recv()).await.unwrap().unwrap();
        assert_eq!(parse_declaration(&first).unwrap(), set(&["trade:kr:005930"]));

        b.send(Message::Text(r#"[{"id":"b"},{"type":"trade:us","codes":["AAPL"]}]"#.into())).await.unwrap();
        let merged = tokio::time::timeout(wait, decls.recv()).await.unwrap().unwrap();
        assert_eq!(parse_declaration(&merged).unwrap(), set(&["trade:kr:005930", "trade:us:AAPL"]));

        // AAPL 체결은 b에게만, 005930 체결은 a에게만
        push_tx.send(r#"{"type":"message","topic":"trade:us:AAPL","data":{"price":"1"}}"#.into()).unwrap();
        push_tx.send(r#"{"type":"message","topic":"trade:kr:005930","data":{"price":"2"}}"#.into()).unwrap();
        let got_b = tokio::time::timeout(wait, b.next()).await.unwrap().unwrap().unwrap();
        assert!(got_b.to_text().unwrap().contains("trade:us:AAPL"));
        let got_a = tokio::time::timeout(wait, a.next()).await.unwrap().unwrap().unwrap();
        assert!(got_a.to_text().unwrap().contains("trade:kr:005930"));

        // b가 나가면 AAPL이 빠진 선언을 다시 보냄
        b.close(None).await.unwrap();
        let after = tokio::time::timeout(wait, decls.recv()).await.unwrap().unwrap();
        assert_eq!(parse_declaration(&after).unwrap(), set(&["trade:kr:005930"]));
    }
}

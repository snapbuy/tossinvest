//! 실시간 웹소켓 연결 공용: 허브 연결, 구독 선언, PING, 무응답 감지, 재연결 백오프, 오류 분류.
//!
//! 시세(toss-ticker 기본)·watch·chart·prob·sml·toss-order status가 같은 규칙으로 연결을 관리한다.
//!
//! ```ignore
//! let mut live = Live::new(declaration);
//! loop {
//!     if let Some(Err(e)) = live.ensure(&mut auth).await { /* 연결 실패: 상태는 live.status() */ }
//!     tokio::select! {
//!         _ = frame.tick() => { /* 그리기 */ }
//!         ev = live.next() => match ev { Event::Message { topic, data } => ..., _ => {} },
//!     }
//! }
//! ```
//!
//! - [`Live::ensure`]는 `select!` 밖에서 부른다. 연결은 수백 ms가 걸릴 수 있어 다른 분기(화면 갱신 타이머 등)에
//!   취소되면 끝나지 않기 때문이다. [`Live::next`]는 취소돼도 안전하다.
//! - 끊김을 알아채는 방법: 서버가 닫거나 오류를 보낼 때, 그리고 [`STALL_AFTER`] 동안 아무 프레임도 받지 못할 때
//!   (네트워크가 바뀌어 TCP만 살아 있는 반쯤 열린 연결). 60초마다 텍스트 `PING`과 웹소켓 Ping 프레임을 함께 보내므로
//!   살아 있는 연결이면 그 사이 응답이 온다.
//! - 허브를 거칠 때 허브의 토스 연결이 끊기면 허브가 `{"type":"hub","upstream":"down"}`을 보내고, 그 사이
//!   상태 줄에 알린다 (클라이언트 쪽 연결은 살아 있으므로 다시 연결하지 않는다).

use std::time::Duration;

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::time::{interval, sleep_until, Instant, Interval, MissedTickBehavior};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use crate::auth::TokenCache;
use crate::hub::{self, Ws};
use crate::ws::{ws_error_is_auth, ws_error_is_benign};

/// PING 간격 (서버는 180초간 수신이 없으면 끊음, 권장 60초)
pub const PING_EVERY: Duration = Duration::from_secs(60);
/// 이 시간 동안 아무 프레임도 받지 못하면 연결이 죽은 것으로 보고 다시 연결한다 (PING 두 번 넘게 응답 없음)
pub const STALL_AFTER: Duration = Duration::from_secs(150);
/// 이만큼 버틴 연결이 끊겼으면 백오프를 처음(1초)부터
const STABLE_AFTER: Duration = Duration::from_secs(10);
const MAX_BACKOFF_SECS: u64 = 60;
/// 요청 한도 초과(rate-limit)로 선언이 거절되면 이만큼 뒤 다시 선언
const REDECLARE_AFTER: Duration = Duration::from_secs(1);

/// [`Live::next`]가 돌려주는 일
#[derive(Debug)]
pub enum Event {
    /// 체결·호가·주문 이벤트 (`{"type":"message"}`)
    Message { topic: String, data: Value },
    /// 거부된 구독 (`subscriptions`의 `rejected`, 비어 있지 않을 때만)
    Rejected(Vec<Value>),
    /// 연결은 유지하는 오류 (없는 종목, 요청 한도 등). 상태 줄은 이미 바뀜
    Warning(Value),
    /// 연결이 끊김. 사유와 재연결 시각은 [`Live::status`]에
    Disconnected,
    /// 허브의 토스 연결 상태 (true = 다시 연결됨)
    Upstream(bool),
    /// 재연결할 때가 됨 등: 루프를 한 번 더 돌아 [`Live::ensure`]를 부르면 됨
    Idle,
}

pub struct Live {
    decl: String,
    url: Option<String>,
    ws: Option<Ws>,
    status: String,
    waiting_text: String,
    fallback: String,
    backoff: u64,
    retry_at: Instant,
    connected_at: Instant,
    last_rx: Instant,
    stall_after: Duration,
    ping: Interval,
    redeclare_at: Option<Instant>,
    invalidate: bool,
    upstream_down: bool,
}

impl Live {
    /// `decl`: 연결할 때마다 보낼 구독 선언 (토스 형식, full-replace)
    pub fn new(decl: String) -> Self {
        let now = Instant::now();
        let mut ping = interval(PING_EVERY);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            decl,
            url: None,
            ws: None,
            status: "웹소켓 연결 중".into(),
            waiting_text: "실시간 연결됨 · 체결 대기 중".into(),
            fallback: String::new(),
            backoff: 1,
            retry_at: now,
            connected_at: now,
            last_rx: now,
            stall_after: STALL_AFTER,
            ping,
            redeclare_at: None,
            invalidate: false,
            upstream_down: false,
        }
    }

    /// 연결된 뒤 아직 메시지가 없을 때의 상태 문구
    pub fn waiting_text(mut self, s: impl Into<String>) -> Self {
        self.waiting_text = s.into();
        self
    }

    /// 끊겼을 때 상태 문구 끝에 붙일 말 (예: " (REST 60초 갱신은 계속)")
    pub fn fallback(mut self, s: impl Into<String>) -> Self {
        self.fallback = s.into();
        self
    }

    /// 허브 대신 이 주소로 직접 연결 (테스트용)
    #[cfg(test)]
    fn with_url(mut self, url: String, stall_after: Duration) -> Self {
        self.url = Some(url);
        self.stall_after = stall_after;
        self
    }

    /// 지금 상태 문구 (연결 중·대기 중·끊김 사유와 재연결까지 남은 초 등)
    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn is_connected(&self) -> bool {
        self.ws.is_some()
    }

    /// 허브의 토스 연결이 끊긴 상태인지 (그동안은 실시간 데이터가 오지 않음)
    pub fn upstream_down(&self) -> bool {
        self.upstream_down
    }

    /// 구독을 바꾼다. 연결돼 있으면 곧바로(다음 [`next`](Self::next)에서) 다시 선언한다
    pub fn set_declaration(&mut self, decl: String) {
        self.decl = decl;
        if self.ws.is_some() {
            self.redeclare_at = Some(Instant::now());
        }
    }

    /// 연결이 없고 재시도할 때가 됐으면 연결하고 구독을 선언한다. 아무것도 안 했으면 None.
    /// 실패하면 재시도 시각을 미루고 에러를 돌려준다 (403처럼 재시도해도 소용없는 에러는 호출한 쪽이 판단).
    pub async fn ensure(&mut self, auth: &mut TokenCache) -> Option<Result<()>> {
        if self.ws.is_some() || Instant::now() < self.retry_at {
            return None;
        }
        if std::mem::take(&mut self.invalidate) {
            auth.invalidate(); // 공유 토큰 파일을 다시 읽고, 그것도 무효면 재발급
        }
        let r = async {
            let mut ws = match &self.url {
                Some(u) => hub::connect_url(u, auth).await?,
                None => hub::connect(auth).await?,
            };
            ws.send(Message::Text(self.decl.clone().into())).await?;
            Ok::<_, anyhow::Error>(ws)
        }
        .await;
        match r {
            Ok(ws) => {
                let now = Instant::now();
                self.ws = Some(ws);
                self.connected_at = now;
                self.last_rx = now;
                self.ping.reset();
                self.redeclare_at = None;
                self.upstream_down = false;
                self.status = self.waiting_text.clone();
                Some(Ok(()))
            }
            Err(e) => {
                let wait = self.backoff;
                self.retry_at = Instant::now() + Duration::from_secs(wait) + hub::jitter();
                self.backoff = (self.backoff * 2).min(MAX_BACKOFF_SECS);
                self.status = format!("웹소켓 연결 실패: {e:#} — {wait}초 후 재시도{}", self.fallback);
                Some(Err(e))
            }
        }
    }

    /// 연결을 버리고 재연결을 예약한다. `delay`가 없으면 백오프만큼 (그리고 백오프를 늘림)
    fn drop_conn(&mut self, reason: &str, delay: Option<Duration>) {
        if self.ws.take().is_some() && self.connected_at.elapsed() >= STABLE_AFTER {
            self.backoff = 1; // 한동안 정상이었다면 처음부터
        }
        let wait = delay.unwrap_or_else(|| {
            let w = Duration::from_secs(self.backoff);
            self.backoff = (self.backoff * 2).min(MAX_BACKOFF_SECS);
            w
        });
        self.retry_at = Instant::now() + wait + hub::jitter();
        self.upstream_down = false;
        self.status = format!("{reason} — {}초 후 재연결{}", wait.as_secs().max(1), self.fallback);
    }

    /// 다음 일. 취소돼도 안전하다 (받은 프레임을 잃지 않음).
    pub async fn next(&mut self) -> Event {
        loop {
            enum Step {
                Ping,
                Stall,
                Redeclare,
                Frame(Option<Result<Message, WsError>>),
            }
            let step = {
                let Some(ws) = self.ws.as_mut() else {
                    sleep_until(self.retry_at).await;
                    return Event::Idle;
                };
                let stall_at = self.last_rx + self.stall_after;
                let redeclare = self.redeclare_at;
                tokio::select! {
                    _ = self.ping.tick() => Step::Ping,
                    _ = sleep_until(stall_at) => Step::Stall,
                    _ = sleep_until(redeclare.unwrap_or_else(far_future)), if redeclare.is_some() => Step::Redeclare,
                    m = ws.next() => Step::Frame(m),
                }
            };
            match step {
                Step::Ping => {
                    let ws = self.ws.as_mut().expect("연결됨");
                    // 텍스트 PING은 토스 규약, Ping 프레임은 웹소켓 표준(서버가 반드시 Pong으로 답함)
                    let sent = ws.send(Message::Text("PING".into())).await.is_ok()
                        && ws.send(Message::Ping(Default::default())).await.is_ok();
                    if !sent {
                        self.drop_conn("PING 전송 실패", None);
                        return Event::Disconnected;
                    }
                }
                Step::Stall => {
                    self.drop_conn(&format!("{}초 동안 응답 없음", self.stall_after.as_secs()), None);
                    return Event::Disconnected;
                }
                Step::Redeclare => {
                    self.redeclare_at = None;
                    let decl = self.decl.clone();
                    if self.ws.as_mut().expect("연결됨").send(Message::Text(decl.into())).await.is_err() {
                        self.drop_conn("구독 선언 전송 실패", None);
                        return Event::Disconnected;
                    }
                }
                Step::Frame(m) => {
                    self.last_rx = Instant::now();
                    match m {
                        Some(Ok(Message::Text(t))) => {
                            if let Some(ev) = self.on_text(&t) {
                                return ev;
                            }
                        }
                        Some(Ok(Message::Close(_))) | None => {
                            self.drop_conn("웹소켓이 닫힘", None);
                            return Event::Disconnected;
                        }
                        Some(Err(e)) => {
                            self.drop_conn(&format!("웹소켓 끊김: {e}"), None);
                            return Event::Disconnected;
                        }
                        Some(Ok(_)) => {} // Pong 등: 받은 시각만 갱신
                    }
                }
            }
        }
    }

    fn on_text(&mut self, text: &str) -> Option<Event> {
        let mut f: Value = serde_json::from_str(text).ok()?;
        match f["type"].as_str().unwrap_or("") {
            "message" => {
                self.upstream_down = false;
                self.status = "실시간".into();
                let topic = f["topic"].as_str().unwrap_or("").to_string();
                Some(Event::Message { topic, data: f["data"].take() })
            }
            "subscriptions" => {
                let rej = f["rejected"].as_array().filter(|a| !a.is_empty())?;
                Some(Event::Rejected(rej.clone()))
            }
            "hub" => {
                let up = f["upstream"].as_str() != Some("down");
                self.upstream_down = !up;
                self.status = if up {
                    self.waiting_text.clone()
                } else {
                    format!("허브의 토스 연결 끊김 — 허브가 다시 연결하는 중{}", self.fallback)
                };
                Some(Event::Upstream(up))
            }
            "error" => {
                let err = f["error"].take();
                if err["code"].as_str() == Some("rate-limit-exceeded") {
                    self.redeclare_at = Some(Instant::now() + REDECLARE_AFTER);
                }
                if ws_error_is_benign(&err) {
                    // 없는 종목(404) 등 종목 단위 오류: 연결은 그대로 두고 나머지 종목을 계속 받음
                    self.status = format!("웹소켓 오류(연결 유지): {err}");
                    Some(Event::Warning(err))
                } else if ws_error_is_auth(&err) {
                    // 다른 프로그램이 토큰을 새로 받아 이 토큰이 끊김 → 공유 토큰 파일을 다시 읽어 곧바로 재연결
                    self.invalidate = true;
                    self.drop_conn(
                        "토큰이 무효가 됨 (다른 프로그램이 재발급) — 공유 토큰으로",
                        Some(Duration::from_secs(1)),
                    );
                    Some(Event::Disconnected)
                } else {
                    self.drop_conn(&format!("웹소켓 오류: {err}"), None);
                    Some(Event::Disconnected)
                }
            }
            _ => None, // pong 등
        }
    }
}

/// 오래 걸리는 REST 재동기화를 실시간 루프 밖(별도 태스크)에서 돌린다.
///
/// 루프의 `select!` 분기 안에서 바로 `await`하면 수십 종목 일봉을 받는 몇 초 동안 체결 반영도 화면 갱신도 멈춘다.
/// 조회에 필요한 상태(토큰 캐시 등)를 태스크로 빌려 줬다가 끝나면 돌려받는다 — 토큰 캐시를 복제하지 않으므로
/// 한 프로세스가 토큰을 두 번 발급해 서로 끊는 일이 없다. 빌려 준 동안 [`state`](Self::state)는 None.
///
/// ```ignore
/// let mut bg = Background::new(auth);
/// tokio::select! {
///     _ = resync.tick() => { bg.start(|mut auth| async move { let r = fetch(&mut auth).await; (auth, r) }); }
///     r = bg.done() => { /* r 반영 */ }
/// }
/// ```
pub struct Background<S, T> {
    state: Option<S>,
    task: Option<tokio::task::JoinHandle<(S, T)>>,
}

impl<S: Send + 'static, T: Send + 'static> Background<S, T> {
    pub fn new(state: S) -> Self {
        Self { state: Some(state), task: None }
    }

    /// 빌려 주지 않은 상태 (조회 중이면 None)
    pub fn state(&mut self) -> Option<&mut S> {
        self.state.as_mut()
    }

    pub fn busy(&self) -> bool {
        self.task.is_some()
    }

    /// 조회를 시작한다. 이미 돌고 있으면 아무것도 하지 않고 false
    pub fn start<F, Fut>(&mut self, f: F) -> bool
    where
        F: FnOnce(S) -> Fut,
        Fut: std::future::Future<Output = (S, T)> + Send + 'static,
    {
        let Some(state) = self.state.take() else { return false };
        self.task = Some(tokio::spawn(f(state)));
        true
    }

    /// 조회가 끝나면 결과 (돌고 있는 조회가 없으면 영영 기다림). 취소돼도 안전하다
    pub async fn done(&mut self) -> T {
        let Some(h) = self.task.as_mut() else { return std::future::pending().await };
        let r = h.await;
        self.task = None;
        match r {
            Ok((state, out)) => {
                self.state = Some(state);
                out
            }
            // 조회 중 패닉은 루프에서 났을 때처럼 그대로 올린다
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(e) => panic!("REST 재동기화 태스크가 취소됨: {e}"),
        }
    }
}

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(86_400)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::TokenStore;
    use tokio::{net::TcpListener, sync::mpsc};
    use tokio_tungstenite::MaybeTlsStream;

    /// 가짜 서버: 연결마다 받은 텍스트를 `got`으로 넘기고, `push`로 받은 프레임을 보낸다 ("CLOSE"면 닫음).
    /// `silent`이면 Ping에 Pong을 하지 않는 반쯤 죽은 서버처럼 행동
    async fn fake_server(silent: bool) -> (String, mpsc::UnboundedReceiver<String>, mpsc::UnboundedSender<String>) {
        let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = format!("ws://127.0.0.1:{}/", l.local_addr().unwrap().port());
        let (got_tx, got) = mpsc::unbounded_channel();
        let (push, push_rx) = mpsc::unbounded_channel::<String>();
        let push_rx = std::sync::Arc::new(tokio::sync::Mutex::new(push_rx));
        tokio::spawn(async move {
            while let Ok((sock, _)) = l.accept().await {
                let got_tx = got_tx.clone();
                let push_rx = push_rx.clone();
                tokio::spawn(async move {
                    let ws = tokio_tungstenite::accept_async(MaybeTlsStream::Plain(sock)).await.unwrap();
                    if silent {
                        // 핸드셰이크만 하고 읽지도 쓰지도 않음
                        let _keep = ws;
                        std::future::pending::<()>().await;
                        return;
                    }
                    let (mut sink, mut stream) = ws.split();
                    let mut push_rx = push_rx.lock().await;
                    loop {
                        tokio::select! {
                            m = stream.next() => match m {
                                Some(Ok(Message::Text(t))) => { let _ = got_tx.send(t.to_string()); }
                                Some(Ok(_)) => {}
                                _ => return,
                            },
                            Some(p) = push_rx.recv() => {
                                if p == "CLOSE" { let _ = sink.close().await; return; }
                                sink.send(Message::Text(p.into())).await.unwrap();
                            }
                        }
                    }
                });
            }
        });
        (url, got, push)
    }

    fn auth(name: &str) -> TokenCache {
        let store = TokenStore::new(std::env::temp_dir().join(format!("toss-live-{name}-{}", std::process::id())));
        store.write("cid", "tok", 3600, crate::auth::unix_now()).unwrap();
        TokenCache::with_store("cid".into(), "secret".into(), Some(store))
    }

    const WAIT: Duration = Duration::from_secs(3);

    async fn next_ev(l: &mut Live) -> Event {
        tokio::time::timeout(WAIT, l.next()).await.expect("이벤트 대기 시간 초과")
    }

    #[tokio::test]
    async fn declares_on_connect_and_delivers_messages() {
        let (url, mut got, push) = fake_server(false).await;
        let mut a = auth("msg");
        let mut l = Live::new("DECL-1".into()).with_url(url, STALL_AFTER).waiting_text("대기");
        assert!(matches!(l.ensure(&mut a).await, Some(Ok(()))));
        assert_eq!(l.status(), "대기");
        assert_eq!(tokio::time::timeout(WAIT, got.recv()).await.unwrap().unwrap(), "DECL-1");
        assert!(l.ensure(&mut a).await.is_none(), "연결돼 있으면 아무것도 안 함");

        push.send(r#"{"type":"pong"}"#.into()).unwrap();
        push.send(r#"{"type":"message","topic":"trade:kr:005930","data":{"price":"1"}}"#.into()).unwrap();
        match next_ev(&mut l).await {
            Event::Message { topic, data } => {
                assert_eq!(topic, "trade:kr:005930");
                assert_eq!(data["price"], "1");
            }
            e => panic!("{e:?}"),
        }
        assert_eq!(l.status(), "실시간");

        // 구독을 바꾸면 같은 연결로 다시 선언
        l.set_declaration("DECL-2".into());
        push.send(r#"{"type":"subscriptions","rejected":[{"target":"trade:kr:X"}]}"#.into()).unwrap();
        assert!(matches!(next_ev(&mut l).await, Event::Rejected(r) if r.len() == 1));
        // 다시 선언은 다음 next() 안에서 보냄 (실제 루프는 계속 next()를 부름)
        let _ = tokio::time::timeout(Duration::from_millis(200), l.next()).await;
        assert_eq!(tokio::time::timeout(WAIT, got.recv()).await.unwrap().unwrap(), "DECL-2");
    }

    #[tokio::test]
    async fn silent_connection_is_dropped_after_stall_and_reconnected() {
        let (url, _got, _push) = fake_server(true).await;
        let mut a = auth("stall");
        let mut l = Live::new("D".into()).with_url(url, Duration::from_millis(300));
        assert!(matches!(l.ensure(&mut a).await, Some(Ok(()))));
        let t = std::time::Instant::now();
        assert!(matches!(next_ev(&mut l).await, Event::Disconnected));
        assert!(t.elapsed() >= Duration::from_millis(250), "무응답 시간 전에는 끊지 않음");
        assert!(!l.is_connected());
        assert!(l.status().contains("응답 없음"), "{}", l.status());
        // 재연결 시각이 되면 Idle → ensure로 다시 연결
        assert!(matches!(next_ev(&mut l).await, Event::Idle));
        assert!(matches!(l.ensure(&mut a).await, Some(Ok(()))));
    }

    #[tokio::test]
    async fn errors_are_classified() {
        let (url, _got, push) = fake_server(false).await;
        let mut a = auth("err");
        let mut l = Live::new("D".into()).with_url(url, STALL_AFTER);
        l.ensure(&mut a).await.unwrap().unwrap();

        // 종목 단위 오류는 연결 유지
        push.send(r#"{"type":"error","error":{"code":"not-found","message":"ANT"}}"#.into()).unwrap();
        assert!(matches!(next_ev(&mut l).await, Event::Warning(_)));
        assert!(l.is_connected());

        // 허브의 토스 연결 상태
        push.send(r#"{"type":"hub","upstream":"down"}"#.into()).unwrap();
        assert!(matches!(next_ev(&mut l).await, Event::Upstream(false)));
        assert!(l.upstream_down() && l.status().contains("허브"), "{}", l.status());
        push.send(r#"{"type":"hub","upstream":"up"}"#.into()).unwrap();
        assert!(matches!(next_ev(&mut l).await, Event::Upstream(true)));
        assert!(!l.upstream_down());

        // 토큰 무효 → 끊고 1초 뒤 재연결, 그때 토큰을 버림
        push.send(r#"{"type":"error","error":{"code":"auth-revoked"}}"#.into()).unwrap();
        assert!(matches!(next_ev(&mut l).await, Event::Disconnected));
        assert!(!l.is_connected() && l.invalidate);
        assert!(l.status().contains("토큰이 무효"), "{}", l.status());
    }

    #[tokio::test]
    async fn background_lends_state_and_returns_it() {
        let mut bg: Background<u32, String> = Background::new(1);
        assert_eq!(bg.state().copied(), Some(1));
        assert!(bg.start(|n| async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            (n + 1, format!("done {n}"))
        }));
        assert!(bg.busy() && bg.state().is_none(), "빌려 준 동안은 쓸 수 없음");
        assert!(!bg.start(|n| async move { (n, String::new()) }), "돌고 있으면 새로 시작하지 않음");
        // done()이 다른 분기에 취소돼도 결과를 잃지 않음
        assert!(tokio::time::timeout(Duration::from_millis(5), bg.done()).await.is_err());
        assert_eq!(bg.done().await, "done 1");
        assert_eq!(bg.state().copied(), Some(2));
        assert!(!bg.busy());
        assert!(tokio::time::timeout(Duration::from_millis(20), bg.done()).await.is_err(), "조회가 없으면 기다리기만");
    }

    #[tokio::test]
    async fn quick_close_backs_off_and_stable_connection_resets() {
        let (url, _got, push) = fake_server(false).await;
        let mut a = auth("backoff");
        let mut l = Live::new("D".into()).with_url(url, STALL_AFTER);
        l.ensure(&mut a).await.unwrap().unwrap();
        push.send("CLOSE".into()).unwrap();
        assert!(matches!(next_ev(&mut l).await, Event::Disconnected));
        assert!(l.status().contains("1초 후 재연결"), "{}", l.status());
        assert_eq!(l.backoff, 2, "곧바로 끊기면 백오프가 늘어남");
        assert!(l.retry_at > Instant::now(), "닫히자마자 다시 붙지 않음");
        // 오래 버틴 연결이 끊기면 처음부터
        l.ensure(&mut a).await.unwrap_or(Ok(())).unwrap();
        tokio::time::sleep_until(l.retry_at).await;
        l.ensure(&mut a).await.unwrap().unwrap();
        l.connected_at = Instant::now() - STABLE_AFTER;
        push.send("CLOSE".into()).unwrap();
        assert!(matches!(next_ev(&mut l).await, Event::Disconnected));
        assert_eq!(l.backoff, 2);
        assert!(l.status().contains("1초 후 재연결"), "{}", l.status());
    }
}

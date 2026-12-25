//! 통합 테스트용 모의 HTTP 서버. 배포 바이너리에는 들어가지 않는다.
//!
//! 각 크레이트의 `#[cfg(test)]`에서 불러 쓴다:
//! `#[cfg(test)] #[path = "../../../tests/support/mock_http.rs"] mod mock_http;`
//!
//! 경로(`"POST /api/v1/orders"`)나 키움 TR(`"kt10000"`)마다 응답을 순서대로 정해 두면 요청이 올 때마다
//! 하나씩 꺼내 주고, 마지막 응답은 계속 되풀이한다. 받은 요청은 전부 기록하므로 "몇 번 보냈는지"와
//! "본문이 무엇이었는지"를 그대로 확인할 수 있다. 정하지 않은 요청에는 501을 준다.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone)]
pub struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
    delay: Duration,
    cut: Cut,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Cut {
    No,
    /// 요청을 다 받고 아무 응답 없이 연결을 끊는다
    BeforeReply,
    /// 헤더와 본문 절반만 보내고 끊는다
    MidBody,
}

impl Reply {
    pub fn json(status: u16, body: Value) -> Self {
        Self::text(status, &body.to_string())
    }

    pub fn text(status: u16, body: &str) -> Self {
        Self { status, headers: Vec::new(), body: body.into(), delay: Duration::ZERO, cut: Cut::No }
    }

    /// 토스 성공 응답 `{"result": ...}`
    pub fn result(v: Value) -> Self {
        Self::json(200, json!({ "result": v }))
    }

    /// 토스 오류 응답 `{"error": {"code", "message"}}`
    pub fn error(status: u16, code: &str) -> Self {
        Self::json(status, json!({"error": {"code": code, "message": "모의 오류"}}))
    }

    pub fn disconnect() -> Self {
        Self { cut: Cut::BeforeReply, ..Self::text(200, "") }
    }

    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    /// 이만큼 기다렸다가 답한다
    pub fn delayed(mut self, d: Duration) -> Self {
        self.delay = d;
        self
    }

    /// 본문을 절반만 보내고 끊는다
    pub fn truncated(mut self) -> Self {
        self.cut = Cut::MidBody;
        self
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    /// 쿼리를 뺀 경로
    pub path: String,
    pub query: String,
    /// 이름은 소문자
    pub headers: HashMap<String, String>,
    pub body: String,
}

impl Request {
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |s| s.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("본문이 JSON이 아님 ({e}): {}", self.body))
    }

    fn matches(&self, key: &str) -> bool {
        key == format!("{} {}", self.method, self.path) || key == self.header("api-id")
    }
}

#[derive(Default)]
struct State {
    routes: HashMap<String, VecDeque<Reply>>,
    seen: Vec<Request>,
}

pub struct MockServer {
    pub base: String,
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockServer {
    pub async fn start() -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let l = TcpListener::bind("127.0.0.1:0").await.expect("모의 서버 포트");
        let base = format!("http://{}", l.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                // 지연 응답 중에도 다음 요청을 받을 수 있게 연결마다 따로 처리한다
                tokio::spawn(serve(s, shared.clone()));
            }
        });
        Self { base, state, task }
    }

    /// `key`: `"GET /api/v1/orders"` 또는 키움 `api-id`. 같은 키를 다시 부르면 새 응답 목록으로 바꾼다
    pub fn on(&self, key: &str, replies: impl IntoIterator<Item = Reply>) -> &Self {
        let replies: VecDeque<Reply> = replies.into_iter().collect();
        assert!(!replies.is_empty(), "{key}: 응답이 하나는 있어야 함");
        self.state.lock().unwrap().routes.insert(key.into(), replies);
        self
    }

    pub fn seen(&self) -> Vec<Request> {
        self.state.lock().unwrap().seen.clone()
    }

    /// 이 키로 받은 요청들 (받은 순서)
    pub fn requests(&self, key: &str) -> Vec<Request> {
        self.seen().into_iter().filter(|r| r.matches(key)).collect()
    }

    pub fn count(&self, key: &str) -> usize {
        self.requests(key).len()
    }
}

async fn serve(mut s: TcpStream, state: Arc<Mutex<State>>) {
    let Some(req) = read_request(&mut s).await else { return };
    let reply = {
        let mut st = state.lock().unwrap();
        let key = st.routes.keys().find(|k| req.matches(k)).cloned();
        st.seen.push(req);
        match key.and_then(|k| st.routes.get_mut(&k)) {
            Some(q) if q.len() > 1 => q.pop_front().unwrap(),
            Some(q) => q[0].clone(),
            None => Reply::text(501, "모의 서버에 정하지 않은 요청"),
        }
    };
    tokio::time::sleep(reply.delay).await;
    if reply.cut == Cut::BeforeReply {
        return;
    }
    let mut head = format!(
        "HTTP/1.1 {} Mock\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
        reply.status,
        reply.body.len()
    );
    for (k, v) in &reply.headers {
        head += &format!("{k}: {v}\r\n");
    }
    head += "\r\n";
    let body = reply.body.as_bytes();
    let body = if reply.cut == Cut::MidBody { &body[..body.len() / 2] } else { body };
    let _ = s.write_all(&[head.as_bytes(), body].concat()).await;
    let _ = s.shutdown().await;
}

async fn read_request(s: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let split = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        match s.read(&mut chunk).await {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => return None,
        }
    };
    let head = String::from_utf8_lossy(&buf[..split]).to_string();
    let mut body = buf.split_off(split + 4);
    let mut lines = head.lines();
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_string(), first.next()?);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let headers: HashMap<String, String> =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.to_lowercase(), v.trim().to_string())).collect();
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    while body.len() < len {
        match s.read(&mut chunk).await {
            Ok(n) if n > 0 => body.extend_from_slice(&chunk[..n]),
            _ => return None,
        }
    }
    let body = String::from_utf8_lossy(&body).to_string();
    Some(Request { method, path: path.into(), query: query.into(), headers, body })
}

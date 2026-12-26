//! stdio JSON-RPC 처리: 줄 읽기, 요청별 태스크, 취소(`notifications/cancelled`), 응답 쓰기
//!
//! 요청 하나가 느리거나 멈추거나 패닉해도 다른 요청과 입력 읽기는 계속된다.
//!   - 취소된 요청은 하던 일을 바로 멈추고, 규격대로 응답을 보내지 않는다
//!   - 패닉한 요청에는 오류 응답을 보낸다 (응답이 없으면 클라이언트가 시간 초과까지 기다린다)
//!   - 입력이 닫히면 진행 중인 요청의 응답을 기다렸다가 끝내고, 출력이 닫히면 바로 끝낸다

use std::{collections::HashMap, future::Future, time::Duration};

use anyhow::Result;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::mpsc,
    task::{AbortHandle, Id, JoinError, JoinSet},
};

pub fn ok(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn err(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message.into() } })
}

/// 응답을 기다리는 요청 하나
struct Running {
    id: Value,
    task: AbortHandle,
    /// 규격상 `initialize`는 취소할 수 없다
    cancellable: bool,
}

/// 진행 중인 요청들. 취소한 요청은 `running`에서 빠지므로, 그 사이 끝났더라도 응답이 나가지 않는다
#[derive(Default)]
struct Requests {
    tasks: JoinSet<Value>,
    running: HashMap<Id, Running>,
}

impl Requests {
    fn start(&mut self, id: Value, cancellable: bool, work: impl Future<Output = Value> + Send + 'static) {
        let task = self.tasks.spawn(work);
        self.running.insert(task.id(), Running { id, task, cancellable });
    }

    /// 모르는 id나 이미 끝난 요청이면 아무것도 하지 않는다
    fn cancel(&mut self, id: &Value) {
        self.running.retain(|_, r| {
            let hit = r.cancellable && r.id == *id;
            if hit {
                r.task.abort();
            }
            !hit
        });
    }

    /// 끝난 태스크 → 보낼 응답 (취소된 요청이면 None)
    fn finish(&mut self, done: Result<(Id, Value), JoinError>) -> Option<Value> {
        match done {
            Ok((task, resp)) => self.running.remove(&task).map(|_| resp),
            Err(e) => {
                let r = self.running.remove(&e.id())?;
                Some(err(&r.id, -32603, "내부 오류로 요청을 처리하지 못했습니다 (자세한 내용은 서버의 stderr)"))
            }
        }
    }
}

/// `input`이 닫힐 때까지 요청을 처리한다. 닫힌 뒤에는 남은 응답을 최대 `drain`까지 기다린다
pub async fn serve<R, W, H, F>(input: R, mut output: W, drain: Duration, handler: H) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
    H: Fn(Value, String, Value) -> F,
    F: Future<Output = Value> + Send + 'static,
{
    // 쓰기는 한 태스크로 직렬화 (동시에 끝난 응답이 섞이지 않도록). 클라이언트가 늦게 읽어도 요청 처리는 막히지 않는다
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        while let Some(v) = rx.recv().await {
            let mut line = v.to_string();
            line.push('\n');
            if output.write_all(line.as_bytes()).await.is_err() || output.flush().await.is_err() {
                break;
            }
        }
    });

    let mut input = BufReader::new(input);
    let mut reqs = Requests::default();
    // 다른 갈래가 먼저 끝나 읽기가 중단돼도 읽던 줄은 여기 남아 있어 이어 읽는다
    let mut line = Vec::new();
    loop {
        tokio::select! {
            n = input.read_until(b'\n', &mut line) => {
                n?;
                if line.is_empty() {
                    break;
                }
                if let Some(resp) = receive(&mut reqs, &line, &handler) {
                    let _ = tx.send(resp);
                }
                line.clear();
            }
            Some(done) = reqs.tasks.join_next_with_id() => {
                if let Some(resp) = reqs.finish(done) {
                    let _ = tx.send(resp);
                }
            }
            _ = tx.closed() => return Ok(()), // 응답을 받을 쪽이 없음. 남은 태스크는 reqs와 함께 멈춘다
        }
    }

    let rest = async {
        while let Some(done) = reqs.tasks.join_next_with_id().await {
            if let Some(resp) = reqs.finish(done) {
                let _ = tx.send(resp);
            }
        }
    };
    tokio::select! {
        _ = tokio::time::timeout(drain, rest) => {}
        _ = tx.closed() => {}
    }
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(5), writer).await;
    Ok(())
}

/// 받은 줄 하나를 처리한다. 바로 보낼 응답이 있으면 돌려준다
fn receive<H, F>(reqs: &mut Requests, line: &[u8], handler: &H) -> Option<Value>
where
    H: Fn(Value, String, Value) -> F,
    F: Future<Output = Value> + Send + 'static,
{
    if line.trim_ascii().is_empty() {
        return None;
    }
    // UTF-8이 아닌 줄도 여기서 걸러진다 (그 줄만 버리고 서버는 계속)
    let mut msg: Value = match serde_json::from_slice(line) {
        Ok(v) => v,
        Err(e) => return Some(err(&Value::Null, -32700, format!("Parse error: {e}"))),
    };
    // method가 없으면 클라이언트가 보낸 응답이다. 이 서버는 요청을 보내지 않으므로 무시
    let method = msg["method"].as_str()?.to_owned();
    let Some(id) = msg.get("id").cloned() else {
        if method == "notifications/cancelled" {
            reqs.cancel(&msg["params"]["requestId"]);
        }
        return None; // 알림에는 응답하지 않는다
    };
    let work = handler(id.clone(), method.clone(), msg["params"].take());
    reqs.start(id, method != "initialize", work);
    None
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    use tokio::io::{duplex, DuplexStream, Lines, ReadHalf, WriteHalf};

    use super::*;

    /// 살아 있는 동안 세어지는 표시: 취소된 요청의 작업이 정말 멈췄는지 본다
    struct Alive(Arc<AtomicUsize>);

    impl Alive {
        fn new(n: &Arc<AtomicUsize>) -> Self {
            n.fetch_add(1, Ordering::SeqCst);
            Self(n.clone())
        }
    }

    impl Drop for Alive {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct Client {
        tx: WriteHalf<DuplexStream>,
        rx: Lines<BufReader<ReadHalf<DuplexStream>>>,
        alive: Arc<AtomicUsize>,
        server: tokio::task::JoinHandle<Result<()>>,
    }

    /// method가 `hang`·`initialize`면 끝나지 않고, `slow`는 1초 뒤, `panic`은 패닉, 나머지는 바로 답하는 서버
    fn start(drain: Duration) -> Client {
        let (ours, theirs) = duplex(64 * 1024);
        let (rx, tx) = tokio::io::split(ours);
        let (input, output) = tokio::io::split(theirs);
        let alive = Arc::new(AtomicUsize::new(0));
        let count = alive.clone();
        let server = tokio::spawn(serve(input, output, drain, move |id, method, params| {
            let alive = Alive::new(&count);
            async move {
                let _alive = alive;
                match method.as_str() {
                    "hang" => std::future::pending().await,
                    "slow" | "initialize" => tokio::time::sleep(Duration::from_secs(1)).await,
                    "panic" => panic!("테스트 패닉"),
                    _ => {}
                }
                ok(&id, params)
            }
        }));
        Client { tx, rx: BufReader::new(rx).lines(), alive, server }
    }

    impl Client {
        async fn send(&mut self, v: Value) {
            self.tx.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        }

        async fn request(&mut self, id: Value, method: &str) {
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": method})).await;
        }

        async fn cancel(&mut self, id: Value) {
            let params = json!({"requestId": id, "reason": "사용자 취소"});
            self.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": params})).await;
        }

        async fn reply(&mut self) -> Value {
            serde_json::from_str(&self.rx.next_line().await.unwrap().expect("응답이 있어야 함")).unwrap()
        }
    }

    const DRAIN: Duration = Duration::from_secs(10);

    #[tokio::test(start_paused = true)]
    async fn cancelled_request_stops_without_a_reply_and_others_continue() {
        let mut c = start(DRAIN);
        c.request(json!(1), "hang").await;
        c.request(json!("1"), "slow").await; // 문자열 "1"은 숫자 1과 다른 요청
        c.request(json!(2), "ping").await;
        assert_eq!(c.reply().await["id"], 2, "멈춘 요청이 다른 요청을 막지 않음");
        c.cancel(json!(1)).await;
        assert_eq!(c.reply().await["id"], "1");
        assert_eq!(c.alive.load(Ordering::SeqCst), 0, "취소한 작업이 계속 돌고 있음");
        // 끝난 요청과 모르는 요청의 취소는 무시한다
        c.cancel(json!(2)).await;
        c.cancel(json!(99)).await;
        c.request(json!(3), "ping").await;
        assert_eq!(c.reply().await["id"], 3);
    }

    #[tokio::test(start_paused = true)]
    async fn initialize_cannot_be_cancelled() {
        let mut c = start(DRAIN);
        c.request(json!(1), "initialize").await;
        c.cancel(json!(1)).await;
        assert_eq!(c.reply().await["id"], 1);
    }

    #[tokio::test(start_paused = true)]
    async fn finished_but_unsent_reply_is_dropped_when_cancelled() {
        let mut reqs = Requests::default();
        reqs.start(json!(1), true, async { ok(&json!(1), json!({})) });
        let done = reqs.tasks.join_next_with_id().await.unwrap();
        reqs.cancel(&json!(1));
        assert!(reqs.finish(done).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn panic_and_bad_lines_do_not_stop_the_server() {
        let mut c = start(DRAIN);
        c.request(json!(1), "panic").await;
        let r = c.reply().await;
        assert_eq!((&r["id"], &r["error"]["code"]), (&json!(1), &json!(-32603)));
        c.tx.write_all(b"\n{oops\n\xff\xfe\n").await.unwrap();
        for _ in 0..2 {
            assert_eq!(c.reply().await["error"]["code"], -32700);
        }
        c.request(json!(2), "ping").await;
        assert_eq!(c.reply().await["id"], 2);
    }

    #[tokio::test(start_paused = true)]
    async fn line_split_by_another_reply_is_still_read_whole() {
        let mut c = start(DRAIN);
        c.request(json!(1), "slow").await;
        c.tx.write_all(b"{\"id\":2,\"meth").await.unwrap();
        assert_eq!(c.reply().await["id"], 1);
        c.tx.write_all(b"od\":\"ping\"}\n").await.unwrap();
        assert_eq!(c.reply().await["id"], 2);
    }

    #[tokio::test(start_paused = true)]
    async fn closing_input_drains_replies_but_not_forever() {
        let mut c = start(DRAIN);
        c.request(json!(1), "slow").await;
        c.request(json!(2), "hang").await;
        c.tx.shutdown().await.unwrap();
        assert_eq!(c.reply().await["id"], 1);
        assert!(c.rx.next_line().await.unwrap().is_none());
        c.server.await.unwrap().unwrap();
        assert_eq!(c.alive.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn server_ends_when_nobody_reads_replies() {
        let (mut tx, input) = duplex(1024);
        let (output, reader) = duplex(1024);
        drop(reader);
        let server = tokio::spawn(serve(input, output, DRAIN, |id, _, _| async move { ok(&id, json!({})) }));
        tx.write_all(b"{\"id\":1,\"method\":\"ping\"}\n").await.unwrap();
        // 입력은 열려 있어도 끝나야 한다
        tokio::time::timeout(DRAIN, server).await.unwrap().unwrap().unwrap();
    }
}

//! 두 주문 CLI가 똑같이 지켜야 하는 규칙 (`docs/order-safety.md`)을 모의 서버로 확인한다.
//! `toss-order`·`kiwoom-order`가 [`Cli`]만 구현하고 [`check_all`]을 부른다. 규칙을 바꾸면 여기 한 곳만 고친다.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Result;
use tossinvest_core::order_lookup::Lookup;
use tossinvest_core::order_safety::{Action, Journal, Record, State};

use crate::mock_http::{MockServer, Reply};

/// 테스트의 요청 시간 제한. 모의 서버의 늦은 응답은 이보다 길다
pub const TIMEOUT: Duration = Duration::from_millis(300);

pub trait Cli {
    /// 매수 요청이 가는 곳 (모의 서버 키)
    const BUY: &'static str;
    const SELL: &'static str;
    const CANCEL: &'static str;
    /// 모의 서버의 공통 준비 (토큰 발급 등)
    fn prepare(_: &MockServer) {}
    /// 접수 응답과 그 주문번호
    fn accepted() -> (Reply, &'static str);
    /// 증권사가 이유를 밝혀 거절한 응답
    fn rejected() -> Reply;
    /// 이 증권사에만 있는 '처리 여부를 알 수 없는' 응답
    fn own_unclear() -> Vec<(&'static str, Reply)>;
    /// 주문 전송 함수를 그대로 부른다 (확인 화면 다음 단계). 취소면 `qty`는 무시
    async fn send(base: &str, j: &Journal, action: Action, symbol: &str, qty: u64) -> Result<String>;
}

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("order-rules-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Self(d)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn nothing(_: Record) -> Result<Lookup> {
    Ok(Lookup::default())
}

fn states(j: &Journal) -> Vec<State> {
    j.records().unwrap().iter().map(|r| r.state).collect()
}

async fn setup<C: Cli>() -> (MockServer, TempDir, Journal) {
    let d = TempDir::new();
    let j = Journal::at(&d.0, "test-order", "status");
    let s = MockServer::start().await;
    C::prepare(&s);
    (s, d, j)
}

pub async fn check_all<C: Cli>() {
    accepted_is_recorded::<C>().await;
    rejected_can_be_sent_again::<C>().await;
    unclear_is_sent_once_and_blocks::<C>().await;
    unreachable_server_does_not_block::<C>().await;
    unclear_cancel_can_be_repeated::<C>().await;
    nothing_is_sent_without_a_record::<C>().await;
}

async fn accepted_is_recorded<C: Cli>() {
    let (s, _d, j) = setup::<C>().await;
    let (reply, id) = C::accepted();
    s.on(C::BUY, [reply]);
    for n in 1..=2 {
        assert_eq!(C::send(&s.base, &j, Action::Buy, "005930", 1).await.unwrap(), id);
        assert_eq!(s.count(C::BUY), n, "접수된 뒤에는 같은 주문을 또 낼 수 있음");
    }
    assert_eq!(states(&j), [State::Accepted; 2]);
    assert_eq!(j.records().unwrap()[0].body, s.requests(C::BUY)[0].json(), "보낸 본문 그대로 기록");
}

async fn rejected_can_be_sent_again<C: Cli>() {
    let (s, _d, j) = setup::<C>().await;
    s.on(C::BUY, [C::rejected(), C::accepted().0]);
    let e = format!("{:#}", C::send(&s.base, &j, Action::Buy, "005930", 1).await.unwrap_err());
    assert!(e.contains("거절했습니다") && !e.contains("접수됐을 수"), "{e}");
    assert_eq!(s.count(C::BUY), 1, "거절돼도 자동으로 다시 보내지 않음");
    C::send(&s.base, &j, Action::Buy, "005930", 1).await.unwrap();
    assert_eq!(states(&j), [State::Rejected, State::Accepted]);
}

async fn unclear_is_sent_once_and_blocks<C: Cli>() {
    let mut cases = vec![
        ("응답 없이 끊김", Reply::disconnect()),
        ("시간 초과", C::accepted().0.delayed(TIMEOUT * 4)),
        ("본문이 잘림", C::accepted().0.truncated()),
        ("502", Reply::text(502, "Bad Gateway")),
        ("해석할 수 없는 200", Reply::text(200, "<html>")),
        ("주문번호 없는 200", Reply::text(200, "{}")),
    ];
    cases.extend(C::own_unclear());
    for (name, reply) in cases {
        let (s, _d, j) = setup::<C>().await;
        s.on(C::BUY, [reply, C::accepted().0]);
        s.on(C::SELL, [C::accepted().0]);
        let e = format!("{:#}", C::send(&s.base, &j, Action::Buy, "005930", 1).await.unwrap_err());
        assert!(e.contains("접수됐을 수") && e.contains("test-order resolve 1"), "{name}: {e}");
        assert!(!e.contains("거절했습니다"), "{name}: {e}");
        assert_eq!((s.count(C::BUY), states(&j)), (1, vec![State::Unknown]), "{name}: 한 번만 보냄");

        // 수량을 바꿔도 같은 종목·방향이면 보내지 않는다
        let e = format!("{:#}", C::send(&s.base, &j, Action::Buy, "005930", 2).await.unwrap_err());
        assert!(e.contains("보내지 않았습니다") && e.contains("#1"), "{name}: {e}");
        assert_eq!(s.count(C::BUY), 1, "{name}: 막힌 주문이 나감");

        // 확인을 거부하면 그대로 막혀 있고, 확인하면 풀린다
        j.resolve(&["1".into()], nothing, |_| Ok(false)).await.unwrap();
        assert!(C::send(&s.base, &j, Action::Buy, "005930", 1).await.is_err(), "{name}");
        // 다른 종목과 반대 방향은 막지 않는다
        C::send(&s.base, &j, Action::Buy, "000660", 1).await.unwrap();
        C::send(&s.base, &j, Action::Sell, "005930", 1).await.unwrap();
        j.resolve(&["1".into()], nothing, |_| Ok(true)).await.unwrap();
        C::send(&s.base, &j, Action::Buy, "005930", 1).await.unwrap();
        assert_eq!(s.count(C::BUY), 3, "{name}");
    }
}

async fn unreachable_server_does_not_block<C: Cli>() {
    let (s, _d, j) = setup::<C>().await;
    s.on(C::BUY, [C::accepted().0]);
    // 아무도 듣지 않는 포트: 연결 자체가 안 되므로 주문이 나가지 않은 것이 확실하다
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let e = format!("{:#}", C::send(&format!("http://{port}"), &j, Action::Buy, "005930", 1).await.unwrap_err());
    assert!(e.contains("보내지 않았습니다") && !e.contains("접수됐을 수"), "{e}");
    C::send(&s.base, &j, Action::Buy, "005930", 1).await.unwrap();
    assert_eq!(states(&j), [State::NotSent, State::Accepted]);
}

async fn unclear_cancel_can_be_repeated<C: Cli>() {
    let (s, _d, j) = setup::<C>().await;
    s.on(C::CANCEL, [Reply::disconnect(), C::accepted().0]);
    s.on(C::BUY, [C::accepted().0]);
    let e = format!("{:#}", C::send(&s.base, &j, Action::Cancel, "005930", 0).await.unwrap_err());
    assert!(e.contains("접수됐을 수") && !e.contains("resolve"), "{e}");
    assert_eq!(s.count(C::CANCEL), 1);
    C::send(&s.base, &j, Action::Cancel, "005930", 0).await.unwrap();
    C::send(&s.base, &j, Action::Buy, "005930", 1).await.unwrap();
}

async fn nothing_is_sent_without_a_record<C: Cli>() {
    let (s, d, _) = setup::<C>().await;
    s.on(C::BUY, [C::accepted().0]).on(C::CANCEL, [C::accepted().0]);
    // 폴더가 있어야 할 자리에 파일이 있어 기록할 수 없음
    std::fs::write(d.0.join("file"), "").unwrap();
    let j = Journal::at(&d.0.join("file"), "test-order", "status");
    let e = format!("{:#}", C::send(&s.base, &j, Action::Buy, "005930", 1).await.unwrap_err());
    assert!(e.contains("보내지 않았습니다"), "{e}");
    assert_eq!(s.count(C::BUY), 0);
    // 취소는 위험을 줄이는 요청이라 기록하지 못해도 보낸다
    C::send(&s.base, &j, Action::Cancel, "005930", 0).await.unwrap();
}

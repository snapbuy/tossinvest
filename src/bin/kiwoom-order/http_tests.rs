//! 모의 HTTP 서버로 토큰·주문·조회의 재시도 규칙을 확인하는 통합 테스트.
//! 부분 체결은 `sdma.rs`의 가짜 증권사 테스트가 다룬다.

use std::time::Duration;

use serde_json::{json, Value};
use toss_ticker::kiwoom::{Config, TokenManager};
use toss_ticker::order_safety::{Action, Journal};

use crate::{
    api::{kr_holdings, us_holdings},
    mock_http::{MockServer, Reply, Request},
    order::{order_call, parse, send, Side},
    order_rules::TempDir,
};

const TOKEN: &str = "POST /oauth2/token";
const BUY: &str = "kt10000";
const HOLDINGS: &str = "kt00018";
const TIMEOUT: Duration = Duration::from_millis(400);

fn token(t: &str) -> Reply {
    Reply::json(200, json!({"return_code": 0, "token": t, "expires_dt": "20991231235959"}))
}

fn rejected(code: i64, msg: &str) -> Reply {
    Reply::json(200, json!({"return_code": code, "return_msg": msg}))
}

fn invalid_token() -> Reply {
    rejected(3, "인증에 실패했습니다[8005:Token이 유효하지 않습니다]")
}

fn accepted() -> Reply {
    Reply::json(200, json!({"return_code": 0, "ord_no": "0000138"}))
}

fn holdings(codes: &[&str]) -> Reply {
    let rows: Vec<Value> = codes.iter().map(|c| json!({"stk_cd": c, "trde_able_qty": "2"})).collect();
    Reply::json(200, json!({"return_code": 0, "acnt_evlt_remn_indv_tot": rows}))
}

async fn server() -> (MockServer, TokenManager) {
    let s = MockServer::start().await;
    s.on(TOKEN, [token("tok-1"), token("tok-2")]).on(BUY, [accepted()]);
    let cfg = Config { app_key: "k".into(), secret_key: "s".into(), mock: false, detect_server: false };
    let t = TokenManager::with_base_timeout(cfg, &s.base, TIMEOUT);
    (s, t)
}

async fn buy(t: &TokenManager) -> Result<String, String> {
    let args: Vec<String> = ["005930", "3", "-p", "70000"].map(String::from).into();
    let call = order_call(&parse(Side::Buy, &args).unwrap(), None, 3);
    let dir = TempDir::new();
    let j = Journal::at(&dir.0, "kiwoom-order", "status");
    send(t, &j, Action::Buy, "005930", "테스트".into(), &call).await.map_err(|e| format!("{e:#}"))
}

fn bearers(reqs: &[Request]) -> Vec<&str> {
    reqs.iter().map(|r| r.header("authorization")).collect()
}

// ───────────────────────── 인증 만료 ─────────────────────────

#[tokio::test]
async fn invalid_token_is_refreshed_and_the_same_order_sent_once_more() {
    let (s, t) = server().await;
    s.on(BUY, [invalid_token(), accepted()]);
    assert_eq!(buy(&t).await.unwrap(), "0000138");
    let sent = s.requests(BUY);
    assert_eq!(bearers(&sent), ["Bearer tok-1", "Bearer tok-2"]);
    let want = json!({"dmst_stex_tp": "KRX", "stk_cd": "005930", "ord_qty": "3", "ord_uv": "70000",
        "trde_tp": "0", "cond_uv": ""});
    assert_eq!([sent[0].json(), sent[1].json()], [want.clone(), want]);
}

#[tokio::test]
async fn token_still_invalid_after_refresh_stops() {
    let (s, t) = server().await;
    s.on(BUY, [invalid_token()]);
    assert!(buy(&t).await.is_err());
    assert_eq!((s.count(BUY), s.count(TOKEN)), (2, 2));
}

#[tokio::test]
async fn order_is_not_sent_when_no_token_can_be_issued() {
    for reply in [Reply::text(503, "점검"), Reply::disconnect(), token("tok").delayed(TIMEOUT * 3)] {
        let (s, t) = server().await;
        s.on(TOKEN, [reply]);
        let e = buy(&t).await.unwrap_err();
        assert!(e.contains("주문을 보내지 않았습니다"), "{e}");
        assert_eq!(s.count(BUY), 0);
    }
}

// ───────────────────────── 429·호출 한도 ─────────────────────────

const LIMIT: &str = "[1700:허용된 요청 개수를 초과하였습니다]";

#[tokio::test]
async fn order_is_not_resent_on_rate_limit() {
    for reply in [
        rejected(5, LIMIT),
        Reply::json(429, json!({"return_code": 5, "return_msg": LIMIT})),
        Reply::text(429, "Too Many Requests"),
    ] {
        let (s, t) = server().await;
        s.on(BUY, [reply, accepted()]);
        assert!(buy(&t).await.is_err());
        assert_eq!(s.count(BUY), 1);
    }
}

#[tokio::test]
async fn query_is_retried_on_rate_limit() {
    let (s, t) = server().await;
    s.on(HOLDINGS, [rejected(5, LIMIT), holdings(&["A005930"])]);
    let v = kr_holdings(&t).await.unwrap();
    assert_eq!(v["acnt_evlt_remn_indv_tot"].as_array().unwrap().len(), 1);
    let seen = s.requests(HOLDINGS);
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].json(), seen[1].json());
}

// ───────────────────────── 지연·끊김 ─────────────────────────

#[tokio::test]
async fn order_without_a_usable_reply_is_unknown_and_never_resent() {
    for (what, reply) in [
        ("지연", accepted().delayed(TIMEOUT * 3)),
        ("응답 없이 끊김", Reply::disconnect()),
        ("본문 중간에 끊김", accepted().truncated()),
        ("502", Reply::text(502, "bad gateway")),
    ] {
        let (s, t) = server().await;
        s.on(BUY, [reply, accepted()]);
        let e = buy(&t).await.unwrap_err();
        assert!(e.contains("접수됐을 수") && !e.contains("거절했습니다"), "{what}: {e}");
        assert_eq!(s.count(BUY), 1, "{what}: 한 번만 보내야 함");
    }
}

// ───────────────────────── 이어받기·중복 응답 ─────────────────────────

#[tokio::test]
async fn paged_holdings_are_joined_and_a_failed_page_is_an_error() {
    let more = |r: Reply| r.header("cont-yn", "Y").header("next-key", "k1");
    let (s, t) = server().await;
    s.on(HOLDINGS, [more(holdings(&["A005930"])), holdings(&["A000660"])]);
    let v = kr_holdings(&t).await.unwrap();
    let codes: Vec<_> = v["acnt_evlt_remn_indv_tot"].as_array().unwrap().iter().map(|r| &r["stk_cd"]).collect();
    assert_eq!(codes, ["A005930", "A000660"]);
    let seen = s.requests(HOLDINGS);
    assert_eq!((seen[0].header("cont-yn"), seen[0].header("next-key")), ("", ""));
    assert_eq!((seen[1].header("cont-yn"), seen[1].header("next-key")), ("Y", "k1"));

    // 뒤쪽을 못 받았는데 앞쪽만으로 "전부"라고 하면 매도 수량이 틀린다
    s.on(HOLDINGS, [more(holdings(&["A005930"])), Reply::disconnect()]);
    assert!(kr_holdings(&t).await.is_err());
}

#[tokio::test]
async fn server_repeating_the_same_page_forever_is_an_error() {
    let (s, t) = server().await;
    let row = json!({"return_code": 0, "result_list": [{"stk_cd": "IBM", "sell_alowq": "2"}]});
    s.on("ust21070", [Reply::json(200, row).header("cont-yn", "Y").header("next-key", "k1")]);
    // 같은 줄이 20번 더해진 수량을 돌려주면 안 된다
    assert!(us_holdings(&t).await.is_err());
    assert_eq!(s.count("ust21070"), 20);
}

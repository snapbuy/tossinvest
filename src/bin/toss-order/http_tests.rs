//! 모의 HTTP 서버로 주문 흐름 전체를 돌리는 통합 테스트.
//! 화면 출력이 아니라 서버가 받은 요청(본문·헤더·횟수)을 확인한다.

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use anyhow::Result;
use serde_json::{json, Value};
use tossinvest_analytics::sigma::SigmaTp;
use tossinvest_brokers::auth::{TokenCache, TokenStore};
use tossinvest_core::order_safety::{Action, Intent, Journal, Record, State};

use crate::{
    api::{Api, COND_PATH},
    cli::tests::args,
    lookup::lookup_with,
    mock_http::{MockServer, Reply, Request},
    order::{build_order, cancel_with, place_with},
    order_rules::TempDir,
    sigma::sdma_with,
};

const TOKEN: &str = "POST /oauth2/token";
const ORDERS: &str = "POST /api/v1/orders";
const HOLDINGS: &str = "GET /api/v1/holdings";
const ORDER_1: &str = "GET /api/v1/orders/ord-1";
const TIMEOUT: Duration = Duration::from_millis(400);

fn token(t: &str) -> Reply {
    Reply::json(200, json!({"access_token": t, "expires_in": 3600}))
}

fn holdings(qty: &str, avg: &str) -> Reply {
    Reply::result(json!({"items": [{"symbol": "005930", "quantity": qty, "averagePurchasePrice": avg}]}))
}

fn accepted() -> Reply {
    Reply::result(json!({"orderId": "ord-1", "clientOrderId": "cid-1"}))
}

/// 조회가 모두 정상인 서버. 토큰은 발급할 때마다 tok-1, tok-2로 바뀐다
async fn server() -> MockServer {
    let s = MockServer::start().await;
    s.on(TOKEN, [token("tok-1"), token("tok-2")])
        .on("GET /api/v1/accounts", [Reply::result(json!([{"accountSeq": 7}]))])
        .on("GET /api/v1/stocks", [Reply::result(json!([{"symbol": "005930", "name": "삼성전자"}]))])
        .on("GET /api/v1/prices", [Reply::result(json!([{"symbol": "005930", "lastPrice": "70000"}]))])
        .on("GET /api/v1/buying-power", [Reply::result(json!({"cashBuyingPower": "1000000"}))])
        .on(HOLDINGS, [holdings("2", "70100")])
        .on(ORDERS, [accepted()]);
    s
}

/// 테스트 하나가 쓰는 Api. 주문 기록은 테스트마다 빈 폴더에 남긴다
struct Client {
    api: Api,
    _dir: TempDir,
}

fn client_with(s: &MockServer, store: Option<TokenStore>) -> Client {
    let auth =
        TokenCache::with_store("id".into(), "secret".into(), store).with_token_url(format!("{}/oauth2/token", s.base));
    let dir = TempDir::new();
    let journal = Journal::at(&dir.0, "toss-order", "list");
    Client { api: Api::with_base(&s.base, auth, journal, TIMEOUT).unwrap(), _dir: dir }
}

fn client(s: &MockServer) -> Client {
    client_with(s, None)
}

fn yes(_: &str) -> Result<bool> {
    Ok(true)
}

/// 지정가 매수 `005930 3 -p 70000`을 확인까지 거쳐 보낸다
async fn buy(s: &MockServer) -> Result<()> {
    let a = args("005930 3 -p 70000");
    let (body, summary) = build_order("BUY", &a, "cid-1")?;
    place_with(&mut client(s).api, "BUY", &a, body, summary, yes).await
}

fn buy_body() -> Value {
    json!({"clientOrderId": "cid-1", "symbol": "005930", "side": "BUY", "quantity": "3",
        "orderType": "LIMIT", "price": "70000"})
}

fn bearer(r: &Request) -> &str {
    r.header("authorization")
}

// ───────────────────────── 정상 전송 ─────────────────────────

#[tokio::test]
async fn order_is_sent_once_with_exact_body_and_headers() {
    let s = server().await;
    buy(&s).await.unwrap();
    let sent = s.requests(ORDERS);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].json(), buy_body());
    assert_eq!((bearer(&sent[0]), sent[0].header("x-tossinvest-account")), ("Bearer tok-1", "7"));
    // 계좌 목록은 초당 1회 한도라 한 번만 조회
    assert_eq!((s.count(TOKEN), s.count("GET /api/v1/accounts")), (1, 1));
}

#[tokio::test]
async fn nothing_is_sent_when_the_user_declines() {
    let s = server().await;
    let asked = Cell::new(0);
    let no = |_: &str| {
        asked.set(asked.get() + 1);
        Ok(false)
    };
    let a = args("005930 3 -p 70000");
    let (body, summary) = build_order("BUY", &a, "cid-1").unwrap();
    let mut c = client(&s);
    place_with(&mut c.api, "BUY", &a, body, summary, no).await.unwrap();
    assert_eq!((asked.get(), s.count(ORDERS)), (1, 0));
    assert!(c.api.journal.records().unwrap().is_empty());
}

// ───────────────────────── 인증 만료 ─────────────────────────

#[tokio::test]
async fn expired_token_on_order_is_refreshed_and_resent_with_the_same_key() {
    let s = server().await;
    s.on(ORDERS, [Reply::error(401, "auth-revoked"), accepted()]);
    buy(&s).await.unwrap();
    let sent = s.requests(ORDERS);
    assert_eq!(sent.iter().map(bearer).collect::<Vec<_>>(), ["Bearer tok-1", "Bearer tok-2"]);
    // clientOrderId까지 같은 본문이어야 서버가 중복을 막아 준다
    assert_eq!([sent[0].json(), sent[1].json()], [buy_body(), buy_body()]);
    assert_eq!(s.count(TOKEN), 2);
}

#[tokio::test]
async fn repeated_401_stops_after_one_refresh() {
    let s = server().await;
    s.on(ORDERS, [Reply::error(401, "auth-revoked")]);
    let e = format!("{:#}", buy(&s).await.unwrap_err());
    assert!(e.contains("401"), "{e}");
    assert_eq!((s.count(ORDERS), s.count(TOKEN)), (2, 2));
}

#[tokio::test]
async fn failed_token_refresh_does_not_resend_the_order() {
    let s = server().await;
    s.on(TOKEN, [token("tok-1"), Reply::text(503, "점검")]).on(ORDERS, [Reply::error(401, "auth-revoked")]);
    let e = format!("{:#}", buy(&s).await.unwrap_err());
    assert!(e.contains("토큰 발급 실패"), "{e}");
    assert_eq!(s.count(ORDERS), 1);
}

#[tokio::test]
async fn token_refreshed_by_another_program_is_used_instead_of_issuing() {
    let s = server().await;
    let dir = TempDir::new();
    let store = TokenStore::new(&dir.0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    store.write("id", "old", 3600, now).unwrap();
    let mut c = client_with(&s, Some(store.clone()));
    c.api.account(None).await.unwrap();
    // 다른 프로그램이 새로 발급해 이전 토큰이 끊긴 상황
    store.write("id", "new", 3600, now).unwrap();
    s.on(ORDERS, [Reply::error(401, "auth-revoked"), accepted()]);
    let intent = Intent {
        action: Action::Buy,
        symbol: "005930".into(),
        account: Some(7),
        summary: "테스트".into(),
        body: buy_body(),
    };
    c.api.order(reqwest::Method::POST, "/api/v1/orders", &intent).await.unwrap();
    assert_eq!(s.requests(ORDERS).iter().map(bearer).collect::<Vec<_>>(), ["Bearer old", "Bearer new"]);
    assert_eq!(s.count(TOKEN), 0, "새로 발급하면 다른 프로그램의 토큰이 끊긴다");
}

// ───────────────────────── 429 ─────────────────────────

#[tokio::test]
async fn order_is_not_resent_on_429() {
    let s = server().await;
    s.on(ORDERS, [Reply::error(429, "rate-limited").header("retry-after", "1"), accepted()]);
    let e = format!("{:#}", buy(&s).await.unwrap_err());
    assert!(e.contains("429"), "{e}");
    assert_eq!(s.count(ORDERS), 1);
}

#[tokio::test]
async fn query_waits_for_retry_after_then_succeeds() {
    let s = server().await;
    s.on(HOLDINGS, [Reply::error(429, "rate-limited").header("retry-after", "1"), holdings("2", "70100")]);
    let t = Instant::now();
    let v = client(&s).api.get("/api/v1/holdings", &[("symbol", "005930")], Some(7)).await.unwrap();
    assert_eq!(v["items"][0]["quantity"], "2");
    assert!(t.elapsed() >= Duration::from_secs(1), "{:?}", t.elapsed());
    let seen = s.requests(HOLDINGS);
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|r| r.query == "symbol=005930" && r.header("x-tossinvest-account") == "7"));
}

#[tokio::test]
async fn query_gives_up_after_two_429_retries() {
    let s = server().await;
    s.on(HOLDINGS, [Reply::error(429, "rate-limited").header("retry-after", "1")]);
    assert!(client(&s).api.get("/api/v1/holdings", &[], Some(7)).await.is_err());
    assert_eq!(s.count(HOLDINGS), 3);
}

// ───────────────────────── 지연·끊김 ─────────────────────────

#[tokio::test]
async fn order_without_a_usable_reply_is_never_resent() {
    for (what, reply) in [
        ("지연", accepted().delayed(TIMEOUT * 3)),
        ("응답 없이 끊김", Reply::disconnect()),
        ("본문 중간에 끊김", accepted().truncated()),
        ("502", Reply::text(502, "bad gateway")),
    ] {
        let s = server().await;
        s.on(ORDERS, [reply, accepted()]);
        assert!(buy(&s).await.is_err(), "{what}: 접수된 것으로 처리하면 안 됨");
        assert_eq!(s.count(ORDERS), 1, "{what}: 한 번만 보내야 함");
    }
}

#[tokio::test]
async fn unanswered_order_error_carries_the_client_order_id() {
    let s = server().await;
    s.on(ORDERS, [Reply::disconnect()]);
    let e = format!("{:#}", buy(&s).await.unwrap_err());
    assert!(e.contains("cid-1"), "{e}");
}

#[tokio::test]
async fn cancel_is_not_resent_after_a_disconnect() {
    let s = server().await;
    let path = "POST /api/v1/orders/ord-1/cancel";
    s.on(ORDER_1, [Reply::result(json!({"orderId": "ord-1", "symbol": "005930", "status": "PENDING"}))])
        .on(path, [Reply::disconnect(), accepted()]);
    assert!(cancel_with(&mut client(&s).api, &args("ord-1"), yes).await.is_err());
    assert_eq!(s.count(path), 1);
}

// ───────────────────────── 중복 응답 ─────────────────────────

#[tokio::test]
async fn duplicate_key_conflict_is_reported_not_retried_with_a_new_key() {
    let s = server().await;
    s.on(ORDERS, [Reply::error(409, "request-in-progress"), accepted()]);
    assert!(buy(&s).await.is_err());
    let sent = s.requests(ORDERS);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].json()["clientOrderId"], "cid-1");
}

#[tokio::test]
async fn sell_all_uses_only_the_matching_symbol_once_even_if_rows_repeat() {
    let s = server().await;
    let row = |sym: &str, q: &str| json!({"symbol": sym, "quantity": q});
    s.on(HOLDINGS, [Reply::result(json!({"items": [row("000660", "99"), row("005930", "2"), row("005930", "2")]}))]);
    let a = args("005930 --amount all");
    let (body, summary) = build_order("SELL", &a, "cid-1").unwrap();
    place_with(&mut client(&s).api, "SELL", &a, body, summary, yes).await.unwrap();
    let sent = s.requests(ORDERS);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].json()["quantity"], "2");
}

// ───────────────────────── 부분 체결 (sdma) ─────────────────────────

fn order_state(status: &str, filled: &str) -> Reply {
    Reply::result(json!({"orderId": "ord-1", "status": status, "quantity": "3",
        "execution": {"filledQuantity": filled}}))
}

/// `sdma 005930 3`: 매수 → 체결 확인 → 익절 조건주문
async fn sdma(s: &MockServer) -> (Result<()>, Vec<State>) {
    let sigma = SigmaTp { k: 1.0, std: 2.0, n: 250, from: "2025-01-01".into(), to: "2026-01-01".into(), fee: 0.23 };
    let ms = Duration::from_millis;
    let mut c = client(s);
    let r = sdma_with(&mut c.api, &args("005930 3"), Some(sigma), ms(300), ms(5), yes).await;
    (r, c.api.journal.records().unwrap().iter().map(|r| r.state).collect())
}

fn cond_ok() -> Reply {
    Reply::result(json!({"conditionalOrderId": "cond-1"}))
}

fn cond_key() -> String {
    format!("POST {COND_PATH}")
}

#[tokio::test]
async fn full_fill_after_partial_registers_one_take_profit_for_everything_held() {
    let s = server().await;
    s.on(ORDER_1, [order_state("PARTIALLY_FILLED", "1"), order_state("FILLED", "3")])
        .on(HOLDINGS, [holdings("2", "70100"), holdings("5", "70040")])
        .on(&cond_key(), [cond_ok()]);
    sdma(&s).await.0.unwrap();
    let buy = s.requests(ORDERS);
    assert_eq!(buy.len(), 1);
    let b = buy[0].json();
    assert_eq!((&b["side"], &b["orderType"], &b["quantity"]), (&json!("BUY"), &json!("MARKET"), &json!("3")));
    assert_eq!(s.count(ORDER_1), 2, "일부 체결에서 멈추지 않고 전량 체결까지 기다림");
    let sell = s.requests(&cond_key());
    assert_eq!(sell.len(), 1);
    let b = sell[0].json();
    // 70,040 × 1.0023 × 1.02 = 71,605.1 → 100원 단위로 올림
    assert_eq!(
        (&b["quantity"], &b["orderType"], &b["first"]),
        (&json!("5"), &json!("LIMIT"), &json!({"orderSide": "SELL", "triggerPrice": "71700", "orderPrice": "71700"}))
    );
}

#[tokio::test]
async fn partial_fill_at_the_deadline_covers_only_what_is_held() {
    let s = server().await;
    s.on(ORDER_1, [order_state("PARTIALLY_FILLED", "1")])
        .on(HOLDINGS, [holdings("2", "70100"), holdings("3", "70067")])
        .on(&cond_key(), [cond_ok()]);
    sdma(&s).await.0.unwrap();
    assert_eq!(s.count(ORDERS), 1, "남은 수량을 다시 주문하지 않음");
    let sell = s.requests(&cond_key());
    assert_eq!(sell.len(), 1);
    assert_eq!(sell[0].json()["quantity"], "3");
}

#[tokio::test]
async fn unfilled_buy_does_not_register_a_sell_for_old_shares() {
    let s = server().await;
    s.on(ORDER_1, [order_state("PENDING", "0")]).on(&cond_key(), [cond_ok()]);
    sdma(&s).await.0.unwrap();
    assert_eq!((s.count(ORDERS), s.count(&cond_key())), (1, 0));
}

#[tokio::test]
async fn sdma_does_not_buy_when_current_holdings_are_unknown() {
    let s = server().await;
    // 첫 조회만 실패하고 그 뒤로는 기존 2주가 보인다: 0주에서 2주로 늘어난 것처럼 보이는 상황
    s.on(HOLDINGS, [Reply::text(500, "오류"), holdings("2", "70100")])
        .on(ORDER_1, [order_state("PENDING", "0")])
        .on(&cond_key(), [cond_ok()]);
    let (r, _) = sdma(&s).await;
    assert_eq!((s.count(ORDERS), s.count(&cond_key())), (0, 0));
    assert!(format!("{:#}", r.unwrap_err()).contains("보유수량"));
}

#[tokio::test]
async fn sdma_sends_no_sell_when_the_buy_result_is_unknown() {
    let s = server().await;
    s.on(ORDERS, [Reply::disconnect()]).on(&cond_key(), [cond_ok()]);
    let (r, states) = sdma(&s).await;
    assert!(r.is_err());
    assert_eq!((s.count(ORDERS), s.count(&cond_key())), (1, 0));
    assert_eq!(states, [State::Unknown]);
}

#[tokio::test]
async fn take_profit_registration_is_not_resent_on_timeout() {
    let s = server().await;
    s.on(ORDER_1, [order_state("FILLED", "3")])
        .on(HOLDINGS, [holdings("2", "70100"), holdings("5", "70040")])
        .on(&cond_key(), [cond_ok().delayed(TIMEOUT * 3), cond_ok()]);
    let (r, states) = sdma(&s).await;
    assert!(r.is_err());
    assert_eq!((s.count(ORDERS), s.count(&cond_key())), (1, 1));
    // 매도는 불명으로 남아 확인 전에는 같은 매도를 또 걸 수 없다
    assert_eq!(states, [State::Accepted, State::Unknown]);
}

// ───────────────────────── resolve 전 조회 ─────────────────────────

fn unclear(body: Value, action: Action) -> Record {
    let at = 1_796_907_600; // 2026-12-10T22:00:00+09:00
    let summary = "테스트".to_string();
    let symbol = "005930".to_string();
    Record { no: 1, at, state: State::Unknown, action, symbol, account: Some(7), summary, body, note: String::new() }
}

fn placed(id: &str, at: &str, qty: &str) -> Value {
    json!({"orderId": id, "symbol": "005930", "side": "BUY", "orderType": "LIMIT", "status": "PENDING",
        "price": "70000.0", "quantity": qty, "orderAmount": null, "orderedAt": at, "execution": {"filledQuantity": "0"}})
}

const SOON: &str = "2026-12-10T22:00:03+09:00";

#[tokio::test]
async fn lookup_joins_open_and_closed_orders_of_that_day() {
    let s = server().await;
    let mut sell = placed("o-sell", SOON, "3");
    sell["side"] = json!("SELL");
    s.on(
        "GET /api/v1/orders",
        [
            Reply::result(json!({"orders": [placed("o-1", SOON, "3"), sell], "hasNext": false})),
            // 그 사이 체결돼 종료 목록에도 나온 같은 주문, 그리고 다음 쪽
            Reply::result(json!({"orders": [placed("o-1", SOON, "3")], "hasNext": true, "nextCursor": "c2"})),
            Reply::result(json!({"orders": [placed("o-2", "2026-12-10T09:00:00+09:00", "5")], "hasNext": false})),
        ],
    );
    let r = unclear(buy_body(), Action::Buy);
    let found = lookup_with(&mut client(&s).api, &r).await.unwrap();
    let got: Vec<_> = found.candidates.iter().map(|c| (c.id.as_str(), c.at.unwrap() - r.at as i64, c.same)).collect();
    assert_eq!(got, [("o-1", 3, Some(true)), ("o-2", -13 * 3600, Some(false))]);
    assert!(found.gaps.is_empty());
    let sent = s.requests("GET /api/v1/orders");
    assert!(sent[0].query.contains("status=OPEN") && sent[1].query.contains("status=CLOSED"));
    assert!(sent[2].query.contains("cursor=c2"));
    for q in &sent {
        assert!(q.query.contains("symbol=005930&") && q.query.contains("from=2026-12-10&to=2026-12-10"), "{}", q.query);
        assert_eq!(q.header("x-tossinvest-account"), "7");
    }
    assert_eq!(s.count(ORDERS), 0, "조회만 한다");
}

#[tokio::test]
async fn failed_half_of_a_lookup_is_reported_as_a_gap() {
    let s = server().await;
    let open = Reply::result(json!({"orders": [], "hasNext": false}));
    s.on("GET /api/v1/orders", [open, Reply::error(500, "internal-error")]);
    let found = lookup_with(&mut client(&s).api, &unclear(buy_body(), Action::Buy)).await.unwrap();
    assert!(found.candidates.is_empty());
    assert!(found.gaps.len() == 1 && found.gaps[0].contains("종료된 주문 조회 실패"), "{:?}", found.gaps);
}

#[tokio::test]
async fn conditional_orders_are_looked_up_in_their_own_list() {
    let s = server().await;
    let row = |tp: &str| {
        json!({"conditionalOrderId": tp, "symbol": "005930", "type": "SINGLE", "status": "WATCHING",
            "quantity": "3", "createdAt": SOON, "first": {"orderSide": "SELL", "triggerPrice": tp}, "second": null})
    };
    s.on(
        &format!("GET {COND_PATH}"),
        [
            Reply::result(json!({"conditionalOrders": [row("72100"), row("80000")], "hasNext": false})),
            Reply::result(json!({"conditionalOrders": [], "hasNext": false})),
        ],
    );
    let body = json!({"symbol": "005930", "type": "SINGLE", "quantity": "3",
        "first": {"orderSide": "SELL", "triggerPrice": "72100"}});
    let found = lookup_with(&mut client(&s).api, &unclear(body, Action::Sell)).await.unwrap();
    let same: Vec<_> = found.candidates.iter().map(|c| c.same).collect();
    assert_eq!(same, [Some(true), Some(false)]);
    assert_eq!(s.count("GET /api/v1/orders"), 0);
}

#[tokio::test]
async fn unclear_cancel_shows_the_original_order() {
    let s = server().await;
    s.on("GET /api/v1/orders/o-1", [Reply::result(placed("o-1", SOON, "3"))]);
    let mut r = unclear(json!({}), Action::Cancel);
    r.summary = "주문 o-1".into();
    let found = lookup_with(&mut client(&s).api, &r).await.unwrap();
    assert!(found.candidates[0].line.contains("PENDING"));
    r.summary = "주문 ../accounts".into();
    assert!(lookup_with(&mut client(&s).api, &r).await.is_err());
}

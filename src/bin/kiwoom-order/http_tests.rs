//! 모의 HTTP 서버로 토큰·주문·조회의 재시도 규칙을 확인하는 통합 테스트.
//! 부분 체결은 `sdma.rs`의 가짜 증권사 테스트가 다룬다.

use std::time::Duration;

use serde_json::{json, Value};
use tossinvest_brokers::kiwoom::{Config, TokenManager};
use tossinvest_core::order_safety::{Action, Journal, Record, State};

use crate::{
    api::{kr_holdings, us_holdings},
    lookup::lookup,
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

// ───────────────────────── resolve 전 조회 ─────────────────────────

/// 2026-12-10T10:00:00+09:00
const SENT: i64 = 1_796_864_400;

fn unclear(action: Action, symbol: &str, at: i64, body: Value) -> Record {
    let (no, at, state) = (1, at as u64, State::Unknown);
    let (summary, note) = ("테스트".to_string(), String::new());
    Record { no, at, state, action, symbol: symbol.into(), account: None, summary, body, note }
}

fn kr_row(no: &str, tm: &str, side: &str, qty: &str, orig: &str) -> Value {
    json!({"ord_no": no, "stk_cd": "A005930", "ord_tm": tm, "io_tp_nm": side, "ord_qty": qty, "ord_uv": "0000070000",
        "cntr_qty": "0", "acpt_tp": "접수", "ori_ord": orig})
}

#[tokio::test]
async fn kr_lookup_reads_that_day_and_compares_terms() {
    let (s, t) = server().await;
    let rows = json!({"return_code": 0, "acnt_ord_cntr_prps_dtl": [
        kr_row("0000138", "10:00:02", "현금매수", "0000000003", "0000000"),
        kr_row("0000139", "100003", "현금매수", "0000000004", "0000000"),
        kr_row("0000140", "10:00:04", "현금매도", "0000000003", "0000000"),
        kr_row("0000141", "10:00:05", "매수취소", "0000000003", "0000138"),
        kr_row("0000142", "", "현금매수", "", "0000000"),
    ]});
    s.on("kt00007", [Reply::json(200, rows)]);
    let body = json!({"dmst_stex_tp": "KRX", "stk_cd": "005930", "ord_qty": "3", "ord_uv": "70000"});
    let r = unclear(Action::Buy, "005930", SENT, body);
    let found = lookup(&t, &r, SENT + 5 * 86_400).await.unwrap();
    let got: Vec<_> = found.candidates.iter().map(|c| (c.id.as_str(), c.at.map(|a| a - SENT), c.same)).collect();
    assert_eq!(
        got,
        [
            ("0000138", Some(2), Some(true)),
            ("0000139", Some(3), Some(false)),
            ("0000141", Some(5), Some(false)),
            ("0000142", None, None)
        ]
    );
    let q = s.requests("kt00007")[0].json();
    assert_eq!((&q["ord_dt"], &q["sell_tp"], &q["stk_cd"]), (&json!("20261210"), &json!("2"), &json!("005930")));

    // 취소 기록이면 원주문과 그 취소 줄만
    let r = unclear(Action::Cancel, "005930", SENT, json!({"orig_ord_no": "0000138", "stk_cd": "005930"}));
    let ids: Vec<_> = lookup(&t, &r, SENT).await.unwrap().candidates.into_iter().map(|c| c.id).collect();
    assert_eq!(ids, ["0000138", "0000141"]);
}

#[tokio::test]
async fn us_lookup_crosses_midnight_and_is_never_complete() {
    let (s, t) = server().await;
    let rows = json!({"return_code": 0, "result_list": [{"ord_no": "7", "stk_cd": "NVDA", "ord_time": "00:00:01",
        "slby_tp_nm": "매수", "ord_qty": "000000000003", "ord_uv": "0.0000"}]});
    s.on("ust21510", [Reply::json(200, rows)]);
    let sent = SENT + 14 * 3600 - 1; // 23:59:59
    let r = unclear(Action::Buy, "NVDA", sent, json!({"stex_tp": "ND", "ord_qty": "3", "ord_uv": ""}));
    let found = lookup(&t, &r, sent + 60).await.unwrap();
    assert_eq!((found.candidates[0].at, found.candidates[0].same), (Some(sent + 2), Some(true)));
    assert_eq!(found.gaps.len(), 1);

    s.on("ust21510", [rejected(20, "[2000](571758:조회내역이 없습니다.)")]);
    assert!(lookup(&t, &r, sent + 60).await.unwrap().candidates.is_empty());
    // 하루가 지난 미국 주문은 조회하지 않고 이유를 알린다
    assert!(lookup(&t, &r, sent + 86_400).await.is_err());
    assert_eq!(s.count("ust21510"), 2);
}

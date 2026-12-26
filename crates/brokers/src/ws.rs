//! 웹소켓 공통: 구독 선언 메시지, `"error"` 프레임 분류

use serde_json::{json, Value};

use tossinvest_core::symbol::is_kr;

pub const WS_URL: &str = "wss://openapi-ws.tossinvest.com/ws/v1";
pub const MAX_SUBS_PER_CONN: usize = 100; // 연결당 구독 100건 (trade + orderbook = 종목당 2건)

/// 구독 선언: 보낸 배열 1개가 곧 "현재 구독 전체"(full-replace).
pub fn declaration(codes: &[String]) -> String {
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

/// 체결(trade)만 구독하는 선언 — 종목당 1건이라 연결당 100종목. `id`는 요청 구분용
pub fn trade_declaration(id: &str, codes: &[String]) -> String {
    let kr: Vec<&String> = codes.iter().filter(|c| is_kr(c)).collect();
    let us: Vec<&String> = codes.iter().filter(|c| !is_kr(c)).collect();
    let mut body = vec![json!({"id": id})];
    if !kr.is_empty() {
        body.push(json!({"type": "trade:kr", "codes": kr}));
    }
    if !us.is_empty() {
        body.push(json!({"type": "trade:us", "codes": us}));
    }
    Value::Array(body).to_string()
}

/// 웹소켓 `"error"` 프레임의 `error`가 토큰 무효(다른 프로세스가 재발급 등)를 뜻하는지.
/// 그렇다면 [`TokenCache::invalidate`] 후 다시 연결해야 한다.
pub fn ws_error_is_auth(err: &Value) -> bool {
    let code = err["code"].as_str().unwrap_or("").to_ascii_lowercase();
    err["status"].as_u64() == Some(401)
        || code == "401"
        || code.contains("auth-revoked")
        || code.contains("unauthorized")
        || code.contains("token-expired")
        || code.contains("invalid-token")
}

/// 웹소켓 `"error"` 프레임(`{"type":"error","error":{...}}`의 `error`)이 종목 단위로 끝나는
/// 오류인지: 404·not-found(없는 종목 등)와 요청 한도 초과. 이런 오류로는 연결을 끊지 않는다.
/// 그 밖의 오류(server-shutdown 등)는 다시 연결해야 한다.
pub fn ws_error_is_benign(err: &Value) -> bool {
    let code = err["code"].as_str().unwrap_or("").to_ascii_lowercase();
    let status = err["status"].as_u64().or_else(|| err["code"].as_u64());
    status == Some(404)
        || status == Some(429)
        || code == "404"
        || code.contains("not-found")
        || code.contains("not_found")
        || code.contains("rate-limit")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benign_ws_errors_keep_connection() {
        assert!(ws_error_is_benign(&json!({"code": "not-found", "message": "ANT"})));
        assert!(ws_error_is_benign(&json!({"code": 404})));
        assert!(ws_error_is_benign(&json!({"status": 404, "code": "x"})));
        assert!(ws_error_is_benign(&json!({"code": "rate-limit-exceeded"})));
        assert!(!ws_error_is_benign(&json!({"code": "server-shutdown"})));
        assert!(!ws_error_is_benign(&json!({"code": "unauthorized"})));
        assert!(!ws_error_is_benign(&Value::Null));
    }

    #[test]
    fn auth_errors_from_websocket_are_recognized() {
        assert!(ws_error_is_auth(&json!({"code": "auth-revoked", "message": "token is no longer valid"})));
        assert!(ws_error_is_auth(&json!({"code": "unauthorized"})));
        assert!(ws_error_is_auth(&json!({"status": 401})));
        assert!(!ws_error_is_auth(&json!({"code": "server-shutdown"})));
        assert!(!ws_error_is_auth(&json!({"code": "rate-limit-exceeded"})));
    }
}

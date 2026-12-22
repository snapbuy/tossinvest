//! 키움 계좌 조회 TR 호출(연속조회·호출 한도 재시도)과 응답 값 해석

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use toss_ticker::book_box::fmt_num;
use toss_ticker::kiwoom::{self, TokenManager};

pub const KR_ACNT: &str = "/api/dostk/acnt";
pub const US_ACNT: &str = "/api/us/acnt";
/// REST 연속 호출 간격 (키움은 초당 호출 수 제한이 있음)
const REST_GAP: Duration = Duration::from_millis(250);
/// 연속조회 최대 페이지 (무한 반복 방지)
const MAX_PAGES: usize = 20;

/// 1700~1702: 허용된 요청 개수 초과
fn is_rate_limited(msg: &str) -> bool {
    msg.contains("허용된") && msg.contains("초과")
}

/// TR 한 번 (연속조회면 `list` 배열을 이어 붙임). 호출 한도에 걸리면 조금 쉬었다가 다시
pub async fn query(tokens: &TokenManager, id: &str, path: &str, body: Value, list: &str) -> Result<Value> {
    let mut out: Option<Value> = None;
    let mut next: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut waits = [1, 2, 3].into_iter();
        let (page, more) = loop {
            tokio::time::sleep(REST_GAP).await;
            match tokens.request_page(id, path, &body, next.as_deref()).await {
                Err(e) if is_rate_limited(&format!("{e:#}")) => match waits.next() {
                    Some(s) => tokio::time::sleep(Duration::from_secs(s)).await,
                    None => return Err(e),
                },
                r => break r?,
            }
        };
        match &mut out {
            None => out = Some(page),
            Some(first) => append_rows(first, page, list),
        }
        next = more;
        if next.is_none() || list.is_empty() {
            return out.ok_or_else(|| anyhow!("키움 {id}: 빈 응답"));
        }
    }
    bail!("키움 {id}: {MAX_PAGES}쪽이 넘어 전부 받지 못했습니다")
}

fn append_rows(first: &mut Value, mut page: Value, list: &str) {
    if let Value::Array(rows) = page[list].take() {
        match &mut first[list] {
            Value::Array(all) => all.extend(rows),
            slot => *slot = Value::Array(rows),
        }
    }
}

pub async fn kr_cash(t: &TokenManager) -> Result<Value> {
    query(t, "kt00001", KR_ACNT, json!({"qry_tp": "3"}), "").await
}

pub async fn kr_holdings(t: &TokenManager) -> Result<Value> {
    query(t, "kt00018", KR_ACNT, json!({"qry_tp": "1", "dmst_stex_tp": "KRX"}), "acnt_evlt_remn_indv_tot").await
}

pub async fn kr_open(t: &TokenManager) -> Result<Value> {
    let body = json!({"all_stk_tp": "0", "trde_tp": "0", "stk_cd": "", "stex_tp": "0"});
    query(t, "ka10075", KR_ACNT, body, "oso").await
}

pub async fn us_cash(t: &TokenManager) -> Result<Value> {
    query(t, "ust21110", US_ACNT, json!({}), "result_list").await
}

pub async fn us_holdings(t: &TokenManager) -> Result<Value> {
    query(t, "ust21070", US_ACNT, json!({"stex_tp": "", "stk_cd": ""}), "result_list").await
}

pub async fn us_open(t: &TokenManager) -> Result<Value> {
    let body = json!({"ord_dt": "", "slby_tp": "0", "stex_tp": "", "stk_cd": ""});
    query(t, "ust21050", US_ACNT, body, "result_list").await
}

/// 국내 당일 실현손익 합계 (수수료·세금 뺀 값)
pub async fn kr_realized(t: &TokenManager) -> Result<Value> {
    let today = kiwoom::kst_ymd(0);
    query(t, "ka10074", KR_ACNT, json!({"strt_dt": today, "end_dt": today}), "dt_rlzt_pl").await
}

/// 국내 당일 실현손익 매도 체결별 (전 종목)
pub async fn kr_realized_rows(t: &TokenManager) -> Result<Value> {
    query(t, "ka10072", KR_ACNT, json!({"stk_cd": "", "strt_dt": kiwoom::kst_ymd(0)}), "dt_stk_div_rlzt_pl").await
}

/// 미국 당일 실현손익 (달러, 합계와 체결별)
pub async fn us_realized(t: &TokenManager) -> Result<Value> {
    let body = json!({"stex_tp": "", "stk_cd": "", "fc_krw_tp": "0"});
    query(t, "ust21630", US_ACNT, body, "result_list").await
}

/// 키움 숫자 문자열 ("-00000000196888", "+74100", "1,507.70") → 수. 비었거나 숫자가 아니면 None
pub fn num(v: &Value) -> Option<f64> {
    kiwoom::num(v.as_str()?)
}

pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("").trim()
}

/// 국내 "A005930" → "005930"
pub fn kr_code(s: &str) -> &str {
    match s.as_bytes() {
        [b'A' | b'J' | b'Q', rest @ ..] if rest.len() == 6 => &s[1..],
        _ => s,
    }
}

pub fn money(v: Option<f64>, usd: bool) -> String {
    let Some(v) = v else { return "-".into() };
    let body = fmt_num(v.abs(), if usd { 2 } else { 0 });
    let sign = if v < 0.0 && body.bytes().any(|b| (b'1'..=b'9').contains(&b)) { "-" } else { "" };
    format!("{sign}{}{body}", if usd { "$" } else { "₩" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_joined() {
        let mut first = json!({"oso": [{"ord_no": "1"}], "x": "keep"});
        append_rows(&mut first, json!({"oso": [{"ord_no": "2"}]}), "oso");
        assert_eq!(first["oso"].as_array().unwrap().len(), 2);
        append_rows(&mut first, json!({}), "oso");
        assert_eq!((first["oso"].as_array().unwrap().len(), first["x"].as_str()), (2, Some("keep")));
    }

    #[test]
    fn rate_limit_message() {
        assert!(is_rate_limited("키움 kt00018 실패 (5): [1700:허용된 API 요청 개수를 초과하였습니다]"));
        assert!(!is_rate_limited("키움 kt00018 실패 (3): 주문번호 1700"));
    }
}

//! `resolve` 전에 보여 줄 토스 주문 내역 조회 (읽기 전용). 비교와 표시는 [`toss_ticker::order_lookup`]
//!
//! 주문 내역에는 `clientOrderId`가 없어 시각·수량·가격으로 견준다. 진행 중 목록을 먼저, 종료 목록을 나중에
//! 받아야 그 사이 체결된 주문을 놓치지 않는다 (둘 다에 나오면 한 번만 센다).

use anyhow::{anyhow, Result};
use serde_json::Value;
use toss_ticker::{
    load_credentials, normalize_code,
    order_lookup::{Candidate, Lookup},
    order_safety::{Action, Record},
};

use crate::{
    api::{Api, COND_PATH},
    cli::{check_id, civil_from_days, days_from_civil},
    cond::cond_line,
    order::order_line,
};

const ORDERS_PATH: &str = "/api/v1/orders";
const MAX_PAGES: usize = 5;

/// 실제 명령용: 인증 정보를 읽어 조회한다
pub async fn lookup(r: Record) -> Result<Lookup> {
    let (id, secret) = load_credentials()?;
    lookup_with(&mut Api::new(id, secret)?, &r).await
}

pub async fn lookup_with(api: &mut Api, r: &Record) -> Result<Lookup> {
    if r.action == Action::Cancel {
        return cancel_target(api, r).await;
    }
    // 조건주문 본문에만 type(OTO·SINGLE)이 있다
    let cond = r.body["type"].is_string();
    let (path, list) = if cond { (COND_PATH, "conditionalOrders") } else { (ORDERS_PATH, "orders") };
    let (from, to) = (kst_date(r.at as i64 - 60), kst_date(r.at as i64 + 300));
    let mut found = Lookup::default();
    for (status, what) in [("OPEN", "진행 중인"), ("CLOSED", "종료된")] {
        let mut q = vec![("status", status), ("symbol", r.symbol.as_str()), ("limit", "100")];
        if !cond {
            q.extend([("from", from.as_str()), ("to", to.as_str())]); // 조건주문 목록에는 날짜 조건이 없다
        }
        match pages(api, path, list, &q, r.account).await {
            Ok((rows, complete)) => {
                for o in rows.iter().filter(|o| is_side(o, r, cond)) {
                    let c = if cond { cond_candidate(o, r) } else { candidate(o, r) };
                    // 뒤에 받은 상태가 새것이다
                    found.candidates.retain(|x| x.id != c.id);
                    found.candidates.push(c);
                }
                if !complete {
                    found.gaps.push(format!("{what} 주문이 많아 일부만 조회했습니다"));
                }
            }
            Err(e) => found.gaps.push(format!("{what} 주문 조회 실패: {e:#}")),
        }
    }
    Ok(found)
}

/// 취소 기록이면 취소하려던 주문 하나를 조회한다 (기록의 설명이 "주문 <ID>" 또는 "조건주문 <ID>")
async fn cancel_target(api: &mut Api, r: &Record) -> Result<Lookup> {
    let (path, id, line): (_, _, fn(&Value) -> String) = match r.summary.split_once(' ') {
        Some(("주문", id)) => (ORDERS_PATH, id, order_line),
        Some(("조건주문", id)) => (COND_PATH, id, cond_line),
        _ => return Err(anyhow!("기록에서 취소하려던 주문ID를 찾지 못했습니다")),
    };
    let o = api.get(&format!("{path}/{}", check_id(id)?), &[], r.account).await?;
    let c = Candidate { id: id.into(), at: None, same: None, line: line(&o) };
    Ok(Lookup { candidates: vec![c], gaps: Vec::new() })
}

/// 목록을 끝까지 받는다. (줄, 끝까지 받았는지)
async fn pages(
    api: &mut Api,
    path: &str,
    list: &str,
    q: &[(&str, &str)],
    account: Option<i64>,
) -> Result<(Vec<Value>, bool)> {
    let mut rows = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut q = q.to_vec();
        if let Some(c) = &cursor {
            q.push(("cursor", c));
        }
        let v = api.get(path, &q, account).await?;
        let page = v[list].as_array().ok_or_else(|| anyhow!("응답에 {list} 목록이 없습니다"))?;
        rows.extend(page.iter().cloned());
        if v["hasNext"].as_bool() != Some(true) {
            return Ok((rows, true));
        }
        cursor = v["nextCursor"].as_str().map(String::from);
        if cursor.is_none() {
            break;
        }
    }
    Ok((rows, false))
}

fn is_side(o: &Value, r: &Record, cond: bool) -> bool {
    let side = if cond { &o["first"]["orderSide"] } else { &o["side"] };
    let want = if r.action == Action::Buy { "BUY" } else { "SELL" };
    // 서버가 종목 조건을 무시해도 다른 종목은 섞이지 않게 한다. 방향을 모르는 줄은 버리지 않고 보여 준다
    o["symbol"].as_str().map(normalize_code).as_deref() == Some(r.symbol.as_str())
        && side.as_str().is_none_or(|s| s == want)
}

fn num(v: &Value) -> Option<f64> {
    v.as_str().map_or_else(|| v.as_f64(), |s| s.replace(',', "").parse().ok())
}

/// 우리가 보낸 값과 같은지. 보내지 않은 값(시장가의 가격 등)은 응답에도 없어야 같다
fn same_num(sent: &Value, got: &Value) -> Option<bool> {
    match (num(sent), num(got)) {
        (Some(a), Some(b)) => Some((a - b).abs() < 1e-9),
        (None, None) => Some(true),
        (None, Some(_)) => Some(false),
        (Some(_), None) => None,
    }
}

/// 하나라도 다르면 다름, 아니면 하나라도 모르면 모름
fn all_same(checks: &[Option<bool>]) -> Option<bool> {
    if checks.contains(&Some(false)) {
        return Some(false);
    }
    checks.iter().all(Option::is_some).then_some(true)
}

fn candidate(o: &Value, r: &Record) -> Candidate {
    let b = &r.body;
    // 금액 주문은 수량을 보내지 않으므로 금액만 견준다
    let size = if b["orderAmount"].is_null() { "quantity" } else { "orderAmount" };
    let known_side = o["side"].as_str().map(|_| true);
    let same = all_same(&[known_side, same_num(&b[size], &o[size]), same_num(&b["price"], &o["price"])]);
    Candidate {
        id: o["orderId"].as_str().unwrap_or_default().into(),
        at: o["orderedAt"].as_str().and_then(unix),
        same,
        line: order_line(o),
    }
}

fn cond_candidate(o: &Value, r: &Record) -> Candidate {
    let b = &r.body;
    let same = all_same(&[
        o["type"].as_str().map(|t| Some(t) == b["type"].as_str()),
        same_num(&b["quantity"], &o["quantity"]),
        same_num(&b["first"]["triggerPrice"], &o["first"]["triggerPrice"]),
        same_num(&b["second"]["triggerPrice"], &o["second"]["triggerPrice"]),
    ]);
    Candidate {
        id: o["conditionalOrderId"].as_str().unwrap_or_default().into(),
        at: o["createdAt"].as_str().and_then(unix),
        same,
        line: cond_line(o),
    }
}

/// 유닉스 초 → 한국 날짜 "YYYY-MM-DD"
fn kst_date(at: i64) -> String {
    let (y, m, d) = civil_from_days((at + 9 * 3600).div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// "2026-12-10T21:30:00(.123)+09:00" 또는 "…Z" → 유닉스 초. 시간대가 없으면 None
fn unix(s: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let days = days_from_civil(n(0..4)?, n(5..7)? as u32, n(8..10)? as u32);
    let local = days * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?;
    let zone = s.get(19..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if zone.eq_ignore_ascii_case("z") {
        return Some(local);
    }
    let sign = match zone.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (h, m) = zone[1..].split_once(':')?;
    Some(local - sign * (h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_with_their_zone() {
        let t = unix("2026-12-10T21:30:00+09:00").unwrap();
        assert_eq!(unix("2026-12-10T12:30:00Z"), Some(t));
        assert_eq!(unix("2026-12-10T07:30:00.123-05:00"), Some(t));
        assert_eq!(kst_date(t), "2026-12-10");
        assert_eq!(kst_date(t + 3 * 3600), "2026-12-11");
        for bad in ["", "2026-12-10", "2026-12-10T21:30:00", "어제"] {
            assert_eq!(unix(bad), None, "{bad}");
        }
    }
}

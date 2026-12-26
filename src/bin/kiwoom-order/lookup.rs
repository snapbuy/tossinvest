//! `resolve` 전에 보여 줄 키움 주문 내역 조회 (읽기 전용). 비교와 표시는 [`tossinvest_core::order_lookup`]
//!
//! 국내는 `kt00007`로 주문한 날의 전체 주문(체결·취소 포함)을, 미국은 `ust21510`으로 당일 주문을 본다.

use anyhow::{bail, Result};
use serde_json::Value;
use tossinvest_brokers::kiwoom::TokenManager;
use tossinvest_core::date::civil;
use tossinvest_core::order_lookup::{Candidate, Lookup};
use tossinvest_core::order_safety::{Action, Record};

use crate::api::{kr_code, kr_orders, num, text, us_orders};
use crate::order::same_no;

const DAY: i64 = 86_400;
const KST: i64 = 9 * 3600;
/// 미국 내역에는 날짜 없이 시각만 있어, 하루가 다 돼 가면 어제 주문과 오늘 주문을 구별할 수 없다
const US_LIMIT: i64 = 20 * 3600;

pub async fn lookup(t: &TokenManager, r: &Record, now: i64) -> Result<Lookup> {
    // 미국 주문 본문에만 stex_tp(거래소)가 있다
    let us = r.body["stex_tp"].as_str();
    let sent = r.at as i64;
    if us.is_some() && now - sent > US_LIMIT {
        bail!("키움은 미국 주문을 당일 것만 보여 줘서 이 기록은 조회할 수 없습니다. 키움 앱에서 확인하세요");
    }
    // 취소는 원래 주문의 방향을 모르므로 전체에서 찾는다
    let side = match r.action {
        Action::Sell => "1",
        Action::Buy => "2",
        Action::Cancel => "0",
    };
    let v = match us {
        None => {
            let (y, m, d) = civil((sent + KST).div_euclid(DAY));
            kr_orders(t, &format!("{y:04}{m:02}{d:02}"), side, &r.symbol).await?
        }
        Some(x) => us_orders(t, side, x, &r.symbol).await?,
    };
    // 미국 응답 예시는 목록 이름이 result_lsit으로 적혀 있어 둘 다 본다
    let lists: &[&str] = if us.is_some() { &["result_list", "result_lsit"] } else { &["acnt_ord_cntr_prps_dtl"] };
    let rows = lists.iter().filter_map(|l| v[*l].as_array()).flatten();
    let candidates = rows.filter(|o| wanted(o, r)).map(|o| candidate(o, r, us.is_some())).collect();
    let mut gaps = Vec::new();
    if us.is_some() {
        gaps.push("미국은 키움이 정한 '오늘' 주문만 조회됩니다".to_string());
    }
    Ok(Lookup { candidates, gaps })
}

fn side_name(o: &Value) -> &str {
    let s = text(o, "io_tp_nm");
    if s.is_empty() {
        text(o, "slby_tp_nm")
    } else {
        s
    }
}

fn wanted(o: &Value, r: &Record) -> bool {
    if r.action == Action::Cancel {
        let orig = text(&r.body, "orig_ord_no");
        return !orig.is_empty() && (same_no(text(o, "ord_no"), orig) || same_no(text(o, "ori_ord"), orig));
    }
    let code = kr_code(text(o, "stk_cd"));
    let other = if r.action == Action::Buy { "매도" } else { "매수" };
    (code.is_empty() || code == r.symbol) && !side_name(o).contains(other)
}

/// 주문 시각 "13:05:43"·"130543" → 하루 중 초
fn time_of_day(o: &Value) -> Option<i64> {
    let t = ["ord_tm", "ord_time"].map(|k| text(o, k)).into_iter().find(|s| !s.is_empty())?;
    let n: Vec<i64> = t.bytes().filter(u8::is_ascii_digit).map(|b| i64::from(b - b'0')).collect();
    let [a, b, c, d, e, f] = n[..] else { return None };
    let (h, m, s) = (a * 10 + b, c * 10 + d, e * 10 + f);
    (h < 24 && m < 60 && s < 60).then_some(h * 3600 + m * 60 + s)
}

fn candidate(o: &Value, r: &Record, us: bool) -> Candidate {
    let sent = r.at as i64;
    let at = time_of_day(o).map(|tod| {
        let day = (sent + KST).div_euclid(DAY) * DAY - KST;
        let at = day + tod;
        // 미국 장은 한국 자정을 넘기므로 기록 시각에 가장 가까운 날로 본다
        match at - sent {
            d if us && d > DAY / 2 => at - DAY,
            d if us && d < -DAY / 2 => at + DAY,
            _ => at,
        }
    });
    let price = |v: &Value| num(v).map(f64::abs);
    // 시장가는 보낸 가격이 빈칸이고 내역에는 0으로 온다
    let want_price = price(&r.body["ord_uv"]).unwrap_or(0.0);
    let qty = num(&o["ord_qty"]).zip(num(&r.body["ord_qty"])).map(|(a, b)| a == b);
    let uv = price(&o["ord_uv"]).map(|p| (p - want_price).abs() < 1e-9);
    // 정정·취소 줄은 원주문번호가 있다. 새로 낸 주문이 아니다
    let amend = !text(o, "ori_ord").trim_matches('0').is_empty();
    let same = match (qty, uv) {
        _ if amend => Some(false),
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    };
    let f = |k: &str| match text(o, k) {
        "" => "-".to_string(),
        s => num(&o[k]).map_or(s.to_string(), |n| n.abs().to_string()),
    };
    let clock = at.map_or("시각 모름".into(), |t| {
        let s = (t + KST).rem_euclid(DAY);
        format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    });
    let state = ["acpt_tp", "mdfy_cncl", "ord_stat"].map(|k| text(o, k)).join(" ");
    let side = side_name(o).trim_start_matches(['+', '-']);
    let line = format!(
        "{clock}  {side}  {}주 × {}  체결 {}주  {}  주문번호 {}",
        f("ord_qty"),
        if uv.is_some() && price(&o["ord_uv"]) == Some(0.0) { "시장가".into() } else { f("ord_uv") },
        f("cntr_qty"),
        state.split_whitespace().collect::<Vec<_>>().join(" "),
        text(o, "ord_no"),
    );
    Candidate { id: text(o, "ord_no").into(), at, same, line }
}

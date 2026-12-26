//! 불명 주문을 `resolve`로 풀기 전에 증권사의 주문 내역을 옆에 보여 주는 조회 보조.
//!
//! 각 CLI가 주문 내역을 [`Candidate`]로 바꿔 주면 여기서 기록과 견줘 표시한다. **판단은 사용자가 한다**:
//! 맞는 주문이 보여도 자동으로 풀지 않고, 조회가 빠졌으면 "없다"고 말하지 않는다.
//! 토스와 키움 모두 주문 내역에 우리가 보낸 식별자가 없어서 시각·수량·가격으로만 견준다.

use anyhow::Result;

use crate::order_safety::{Action, Record};

/// 기록 시각(보내기 직전)과 증권사 주문 시각이 이만큼 어긋나도 같은 주문으로 본다 (초)
const BEFORE: i64 = 60;
const AFTER: i64 = 300;
/// 화면에 보일 최대 줄 수
const MAX_SHOWN: usize = 10;

/// 증권사 주문 내역 한 줄. 종목과 매수·매도는 이미 맞는 것만 넣는다
#[derive(Debug, Clone)]
pub struct Candidate {
    pub id: String,
    /// 주문 시각 (유닉스 초). 읽지 못했으면 None
    pub at: Option<i64>,
    /// 수량·가격이 기록과 같은지. 읽지 못했으면 None
    pub same: Option<bool>,
    pub line: String,
}

#[derive(Debug, Default)]
pub struct Lookup {
    pub candidates: Vec<Candidate>,
    /// 조회하지 못했거나 이 조회로는 알 수 없는 부분. 하나라도 있으면 "없다"고 하지 않는다
    pub gaps: Vec<String>,
}

fn same_id(a: &str, b: &str) -> bool {
    a.trim_start_matches('0') == b.trim_start_matches('0')
}

/// 기록 시각 근처인지 (유닉스 초)
fn near(sent: i64, at: i64) -> bool {
    (sent - BEFORE..=sent + AFTER).contains(&at)
}

/// 조회 결과를 사람이 읽을 글로. `all`은 전체 기록 (다른 기록의 주문으로 이미 확인된 것을 가려낸다)
pub fn report(r: &Record, all: &[Record], found: &Result<Lookup>) -> String {
    let found = match found {
        Ok(f) => f,
        Err(e) => {
            return format!(
                "  \x1b[33m증권사 조회 실패: {e:#}\x1b[0m\n  주문이 없다는 뜻이 아닙니다. 직접 확인하세요.\n"
            )
        }
    };
    let sent = r.at as i64;
    let owner = |id: &str| {
        let own = |o: &&Record| o.no != r.no && o.accepted_id().is_some_and(|a| same_id(a, id));
        all.iter().find(own).map(|o| o.no)
    };
    let mut rows: Vec<&Candidate> = found.candidates.iter().collect();
    rows.sort_by_key(|c| c.at.map_or(i64::MAX, |t| (t - sent).abs()));

    let (mut hits, mut unread) = (0, 0);
    let mut lines = String::new();
    for (i, c) in rows.iter().enumerate() {
        let owner = owner(&c.id);
        let time = c.at.map(|t| near(sent, t));
        let hit = owner.is_none() && c.same == Some(true) && time == Some(true);
        hits += usize::from(hit);
        // 시각과 수량·가격 중 하나라도 다른 것이 확실하면 다른 주문이다
        let maybe = owner.is_none() && c.same != Some(false) && time != Some(false);
        unread += usize::from(maybe && !hit);
        if i < MAX_SHOWN || hit {
            let mark = if hit { "\x1b[33m★\x1b[0m" } else { " " };
            let tail = owner.map_or(String::new(), |n| format!("  (기록 #{n}의 주문)"));
            lines += &format!("  {mark} {}{tail}\n", c.line);
        }
    }
    if rows.len() > MAX_SHOWN {
        lines += &format!("    (전체 {}건 중 기록 시각에 가까운 순서로 표시)\n", rows.len());
    }

    let title = if r.action == Action::Cancel {
        "취소하려던 주문의 지금 상태".to_string()
    } else {
        format!("증권사 주문 내역: {} {}", r.symbol, r.action.ko())
    };
    let mut out = format!("\n  {title}\n");
    out += if lines.is_empty() { "    조회된 주문 없음\n" } else { &lines };
    for g in &found.gaps {
        out += &format!("  \x1b[33m주의: {g}\x1b[0m\n");
    }
    if r.action == Action::Cancel {
        return out;
    }
    out += &match hits {
        0 if unread > 0 => "  시각·수량·가격을 다 읽지 못한 주문이 있어 맞는지 판단할 수 없습니다. 직접 비교하세요.\n".into(),
        0 if !found.gaps.is_empty() => {
            "  맞는 주문이 보이지 않지만 조회가 완전하지 않아 접수되지 않았다고 볼 수 없습니다. 앱에서 확인하세요.\n".into()
        }
        0 => "  시각·수량·가격이 맞는 주문이 없습니다. 늦게 나타날 수 있으니 1분쯤 뒤 다시 조회하고 앱에서도 확인하세요.\n"
            .into(),
        1 => "  ★ 시각·수량·가격이 기록과 맞습니다. 접수된 것으로 보이니 같은 주문을 다시 내지 마세요.\n".to_string(),
        n => format!("  ★ 기록과 맞는 주문이 {n}건입니다. 앱에서 낸 주문이 섞였을 수 있으니 직접 비교하세요.\n"),
    };
    out
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;
    use serde_json::json;

    use super::*;
    use crate::order_safety::State;

    const SENT: u64 = 1_800_000_000;

    fn record(no: u64, action: Action, state: State, note: &str) -> Record {
        Record {
            no,
            at: SENT,
            state,
            action,
            symbol: "005930".into(),
            account: None,
            summary: "시장가 × 1주".into(),
            body: json!({}),
            note: note.into(),
        }
    }

    fn row(id: &str, after: Option<i64>, same: Option<bool>) -> Candidate {
        Candidate { id: id.into(), at: after.map(|a| SENT as i64 + a), same, line: format!("주문 {id}") }
    }

    fn show(rows: Vec<Candidate>, gaps: &[&str]) -> String {
        let all = [
            record(1, Action::Buy, State::Accepted, "주문번호 0000138"),
            record(2, Action::Buy, State::Unknown, "시간 초과"),
        ];
        let l = Lookup { candidates: rows, gaps: gaps.iter().map(|g| g.to_string()).collect() };
        report(&all[1], &all, &Ok(l))
    }

    #[test]
    fn only_time_and_terms_together_make_a_match() {
        let s = show(vec![row("a", Some(2), Some(true))], &[]);
        assert!(s.contains("★\x1b[0m 주문 a") && s.contains("다시 내지 마세요"), "{s}");
        for (at, same) in [(-61, true), (301, true), (2, false)] {
            let s = show(vec![row("a", Some(at), Some(same))], &[]);
            assert!(s.contains("주문 a") && !s.contains('★') && s.contains("맞는 주문이 없습니다"), "{at} {same}: {s}");
        }
        let s = show(vec![row("a", Some(2), Some(true)), row("b", Some(9), Some(true))], &[]);
        assert!(s.contains("2건"), "{s}");
    }

    #[test]
    fn order_already_tied_to_another_record_is_not_a_match() {
        let s = show(vec![row("138", Some(0), Some(true))], &[]);
        assert!(s.contains("기록 #1의 주문") && !s.contains('★'), "{s}");
    }

    #[test]
    fn incomplete_lookup_never_says_there_is_no_order() {
        for s in [
            show(vec![], &["체결 내역 조회 실패"]),
            show(vec![row("a", None, Some(true))], &[]),
            show(vec![row("a", Some(1), None)], &[]),
            report(&record(2, Action::Buy, State::Unknown, ""), &[], &Err(anyhow!("시간 초과"))),
        ] {
            assert!(!s.contains("맞는 주문이 없습니다") && !s.contains('★'), "{s}");
        }
        assert!(show(vec![], &[]).contains("1분쯤 뒤 다시"));
    }

    #[test]
    fn long_list_keeps_the_nearest_orders() {
        let mut rows: Vec<_> = (0..30).map(|i| row(&format!("far{i}"), Some(9000 + i), Some(true))).collect();
        rows.push(row("hit", Some(1), Some(true)));
        let s = show(rows, &[]);
        assert!(s.contains("주문 hit") && s.contains("전체 31건") && !s.contains("far20"), "{s}");
    }
}

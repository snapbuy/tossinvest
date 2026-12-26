//! `toss-ticker watch pick`: 추천 종목 표

use tossinvest_core::picks::Pick;
use tossinvest_core::symbol::with_commas;

use crate::book_box::{BLUE, RED, RST};
use crate::text::{pad, rpad, short};

const NAME_W: usize = 24;

/// 추천 종목의 통화에 맞춘 가격 표기 (원화는 소수 없이)
pub fn price(p: &Pick, v: f64) -> String {
    let dec = if p.krw() { 0 } else { 2 };
    let s = format!("{v:.dec$}");
    with_commas(&s).unwrap_or(s)
}

/// 추천 순서대로 한 줄씩. 표시: `+` 이번에 추가, `x` 사용자가 뺀 종목이라 건너뜀, 공백은 이미 관심종목
pub fn render(picks: &[Pick], added: &[String], skipped: &[String], color: bool) -> String {
    let mut out = format!(
        "  {} {} {} {} {} {}\n",
        pad("종목", 7),
        pad("이름", NAME_W),
        pad("추천 근거", 13),
        rpad("현재가", 11),
        rpad("목표가", 11),
        rpad("여력", 7)
    );
    for p in picks {
        let mark = if added.contains(&p.code) {
            '+'
        } else if skipped.contains(&p.code) {
            'x'
        } else {
            ' '
        };
        let up = rpad(&format!("{:+.1}%", p.upside() * 100.0), 7);
        let up = match color {
            true => format!("{}{up}{RST}", if p.upside() < 0.0 { BLUE } else { RED }),
            false => up,
        };
        out.push_str(&format!(
            "{mark} {} {} {} {} {} {up}\n",
            pad(&p.code, 7),
            pad(&short(&p.name, NAME_W), NAME_W),
            pad(&p.basis, 13),
            rpad(&price(p, p.price), 11),
            rpad(&price(p, p.target), 11),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_added_and_skipped() {
        let p = |code: &str, price, target| Pick {
            code: code.into(),
            name: "이름".into(),
            basis: "매수 3곳".into(),
            price,
            target,
            sources: vec![],
        };
        let picks = [p("005930", 182300.0, 260000.0), p("NVDA", 141.83, 1225.29), p("MU", 100.0, 120.0)];
        let t = render(&picks, &["005930".into()], &["NVDA".into()], false);
        let l: Vec<&str> = t.lines().collect();
        assert!(l[1].starts_with("+ 005930") && l[1].contains("182,300") && l[1].ends_with("+42.6%"), "{t}");
        assert!(l[2].starts_with("x NVDA") && l[2].contains("1,225.29"), "{t}");
        assert!(l[3].starts_with("  MU"), "{t}");
    }
}

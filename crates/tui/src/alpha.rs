//! 젠센 알파 표 (`toss-ticker alpha`)

use std::collections::HashMap;

use tossinvest_analytics::sml::{Group, Sml};
use tossinvest_analytics::strategy::sma_at;
use tossinvest_core::symbol::{fmt_price, is_kr};

use crate::sml::render::pctf;
use crate::text::{pad, rpad};

/// 표에 함께 보이는 이동평균 기간
const MA_N: usize = 5;

/// 종목별 MA(5) (마지막 봉 종가 기준)
pub fn ma_of(g: &Group) -> HashMap<String, f64> {
    g.stocks
        .iter()
        .filter_map(|(code, cs)| {
            let closes: Vec<f64> = cs.iter().map(|c| c.c).collect();
            let last = *closes.last()?;
            Some((code.clone(), sma_at(&closes, last, MA_N)?))
        })
        .collect()
}

fn money(v: f64, code: &str) -> String {
    let krw = is_kr(code);
    let p = fmt_price(v, krw);
    if krw {
        p
    } else {
        format!("${p}")
    }
}

/// 시장 하나의 알파 표 (알파 큰 순). `ma`는 종목별 MA(5)
pub fn render(s: &Sml, ma: &HashMap<String, f64>, color: bool) -> String {
    let col = |c: &'static str| if color { c } else { "" };
    let (b, d, r) = (col("\x1b[1m"), col("\x1b[2m"), col("\x1b[0m"));
    let mut out = format!(
        "{b}젠센 알파 · {}{r}  {d}시장 {} · {} ~ {} ({}거래일) · rf {} · Rm {}{}{r}\n",
        s.title.trim_start_matches("증권시장선 · "),
        s.market,
        s.period.0,
        s.period.1,
        s.days,
        pctf(s.rf),
        pctf(s.rm),
        if s.rm_given { " (지정)" } else { "" },
    );
    out += &format!(
        "{b}{}{}{}{}{}{}{}{}{}{}{r}\n",
        rpad("#", 3),
        pad("  종목", 18),
        pad("종목코드", 10),
        rpad("β", 7),
        rpad("R²", 6),
        rpad("실현", 10),
        rpad("SML기대", 10),
        rpad("알파", 10),
        rpad("현재가", 12),
        rpad("MA(5)", 12),
    );
    let mut pts: Vec<_> = s.points.iter().map(|p| (p, s.alpha(p), s.expected_for(p))).collect();
    pts.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (i, (p, alpha, exp)) in pts.iter().enumerate() {
        let c = if *alpha >= 0.0 { col("\x1b[31m") } else { col("\x1b[34m") };
        let name: String = p.name.chars().take(7).collect();
        let (ma5, mc) = match ma.get(&p.code) {
            Some(&m) => (
                money(m, &p.code),
                if p.price > m {
                    col("\x1b[31m")
                } else if p.price < m {
                    col("\x1b[34m")
                } else {
                    ""
                },
            ),
            None => ("-".into(), ""),
        };
        out += &format!(
            "{}  {}{}{:>7.2}{:>6.2}{:>10}{:>10}{c}{}{r}{}{mc}{}{r}{}\n",
            rpad(&(i + 1).to_string(), 3),
            pad(&name, 16),
            pad(&p.code, 10),
            p.beta,
            p.r2,
            pctf(p.ret),
            pctf(*exp),
            rpad(&pctf(*alpha), 10),
            rpad(&if p.price > 0.0 { money(p.price, &p.code) } else { "-".into() }, 12),
            rpad(&ma5, 12),
            if p.periodic { format!(" {d}기간 {}일{r}", p.days) } else { String::new() },
        );
    }
    for (code, why) in &s.skipped {
        out += &format!("{d}     {code:<10}제외: {why}{r}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tossinvest_analytics::sml::Point;

    fn pt(code: &str, beta: f64, ret: f64) -> Point {
        Point {
            code: code.into(),
            name: String::new(),
            beta,
            r2: 0.5,
            ret,
            mret: 0.10,
            days: 250,
            short: false,
            periodic: false,
            trail: vec![],
            price: 1.0,
            chg: None,
        }
    }

    #[test]
    fn sorted_by_alpha_and_matches_sml() {
        let s = Sml {
            title: "증권시장선 · 해외".into(),
            market: "SPY".into(),
            rf: 0.04,
            rm: 0.10,
            rm_given: false,
            period: ("2025-12-19".into(), "2026-12-18".into()),
            days: 250,
            points: vec![pt("AAA", 1.0, 0.05), pt("BBB", 2.0, 0.40)],
            skipped: vec![("CCC".into(), "x".into())],
        };
        let ma = HashMap::from([("BBB".to_string(), 0.8)]);
        let t = render(&s, &ma, false);
        // BBB: 0.40 − (0.04 + 2×0.06) = +24.0%, AAA: 0.05 − 0.10 = −5.0%
        let bbb = t.find("BBB").unwrap();
        let aaa = t.find("AAA").unwrap();
        assert!(bbb < aaa, "{t}");
        assert!(t.contains("+24.0%") && t.contains("-5.0%"), "{t}");
        assert!(t.contains("제외: x") && !t.contains('\x1b'), "{t}");
        assert!(t.contains("MA(5)") && t.contains("$0.8000"), "{t}");
        // 현재가 1.0 > MA 0.8 → 빨강
        let c = render(&s, &ma, true);
        let line = c.lines().find(|l| l.contains("BBB")).unwrap();
        assert!(line.contains("\x1b[31m     $0.8000"), "{line:?}");
    }
}

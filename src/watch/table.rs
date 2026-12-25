//! 워치리스트 표 그리기: 행 → 문자열. 터미널에 직접 쓰지 않는다

use super::{Row, LONG_RSI_PERIOD, RSI_PERIOD, SHORT_MAS};
use crate::chart::fmt_price;

/// 한글은 터미널에서 2칸
pub(crate) fn width(s: &str) -> usize {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

pub(crate) fn right(s: &str, n: usize) -> String {
    format!("{}{s}", " ".repeat(n.saturating_sub(width(s))))
}

pub(crate) fn left(s: &str, n: usize) -> String {
    format!("{s}{}", " ".repeat(n.saturating_sub(width(s))))
}

/// 폭을 넘는 이름은 자름
pub(crate) fn clip(s: &str, n: usize) -> String {
    if width(s) <= n {
        return s.to_string();
    }
    let mut out = String::new();
    for c in s.chars() {
        if width(&out) + width(&c.to_string()) > n.saturating_sub(1) {
            break;
        }
        out.push(c);
    }
    out + "…"
}

/// 표 본문 (제목줄 제외). color=false면 ANSI 코드 없음
pub fn render_table(rows: &[Row], color: bool) -> String {
    let (red, blue, rst) = if color { ("\x1b[31m", "\x1b[34m", "\x1b[0m") } else { ("", "", "") };
    let mut out = format!(
        "{} {} {} {} {} {} {} {} {} {} {}\n",
        right("", 3),
        left("종목", 8),
        left("종목명", 20),
        right("EPS", 10),
        right("PER", 7),
        right(&format!("MA({})", SHORT_MAS[0]), 11),
        right(&format!("MA({})", SHORT_MAS[1]), 11),
        right(&format!("RSI({RSI_PERIOD})"), 7),
        right(&format!("RSI({LONG_RSI_PERIOD})"), 7),
        right("현재가", 12),
        right("등락률", 9)
    );
    out += &"-".repeat(115);
    out += "\n";
    for (i, r) in rows.iter().enumerate() {
        let krw = r.krw();
        let price = match r.price {
            Some(p) if krw => fmt_price(p, true),
            Some(p) => format!("${}", fmt_price(p, false)),
            None => "-".into(),
        };
        // 현재가가 없어 최근 일봉 종가로 대신한 종목은 가격 뒤에 *
        let price = if r.from_close && r.price.is_some() { format!("{price}*") } else { price };
        let (rate, c) = match r.change() {
            Some((d, rt)) => {
                let c = if d > 0.0 {
                    red
                } else if d < 0.0 {
                    blue
                } else {
                    ""
                };
                (format!("{:+.2}%", rt * 100.0), c)
            }
            None => ("-".into(), ""),
        };
        let eps = match r.eps {
            Some(e) if krw => fmt_price(e, true),
            Some(e) => format!("{}${}", if e < 0.0 { "-" } else { "" }, fmt_price(e.abs(), false)),
            None => "-".into(),
        };
        let per = r.per().map(|p| format!("{p:.2}")).unwrap_or_else(|| "-".into());
        let rsi = |v: Option<f64>| right(&v.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()), 7);
        // 200일선 위 빨강, 아래 파랑
        let (rc, rr) = match r.vs_ma() {
            Some(1) if color => (red, rst),
            Some(-1) if color => (blue, rst),
            _ => ("", ""),
        };
        // 단기 이동평균: 현재가가 선 위면 빨강, 아래면 파랑
        let mas: Vec<String> = (0..SHORT_MAS.len())
            .map(|i| {
                let Some(m) = r.short_ma(i) else { return right("-", 11) };
                let v = if krw { fmt_price(m, true) } else { format!("${}", fmt_price(m, false)) };
                let p = r.price.unwrap_or(m);
                let c = if !color || p == m {
                    ""
                } else if p > m {
                    red
                } else {
                    blue
                };
                if c.is_empty() {
                    right(&v, 11)
                } else {
                    format!("{c}{}{rst}", right(&v, 11))
                }
            })
            .collect();
        out += &format!(
            "{} {} {} {} {} {} {} {rc}{}{rr} {rc}{}{rr} {c}{} {}{rst}\n",
            right(&(i + 1).to_string(), 3),
            left(&r.code, 8),
            left(&clip(&r.name, 20), 20),
            right(&eps, 10),
            right(&per, 7),
            mas[0],
            mas[1],
            rsi(r.rsi()),
            rsi(r.long_rsi()),
            right(&price, 12),
            right(&rate, 9),
        );
    }
    out
}

/// 표 아래 안내: 종가로 대신한 종목, 시세를 못 받은 종목, 현재가 조회 에러
pub fn footnote(rows: &[Row], price_err: Option<&str>) -> String {
    let mut out = String::new();
    if rows.iter().any(|r| r.from_close) {
        out += "\n* 현재가 뒤에 *가 붙은 종목은 현재가가 없어 최근 일봉 종가로 표시 (휴장·장 마감)";
    }
    let missing: Vec<&str> = rows.iter().filter(|r| r.price.is_none()).map(|r| r.code.as_str()).collect();
    if !missing.is_empty() {
        out += &format!("\n* 시세를 받지 못한 종목: {} (종목코드 확인)", missing.join(", "));
    }
    if let Some(e) = price_err {
        out += &format!("\n* 현재가 조회 실패: {e}");
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// 화면이 터미널 높이(rows)보다 길면 마지막 줄을 "… N줄 더" 안내로 바꿔 rows줄에 맞춘다
pub fn fit_height(screen: &str, rows: usize, dim: &str, rst: &str) -> String {
    let lines: Vec<&str> = screen.trim_end_matches('\n').split('\n').collect();
    let rows = rows.max(2);
    if lines.len() <= rows {
        return screen.to_string();
    }
    let keep = rows - 1;
    let mut out = lines[..keep].join("\n");
    out += &format!("\n{dim}… {}줄 더 (창을 키우면 모두 보임){rst}", lines.len() - keep);
    out
}

#[cfg(test)]
mod tests {
    use super::super::{build_row, Daily, Tech};
    use super::*;

    fn wave(n: usize) -> Vec<f64> {
        (0..n).map(|i| 100.0 + (i as f64 * 0.7).sin() * 5.0 + i as f64 * 0.1).collect()
    }

    fn row(code: &str, price: f64, base: Option<f64>) -> Row {
        Row { code: code.into(), price: Some(price), base, ..Default::default() }
    }

    #[test]
    fn closed_market_falls_back_to_last_close() {
        let d = Daily {
            last: Some((56500.0, "2026-12-11T00:00:00+09:00".into())),
            prev: Some(55800.0),
            ..Default::default()
        };
        let r = build_row("005930", None, None, Some(&d));
        assert_eq!(r.price, Some(56500.0));
        assert!(r.from_close);
        assert!(r.krw());
        let t = render_table(std::slice::from_ref(&r), false);
        assert!(t.contains("56,500*") && t.contains("+1.25%"), "{t}");
        assert!(footnote(&[r], None).contains("종가"));
        // 현재가가 오면 그걸 쓰고 종가 표시는 안 함
        let p = serde_json::json!({"lastPrice": "57000", "currency": "KRW", "timestamp": "2026-12-14T09:00:01+09:00"});
        let r = build_row("005930", None, Some(&p), Some(&d));
        assert_eq!(r.price, Some(57000.0));
        assert!(!r.from_close);
        // 아무것도 없으면 빈 줄 + 안내
        let r = build_row("ZZZZ", None, None, None);
        assert!(footnote(&[r], Some("HTTP 500")).contains("ZZZZ"));
    }

    #[test]
    fn fit_height_cuts_long_screen_with_hint() {
        let s = "a\nb\nc\nd\ne\n";
        assert_eq!(fit_height(s, 10, "", ""), s);
        assert_eq!(fit_height(s, 3, "", ""), "a\nb\n… 3줄 더 (창을 키우면 모두 보임)");
    }

    #[test]
    fn table_formats_krw_and_usd() {
        let mut kr = row("005930", 56500.0, Some(55800.0));
        kr.name = "삼성전자".into();
        kr.currency = "KRW".into();
        kr.eps = Some(5000.0);
        let mut us = row("AAPL", 190.5, Some(195.0));
        us.currency = "USD".into();
        let t = render_table(&[kr, us, Row { code: "XYZ".into(), ..Default::default() }], false);
        assert!(t.contains("56,500") && t.contains("+1.25%"), "{t}");
        assert!(t.contains("$190.50") && t.contains("-2.31%"), "{t}");
        let head: Vec<&str> = t.lines().next().unwrap().split_whitespace().collect();
        assert_eq!(
            head,
            ["종목", "종목명", "EPS", "PER", "MA(5)", "MA(30)", "RSI(14)", "RSI(30)", "현재가", "등락률"],
            "{t}"
        );
        assert!(!t.contains('\x1b'));
        // 행번호: 표시 순서대로 1부터
        let nums: Vec<&str> = t.lines().skip(2).map(|l| l.split_whitespace().next().unwrap_or("")).collect();
        assert_eq!(nums, ["1", "2", "3"], "{t}");
        // 한글 이름이 있어도 줄 폭이 모두 같다
        assert!(t.lines().all(|l| width(l) == 115), "{t}");
    }

    #[test]
    fn table_shows_eps_and_per() {
        let mut kr = row("005930", 174800.0, Some(171700.0));
        kr.currency = "KRW".into();
        kr.eps = Some(31809.0);
        let mut us = row("AAPL", 326.97, Some(327.68));
        us.currency = "USD".into();
        us.eps = Some(8.97);
        let mut loss = row("LOSS", 10.0, None);
        loss.eps = Some(-1.5);
        let t = render_table(&[kr, us, loss, row("XYZ", 1.0, None)], false);
        assert!(t.contains("EPS") && t.contains("PER"), "{t}");
        assert!(t.contains("31,809") && t.contains("5.50"), "{t}");
        assert!(t.contains("$8.97") && t.contains("36.45"), "{t}");
        assert!(t.contains("-$1.50"), "{t}");
        // 적자·EPS 없음이면 PER은 "-"
        let loss_line = t.lines().find(|l| l[4..].starts_with("LOSS")).unwrap();
        assert!(loss_line.split_whitespace().nth(3) == Some("-"), "{loss_line}");
    }

    #[test]
    fn rsi_colored_by_200_day_line() {
        let tech = Tech::from_closes(&wave(200));
        let ma = tech.unwrap().ma(0.0).unwrap() * 200.0 / 199.0; // 현재가 = 나머지 평균이면 선 위·아래 경계 근처
        let mut above = row("UP", ma * 1.2, None);
        above.tech = tech;
        let mut below = row("DN", ma * 0.8, None);
        below.tech = tech;
        assert_eq!(above.vs_ma(), Some(1));
        assert_eq!(below.vs_ma(), Some(-1));
        let t = render_table(&[above.clone(), below.clone(), row("NA", 1.0, None)], true);
        let line = |c: &str| t.lines().find(|l| l.get(4..).is_some_and(|x| x.starts_with(c))).unwrap().to_string();
        let rsi_up = format!("{:.1}", above.rsi().unwrap());
        let rsi_dn = format!("{:.1}", below.rsi().unwrap());
        assert!(line("UP").contains(&format!("\x1b[31m{}{rsi_up}\x1b[0m", " ".repeat(7 - rsi_up.len()))), "{t}");
        assert!(line("DN").contains(&format!("\x1b[34m{}{rsi_dn}\x1b[0m", " ".repeat(7 - rsi_dn.len()))), "{t}");
        assert!(!line("NA").contains("\x1b[31m") && !line("NA").contains("\x1b[34m"), "{t}");
        assert!(render_table(&[above], false).contains("RSI(14)"));
    }

    #[test]
    fn table_shows_ma5_ma30_colored_by_price() {
        let closes: Vec<f64> = (1..=40).map(|i| i as f64).collect();
        let tech = Tech::from_closes(&closes);
        // 5일선 = (36+37+38+39+p)/5, 30일선 = (11..=39 합 + p)/30
        let t = tech.unwrap();
        assert_eq!(t.short_ma(0, 40.0), Some(38.0));
        assert_eq!(t.short_ma(1, 40.0), Some(25.5));
        assert!(Tech::from_closes(&closes[..4]).unwrap().short_ma(0, 1.0).is_none());
        assert!(Tech::from_closes(&closes[..5]).unwrap().short_ma(0, 1.0).is_some());
        let mut mid = row("MID", 34.0, None); // 5일선(36.8) 아래, 30일선(25.3) 위
        mid.currency = "USD".into();
        mid.tech = tech;
        let tb = render_table(&[mid, row("NA", 1.0, None)], true);
        assert!(tb.contains("MA(5)") && tb.contains("MA(30)"), "{tb}");
        let line = tb.lines().find(|l| l.get(4..).is_some_and(|x| x.starts_with("MID"))).unwrap();
        assert!(line.contains("\x1b[34m     $36.80\x1b[0m"), "{line}");
        assert!(line.contains("\x1b[31m     $25.30\x1b[0m"), "{line}");
        let plain = render_table(&[row("NA", 1.0, None)], false);
        assert_eq!(plain.lines().next().map(width), plain.lines().nth(1).map(width), "{plain}");
    }

    #[test]
    fn long_names_are_clipped() {
        let c = clip("아주아주아주긴종목이름입니다요", 20);
        assert!(width(&c) <= 20, "{c}");
        assert!(c.ends_with('…'));
    }
}

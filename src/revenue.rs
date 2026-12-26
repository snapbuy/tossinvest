//! `toss-ticker rev <종목...>`: 기업의 매출 성장을 표·막대·요약으로 출력
//!
//! 자료는 `cash`·`cpx`·`np`와 같은 야후 파이낸스 재무제표다 (cashflow.rs에서 받음). 토스 자격증명은 필요 없다.

use anyhow::{bail, Result};

use crate::cashflow::{self, month, months_apart, Flow, Info, Statement, Unit, BLUE, BOLD, DIM, RED, RST};
use crate::watch::{left, right};

pub const USAGE: &str = "\
사용법: toss-ticker rev <종목...>

  기업의 매출(revenue) 성장을 종목마다 출력합니다.
    표      연간 최근 4년 + 최근 4분기 합, 그리고 최근 5분기
    막대    매출 크기와 성장률 (늘면 빨강, 줄면 파랑)
    요약    연평균 성장률, 성장이 빨라지는지, 1년 전 같은 분기 대비, 시가총액 ÷ 매출

  성장률      바로 앞 연도·분기 대비 (최근4분기는 마지막 연도 대비)
  증가액      바로 앞 연도·분기보다 늘어난 매출
  영업이익률  영업이익 ÷ 매출. 매출이 늘 때 같이 오르면 남는 장사가 커지는 것

  은행·보험사 등은 야후에 영업이익이 없어 -로 나오고, 매출도 회사 발표와 기준이 다를 수 있습니다.
  자료: 야후 파이낸스(재무제표), 네이버 증권(종목명·시가총액). 토스 자격증명 없이 됩니다.

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개. ETF는 없음.

  예: toss-ticker rev 005930
      toss-ticker rev NVDA AAPL";

/// 막대 최대 칸 수
const BAR: usize = 40;

/// 소문자만 명령. 대문자는 종목 티커로 본다
pub fn is_cmd(a: &str) -> bool {
    matches!(a, "rev" | "--rev")
}

/// 성장률(%). 앞 매출이 0 이하면 비율에 뜻이 없어 None
fn growth(prev: f64, cur: f64) -> Option<f64> {
    (prev > 0.0).then_some((cur / prev - 1.0) * 100.0)
}

/// 여러 해의 연평균 성장률(%)
fn cagr(first: f64, last: f64, years: f64) -> Option<f64> {
    (first > 0.0 && last > 0.0 && years > 0.0).then(|| ((last / first).powf(1.0 / years) - 1.0) * 100.0)
}

fn pct(v: f64) -> String {
    format!("{v:+.1}%")
}

struct Row {
    date: String,
    label: String,
    revenue: f64,
    operating_income: Option<f64>,
    /// 비교할 앞 기간의 매출
    prev: Option<f64>,
}

impl Row {
    fn growth(&self) -> Option<f64> {
        growth(self.prev?, self.revenue)
    }
}

/// 간격이 `gap`개월인 앞 줄하고만 비교한다 (야후에 빠진 분기가 있으면 "-")
fn rows(list: &[(String, Flow)], gap: i32) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    for (date, f) in list {
        let Some(revenue) = f.revenue else { continue };
        let prev = out.last().filter(|p| months_apart(&p.date, date) == Some(gap)).map(|p| p.revenue);
        out.push(Row {
            date: date.clone(),
            label: month(date).to_string(),
            revenue,
            operating_income: f.operating_income,
            prev,
        });
    }
    out
}

/// 늘었으면 빨강, 줄었으면 파랑
fn paint(s: &str, v: Option<f64>, color: bool) -> String {
    match v {
        Some(x) if color && x > 0.0 => format!("{RED}{s}{RST}"),
        Some(x) if color && x < 0.0 => format!("{BLUE}{s}{RST}"),
        _ => s.to_string(),
    }
}

fn table(rows: &[Row], first: &str, u: &Unit, color: bool) -> String {
    let mut out = left(first, 11);
    for h in ["매출", "성장률", "증가액", "영업이익", "영업이익률"] {
        out += &right(h, 12);
    }
    out += "\n";
    out += &"-".repeat(71);
    out += "\n";
    for r in rows {
        let cell = |s: Option<String>| right(&s.unwrap_or_else(|| "-".into()), 12);
        let g = r.growth();
        out += &left(&r.label, 11);
        out += &cell(Some(u.num(r.revenue)));
        out += &paint(&cell(g.map(pct)), g, color);
        out += &cell(r.prev.map(|p| u.num(r.revenue - p)));
        out += &cell(r.operating_income.map(|x| u.num(x)));
        out += &cell(r.operating_income.filter(|_| r.revenue > 0.0).map(|x| format!("{:.1}%", x / r.revenue * 100.0)));
        out += "\n";
    }
    out
}

fn bars(rows: &[Row], u: &Unit, color: bool) -> String {
    let max = rows.iter().map(|r| r.revenue).fold(0.0, f64::max);
    let mut out = String::new();
    for r in rows {
        let n = if max > 0.0 { (r.revenue.max(0.0) / max * BAR as f64).round() as usize } else { 0 };
        let g = r.growth();
        let note = g.map(|x| format!(" ({})", pct(x))).unwrap_or_default();
        out += &format!(
            "{}│{} {}{}\n",
            left(&r.label, 11),
            paint(&"█".repeat(n), g, color),
            u.num(r.revenue),
            paint(&note, g, color)
        );
    }
    out
}

/// `years`는 연간만, `ttm`은 마지막 연도보다 새로운 최근 4분기 합
fn summary(s: &Statement, years: &[Row], ttm: Option<&Row>, quarters: &[Row], info: &Info, u: &Unit) -> Vec<String> {
    let mut out = Vec::new();
    let Some(latest) = ttm.or(years.last()) else { return out };
    let mut line = format!("{} 매출 {}", latest.label, u.with_label(latest.revenue));
    if let Some(g) = latest.growth() {
        line += &format!(", {} 대비 {}", if ttm.is_some() { "마지막 연도" } else { "전년" }, pct(g));
    }
    out.push(line);
    // 계절을 타는 회사가 많아 최근 분기는 1년 전 같은 분기와 비교
    if let Some(q) = quarters.last() {
        let year_ago = quarters.iter().find(|p| months_apart(&p.date, &q.date) == Some(12));
        if let Some(g) = year_ago.and_then(|p| growth(p.revenue, q.revenue)) {
            out.push(format!("최근 분기({}) {}, 1년 전 같은 분기 대비 {}", q.label, u.with_label(q.revenue), pct(g)));
        }
    }
    if let [first, .., last] = years {
        let n = months_apart(&first.date, &last.date).unwrap_or(0) as f64 / 12.0;
        if let Some(g) = cagr(first.revenue, last.revenue, n).filter(|_| n >= 2.0) {
            out.push(format!("{} → {} {n:.0}년 연평균 {}", first.label, last.label, pct(g)));
        }
    }
    if let [.., a, b] = years {
        if let (Some(x), Some(y)) = (a.growth(), b.growth()) {
            // 1%p 안쪽 차이는 비슷하다고 본다
            let note = match y - x {
                d if d > 1.0 => "빨라짐",
                d if d < -1.0 => "느려짐",
                _ => "비슷함",
            };
            out.push(format!("연간 성장률 {}({}) → {}({}), {note}", pct(x), a.label, pct(y), b.label));
        }
    }
    match &info.cap {
        Some((cap, c)) if *c == s.currency && latest.revenue > 0.0 => {
            out.push(format!("시가총액은 매출의 {:.1}배 (PSR)", cap / latest.revenue))
        }
        Some((_, c)) if *c != s.currency => {
            out.push(format!("시가총액 ÷ 매출: 계산 안 함 (재무제표 {}, 시가총액 {c})", s.currency))
        }
        _ => {}
    }
    out
}

pub fn render(code: &str, info: &Info, s: &Statement, color: bool) -> Result<String> {
    let (bold, dim, rst) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let mut years = rows(&s.annual, 12);
    let ttm = s.newer_trailing().and_then(|(d, f)| {
        Some(Row {
            date: d.clone(),
            label: "최근4분기".into(),
            revenue: f.revenue?,
            operating_income: f.operating_income,
            prev: years.last().map(|r| r.revenue),
        })
    });
    let quarters = rows(&s.quarterly, 3);
    if years.is_empty() && quarters.is_empty() {
        bail!("야후 재무제표에 매출 항목이 없음");
    }
    let max = years.iter().chain(&ttm).chain(&quarters).map(|r| r.revenue).fold(0.0, f64::max);
    let u = Unit::of(&s.currency, max);
    let lines = summary(s, &years, ttm.as_ref(), &quarters, info, &u);

    let name = if info.name.is_empty() { String::new() } else { format!("{} ", info.name) };
    let mut out = format!("{bold}{name}({code}) 매출 성장{rst}  단위: {}", u.label);
    if let Some(t) = &ttm {
        out += &format!(", 최근4분기 = {}까지 1년", month(&t.date));
    }
    out += "\n\n";
    years.extend(ttm);
    for (list, first) in [(&years, "연간"), (&quarters, "분기")] {
        if !list.is_empty() {
            out += &format!("{}\n{}\n", table(list, first, &u, color), bars(list, &u, color));
        }
    }
    if !lines.is_empty() {
        out += &format!("{bold}요약{rst}\n");
        for l in lines {
            out += &format!("  {l}\n");
        }
    }
    out += &format!("{dim}자료: 야후 파이낸스, 시가총액은 네이버 증권{rst}\n");
    Ok(out)
}

pub async fn run(symbols: Vec<String>) -> Result<()> {
    cashflow::show(&symbols, render).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(rev: f64, op: Option<f64>) -> Flow {
        Flow { revenue: Some(rev * 1e12), operating_income: op.map(|x| x * 1e12), ..Default::default() }
    }

    fn samsung() -> Statement {
        Statement {
            currency: "KRW".into(),
            annual: vec![
                ("2022-12-31".into(), flow(302.23, Some(43.38))),
                ("2023-12-31".into(), flow(258.94, Some(6.57))),
                ("2024-12-31".into(), flow(300.87, Some(32.73))),
                ("2025-12-31".into(), flow(333.61, Some(43.60))),
            ],
            quarterly: vec![
                ("2025-09-30".into(), flow(86.06, Some(12.17))),
                // 2025-12가 빠진 경우
                ("2026-03-31".into(), flow(133.87, Some(57.23))),
                ("2026-06-30".into(), flow(171.50, Some(89.49))),
                ("2026-09-30".into(), flow(195.25, Some(107.44))),
            ],
            trailing: Some(("2026-09-30".into(), flow(594.46, Some(274.24)))),
        }
    }

    #[test]
    fn command_and_growth() {
        assert!(is_cmd("rev") && is_cmd("--rev") && !is_cmd("REV") && !is_cmd("revenue"));
        assert_eq!(growth(0.0, 5.0), None);
        assert!((growth(100.0, 90.0).unwrap() + 10.0).abs() < 1e-9);
        assert!((cagr(100.0, 121.0, 2.0).unwrap() - 10.0).abs() < 1e-9);
        let q = rows(&samsung().quarterly, 3);
        assert_eq!((q[0].growth(), q[1].growth()), (None, None)); // 빠진 분기 너머로는 비교하지 않음
        assert_eq!(pct(q[2].growth().unwrap()), "+28.1%");
    }

    #[test]
    fn renders_revenue() {
        let info = Info { name: "삼성전자".into(), cap: Some((1075.13e12, "KRW".into())), ..Default::default() };
        let t = render("005930", &info, &samsung(), false).unwrap();
        assert!(!t.contains('\x1b') && t.contains("단위: 조원, 최근4분기 = 2026-09까지 1년"), "{t}");
        let line = |p: &str| t.lines().find(|l| l.starts_with(p)).unwrap().split_whitespace().collect::<Vec<_>>();
        assert_eq!(line("2023-12"), ["2023-12", "258.9", "-14.3%", "-43.3", "6.6", "2.5%"]);
        assert_eq!(line("최근4분기 "), ["최근4분기", "594.5", "+78.2%", "260.9", "274.2", "46.1%"]);
        assert!(t.contains(&format!("│{} 594.5 (+78.2%)", "█".repeat(BAR))), "{t}");
        assert!(t.contains("1년 전 같은 분기 대비 +126.9%"), "{t}");
        assert!(t.contains("2022-12 → 2025-12 3년 연평균 +3.3%"), "{t}");
        assert!(t.contains("+16.2%(2024-12) → +10.9%(2025-12), 느려짐"), "{t}");
        assert!(t.contains("매출의 1.8배 (PSR)"), "{t}");
        let c = render("005930", &info, &samsung(), true).unwrap();
        assert!(c.contains(RED) && c.contains(BLUE));
    }

    #[test]
    fn banks_currency_and_missing() {
        let s = Statement {
            currency: "TWD".into(),
            annual: vec![("2025-12-31".into(), flow(0.2, None))],
            ..Default::default()
        };
        let info = Info { cap: Some((1e12, "USD".into())), ..Default::default() };
        let t = render("X", &info, &s, false).unwrap();
        assert!(t.contains("계산 안 함") && !t.contains("연평균") && !t.contains("대비"), "{t}");
        assert!(render("X", &info, &Statement::default(), false).is_err());
    }
}

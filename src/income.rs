//! `toss-ticker inc <종목...>`: 손익계산서(income statement) 추이. 매출에서 비용을 차례로 빼 순이익까지 보여 준다
//!
//! 자료는 야후 파이낸스 (cashflow.rs·statement.rs). 토스 자격증명은 필요 없다.
//! 순이익은 `np`와 같은 지배주주 순이익이다.

use anyhow::Result;

use crate::cashflow::{self, month, series_types, Info, BOLD, DIM, RST};
use crate::statement::{self, growth, percent, table, unit, Items, Kind, Line, Period};
use toss_ticker::text::pad;

pub const USAGE: &str = "\
사용법: toss-ticker inc <종목...>

  기업의 손익계산서 추이를 종목마다 출력합니다.
    표      연간 최근 4년 + 최근 4분기 합, 그리고 최근 5분기 (항목이 줄, 기간이 열)
    막대    매출을 100으로 봤을 때 비용과 이익의 몫
    요약    매출·영업이익 증가, 영업이익률 변화, 세율

  매출총이익    매출 − 매출원가 (만드는 데 든 돈)
  영업이익      매출총이익 − 판관·연구비 (파는 데·개발에 든 돈)
  영업외손익    이자·환율·투자처럼 본업 밖의 손익 (세전이익 − 영업이익)
  순이익        세금까지 뺀 지배주주 몫
  매출 성장률   바로 앞 연도·분기 대비 (최근4분기는 마지막 연도 대비)

  은행·보험사 등은 원가·영업이익 구분이 없어 그 줄이 빠지고, 은행은 순이자이익·비이자비용이 나옵니다.
  자료: 야후 파이낸스(재무제표), 네이버 증권(종목명). 토스 자격증명 없이 됩니다.

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개. ETF는 없음.

  예: toss-ticker inc 005930
      toss-ticker inc NVDA AAPL";

const BAR: usize = 40;

pub const REVENUE: &str = "OperatingRevenue";
const FIELDS: [&str; 11] = [
    REVENUE,
    "CostOfRevenue",
    "GrossProfit",
    "OperatingExpense",
    "ResearchAndDevelopment",
    "OperatingIncome",
    "PretaxIncome",
    "TaxProvision",
    "NetIncome",
    "NetInterestIncome",
    "NonInterestExpense",
];

/// 소문자만 명령. 대문자는 종목 티커로 본다
pub fn is_cmd(a: &str) -> bool {
    matches!(a, "inc" | "--inc")
}

pub fn margin(p: &Period, name: &str) -> Option<f64> {
    percent(p.get(name), p.get(REVENUE))
}

fn lines(financial: bool) -> Vec<Line> {
    let mut v = vec![Line { label: "매출", kind: Kind::Total, value: |p| p.get(REVENUE) }];
    // 일반 기업의 순이자이익은 영업외손익에 이미 들어 있어 금융회사만 보여 준다
    if financial {
        v.push(Line { label: "  순이자이익", kind: Kind::Money, value: |p| p.get("NetInterestIncome") });
        v.push(Line { label: "- 비이자비용", kind: Kind::Money, value: |p| p.get("NonInterestExpense") });
    }
    v.extend([
        Line { label: "- 매출원가", kind: Kind::Money, value: |p| p.get("CostOfRevenue") },
        Line { label: "매출총이익", kind: Kind::Total, value: |p| p.get("GrossProfit") },
        Line { label: "- 판관·연구비", kind: Kind::Money, value: |p| p.get("OperatingExpense") },
        Line { label: "  (연구개발비)", kind: Kind::Money, value: |p| p.get("ResearchAndDevelopment") },
        Line { label: "영업이익", kind: Kind::Total, value: |p| p.get("OperatingIncome") },
        Line {
            label: "+ 영업외손익",
            kind: Kind::Signed,
            value: |p| Some(p.get("PretaxIncome")? - p.get("OperatingIncome")?),
        },
        Line { label: "세전이익", kind: Kind::Total, value: |p| p.get("PretaxIncome") },
        Line { label: "- 법인세", kind: Kind::Money, value: |p| p.get("TaxProvision") },
        Line { label: "순이익", kind: Kind::Total, value: |p| p.get("NetIncome") },
        Line { label: "매출 성장률", kind: Kind::Growth, value: |p| p.get(REVENUE) },
        Line { label: "매출총이익률", kind: Kind::Percent, value: |p| margin(p, "GrossProfit") },
        Line { label: "영업이익률", kind: Kind::Percent, value: |p| margin(p, "OperatingIncome") },
        Line { label: "순이익률", kind: Kind::Percent, value: |p| margin(p, "NetIncome") },
    ]);
    v
}

/// 매출을 100으로 본 몫. 적자 항목은 막대 없이 숫자만
fn shares(p: &Period) -> String {
    let mut out = String::new();
    for (label, name, c) in [
        ("매출원가", "CostOfRevenue", "░"),
        ("판관·연구비", "OperatingExpense", "░"),
        ("영업이익", "OperatingIncome", "█"),
        ("순이익", "NetIncome", "█"),
    ] {
        if let Some(m) = margin(p, name) {
            // 비용이 매출보다 큰 회사는 100에서 자른다
            let n = (m.clamp(0.0, 100.0) / 100.0 * BAR as f64).round() as usize;
            out += &format!("{}│{} {m:.1}\n", pad(label, 13), c.repeat(n));
        }
    }
    out
}

/// 마지막 기간과 그 앞 연도의 비교
fn summary(s: &Items, columns: &[&Period]) -> Vec<String> {
    let mut out = Vec::new();
    let [.., prev, last] = columns else { return out };
    let base = if s.trailing.is_some() { "마지막 연도" } else { "전년" };
    if let Some(r) = growth(prev.get(REVENUE), last.get(REVENUE)) {
        let mut line = format!("{} 매출 {base} 대비 {r:+.1}%", last.label);
        // 적자가 끼면 증감률에 뜻이 없다
        if let Some(o) = growth(prev.get("OperatingIncome"), last.get("OperatingIncome").filter(|x| *x > 0.0)) {
            line += &format!(", 영업이익 {o:+.1}%");
        }
        out.push(line);
    }
    if let (Some(a), Some(b)) = (margin(prev, "OperatingIncome"), margin(last, "OperatingIncome")) {
        let note = match b - a {
            d if d > 1.0 => "매출에서 남는 몫이 커짐",
            d if d < -1.0 => "매출에서 남는 몫이 작아짐",
            _ => "비슷함",
        };
        out.push(format!("영업이익률 {a:.1}% → {b:.1}% ({:+.1}%p, {note})", b - a));
    }
    if let Some(t) = percent(last.get("TaxProvision"), last.get("PretaxIncome")).filter(|t| *t >= 0.0) {
        out.push(format!("세금은 세전이익의 {t:.1}%"));
    }
    out
}

pub fn render(code: &str, info: &Info, s: &Items, color: bool) -> Result<String> {
    let (bold, dim, rst) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let years: Vec<&Period> = s.annual.iter().chain(&s.trailing).collect();
    let quarters: Vec<&Period> = s.quarterly.iter().collect();
    let lines = lines(info.financial);
    let all: Vec<&Period> = years.iter().chain(&quarters).copied().collect();
    let u = unit(&s.currency, &lines, &all);

    let name = if info.name.is_empty() { String::new() } else { format!("{} ", info.name) };
    let mut out = format!("{bold}{name}({code}) 손익계산서{rst}  단위: {}", u.label);
    if let Some(t) = &s.trailing {
        out += &format!(", 최근4분기 = {}까지 1년", month(&t.date));
    }
    out += "\n\n";
    for (list, first, gap) in [(&years, "연간", 12), (&quarters, "분기", 3)] {
        if !list.is_empty() {
            out += &format!("{}\n", table(first, list, &lines, gap, &u, color));
        }
    }
    let last = years.last().or(quarters.last());
    if let Some((p, bars)) = last.map(|p| (p, shares(p))).filter(|(_, b)| !b.is_empty()) {
        out += &format!("{bold}매출을 100으로 보면 ({}){rst}\n{bars}\n", p.label);
    }
    let notes = summary(s, &years);
    if !notes.is_empty() {
        out += &format!("{bold}요약{rst}\n");
        for l in notes {
            out += &format!("  {l}\n");
        }
    }
    out += &format!("{dim}순이익 = 지배주주 순이익. 자료: 야후 파이낸스{rst}\n");
    Ok(out)
}

pub async fn run(symbols: Vec<String>) -> Result<()> {
    let types = series_types(&["annual", "quarterly", "trailing"], FIELDS.iter().copied());
    cashflow::show_with(&symbols, &types, |v| statement::parse(v, REVENUE), render).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::statement::tests::response;

    fn samsung() -> Items {
        let (y, t) = ("2025-12-31", "2026-09-30");
        let v = response(
            "KRW",
            &[
                ("annualOperatingRevenue", &[("2024-12-31", 300.87e12), (y, 333.61e12)]),
                ("annualOperatingIncome", &[("2024-12-31", 32.73e12), (y, 43.60e12)]),
                ("annualPretaxIncome", &[(y, 49.48e12)]),
                ("trailingOperatingRevenue", &[(t, 594.46e12)]),
                ("trailingCostOfRevenue", &[(t, 213.73e12)]),
                ("trailingOperatingExpense", &[(t, 106.49e12)]),
                ("trailingOperatingIncome", &[(t, 274.24e12)]),
                ("trailingPretaxIncome", &[(t, 272.83e12)]),
                ("trailingTaxProvision", &[(t, 59.20e12)]),
                ("trailingNetIncome", &[(t, 212.87e12)]),
                ("trailingNetInterestIncome", &[(t, 5.32e12)]),
                ("quarterlyOperatingRevenue", &[("2026-06-30", 171.5e12), (t, 195.25e12)]),
            ],
        );
        statement::parse(&v, REVENUE).unwrap()
    }

    #[test]
    fn renders_income_statement() {
        assert!(is_cmd("inc") && is_cmd("--inc") && !is_cmd("INC") && !is_cmd("income"));
        let info = Info { name: "삼성전자".into(), ..Default::default() };
        let t = render("005930", &info, &samsung(), false).unwrap();
        assert!(!t.contains('\x1b') && t.contains("단위: 조원, 최근4분기 = 2026-09까지 1년"), "{t}");
        let row = |p: &str| {
            t.lines().find_map(|l| l.strip_prefix(p)).unwrap().split_whitespace().map(String::from).collect::<Vec<_>>()
        };
        assert_eq!(row("매출 "), ["300.9", "333.6", "594.5"]);
        assert_eq!(row("+ 영업외손익"), ["-", "5.9", "-1.4"]);
        assert_eq!(row("매출 성장률"), ["-", "+10.9%", "+78.2%"]);
        assert_eq!(row("영업이익률"), ["10.9%", "13.1%", "46.1%"]);
        assert!(!t.contains("순이자이익") && !t.contains("매출총이익"), "{t}"); // 값이 없는 줄은 빠짐
        assert!(
            t.contains("매출을 100으로 보면 (최근4분기)") && t.contains(&format!("│{} 36.0", "░".repeat(14))),
            "{t}"
        );
        assert!(t.contains("마지막 연도 대비 +78.2%, 영업이익 +529.0%"), "{t}");
        assert!(t.contains("13.1% → 46.1% (+33.1%p, 매출에서 남는 몫이 커짐)"), "{t}");
        assert!(t.contains("세금은 세전이익의 21.7%"), "{t}");
        let bank = render("X", &Info { financial: true, ..Default::default() }, &samsung(), true).unwrap();
        assert!(bank.contains("순이자이익") && bank.contains(BOLD), "{bank}");
    }

    #[test]
    fn losses() {
        let y = "2025-12-31";
        let v = response(
            "USD",
            &[
                ("annualOperatingRevenue", &[("2024-12-31", 5e9), (y, 5e9)]),
                ("annualCostOfRevenue", &[(y, 6e9)]),
                ("annualOperatingIncome", &[("2024-12-31", 1e9), (y, -3e9)]),
                ("annualPretaxIncome", &[(y, -3e9)]),
                ("annualTaxProvision", &[(y, 1e7)]),
            ],
        );
        let t = render("X", &Info::default(), &statement::parse(&v, REVENUE).unwrap(), false).unwrap();
        assert!(t.contains(&format!("│{} 120.0", "░".repeat(BAR))) && t.contains("│ -60.0"), "{t}");
        assert!(t.contains("전년 대비 +0.0%\n") && !t.contains("세금은") && t.contains("작아짐"), "{t}");
    }
}

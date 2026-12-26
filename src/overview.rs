//! `toss-ticker fundamentals <종목...>`: `rev`·`inc`·`np`·`cash`·`cpx`·`bal`의 핵심을 한 화면에 요약
//!
//! 자료는 다른 재무 명령과 같은 야후 파이낸스에서 한 번에 받는다 (cashflow.rs·statement.rs).
//! 대차대조표는 시점 값이라 '최근4분기' 열에는 가장 최근 분기 말 값을 넣는다.
//! (네이버 EPS를 받는 fundamentals.rs와는 다른 파일이다)

use anyhow::Result;

use crate::balance::{current_ratio, debt_ratio, liabilities, net_cash, ASSETS, EQUITY};
use crate::cashflow::{self, month, months_apart, series_types, Info, Unit, BOLD, DIM, RST};
use crate::income::{margin, REVENUE};
use crate::statement::{self, growth, percent, table, unit, Items, Kind, Line, Period};
use crate::watch::left;

pub const USAGE: &str = "\
사용법: toss-ticker fundamentals <종목...>

  기업의 재무 상태를 한 화면에 요약합니다. 연간 최근 4년 + 최근 4분기 합.
    성장·이익  매출, 영업이익, 순이익과 성장률·이익률
    현금흐름   영업현금, 설비투자, 잉여현금흐름(FCF)
    재무상태   자산, 부채, 자본, 순현금, 부채비율·유동비율
               ('최근4분기' 열은 가장 최근 분기 말 값)
    요약       성장, 이익, 현금, 투자, 안정성, 가격(PER·PBR·PSR·FCF 수익률)을 한 줄씩

  자세히 보려면: rev(매출), inc(손익계산서), np(순이익), cash(현금흐름), cpx(설비투자), bal(대차대조표)

  은행·보험·증권사는 예금·보험금이 현금흐름과 부채에 섞여 있어 현금·투자 줄과 순현금을 빼고 보여 줍니다.
  자료: 야후 파이낸스(재무제표), 네이버 증권(종목명·시가총액). 토스 자격증명 없이 됩니다.

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개. ETF는 없음.

  예: toss-ticker fundamentals 005930
      toss-ticker fundamentals NVDA AAPL";

const FLOWS: [&str; 6] =
    [REVENUE, "OperatingIncome", "NetIncome", "OperatingCashFlow", "CapitalExpenditure", "FreeCashFlow"];

pub fn is_cmd(a: &str) -> bool {
    a.strip_prefix("--").unwrap_or(a).eq_ignore_ascii_case("fundamentals")
}

/// 쓴 돈(양수). 야후에는 음수로 들어온다
fn capex(p: &Period) -> Option<f64> {
    p.get("CapitalExpenditure").map(|x| if x == 0.0 { 0.0 } else { -x })
}

/// (제목, 줄들). 금융회사는 현금흐름과 순현금을 뺀다
fn sections(financial: bool) -> Vec<(&'static str, Vec<Line>)> {
    let mut out = vec![(
        "성장·이익",
        vec![
            Line { label: "매출", kind: Kind::Money, value: |p| p.get(REVENUE) },
            Line { label: "영업이익", kind: Kind::Money, value: |p| p.get("OperatingIncome") },
            Line { label: "순이익", kind: Kind::Money, value: |p| p.get("NetIncome") },
            Line { label: "매출 성장률", kind: Kind::Growth, value: |p| p.get(REVENUE) },
            Line { label: "영업이익률", kind: Kind::Percent, value: |p| margin(p, "OperatingIncome") },
            Line { label: "순이익률", kind: Kind::Percent, value: |p| margin(p, "NetIncome") },
        ],
    )];
    if !financial {
        out.push((
            "현금흐름",
            vec![
                Line { label: "영업현금", kind: Kind::Money, value: |p| p.get("OperatingCashFlow") },
                Line { label: "- 설비투자", kind: Kind::Money, value: capex },
                Line { label: "FCF", kind: Kind::Signed, value: |p| p.get("FreeCashFlow") },
            ],
        ));
    }
    let mut state = vec![
        Line { label: "자산", kind: Kind::Money, value: |p| p.get(ASSETS) },
        Line { label: "부채", kind: Kind::Money, value: liabilities },
        Line { label: "자본", kind: Kind::Money, value: |p| p.get(EQUITY) },
    ];
    if !financial {
        state.push(Line { label: "순현금", kind: Kind::Signed, value: net_cash });
    }
    state.push(Line { label: "부채비율", kind: Kind::Percent, value: debt_ratio });
    state.push(Line { label: "유동비율", kind: Kind::Percent, value: current_ratio });
    out.push(("재무상태", state));
    out
}

/// 한 줄씩 (주제, 내용, 자세히 볼 명령)
fn summary(s: &Items, columns: &[Period], info: &Info, u: &Unit) -> Vec<(&'static str, String, &'static str)> {
    let mut out = Vec::new();
    let Some(last) = columns.last() else { return out };
    let mut add = |topic, parts: Vec<Option<String>>, cmd| {
        let parts: Vec<String> = parts.into_iter().flatten().collect();
        if !parts.is_empty() {
            out.push((topic, parts.join(", "), cmd));
        }
    };

    let prev = columns.len().checked_sub(2).map(|i| &columns[i]);
    let base = if s.trailing.is_some() { "마지막 연도" } else { "전년" };
    let year_ago = s.quarterly.last().and_then(|q| {
        let p = s.quarterly.iter().find(|p| months_apart(&p.date, &q.date) == Some(12))?;
        growth(p.get(REVENUE), q.get(REVENUE)).map(|g| format!("최근 분기({}) 1년 전 대비 {g:+.1}%", q.label))
    });
    add(
        "성장",
        vec![
            prev.and_then(|p| growth(p.get(REVENUE), last.get(REVENUE))).map(|g| format!("매출 {base} 대비 {g:+.1}%")),
            year_ago,
        ],
        "rev",
    );
    add(
        "이익",
        vec![
            margin(last, "OperatingIncome").map(|m| format!("영업이익률 {m:.1}%")),
            last.get("NetIncome").map(|n| format!("순이익 {}", u.with_label(n))),
            margin(last, "NetIncome").map(|m| format!("순이익률 {m:.1}%")),
        ],
        "inc, np",
    );
    if !info.financial {
        let operating = last.get("OperatingCashFlow");
        add(
            "현금",
            vec![
                last.get("FreeCashFlow").map(|f| format!("FCF {}", u.with_label(f))),
                percent(operating, last.get("NetIncome")).map(|r| format!("영업현금은 순이익의 {:.2}배", r / 100.0)),
            ],
            "cash",
        );
        add(
            "투자",
            vec![
                capex(last).map(|c| format!("설비투자 {}", u.with_label(c))),
                percent(capex(last), operating).map(|r| format!("영업현금의 {r:.0}%")),
            ],
            "cpx",
        );
    }
    add(
        "안정성",
        vec![
            debt_ratio(last).map(|r| format!("부채비율 {r:.0}%")),
            last.get(EQUITY).filter(|e| *e <= 0.0).map(|_| "자본이 마이너스".into()),
            current_ratio(last).map(|r| format!("유동비율 {r:.0}%")),
            net_cash(last)
                .filter(|_| !info.financial)
                .map(|n| format!("{} {}", if n >= 0.0 { "순현금" } else { "순차입금" }, u.with_label(n.abs()))),
        ],
        "bal",
    );
    match &info.cap {
        Some((cap, c)) if *c == s.currency => {
            let times =
                |label: &str, v: Option<f64>| v.filter(|x| *x > 0.0).map(|x| format!("{label} {:.1}배", cap / x));
            add(
                "가격",
                vec![
                    times("PER", last.get("NetIncome")),
                    times("PBR", last.get("StockholdersEquity")),
                    times("PSR", last.get(REVENUE)),
                    last.get("FreeCashFlow")
                        .filter(|_| !info.financial)
                        .map(|f| format!("FCF 수익률 {:.1}%", f / cap * 100.0)),
                ],
                "",
            );
        }
        Some((_, c)) => {
            add("가격", vec![Some(format!("계산 안 함 (재무제표 {}, 시가총액 {c})", s.currency))], "");
        }
        None => {}
    }
    out
}

/// 연간 열 + 최근4분기 열. 최근4분기에는 가장 최근 분기 말의 대차대조표를 합친다.
/// 두 번째 값은 그 분기 이름
fn columns(s: &Items) -> (Vec<Period>, Option<String>) {
    let mut out = s.annual.clone();
    let mut state = None;
    if let Some(t) = &s.trailing {
        let mut t = t.clone();
        if let Some(q) = s.quarterly.iter().rev().find(|q| q.get(ASSETS).is_some()) {
            t.fill_from(q, &crate::balance::FIELDS);
            state = Some(q.label.clone());
        }
        out.push(t);
    }
    // 연간 자료가 없는 신규 상장사는 분기로 대신한다
    if out.is_empty() {
        out = s.quarterly.clone();
    }
    (out, state)
}

pub fn render(code: &str, info: &Info, s: &Items, color: bool) -> Result<String> {
    let (bold, dim, rst) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let (cols, state) = columns(s);
    let periods: Vec<&Period> = cols.iter().collect();
    let sections = sections(info.financial);
    // 은행 자산은 이익의 수백 배라 구역마다 단위를 따로 잡지 않고 한 단위로 통일한다
    let max = sections
        .iter()
        .map(|(_, lines)| unit(&s.currency, lines, &periods))
        .max_by(|a, b| a.scale().total_cmp(&b.scale()));
    let Some(u) = max else { anyhow::bail!("보여 줄 자료가 없음") };

    let name = if info.name.is_empty() { String::new() } else { format!("{} ", info.name) };
    let mut out = format!("{bold}{name}({code}) 재무 요약{rst}  단위: {}", u.label);
    if let Some((cap, c)) = &info.cap {
        out += &format!(", 시가총액 {}", Unit::of(c, *cap).with_label(*cap));
    }
    out += "\n";
    if let Some(t) = &s.trailing {
        out += &format!("최근4분기 = {}까지 1년", month(&t.date));
        if let Some(q) = state {
            out += &format!(", 재무상태는 {q} 말");
        }
        out += "\n";
    }
    out += "\n";
    let gap = if s.annual.is_empty() { 3 } else { 12 };
    for (title, lines) in &sections {
        out += &format!("{}\n", table(title, &periods, lines, gap, &u, color));
    }
    let notes = summary(s, &cols, info, &u);
    if !notes.is_empty() {
        out += &format!("{bold}요약{rst}\n");
        for (topic, text, cmd) in notes {
            let more = if cmd.is_empty() { String::new() } else { format!("  {dim}→ {cmd}{rst}") };
            out += &format!("  {}{text}{more}\n", left(topic, 8));
        }
    }
    out += &format!("{dim}→ 뒤는 자세히 보는 명령. 자료: 야후 파이낸스, 시가총액은 네이버 증권{rst}\n");
    Ok(out)
}

pub async fn run(symbols: Vec<String>) -> Result<()> {
    let fields = FLOWS.iter().chain(&crate::balance::FIELDS).copied();
    let types = series_types(&["annual", "quarterly", "trailing"], fields);
    cashflow::show_with(&symbols, &types, |v| statement::parse(v, REVENUE), render).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::statement::tests::response;

    fn samsung() -> Items {
        let (y, a, b) = ("2025-12-31", "2025-09-30", "2026-09-30");
        let v = response(
            "KRW",
            &[
                ("annualOperatingRevenue", &[(y, 333.61e12)]),
                ("annualTotalAssets", &[(y, 566.94e12)]),
                ("quarterlyOperatingRevenue", &[(a, 86.06e12), (b, 195.25e12)]),
                ("quarterlyTotalAssets", &[(b, 791.84e12)]),
                ("quarterlyTotalEquityGrossMinorityInterest", &[(b, 614.11e12)]),
                ("quarterlyStockholdersEquity", &[(b, 605.44e12)]),
                ("quarterlyCashAndCashEquivalents", &[(b, 214.82e12)]),
                ("quarterlyTotalDebt", &[(b, 17.19e12)]),
                ("trailingOperatingRevenue", &[(b, 594.46e12)]),
                ("trailingOperatingIncome", &[(b, 274.24e12)]),
                ("trailingNetIncome", &[(b, 212.87e12)]),
                ("trailingOperatingCashFlow", &[(b, 272.74e12)]),
                ("trailingCapitalExpenditure", &[(b, -71.72e12)]),
                ("trailingFreeCashFlow", &[(b, 201.02e12)]),
            ],
        );
        statement::parse(&v, REVENUE).unwrap()
    }

    #[test]
    fn renders_overview() {
        assert!(is_cmd("fundamentals") && is_cmd("--fundamentals") && !is_cmd("fund"));
        let info = Info { name: "삼성전자".into(), cap: Some((1075.13e12, "KRW".into())), ..Default::default() };
        let t = render("005930", &info, &samsung(), false).unwrap();
        assert!(!t.contains('\x1b') && t.contains("단위: 조원, 시가총액 1,075.1조원"), "{t}");
        assert!(t.contains("최근4분기 = 2026-09까지 1년, 재무상태는 2026-09 말"), "{t}");
        let row = |p: &str| {
            t.lines().find_map(|l| l.strip_prefix(p)).unwrap().split_whitespace().map(String::from).collect::<Vec<_>>()
        };
        assert_eq!(row("매출 "), ["333.6", "594.5"]);
        assert_eq!(row("- 설비투자"), ["-", "71.7"]);
        assert_eq!(row("자산 "), ["566.9", "791.8"]); // 분기 말 대차대조표가 최근4분기 열로
        assert_eq!(row("부채비율"), ["-", "28.9%"]);
        assert!(t.contains("매출 마지막 연도 대비 +78.2%, 최근 분기(2026-09) 1년 전 대비 +126.9%  → rev"), "{t}");
        assert!(t.contains("FCF 201.0조원, 영업현금은 순이익의 1.28배  → cash"), "{t}");
        assert!(t.contains("PER 5.1배, PBR 1.8배, PSR 1.8배, FCF 수익률 18.7%"), "{t}");
        assert!(t.contains("순현금 197.6조원"), "{t}");
    }

    #[test]
    fn banks_and_currency() {
        let bank = Info { financial: true, cap: Some((1e12, "USD".into())), ..Default::default() };
        let t = render("X", &bank, &samsung(), true).unwrap();
        assert!(!t.contains("FCF") && !t.contains("순현금") && !t.contains("설비투자"), "{t}");
        assert!(t.contains("계산 안 함") && t.contains(BOLD), "{t}");
    }
}

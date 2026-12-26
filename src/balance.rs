//! `toss-ticker bal <종목...>`: 대차대조표(재무상태표) 요약. 계좌 잔고가 아니라 기업의 자산·부채·자본
//!
//! 자료는 야후 파이낸스 (cashflow.rs·statement.rs). 토스 자격증명은 필요 없다.
//! 부채비율 = 부채총계 ÷ 자본총계(비지배지분 포함)로, 네이버 증권의 부채비율과 같은 계산이다.

use anyhow::Result;

use crate::cashflow::{self, months_apart, series_types, Info, Unit, BOLD, DIM, RST};
use crate::statement::{self, growth, percent, table, unit, Items, Kind, Line, Period};
use toss_ticker::text::pad;

pub const USAGE: &str = "\
사용법: toss-ticker bal <종목...>

  기업의 대차대조표(재무상태표) 요약을 종목마다 출력합니다. 계좌 잔고가 아닙니다.
    표      최근 4년 말과 최근 5분기 말 (항목이 줄, 기간이 열)
    막대    가장 최근 분기의 자산 구성, 부채와 자본의 비중
    요약    부채비율, 유동비율, 순현금, 자본 증가, 시가총액 ÷ 자본

  자산 = 부채 + 자본
  유동자산·유동부채  1년 안에 현금이 되거나 갚아야 하는 것
  차입금             이자를 내는 빚 (리스 포함)
  순현금             현금·단기투자 − 차입금. 마이너스면 빚이 더 많음
  부채비율           부채 ÷ 자본
  유동비율           유동자산 ÷ 유동부채. 100%보다 낮으면 1년 안에 갚을 돈이 더 많음

  은행·보험·증권사는 고객 예금과 보험금이 부채라 부채비율이 높은 것이 보통이고, 유동 구분이 없습니다.
  자료: 야후 파이낸스(재무제표), 네이버 증권(종목명·시가총액). 토스 자격증명 없이 됩니다.

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개. ETF는 없음.

  예: toss-ticker bal 005930
      toss-ticker bal NVDA AAPL";

const BAR: usize = 50;

pub const ASSETS: &str = "TotalAssets";
pub const EQUITY: &str = "TotalEquityGrossMinorityInterest";
pub const FIELDS: [&str; 15] = [
    ASSETS,
    "CurrentAssets",
    "CashCashEquivalentsAndShortTermInvestments",
    "CashAndCashEquivalents",
    "AccountsReceivable",
    "Inventory",
    "TotalNonCurrentAssets",
    "NetPPE",
    "TotalLiabilitiesNetMinorityInterest",
    "CurrentLiabilities",
    "TotalNonCurrentLiabilitiesNetMinorityInterest",
    "TotalDebt",
    EQUITY,
    "StockholdersEquity",
    "RetainedEarnings",
];

/// 소문자만 명령. 대문자는 종목 티커로 본다
pub fn is_cmd(a: &str) -> bool {
    matches!(a, "bal" | "--bal")
}

/// 단기투자까지 더한 현금. 은행처럼 없으면 현금만
fn cash(p: &Period) -> Option<f64> {
    p.get("CashCashEquivalentsAndShortTermInvestments").or(p.get("CashAndCashEquivalents"))
}

/// 부채총계. 야후에 빠진 해(NVDA 연간 등)는 자산 − 자본
pub fn liabilities(p: &Period) -> Option<f64> {
    p.get("TotalLiabilitiesNetMinorityInterest").or_else(|| Some(p.get(ASSETS)? - p.get(EQUITY)?))
}

pub fn net_cash(p: &Period) -> Option<f64> {
    // 차입금 칸이 없으면 빚이 없는 것인지 자료가 없는 것인지 알 수 없다
    Some(cash(p)? - p.get("TotalDebt")?)
}

pub fn debt_ratio(p: &Period) -> Option<f64> {
    percent(liabilities(p), p.get(EQUITY))
}

pub fn current_ratio(p: &Period) -> Option<f64> {
    percent(p.get("CurrentAssets"), p.get("CurrentLiabilities"))
}

fn lines(financial: bool) -> Vec<Line> {
    let mut v = vec![
        Line { label: "자산총계", kind: Kind::Total, value: |p| p.get(ASSETS) },
        Line { label: "  유동자산", kind: Kind::Money, value: |p| p.get("CurrentAssets") },
        Line { label: "    현금·단기투자", kind: Kind::Money, value: cash },
        Line { label: "    매출채권", kind: Kind::Money, value: |p| p.get("AccountsReceivable") },
        Line { label: "    재고자산", kind: Kind::Money, value: |p| p.get("Inventory") },
        Line { label: "  비유동자산", kind: Kind::Money, value: |p| p.get("TotalNonCurrentAssets") },
        Line { label: "    유형자산", kind: Kind::Money, value: |p| p.get("NetPPE") },
        Line { label: "부채총계", kind: Kind::Total, value: liabilities },
        Line { label: "  유동부채", kind: Kind::Money, value: |p| p.get("CurrentLiabilities") },
        Line {
            label: "  비유동부채",
            kind: Kind::Money,
            value: |p| p.get("TotalNonCurrentLiabilitiesNetMinorityInterest"),
        },
        Line { label: "  (차입금)", kind: Kind::Money, value: |p| p.get("TotalDebt") },
        Line { label: "자본총계", kind: Kind::Total, value: |p| p.get(EQUITY) },
        Line { label: "  이익잉여금", kind: Kind::Money, value: |p| p.get("RetainedEarnings") },
    ];
    // 은행의 차입금은 영업 자금이라 순현금에 뜻이 없다
    if !financial {
        v.push(Line { label: "순현금", kind: Kind::Signed, value: net_cash });
    }
    v.push(Line { label: "부채비율", kind: Kind::Percent, value: debt_ratio });
    v.push(Line { label: "유동비율", kind: Kind::Percent, value: current_ratio });
    v
}

/// 자산 구성과 부채·자본 비중을 같은 길이의 막대 두 줄로
fn bars(p: &Period) -> String {
    let Some(total) = p.get(ASSETS).filter(|x| *x > 0.0) else { return String::new() };
    let split = |title: &str, (la, a): (&str, f64), (lb, b): (&str, f64)| {
        let n = (a.clamp(0.0, total) / total * BAR as f64).round() as usize;
        let (pa, pb) = (a / total * 100.0, b / total * 100.0);
        format!("{}│{}{}│ {la} {pa:.0}% █  {lb} {pb:.0}% ░\n", pad(title, 11), "█".repeat(n), "░".repeat(BAR - n))
    };
    let mut out = String::new();
    if let Some(c) = p.get("CurrentAssets") {
        out += &split("자산", ("유동", c), ("비유동", total - c));
    }
    // 자본이 마이너스면 비중으로 그릴 수 없다
    if let (Some(l), Some(e)) = (liabilities(p), p.get(EQUITY).filter(|e| *e >= 0.0)) {
        out += &split("부채·자본", ("부채", l), ("자본", e));
    }
    out
}

fn summary(s: &Items, last: &Period, info: &Info, u: &Unit) -> Vec<String> {
    let mut out = Vec::new();
    match (debt_ratio(last), last.get(EQUITY)) {
        (Some(r), _) if info.financial => {
            out.push(format!("부채비율 {r:.0}%: 금융회사는 고객 예금·보험금이 부채라 높은 것이 보통"))
        }
        (Some(r), _) => {
            let note = if r <= 100.0 { "부채보다 자본이 많음" } else { "자본보다 부채가 많음" };
            out.push(format!("부채비율 {r:.0}% ({note})"));
        }
        (None, Some(e)) if e <= 0.0 => {
            out.push("자본이 마이너스: 누적 적자나 자사주 매입이 쌓인 자본보다 큼".into());
        }
        _ => {}
    }
    if let Some(r) = current_ratio(last) {
        let note = if r >= 100.0 { "많음" } else { "적음" };
        out.push(format!("유동비율 {r:.0}% (1년 안에 현금이 될 자산이 갚을 돈보다 {note})"));
    }
    if let Some(n) = net_cash(last).filter(|_| !info.financial) {
        out.push(if n >= 0.0 {
            format!("순현금 {}: 현금·단기투자로 차입금을 다 갚고도 남는 돈", u.with_label(n))
        } else {
            format!("순차입금 {}: 차입금이 현금·단기투자보다 많음", u.with_label(-n))
        });
    }
    let year_ago = s.quarterly.iter().chain(&s.annual).find(|p| months_apart(&p.date, &last.date) == Some(12));
    if let Some(p) = year_ago {
        let parts: Vec<String> = [
            ("자산", growth(p.get(ASSETS), last.get(ASSETS))),
            ("부채", growth(liabilities(p), liabilities(last))),
            ("자본", growth(p.get(EQUITY), last.get(EQUITY))),
        ]
        .into_iter()
        .filter_map(|(l, g)| Some(format!("{l} {:+.1}%", g?)))
        .collect();
        if !parts.is_empty() {
            out.push(format!("1년 전({}) 대비 {}", p.label, parts.join(", ")));
        }
    }
    match (&info.cap, last.get("StockholdersEquity").filter(|e| *e > 0.0)) {
        (Some((cap, c)), Some(e)) if *c == s.currency => {
            out.push(format!("시가총액은 지배주주 자본의 {:.1}배 (PBR과 같은 뜻)", cap / e))
        }
        (Some((_, c)), Some(_)) => {
            out.push(format!("시가총액 ÷ 자본: 계산 안 함 (재무제표 {}, 시가총액 {c})", s.currency))
        }
        _ => {}
    }
    out
}

pub fn render(code: &str, info: &Info, s: &Items, color: bool) -> Result<String> {
    let (bold, dim, rst) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let (years, quarters): (Vec<&Period>, Vec<&Period>) = (s.annual.iter().collect(), s.quarterly.iter().collect());
    let lines = lines(info.financial);
    let all: Vec<&Period> = years.iter().chain(&quarters).copied().collect();
    let u = unit(&s.currency, &lines, &all);

    let name = if info.name.is_empty() { String::new() } else { format!("{} ", info.name) };
    let mut out = format!("{bold}{name}({code}) 대차대조표{rst}  단위: {}\n\n", u.label);
    for (list, first, gap) in [(&years, "연말", 12), (&quarters, "분기 말", 3)] {
        if !list.is_empty() {
            out += &format!("{}\n", table(first, list, &lines, gap, &u, color));
        }
    }
    // 분기 자료가 늦는 회사도 있어 날짜로 고른다
    if let Some(last) = all.iter().max_by(|a, b| a.date.cmp(&b.date)) {
        let b = bars(last);
        if !b.is_empty() {
            out += &format!("{bold}구성 ({}){rst}\n{b}\n", last.label);
        }
        let notes = summary(s, last, info, &u);
        if !notes.is_empty() {
            out += &format!("{bold}요약 ({}){rst}\n", last.label);
            for l in notes {
                out += &format!("  {l}\n");
            }
        }
    }
    out += &format!("{dim}자산 = 부채 + 자본. 자료: 야후 파이낸스, 시가총액은 네이버 증권{rst}\n");
    Ok(out)
}

pub async fn run(symbols: Vec<String>) -> Result<()> {
    // 대차대조표는 시점 값이라 4분기 합(trailing)이 없다
    let types = series_types(&["annual", "quarterly"], FIELDS.iter().copied());
    cashflow::show_with(&symbols, &types, |v| statement::parse(v, ASSETS), render).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::statement::tests::response;

    fn samsung() -> Items {
        let (a, b) = ("2025-09-30", "2026-09-30");
        let v = response(
            "KRW",
            &[
                ("annualTotalAssets", &[("2025-12-31", 566.94e12)]),
                ("annualTotalEquityGrossMinorityInterest", &[("2025-12-31", 436.32e12)]),
                ("quarterlyTotalAssets", &[(a, 523.66e12), (b, 791.84e12)]),
                ("quarterlyCurrentAssets", &[(a, 229.44e12), (b, 414.45e12)]),
                ("quarterlyCurrentLiabilities", &[(a, 87.26e12), (b, 133.77e12)]),
                ("quarterlyCashCashEquivalentsAndShortTermInvestments", &[(a, 108.46e12), (b, 214.82e12)]),
                ("quarterlyTotalDebt", &[(a, 16.67e12), (b, 17.19e12)]),
                ("quarterlyTotalLiabilitiesNetMinorityInterest", &[(a, 110.16e12), (b, 177.73e12)]),
                ("quarterlyTotalEquityGrossMinorityInterest", &[(a, 413.50e12), (b, 614.11e12)]),
                ("quarterlyStockholdersEquity", &[(b, 605.44e12)]),
            ],
        );
        statement::parse(&v, ASSETS).unwrap()
    }

    #[test]
    fn renders_balance_sheet() {
        assert!(is_cmd("bal") && is_cmd("--bal") && !is_cmd("BAL") && !is_cmd("balance"));
        let info = Info { name: "삼성전자".into(), cap: Some((1075.13e12, "KRW".into())), ..Default::default() };
        let t = render("005930", &info, &samsung(), false).unwrap();
        assert!(!t.contains('\x1b') && t.contains("대차대조표  단위: 조원"), "{t}");
        // 연간 부채총계가 빠져도 자산 − 자본으로 채움
        assert!(t.contains("130.6") && t.contains("29.9%"), "{t}");
        assert!(t.contains("구성 (2026-09)") && t.contains("유동 52% █  비유동 48% ░"), "{t}");
        assert!(t.contains(&format!("│{}{}│ 부채 22%", "█".repeat(11), "░".repeat(39))), "{t}");
        assert!(t.contains("부채비율 29% (부채보다 자본이 많음)") && t.contains("유동비율 310%"), "{t}");
        assert!(t.contains("순현금 197.6조원"), "{t}");
        assert!(t.contains("1년 전(2025-09) 대비 자산 +51.2%, 부채 +61.3%, 자본 +48.5%"), "{t}");
        assert!(t.contains("자본의 1.8배"), "{t}");
        assert!(render("005930", &info, &samsung(), true).unwrap().contains(BOLD));
    }

    #[test]
    fn banks_and_negative_equity() {
        let bank = Info { financial: true, cap: Some((1e12, "USD".into())), ..Default::default() };
        let t = render("X", &bank, &samsung(), false).unwrap();
        assert!(t.contains("금융회사는") && !t.contains("순현금") && t.contains("계산 안 함"), "{t}");

        let d = "2026-09-30";
        let v = response(
            "USD",
            &[
                ("quarterlyTotalAssets", &[(d, 50e9)]),
                ("quarterlyTotalEquityGrossMinorityInterest", &[(d, -5e9)]),
                ("quarterlyCashAndCashEquivalents", &[(d, 1e9)]),
                ("quarterlyTotalDebt", &[(d, 40e9)]),
            ],
        );
        let t = render("X", &Info::default(), &statement::parse(&v, ASSETS).unwrap(), false).unwrap();
        assert!(t.contains("자본이 마이너스") && t.contains("순차입금 390.0억 달러"), "{t}");
        assert!(!t.contains("부채비율") && !t.contains("구성"), "{t}");
    }
}

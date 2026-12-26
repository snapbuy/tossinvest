//! `toss-ticker np <종목...>`: 기업의 순이익(net profit) 추이를 표·막대·요약으로 출력
//!
//! 자료는 `cash`·`cpx`와 같은 야후 파이낸스 재무제표다 (cashflow.rs에서 받음). 토스 자격증명은 필요 없다.
//! 야후의 NetIncome은 비지배지분을 뺀 지배주주 순이익이라 네이버의 '당기순이익'과는 조금 다르다.

use anyhow::{bail, Result};

use crate::cashflow::{self, month, months_apart, Flow, Info, Statement, Unit, BLUE, BOLD, DIM, RED, RST};
use crate::watch::{left, right};

pub const USAGE: &str = "\
사용법: toss-ticker np <종목...>

  기업의 순이익(net profit) 추이를 종목마다 출력합니다.
    표      연간 최근 4년 + 최근 4분기 합, 그리고 최근 5분기
    막대    순이익(█, 흑자 빨강·적자 파랑)과 영업이익(░)
    요약    늘고 있는지, 이익률, 시가총액 ÷ 순이익

  순이익      지배주주 순이익 (자회사의 다른 주주 몫을 뺀 금액)
  증감        순이익의 바로 앞 연도·분기 대비 (최근4분기는 마지막 연도 대비)
  영업이익률  영업이익 ÷ 매출
  순이익률    순이익 ÷ 매출

  은행·보험사 등은 야후에 영업이익이 없어 -로 나옵니다.
  자료: 야후 파이낸스(재무제표), 네이버 증권(종목명·시가총액). 토스 자격증명 없이 됩니다.

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개. ETF는 없음.

  예: toss-ticker np 005930
      toss-ticker np NVDA AAPL";

/// 막대 최대 칸 수 (적자가 있으면 왼쪽·오른쪽이 나눠 씀)
const BAR: usize = 40;

/// 소문자만 명령. 대문자는 종목 티커로 본다
pub fn is_cmd(a: &str) -> bool {
    matches!(a, "np" | "--np")
}

/// 앞 기간 대비 변화. 적자가 끼면 비율에 뜻이 없어 말로 쓴다
#[derive(Debug, Clone, PartialEq)]
struct Change {
    text: String,
    better: bool,
}

fn change(prev: f64, cur: f64) -> Change {
    let better = cur >= prev;
    let text = match (prev > 0.0, cur > 0.0) {
        (true, true) => format!("{:+.1}%", (cur / prev - 1.0) * 100.0),
        (false, true) => "흑자전환".into(),
        (true, false) => "적자전환".into(),
        (false, false) if better => "적자축소".into(),
        (false, false) => "적자확대".into(),
    };
    Change { text, better }
}

struct Row {
    label: String,
    flow: Flow,
    change: Option<Change>,
}

/// 간격이 `gap`개월인 앞 줄하고만 비교한다 (야후에 빠진 분기가 있으면 "-")
fn rows(list: &[(String, Flow)], gap: i32) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let mut prev: Option<(&str, f64)> = None;
    for (date, flow) in list {
        let Some(np) = flow.net_income else { continue };
        let change = prev.filter(|(d, _)| months_apart(d, date) == Some(gap)).map(|(_, p)| change(p, np));
        out.push(Row { label: month(date).to_string(), flow: flow.clone(), change });
        prev = Some((date, np));
    }
    out
}

/// 매출 대비 %. 매출이 없거나 0 이하면 None
fn margin(v: Option<f64>, revenue: Option<f64>) -> Option<f64> {
    let (v, r) = (v?, revenue?);
    (r > 0.0).then_some(v / r * 100.0)
}

fn paint(s: &str, up: bool, color: bool) -> String {
    if color {
        format!("{}{s}{RST}", if up { RED } else { BLUE })
    } else {
        s.to_string()
    }
}

fn table(rows: &[Row], first: &str, u: &Unit, color: bool) -> String {
    let mut out = left(first, 11);
    for h in ["매출", "영업이익", "영업이익률", "순이익", "증감", "순이익률"] {
        out += &right(h, 11);
    }
    out += "\n";
    out += &"-".repeat(77);
    out += "\n";
    for r in rows {
        let f = &r.flow;
        let cell = |s: Option<String>| right(&s.unwrap_or_else(|| "-".into()), 11);
        let money = |v: Option<f64>| cell(v.map(|x| u.num(x)));
        let pct = |v: Option<f64>| cell(v.map(|x| format!("{x:.1}%")));
        out += &left(&r.label, 11);
        out += &money(f.revenue);
        out += &money(f.operating_income);
        out += &pct(margin(f.operating_income, f.revenue));
        out += &paint(&money(f.net_income), f.net_income.is_some_and(|x| x >= 0.0), color);
        out += &match &r.change {
            Some(c) => paint(&cell(Some(c.text.clone())), c.better, color),
            None => cell(None),
        };
        out += &pct(margin(f.net_income, f.revenue));
        out += "\n";
    }
    out
}

/// 기간마다 순이익(█)·영업이익(░) 두 줄. 적자가 있으면 0 기준선 왼쪽으로 뻗는다
fn bars(rows: &[Row], u: &Unit, color: bool) -> String {
    let vals = || rows.iter().flat_map(|r| [r.flow.net_income, r.flow.operating_income]).flatten();
    let (hi, lo) = (vals().fold(0.0, f64::max), -vals().fold(0.0, f64::min));
    if hi + lo <= 0.0 {
        return String::new();
    }
    let cells = |v: f64| (v.abs() / (hi + lo) * BAR as f64).round() as usize;
    let axis = cells(lo);
    let mut out = String::new();
    for r in rows {
        for (label, v, c) in [(r.label.as_str(), r.flow.net_income, "█"), ("", r.flow.operating_income, "░")] {
            let Some(v) = v else { continue };
            let n = if v < 0.0 { cells(v).min(axis) } else { cells(v) };
            // 영업이익은 비교용이라 색을 넣지 않는다
            let bar = paint(&c.repeat(n), v >= 0.0, color && c == "█");
            out += &left(label, 11);
            out += &if v < 0.0 {
                format!("{}{bar}│ {}\n", " ".repeat(axis - n), u.num(v))
            } else {
                format!("{}│{bar} {}\n", " ".repeat(axis), u.num(v))
            };
        }
    }
    out
}

fn summary(s: &Statement, years: &[Row], ttm: bool, info: &Info, u: &Unit) -> Vec<String> {
    let mut out = Vec::new();
    if let Some((last, np)) = years.last().and_then(|r| Some((r, r.flow.net_income?))) {
        let mut line = format!("{} 순이익 {}", last.label, u.with_label(np));
        if let Some(c) = &last.change {
            line += &format!(", {} 대비 {}", if ttm { "마지막 연도" } else { "전년" }, c.text);
        }
        out.push(line);
    }
    // 계절을 타는 회사가 많아 최근 분기는 1년 전 같은 분기와 비교
    if let Some((d, np)) = s.quarterly.iter().rev().find_map(|(d, f)| Some((d, f.net_income?))) {
        let year_ago = s.quarterly.iter().find(|(p, _)| months_apart(p, d) == Some(12)).and_then(|(_, f)| f.net_income);
        if let Some(p) = year_ago {
            let c = change(p, np);
            out.push(format!("최근 분기({}) {}, 1년 전 같은 분기 대비 {}", month(d), u.with_label(np), c.text));
        }
    }
    let Some((f, np)) = years.last().and_then(|r| Some((&r.flow, r.flow.net_income?))) else { return out };
    if let Some(m) = margin(Some(np), f.revenue) {
        out.push(format!("순이익률 {m:.1}% (매출 중 순이익으로 남는 비율)"));
    }
    match f.operating_income {
        Some(o) if np > 0.0 && np > o => {
            out.push("순이익이 영업이익보다 큼: 투자이익·이자·세금 환급처럼 본업 밖의 이익이 보탠 것".into())
        }
        _ => {}
    }
    match &info.cap {
        Some((cap, c)) if *c == s.currency && np > 0.0 => {
            out.push(format!("시가총액은 순이익의 {:.1}배 (PER과 같은 뜻)", cap / np))
        }
        Some((_, c)) if *c != s.currency => {
            out.push(format!("시가총액 ÷ 순이익: 계산 안 함 (재무제표 {}, 시가총액 {c})", s.currency))
        }
        _ => {}
    }
    out
}

pub fn render(code: &str, info: &Info, s: &Statement, color: bool) -> Result<String> {
    let (bold, dim, rst) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let mut years = rows(&s.annual, 12);
    let ttm = s.newer_trailing().and_then(|(d, f)| Some((d, f, f.net_income?)));
    if let Some((_, f, np)) = ttm {
        let change = years.last().and_then(|r| r.flow.net_income).map(|p| change(p, np));
        years.push(Row { label: "최근4분기".into(), flow: f.clone(), change });
    }
    let quarters = rows(&s.quarterly, 3);
    if years.is_empty() && quarters.is_empty() {
        bail!("야후 재무제표에 순이익 항목이 없음");
    }
    // 매출은 이익보다 훨씬 커서 단위는 이익에 맞춘다
    let max = years
        .iter()
        .chain(&quarters)
        .flat_map(|r| [r.flow.net_income, r.flow.operating_income])
        .flatten()
        .fold(0.0, |m: f64, v| m.max(v.abs()));
    let u = Unit::of(&s.currency, max);

    let name = if info.name.is_empty() { String::new() } else { format!("{} ", info.name) };
    let mut out = format!("{bold}{name}({code}) 순이익{rst}  단위: {}", u.label);
    if let Some((d, _, _)) = ttm {
        out += &format!(", 최근4분기 = {}까지 1년", month(d));
    }
    out += "\n막대: █ 순이익  ░ 영업이익\n\n";
    for (list, first) in [(&years, "연간"), (&quarters, "분기")] {
        if !list.is_empty() {
            out += &format!("{}\n{}\n", table(list, first, &u, color), bars(list, &u, color));
        }
    }
    let lines = summary(s, &years, ttm.is_some(), info, &u);
    if !lines.is_empty() {
        out += &format!("{bold}요약{rst}\n");
        for l in lines {
            out += &format!("  {l}\n");
        }
    }
    out += &format!("{dim}순이익 = 지배주주 순이익. 자료: 야후 파이낸스, 시가총액은 네이버 증권{rst}\n");
    Ok(out)
}

pub async fn run(symbols: Vec<String>) -> Result<()> {
    cashflow::show(&symbols, render).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(np: f64, op: Option<f64>, rev: f64) -> Flow {
        Flow {
            net_income: Some(np * 1e12),
            operating_income: op.map(|x| x * 1e12),
            revenue: Some(rev * 1e12),
            ..Default::default()
        }
    }

    fn samsung() -> Statement {
        Statement {
            currency: "KRW".into(),
            annual: vec![
                ("2024-12-31".into(), flow(33.62, Some(32.73), 300.87)),
                ("2025-12-31".into(), flow(44.26, Some(43.60), 333.61)),
            ],
            quarterly: vec![
                ("2025-09-30".into(), flow(12.01, Some(12.17), 86.06)),
                // 2025-12가 빠진 경우
                ("2026-03-31".into(), flow(47.10, Some(57.23), 133.87)),
                ("2026-06-30".into(), flow(71.27, Some(89.49), 171.50)),
                ("2026-09-30".into(), flow(75.21, Some(107.44), 195.25)),
            ],
            trailing: Some(("2026-09-30".into(), flow(212.87, Some(274.24), 594.46))),
        }
    }

    #[test]
    fn command_and_change() {
        assert!(is_cmd("np") && is_cmd("--np") && !is_cmd("NP") && !is_cmd("npx"));
        assert_eq!(change(100.0, 150.0), Change { text: "+50.0%".into(), better: true });
        assert_eq!(change(-1.0, 1.0).text, "흑자전환");
        assert_eq!(change(1.0, -1.0), Change { text: "적자전환".into(), better: false });
        assert_eq!((change(-2.0, -1.0).text, change(-1.0, -2.0).text), ("적자축소".into(), "적자확대".into()));
        let q = rows(&samsung().quarterly, 3);
        assert_eq!((&q[0].change, &q[1].change), (&None, &None)); // 빠진 분기 너머로는 비교하지 않음
        assert_eq!(q[2].change.as_ref().unwrap().text, "+51.3%");
    }

    #[test]
    fn renders_profit() {
        let info = Info { name: "삼성전자".into(), cap: Some((1075.13e12, "KRW".into())), ..Default::default() };
        let t = render("005930", &info, &samsung(), false).unwrap();
        assert!(!t.contains('\x1b') && t.contains("단위: 조원, 최근4분기 = 2026-09까지 1년"), "{t}");
        let line = |p: &str| t.lines().find(|l| l.starts_with(p)).unwrap().split_whitespace().collect::<Vec<_>>();
        assert_eq!(line("2025-12"), ["2025-12", "333.6", "43.6", "13.1%", "44.3", "+31.6%", "13.3%"]);
        assert_eq!(line("최근4분기 "), ["최근4분기", "594.5", "274.2", "46.1%", "212.9", "+381.0%", "35.8%"]);
        assert!(t.contains(&format!("│{} 274.2", "░".repeat(BAR))), "{t}");
        assert!(t.contains("1년 전 같은 분기 대비 +526.2%") && t.contains("순이익의 5.1배"), "{t}");
        assert!(render("005930", &info, &samsung(), true).unwrap().contains(RED));
    }

    #[test]
    fn losses_banks_and_missing() {
        let s = Statement {
            currency: "USD".into(),
            annual: vec![
                ("2024-12-31".into(), flow(-3.0, Some(-4.0), 5.0)),
                ("2025-12-31".into(), flow(1.0, Some(-1.0), 5.0)),
            ],
            ..Default::default()
        };
        let info = Info { cap: Some((1e12, "KRW".into())), ..Default::default() };
        let t = render("X", &info, &s, false).unwrap();
        // 전체 5칸 폭 중 적자 4/5가 왼쪽
        assert!(t.contains(&format!("{}│ -4", "░".repeat(32))), "{t}");
        assert!(t.contains(&format!("{}│{} 1", " ".repeat(32), "█".repeat(8))), "{t}");
        assert!(t.contains("흑자전환") && t.contains("본업 밖의 이익") && t.contains("계산 안 함"), "{t}");

        let bank = Statement { annual: vec![("2025-12-31".into(), flow(5.83, None, 21.23))], ..Default::default() };
        let t = render("X", &Info::default(), &bank, false).unwrap();
        assert!(t.contains("27.5%") && !t.contains("순이익이 영업이익보다"), "{t}");
        assert!(render("X", &Info::default(), &Statement::default(), false).is_err());
    }
}

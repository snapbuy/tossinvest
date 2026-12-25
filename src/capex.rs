//! `toss-ticker capex <종목...>`: 기업의 설비투자(CAPEX) 추이를 표·막대·요약으로 출력
//!
//! 자료는 `cash`와 같은 야후 파이낸스 현금흐름표다 (cashflow.rs에서 받음). 토스 자격증명은 필요 없다.
//! 설비투자는 나간 돈이라 야후에는 음수로 오지만, 여기서는 쓴 금액을 양수로 보여 준다.

use anyhow::{bail, Result};

use crate::cashflow::{self, month, Flow, Info, Statement, Unit, BLUE, BOLD, DIM, RED, RST};
use crate::watch::{left, right};

pub const USAGE: &str = "\
사용법: toss-ticker capex <종목...>

  기업의 설비투자(CAPEX) 추이를 종목마다 출력합니다.
    표      연간 최근 4년 + 최근 4분기 합, 그리고 최근 5분기
    막대    설비투자(█)와 감가상각(░)
    요약    늘고 있는지, 감가상각·영업현금에 비해 얼마나 쓰는지

  증감        바로 앞 연도·분기 대비 (최근4분기는 마지막 연도 대비)
  매출대비    설비투자 ÷ 매출
  영업대비    설비투자 ÷ 영업현금흐름. 100%를 넘으면 번 현금보다 많이 투자
  감가대비    설비투자 ÷ 감가상각. 1배보다 크면 낡는 것보다 많이 새로 투자

  설비투자는 공장·장비 같은 유형자산에 무형자산 취득을 더한 금액입니다.
  자료: 야후 파이낸스. 토스 자격증명 없이 됩니다.

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개. ETF는 없음.

  예: toss-ticker capex 005930
      toss-ticker capex MSFT GOOGL AMZN META";

/// 막대 최대 칸 수
const BAR: usize = 40;

pub fn is_cmd(a: &str) -> bool {
    a.strip_prefix("--").unwrap_or(a).eq_ignore_ascii_case("capex")
}

/// 쓴 금액(양수)
fn spent(f: &Flow) -> Option<f64> {
    f.capex.map(|x| if x == 0.0 { 0.0 } else { -x })
}

/// a ÷ b. b가 0 이하면 비율에 뜻이 없어 None
fn ratio(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    let (a, b) = (a?, b?);
    (b > 0.0).then_some(a / b)
}

/// "2026-09-30" → 2026×12+9
fn months(date: &str) -> Option<i32> {
    let mut it = date.split('-').map(|x| x.parse::<i32>().ok());
    Some(it.next()?? * 12 + it.next()??)
}

struct Row {
    label: String,
    flow: Flow,
    /// 앞 기간 대비 증감률
    change: Option<f64>,
}

/// 기간 간격이 `gap`개월인 앞 줄하고만 증감을 계산한다 (야후에 빠진 분기가 있으면 "-")
fn rows(list: &[(String, Flow)], gap: i32) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let mut prev: Option<&(String, Flow)> = None;
    for cur in list.iter().filter(|(_, f)| f.capex.is_some()) {
        let change = prev
            .filter(|p| months(&cur.0).zip(months(&p.0)).is_some_and(|(a, b)| a - b == gap))
            .and_then(|p| ratio(spent(&cur.1), spent(&p.1)))
            .map(|r| r - 1.0);
        out.push(Row { label: month(&cur.0).to_string(), flow: cur.1.clone(), change });
        prev = Some(cur);
    }
    out
}

fn pct(v: f64) -> String {
    format!("{:+.1}%", v * 100.0)
}

fn table(rows: &[Row], first: &str, u: &Unit, color: bool) -> String {
    let mut out = left(first, 11);
    for h in ["설비투자", "증감", "매출대비", "영업대비", "감가상각", "감가대비"] {
        out += &right(h, 11);
    }
    out += "\n";
    out += &"-".repeat(77);
    out += "\n";
    for r in rows {
        let (f, c) = (&r.flow, spent(&r.flow));
        let cell = |s: Option<String>| right(&s.unwrap_or_else(|| "-".into()), 11);
        let share = |v: Option<f64>| cell(v.map(|x| format!("{:.1}%", x * 100.0)));
        let change = cell(r.change.map(pct));
        out += &left(&r.label, 11);
        out += &cell(c.map(|x| u.num(x)));
        out += &match r.change {
            Some(x) if color && x > 0.0 => format!("{RED}{change}{RST}"),
            Some(x) if color && x < 0.0 => format!("{BLUE}{change}{RST}"),
            _ => change,
        };
        out += &share(ratio(c, f.revenue));
        out += &share(ratio(c, f.operating));
        out += &cell(f.depreciation.map(|x| u.num(x)));
        out += &cell(ratio(c, f.depreciation).map(|x| format!("{x:.2}배")));
        out += "\n";
    }
    out
}

/// 기간마다 설비투자(█)와 감가상각(░) 막대 두 줄
fn bars(rows: &[Row], u: &Unit, color: bool) -> String {
    let max = rows.iter().flat_map(|r| [spent(&r.flow), r.flow.depreciation]).flatten().fold(0.0, |m: f64, v| m.max(v));
    let bar = |v: f64, c: &str| {
        let n = if max > 0.0 { (v.max(0.0) / max * BAR as f64).round() as usize } else { 0 };
        c.repeat(n)
    };
    let (red, rst) = if color { (RED, RST) } else { ("", "") };
    let mut out = String::new();
    for r in rows {
        if let Some(v) = spent(&r.flow) {
            out += &format!("{}│{red}{}{rst} {}\n", left(&r.label, 11), bar(v, "█"), u.num(v));
        }
        if let Some(v) = r.flow.depreciation {
            out += &format!("{}│{} {}\n", " ".repeat(11), bar(v, "░"), u.num(v));
        }
    }
    out
}

fn summary(s: &Statement, years: &[Row], info: &Info, u: &Unit) -> Vec<String> {
    let mut out = Vec::new();
    let Some(last) = years.last() else { return out };
    let Some(now) = spent(&last.flow) else { return out };
    let mut line = format!("{} 설비투자 {}", last.label, u.with_label(now));
    if let Some(c) = last.change {
        let base = if s.newer_trailing().is_some() { "마지막 연도" } else { "전년" };
        line += &format!(", {base} 대비 {}", pct(c));
    }
    out.push(line);
    // 계절을 타는 회사가 많아 최근 분기는 1년 전 같은 분기와 비교
    if let Some((d, f)) = s.quarterly.iter().rev().find(|(_, f)| f.capex.is_some()) {
        let year_ago = s
            .quarterly
            .iter()
            .find(|(p, _)| months(d).zip(months(p)).is_some_and(|(a, b)| a - b == 12))
            .map(|(_, f)| f);
        if let (Some(v), Some(r)) = (spent(f), ratio(spent(f), year_ago.and_then(spent))) {
            out.push(format!("최근 분기({}) {}, 1년 전 같은 분기 대비 {}", month(d), u.with_label(v), pct(r - 1.0)));
        }
    }
    if let Some(r) = ratio(Some(now), last.flow.depreciation) {
        let note = match r {
            r if r >= 1.2 => "설비를 늘리는 중",
            r if r >= 0.8 => "지금 설비를 유지하는 수준",
            _ => "설비가 줄어드는 수준",
        };
        out.push(format!("감가상각의 {r:.2}배 ({note})"));
    }
    if info.financial {
        out.push("금융회사: 영업현금에 예금·대출이 섞여 있어 영업대비는 참고하지 마세요".into());
    } else {
        match (ratio(Some(now), last.flow.operating), last.flow.operating) {
            (Some(r), _) if r <= 1.0 => out.push(format!("영업현금의 {:.0}%를 투자, 나머지는 FCF로 남음", r * 100.0)),
            (Some(r), _) => {
                out.push(format!("영업현금의 {:.0}%를 투자, 번 현금보다 많아 부족분은 보유현금·외부 자금", r * 100.0))
            }
            (None, Some(_)) => out.push("영업현금이 마이너스라 보유현금·외부 자금으로 투자".into()),
            _ => {}
        }
    }
    out
}

pub fn render(code: &str, info: &Info, s: &Statement, color: bool) -> Result<String> {
    let (bold, dim, rst) = if color { (BOLD, DIM, RST) } else { ("", "", "") };
    let mut years = rows(&s.annual, 12);
    let ttm = s.newer_trailing().filter(|(_, f)| f.capex.is_some());
    if let Some((_, f)) = ttm {
        let change = ratio(spent(f), years.last().and_then(|r| spent(&r.flow))).map(|r| r - 1.0);
        years.push(Row { label: "최근4분기".into(), flow: f.clone(), change });
    }
    let quarters = rows(&s.quarterly, 3);
    if years.is_empty() && quarters.is_empty() {
        bail!("야후 현금흐름표에 설비투자 항목이 없음");
    }
    let max = years
        .iter()
        .chain(&quarters)
        .flat_map(|r| [spent(&r.flow), r.flow.depreciation])
        .flatten()
        .fold(0.0, |m: f64, v| m.max(v.abs()));
    let u = Unit::of(&s.currency, max);

    let name = if info.name.is_empty() { String::new() } else { format!("{} ", info.name) };
    let mut out = format!("{bold}{name}({code}) 설비투자(CAPEX){rst}  단위: {}", u.label);
    if let Some((d, _)) = ttm {
        out += &format!(", 최근4분기 = {}까지 1년", month(d));
    }
    out += "\n막대: █ 설비투자  ░ 감가상각\n\n";
    for (list, first) in [(&years, "연간"), (&quarters, "분기")] {
        if !list.is_empty() {
            out += &format!("{}\n{}\n", table(list, first, &u, color), bars(list, &u, color));
        }
    }
    let lines = summary(s, &years, info, &u);
    if !lines.is_empty() {
        out += &format!("{bold}요약{rst}\n");
        for l in lines {
            out += &format!("  {l}\n");
        }
    }
    out += &format!("{dim}설비투자 = 유형·무형자산 취득. 자료: 야후 파이낸스{rst}\n");
    Ok(out)
}

pub async fn run(symbols: Vec<String>) -> Result<()> {
    cashflow::show(&symbols, render).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(capex: f64, op: f64, rev: f64, dep: f64) -> Flow {
        Flow {
            capex: Some(-capex * 1e12),
            operating: Some(op * 1e12),
            revenue: Some(rev * 1e12),
            depreciation: Some(dep * 1e12),
            ..Default::default()
        }
    }

    fn samsung() -> Statement {
        Statement {
            currency: "KRW".into(),
            annual: vec![
                ("2024-12-31".into(), flow(53.74, 72.98, 300.87, 42.63)),
                ("2025-12-31".into(), flow(52.15, 85.32, 333.61, 46.93)),
            ],
            quarterly: vec![
                ("2025-09-30".into(), flow(12.19, 22.57, 86.06, 11.82)),
                // 2025-12가 빠진 경우
                ("2026-03-31".into(), flow(18.18, 40.27, 133.87, 12.37)),
                ("2026-06-30".into(), flow(14.78, 105.08, 171.50, 13.01)),
                ("2026-09-30".into(), flow(27.67, 98.59, 195.25, 12.76)),
            ],
            trailing: Some(("2026-09-30".into(), flow(71.72, 272.74, 594.46, 50.37))),
        }
    }

    #[test]
    fn command_and_change() {
        assert!(is_cmd("capex") && is_cmd("--CAPEX") && !is_cmd("cash"));
        let q = rows(&samsung().quarterly, 3);
        assert_eq!((q[0].change, q[1].change), (None, None)); // 빠진 분기 너머로는 비교하지 않음
        assert!((q[2].change.unwrap() + 0.187).abs() < 1e-3);
        assert_eq!(ratio(Some(1.0), Some(-1.0)), None);
    }

    #[test]
    fn renders_capex() {
        let info = Info { name: "삼성전자".into(), ..Default::default() };
        let t = render("005930", &info, &samsung(), false).unwrap();
        assert!(!t.contains('\x1b') && t.contains("단위: 조원, 최근4분기 = 2026-09까지 1년"), "{t}");
        let line = |p: &str| t.lines().find(|l| l.starts_with(p)).unwrap().split_whitespace().collect::<Vec<_>>();
        assert_eq!(line("2025-12"), ["2025-12", "52.1", "-3.0%", "15.6%", "61.1%", "46.9", "1.11배"]);
        assert_eq!(line("최근4분기 "), ["최근4분기", "71.7", "+37.5%", "12.1%", "26.3%", "50.4", "1.42배"]);
        assert!(t.contains(&format!("│{} 71.7", "█".repeat(BAR))), "{t}");
        assert!(t.contains("마지막 연도 대비 +37.5%") && t.contains("1년 전 같은 분기 대비 +127.0%"), "{t}");
        assert!(t.contains("1.42배 (설비를 늘리는 중)") && t.contains("영업현금의 26%를 투자"), "{t}");
        assert!(render("005930", &info, &samsung(), true).unwrap().contains(RED));
    }

    #[test]
    fn negative_operating_cash_and_missing_capex() {
        let mut s = samsung();
        s.trailing.as_mut().unwrap().1.operating = Some(-1e12);
        let t = render("X", &Info::default(), &s, false).unwrap();
        assert!(t.contains("영업현금이 마이너스라"), "{t}");
        let bank = Info { financial: true, ..Default::default() };
        assert!(render("X", &bank, &s, false).unwrap().contains("금융회사"));
        let none = Statement {
            annual: vec![("2025-12-31".into(), Flow { operating: Some(1.0), ..Default::default() })],
            ..Default::default()
        };
        assert!(render("X", &Info::default(), &none, false).is_err());
    }
}

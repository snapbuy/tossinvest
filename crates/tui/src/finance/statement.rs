//! 재무제표를 원래 모양(항목이 줄, 기간이 열)으로 보여 주는 공통 부분. `inc`(손익계산서)·`bal`(대차대조표)·`fds`(요약)가 쓴다.
//! 자료는 `cash`와 같은 야후 fundamentals-timeseries 주소에서 받는다.

use tossinvest_core::date::months_apart;
pub use tossinvest_core::finance::{Items, Period};

use crate::finance::cashflow::{Unit, BLUE, BOLD, RED, RST};
use crate::text::{pad, rpad};

/// 표의 한 줄
pub struct Line {
    pub label: &'static str,
    pub kind: Kind,
    pub value: fn(&Period) -> Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// 합계 금액 (굵게)
    Total,
    /// 세부 금액
    Money,
    /// 부호에 뜻이 있는 금액 (+ 빨강, - 파랑)
    Signed,
    /// %
    Percent,
    /// 앞 기간 대비 증감률. `value`는 비교할 금액
    Growth,
}

/// a ÷ b (%). b가 0 이하면 뜻이 없어 None
pub fn percent(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    let (a, b) = (a?, b?);
    (b > 0.0).then_some(a / b * 100.0)
}

pub fn growth(prev: Option<f64>, cur: Option<f64>) -> Option<f64> {
    percent(cur, prev).map(|x| x - 100.0)
}

/// 금액 줄에서 가장 큰 값에 맞춘 단위
pub fn unit(currency: &str, lines: &[Line], periods: &[&Period]) -> Unit {
    let money = lines.iter().filter(|l| matches!(l.kind, Kind::Total | Kind::Money | Kind::Signed));
    let max = money.flat_map(|l| periods.iter().filter_map(|p| (l.value)(p))).fold(0.0, |m: f64, v| m.max(v.abs()));
    Unit::of(currency, max)
}

const LABEL: usize = 18;
const COL: usize = 11;

/// 항목이 줄, 기간이 열인 표. 모든 기간에 값이 없는 줄은 뺀다 (은행의 매출원가 등).
/// 증감률은 `gap`개월 앞 열하고만 계산하고, 최근4분기는 마지막 연도와 비교한다
pub fn table(first: &str, periods: &[&Period], lines: &[Line], gap: i32, u: &Unit, color: bool) -> String {
    let mut out = pad(first, LABEL);
    for p in periods {
        out += &rpad(&p.label, COL);
    }
    let rule = format!("\n{}\n", "-".repeat(LABEL + COL * periods.len()));
    out += &rule;
    let mut ratios = false;
    for l in lines {
        let vals: Vec<Option<f64>> = match l.kind {
            Kind::Growth => (0..periods.len())
                .map(|i| {
                    let (prev, cur) = (periods.get(i.checked_sub(1)?)?, periods[i]);
                    let near = months_apart(&prev.date, &cur.date) == Some(gap) || cur.label == "최근4분기";
                    growth((l.value)(prev).filter(|_| near), (l.value)(cur))
                })
                .collect(),
            _ => periods.iter().map(|p| (l.value)(p)).collect(),
        };
        if vals.iter().all(Option::is_none) {
            continue;
        }
        // 금액과 비율 사이에 줄을 긋는다
        if !ratios && matches!(l.kind, Kind::Percent | Kind::Growth) {
            ratios = true;
            out += &rule[1..];
        }
        let mut row = pad(l.label, LABEL);
        for v in vals {
            let text = match (v, l.kind) {
                (None, _) => "-".into(),
                (Some(x), Kind::Percent) => format!("{x:.1}%"),
                (Some(x), Kind::Growth) => format!("{x:+.1}%"),
                (Some(x), _) => u.num(x),
            };
            let cell = rpad(&text, COL);
            row += &match v {
                Some(x) if color && x != 0.0 && matches!(l.kind, Kind::Signed | Kind::Growth) => {
                    format!("{}{cell}{RST}", if x > 0.0 { RED } else { BLUE })
                }
                _ => cell,
            };
        }
        out += &if color && l.kind == Kind::Total { format!("{BOLD}{row}{RST}\n") } else { format!("{row}\n") };
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::{json, Value};
    use tossinvest_brokers::public::yahoo::parse_items as parse;

    /// (야후 type, [(날짜, 값)]) 목록 → 응답 JSON
    pub fn response(currency: &str, series: &[(&str, &[(&str, f64)])]) -> Value {
        let result: Vec<Value> = series
            .iter()
            .map(|(kind, vals)| {
                let mut list = vec![Value::Null];
                list.extend(
                    vals.iter()
                        .map(|(d, v)| json!({"asOfDate": d, "currencyCode": currency, "reportedValue": {"raw": v}})),
                );
                json!({"meta": {"symbol": ["X"], "type": [kind]}, *kind: list})
            })
            .collect();
        json!({"timeseries": {"result": result, "error": null}})
    }

    #[test]
    fn parses_periods() {
        let v = response(
            "KRW",
            &[
                ("annualA", &[("2024-12-31", 1.0), ("2025-12-31", 2.0)]),
                ("annualB", &[("2021-12-31", 9.0), ("2025-12-31", 3.0)]),
                ("trailingA", &[("2025-06-30", 5.0), ("2026-09-30", 6.0)]),
            ],
        );
        let s = parse(&v, "A").unwrap();
        // 기준 항목이 없는 2021은 빠진다
        assert_eq!(s.annual.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["2024-12", "2025-12"]);
        assert_eq!((s.annual[0].get("B"), s.annual[1].get("B")), (None, Some(3.0)));
        let t = s.trailing.unwrap();
        assert_eq!((t.label.as_str(), t.get("A")), ("최근4분기", Some(6.0)));
        assert_eq!(parse(&v, "없음"), None);
    }

    #[test]
    fn table_skips_empty_lines_and_gaps() {
        let v = response("KRW", &[("quarterlyA", &[("2025-09-30", 1e12), ("2026-03-31", 2e12), ("2026-06-30", 3e12)])]);
        let s = parse(&v, "A").unwrap();
        let p: Vec<&Period> = s.quarterly.iter().collect();
        let lines = [
            Line { label: "가", kind: Kind::Total, value: |p| p.get("A") },
            Line { label: "없는 줄", kind: Kind::Money, value: |p| p.get("B") },
            Line { label: "성장률", kind: Kind::Growth, value: |p| p.get("A") },
        ];
        let u = unit("KRW", &lines, &p);
        let t = table("분기", &p, &lines, 3, &u, false);
        assert!(!t.contains("없는 줄") && !t.contains('\x1b'), "{t}");
        let g: Vec<_> = t.lines().last().unwrap().split_whitespace().collect();
        assert_eq!(g, ["성장률", "-", "-", "+50.0%"]); // 빠진 분기 너머로는 비교하지 않음
        assert!(table("분기", &p, &lines, 3, &u, true).contains(RED));
    }
}

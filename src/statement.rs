//! 재무제표를 원래 모양(항목이 줄, 기간이 열)으로 보여 주는 공통 부분. `inc`(손익계산서)·`bal`(대차대조표)·`fundamentals`(요약)가 쓴다.
//! 자료는 `cash`와 같은 야후 fundamentals-timeseries 주소에서 받는다 (cashflow.rs).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::cashflow::{month, months_apart, Unit, BLUE, BOLD, RED, RST};
use crate::watch::{left, right};

/// 한 기간의 항목들 (야후 항목 이름 → 원 통화 금액)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Period {
    pub date: String,
    /// "2025-12" 또는 "최근4분기"
    pub label: String,
    values: BTreeMap<String, f64>,
}

impl Period {
    pub fn get(&self, name: &str) -> Option<f64> {
        self.values.get(name).copied()
    }

    /// `names` 항목을 다른 기간의 값으로 채운다
    pub fn fill_from(&mut self, other: &Period, names: &[&str]) {
        for n in names {
            if let Some(v) = other.get(n) {
                self.values.insert(n.to_string(), v);
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Items {
    pub currency: String,
    /// 오래된 순, 최근 4년
    pub annual: Vec<Period>,
    /// 오래된 순, 최근 5분기
    pub quarterly: Vec<Period>,
    /// 최근 4분기 합. 마지막 연도보다 새로울 때만
    pub trailing: Option<Period>,
}

/// 야후 응답 → Items. `key` 항목이 있는 기간만 남기고, 하나도 없으면(ETF·없는 종목) None
pub fn parse(v: &Value, key: &str) -> Option<Items> {
    let mut by: [BTreeMap<String, Period>; 3] = Default::default();
    let mut currency = String::new();
    for series in v["timeseries"]["result"].as_array()? {
        let Some(kind) = series["meta"]["type"][0].as_str() else { continue };
        let Some((i, name)) =
            ["annual", "quarterly", "trailing"].iter().enumerate().find_map(|(i, p)| Some((i, kind.strip_prefix(p)?)))
        else {
            continue;
        };
        // 값이 없는 해는 배열에 null로 들어온다
        for p in series[kind].as_array().into_iter().flatten() {
            let (Some(date), Some(raw)) = (p["asOfDate"].as_str(), p["reportedValue"]["raw"].as_f64()) else {
                continue;
            };
            if let (true, Some(c)) = (currency.is_empty(), p["currencyCode"].as_str()) {
                currency = c.to_string();
            }
            let period = by[i].entry(date.to_string()).or_insert_with(|| Period {
                date: date.to_string(),
                label: month(date).to_string(),
                ..Default::default()
            });
            period.values.insert(name.to_string(), raw);
        }
    }
    let recent = |m: &BTreeMap<String, Period>, n: usize| {
        let all: Vec<Period> = m.values().filter(|p| p.get(key).is_some()).cloned().collect();
        all[all.len().saturating_sub(n)..].to_vec()
    };
    let (annual, quarterly) = (recent(&by[0], 4), recent(&by[1], 5));
    if annual.is_empty() && quarterly.is_empty() {
        return None;
    }
    let trailing = recent(&by[2], 1)
        .pop()
        .filter(|t| annual.last().is_none_or(|a| t.date > a.date))
        .map(|t| Period { label: "최근4분기".into(), ..t });
    Some(Items { currency, annual, quarterly, trailing })
}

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
    let mut out = left(first, LABEL);
    for p in periods {
        out += &right(&p.label, COL);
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
        let mut row = left(l.label, LABEL);
        for v in vals {
            let text = match (v, l.kind) {
                (None, _) => "-".into(),
                (Some(x), Kind::Percent) => format!("{x:.1}%"),
                (Some(x), Kind::Growth) => format!("{x:+.1}%"),
                (Some(x), _) => u.num(x),
            };
            let cell = right(&text, COL);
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
    use serde_json::json;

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

//! 재무제표 조회: 야후 파이낸스 fundamentals-timeseries
//!
//!   GET https://query1.finance.yahoo.com/ws/fundamentals-timeseries/v1/finance/timeseries/{심볼}
//!   type=annualX,quarterlyX,trailingX → 연간 4년, 최근 5분기, 최근 4분기 합
//!   국내 심볼은 코스피 .KS, 코스닥 .KQ (네이버 basic의 거래소로 정하고, 자료가 없으면 다른 쪽도 시도)

use std::collections::BTreeMap;

use anyhow::{anyhow, Result};
use serde_json::Value;
use tossinvest_core::date::month;
use tossinvest_core::finance::{Flow, Items, Period, Statement};
use tossinvest_core::http::{get_public, Provider, Retry};
use tossinvest_core::symbol::is_kr;

type Slot = fn(&mut Flow) -> &mut Option<f64>;

const FIELDS: [(&str, Slot); 11] = [
    ("OperatingCashFlow", |f| &mut f.operating),
    ("InvestingCashFlow", |f| &mut f.investing),
    ("FinancingCashFlow", |f| &mut f.financing),
    ("CapitalExpenditure", |f| &mut f.capex),
    ("FreeCashFlow", |f| &mut f.free),
    ("NetIncome", |f| &mut f.net_income),
    ("CashDividendsPaid", |f| &mut f.dividends),
    ("RepurchaseOfCapitalStock", |f| &mut f.buyback),
    // TotalRevenue는 이 주소에서 값이 오지 않는다
    ("OperatingRevenue", |f| &mut f.revenue),
    ("ReconciledDepreciation", |f| &mut f.depreciation),
    ("OperatingIncome", |f| &mut f.operating_income),
];

/// 야후 fundamentals-timeseries 응답 → Statement. 재무제표 자료가 없으면(ETF·없는 종목) None
pub fn parse_statement(v: &Value) -> Option<Statement> {
    let mut by_period: [BTreeMap<String, Flow>; 3] = Default::default();
    let mut currency = String::new();
    for series in v["timeseries"]["result"].as_array()? {
        let Some(kind) = series["meta"]["type"][0].as_str() else { continue };
        let Some((i, field)) = ["annual", "quarterly", "trailing"]
            .iter()
            .enumerate()
            .find_map(|(i, p)| kind.strip_prefix(p).map(|field| (i, field)))
        else {
            continue;
        };
        let Some((_, slot)) = FIELDS.iter().find(|(name, _)| *name == field) else { continue };
        // 값이 없는 해는 배열에 null로 들어온다
        for p in series[kind].as_array().into_iter().flatten() {
            let (Some(date), Some(raw)) = (p["asOfDate"].as_str(), p["reportedValue"]["raw"].as_f64()) else {
                continue;
            };
            if let (true, Some(c)) = (currency.is_empty(), p["currencyCode"].as_str()) {
                currency = c.to_string();
            }
            *slot(by_period[i].entry(date.to_string()).or_default()) = Some(raw);
        }
    }
    let [annual, quarterly, trailing] =
        by_period.map(|m| m.into_iter().filter(|(_, f)| f.has_cash() || f.net_income.is_some()).collect());
    let annual: Vec<(String, Flow)> = annual;
    let quarterly: Vec<(String, Flow)> = quarterly;
    // 예전 기준일의 합이 섞여 오기도 해서 가장 최근 것만 쓴다
    let trailing = Vec::pop(&mut { trailing });
    if annual.is_empty() && quarterly.is_empty() {
        return None;
    }
    Some(Statement { currency, annual, quarterly, trailing })
}

/// 야후 응답 → Items. `key` 항목이 있는 기간만 남기고, 하나도 없으면(ETF·없는 종목) None
pub fn parse_items(v: &Value, key: &str) -> Option<Items> {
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

/// 야후에서 차례로 시도할 심볼
pub fn yahoo_symbols(code: &str, kosdaq: bool) -> Vec<String> {
    if !is_kr(code) {
        return vec![code.replace('.', "-")]; // BRK.B → BRK-B
    }
    let (first, second) = if kosdaq { ("KQ", "KS") } else { ("KS", "KQ") };
    vec![format!("{code}.{first}"), format!("{code}.{second}")]
}

/// `cash`·`cpx`·`np`·`rev`가 쓰는 야후 항목 이름 (쉼표로 이음)
pub fn flow_types() -> String {
    series_types(&["annual", "quarterly", "trailing"], FIELDS.iter().map(|(name, _)| *name))
}

/// 기간 종류 × 항목 이름 → 야후 `type` 인자
pub fn series_types<'a>(periods: &[&str], names: impl Iterator<Item = &'a str> + Clone) -> String {
    let all: Vec<String> = periods.iter().flat_map(|p| names.clone().map(move |n| format!("{p}{n}"))).collect();
    all.join(",")
}

/// 종목 하나의 `types` 항목을 받아 `parse`로 해석. 첫 심볼에 자료가 없으면 다른 거래소 심볼도 시도
pub async fn fetch_series<T>(
    http: &reqwest::Client,
    code: &str,
    kosdaq: bool,
    types: &str,
    parse: impl Fn(&Value) -> Option<T>,
) -> Result<T> {
    // 끝 시각이 너무 먼 미래(2100년 등)면 야후가 오류 없이 빈 자료를 준다 → 내일까지
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let until = (now + 86_400).to_string();
    for sym in yahoo_symbols(code, kosdaq) {
        let url = format!("https://query1.finance.yahoo.com/ws/fundamentals-timeseries/v1/finance/timeseries/{sym}");
        let query = [("symbol", sym.as_str()), ("type", types), ("period1", "1262304000"), ("period2", until.as_str())];
        let v = get_public(http, Provider::Yahoo, &url, &query, Retry::READ).await?;
        if let Some(s) = parse(&v) {
            return Ok(s);
        }
    }
    Err(anyhow!("야후에 재무제표가 없음 (ETF이거나 없는 종목코드)"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn series(kind: &str, cur: &str, vals: &[(&str, f64)]) -> Value {
        let mut list: Vec<Value> = vals
            .iter()
            .map(|(d, v)| json!({"asOfDate": d, "currencyCode": cur, "reportedValue": {"raw": v}}))
            .collect();
        list.insert(0, Value::Null);
        json!({"meta": {"symbol": ["X"], "type": [kind]}, kind: list})
    }

    fn samsung() -> Value {
        let (y, t) = ("2025-12-31", "2026-09-30");
        json!({"timeseries": {"error": null, "result": [
            series("annualOperatingCashFlow", "KRW", &[("2024-12-31", 72.98e12), (y, 85.32e12)]),
            series("annualInvestingCashFlow", "KRW", &[("2024-12-31", -85.38e12), (y, -68.51e12)]),
            series("annualFinancingCashFlow", "KRW", &[("2024-12-31", -7.80e12), (y, -13.48e12)]),
            // 현금흐름 없이 자사주만 있는 해
            series("annualRepurchaseOfCapitalStock", "KRW", &[("2021-12-31", -1e9), (y, -8.19e12)]),
            series("quarterlyOperatingCashFlow", "KRW", &[(t, 98.59e12)]),
            series("quarterlyFreeCashFlow", "KRW", &[("2026-06-30", 90.30e12), (t, 70.92e12)]),
            series("trailingOperatingCashFlow", "KRW", &[("2025-03-31", 1e12), (t, 272.74e12)]),
            series("trailingInvestingCashFlow", "KRW", &[(t, -190.51e12)]),
            series("trailingFinancingCashFlow", "KRW", &[(t, -41.88e12)]),
            series("trailingFreeCashFlow", "KRW", &[(t, 201.02e12)]),
            series("trailingNetIncome", "KRW", &[(t, 212.87e12)]),
            series("trailingCashDividendsPaid", "KRW", &[(t, -11.13e12)]),
            series("trailingRepurchaseOfCapitalStock", "KRW", &[(t, -25.82e12)]),
            {"meta": {"symbol": ["X"], "type": ["annualTotalRevenue"]}}
        ]}})
    }

    #[test]
    fn symbols_by_exchange() {
        assert_eq!(yahoo_symbols("196170", true), ["196170.KQ", "196170.KS"]);
        assert_eq!(yahoo_symbols("005930", false)[0], "005930.KS");
        assert_eq!(yahoo_symbols("BRK.B", false), ["BRK-B"]);
    }

    #[test]
    fn parses_statement() {
        let s = parse_statement(&samsung()).unwrap();
        assert_eq!(s.currency, "KRW");
        assert_eq!(s.annual.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["2024-12-31", "2025-12-31"]);
        assert_eq!(s.annual[1].1.buyback, Some(-8.19e12));
        assert_eq!((s.quarterly[0].1.operating, s.quarterly[0].1.free), (None, Some(90.30e12)));
        let (d, t) = s.trailing.unwrap();
        assert_eq!((d.as_str(), t.operating), ("2026-09-30", Some(272.74e12)));
        // ETF·없는 종목: 항목 이름만 오고 값이 없음
        let empty =
            json!({"timeseries": {"result": [{"meta": {"symbol": ["SPY"], "type": ["annualOperatingCashFlow"]}}]}});
        assert_eq!(parse_statement(&empty), None);
    }
}

//! 시가총액 상위 N종목 (`cov`·`corl --top N`)
//!
//! 토스 Open API에는 시가총액 순위가 없어서 실행할 때 네이버 증권에서 받는다.
//!   국내: GET https://m.stock.naver.com/api/stocks/marketValue/{KOSPI|KOSDAQ}
//!   미국: GET https://api.stock.naver.com/stock/exchange/{NASDAQ|NYSE}/marketValue
//! 고르는 기준은 `watch kr`·`watch us`의 기본 목록(`tossinvest_core::watchlist`)과 같다:
//! 국내는 코스피·코스닥 합산에서 우선주·ETF 제외, 미국은 해외 기업 제외, 한 회사는 한 종목만.

use anyhow::{bail, Context, Result};
use futures_util::future::try_join_all;
use serde_json::Value;
use tossinvest_core::symbol::is_kr;
use tossinvest_core::watchlist::{valid_code, Market, KR_TOP30, US_TOP30};

use super::naver::{get_json, parse_value};

/// 한 번에 받을 수 있는 최대 종목 수
const PAGE: usize = 60;

/// 미국에 상장했지만 이름에 ADR이 붙지 않는 해외 기업 (네이버 응답에는 본사 국가가 없음)
const FOREIGN: &[&str] = &[
    "AZN", "TTE", "UBS", "SPOT", // 유럽
    "RY", "TD", "SHOP", "ENB", "BMO", "BN", "BNS", "CM", "CNQ", "CP", "CNI", "TRI", "SU", "AEM", "MFC",
    "TRP", // 캐나다
];

/// 순위의 종목 하나
#[derive(Debug, Clone)]
pub(super) struct Stock {
    pub code: String,
    pub name: String,
    /// 네이버의 종목 주소에 쓰는 코드 (국내는 종목코드와 같음)
    pub reuters: String,
    pub price: Option<f64>,
    company: String,
    cap: f64,
}

/// 응답의 종목 하나. 목록에 넣지 않을 종목이면 None
fn parse_stock(v: &Value, m: Market) -> Option<Stock> {
    if v["stockEndType"].as_str() != Some("stock") {
        return None; // ETF·ETN
    }
    let name = v["stockName"].as_str()?.trim();
    let cap: f64 = v["marketValueRaw"].as_str()?.parse().ok()?;
    let code = match m {
        // 국내 보통주는 코드가 0으로 끝난다 (005935 삼성전자우)
        Market::Kr => v["itemCode"].as_str().filter(|c| is_kr(c) && c.ends_with('0'))?.to_string(),
        // 네이버의 "BRK B"는 토스에서 BRK.B
        Market::Us => v["symbolCode"].as_str().filter(|c| !FOREIGN.contains(c))?.replace(' ', "."),
    };
    if !valid_code(&code) || (m == Market::Us && name.ends_with("ADR")) {
        return None;
    }
    // "알파벳 Class A"·"알파벳 Class C"는 같은 회사
    let company = name.split(" Class ").next().unwrap_or(name).to_string();
    Some(Stock {
        reuters: v["reutersCode"].as_str().unwrap_or(&code).to_string(),
        price: v["closePrice"].as_str().and_then(parse_value),
        name: name.to_string(),
        company,
        code,
        cap,
    })
}

/// 거래소별 응답들 → 시가총액이 큰 순서로 n종목
pub(super) fn pick(pages: &[Value], m: Market, n: usize) -> Vec<Stock> {
    let mut all: Vec<_> =
        pages.iter().filter_map(|p| p["stocks"].as_array()).flatten().filter_map(|v| parse_stock(v, m)).collect();
    all.sort_by(|a, b| b.cap.total_cmp(&a.cap));
    let mut companies: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for s in all {
        if out.len() == n {
            break;
        }
        if !companies.contains(&s.company) {
            companies.push(s.company.clone());
            out.push(s);
        }
    }
    out
}

/// 시가총액 상위 n종목을 이름·현재가와 함께 (큰 순서)
pub(super) async fn fetch(http: &reqwest::Client, m: Market, n: usize) -> Result<Vec<Stock>> {
    let bases: &[&str] = match m {
        Market::Kr => &[
            "https://m.stock.naver.com/api/stocks/marketValue/KOSPI",
            "https://m.stock.naver.com/api/stocks/marketValue/KOSDAQ",
        ],
        Market::Us => &[
            "https://api.stock.naver.com/stock/exchange/NASDAQ/marketValue",
            "https://api.stock.naver.com/stock/exchange/NYSE/marketValue",
        ],
    };
    // 빼는 종목(ETF·우선주·ADR)이 있으므로 거래소마다 n개보다 넉넉히 받는다
    let pages = 1 + n / (PAGE / 2);
    let urls: Vec<String> =
        bases.iter().flat_map(|b| (1..=pages).map(move |p| format!("{b}?page={p}&pageSize={PAGE}"))).collect();
    let got = try_join_all(urls.iter().map(|u| get_json(http, u))).await?;
    let list = pick(&got, m, n);
    if list.len() < n {
        bail!("{n}종목을 요청했는데 {}종목만 받았습니다", list.len());
    }
    Ok(list)
}

/// 시가총액 상위 n종목 (큰 순서). 네이버 조회가 실패하면 30종목까지는 내장 목록을 쓰고 그 사실을 알린다
pub async fn top(http: &reqwest::Client, m: Market, n: usize) -> Result<Vec<String>> {
    match fetch(http, m, n).await {
        Ok(v) => Ok(v.into_iter().map(|s| s.code).collect()),
        Err(e) => {
            let saved = match m {
                Market::Kr => KR_TOP30,
                Market::Us => US_TOP30,
            };
            if n > saved.len() {
                return Err(e).context("네이버 시가총액 순위 조회 실패");
            }
            eprintln!("네이버 시가총액 순위 조회 실패({e:#}) → 2026-12-18 기준 내장 목록을 씁니다");
            Ok(saved[..n].iter().map(|s| s.to_string()).collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn codes(pages: &[Value], m: Market, n: usize) -> Vec<String> {
        pick(pages, m, n).into_iter().map(|s| s.code).collect()
    }

    #[test]
    fn picks_common_stocks_by_cap() {
        let s = |code: &str, name: &str, kind: &str, cap: &str| json!({"itemCode": code, "stockName": name, "stockEndType": kind, "marketValueRaw": cap});
        let kospi = json!({"stocks": [
            s("005930", "삼성전자", "stock", "1000"), s("005935", "삼성전자우", "stock", "900"),
            s("069500", "KODEX 200", "etf", "800"), s("000660", "SK하이닉스", "stock", "300"),
        ]});
        let kosdaq = json!({"stocks": [s("196170", "알테오젠", "stock", "500")]});
        assert_eq!(codes(&[kospi, kosdaq], Market::Kr, 10), ["005930", "196170", "000660"]);
    }

    #[test]
    fn us_skips_foreign_and_second_share_class() {
        let s = |code: &str, name: &str, cap: &str| json!({"itemCode": null, "symbolCode": code, "stockName": name, "stockEndType": "stock", "marketValueRaw": cap});
        let page = json!({"stocks": [
            s("GOOGL", "알파벳 Class A", "900"), s("GOOG", "알파벳 Class C", "800"), s("TSM", "TSMC ADR", "700"),
            s("BRK B", "버크셔 해서웨이 Class B", "600"), s("BRK A", "버크셔 해서웨이 Class A", "500"),
            s("AZN", "아스트라제네카", "400"), s("V", "비자", "300"), s("KO", "코카콜라", "200"),
        ]});
        assert_eq!(codes(std::slice::from_ref(&page), Market::Us, 10), ["GOOGL", "BRK.B", "V", "KO"]);
        assert_eq!(codes(&[page], Market::Us, 2), ["GOOGL", "BRK.B"]);
    }
}

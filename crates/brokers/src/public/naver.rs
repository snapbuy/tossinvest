//! EPS(주당순이익) 조회 — 토스 Open API에는 재무 지표가 없어서 네이버 증권에서 받는다.
//!
//! 국내: GET https://m.stock.naver.com/api/stock/{코드}/integration → totalInfos[code=eps]
//! 미국: GET https://api.stock.naver.com/stock/{로이터코드}/basic → stockItemTotalInfos[code=eps]
//!   로이터코드는 거래소마다 접미사가 달라서(NYSE는 없음, 나스닥 .O, 아멕스 .K) 차례로 시도한다.
//!   BRK.B 같은 클래스주는 네이버에서 BRKb로 쓴다.

use anyhow::{anyhow, Result};
use futures_util::{stream, StreamExt};
use serde_json::Value;
use tossinvest_core::finance::{Info, Snapshot};
use tossinvest_core::http::{get_public, Provider, Retry};
use tossinvest_core::symbol::is_kr;

const CONCURRENCY: usize = 8;

/// 지표 값 문자열 → 숫자. "31,809원", "8.97", "-1,234원" 등. "N/A"·빈 값이면 None
pub fn parse_value(s: &str) -> Option<f64> {
    let t: String = s.chars().filter(|c| c.is_ascii_digit() || *c == '.' || *c == '-').collect();
    if !t.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    t.parse().ok()
}

/// 지표 목록([{code, key, value}, ...])에서 code가 같은 항목의 값 문자열
pub fn find_info_str<'a>(list: &'a Value, code: &str) -> Option<&'a str> {
    list.as_array()?.iter().find(|x| x["code"].as_str() == Some(code))?["value"].as_str()
}

/// 위와 같은데 숫자로
pub fn find_info(list: &Value, code: &str) -> Option<f64> {
    parse_value(find_info_str(list, code)?)
}

/// 응답에서 EPS (국내는 totalInfos, 해외는 stockItemTotalInfos)
pub fn parse_eps(v: &Value) -> Option<f64> {
    find_info(&v["totalInfos"], "eps").or_else(|| find_info(&v["stockItemTotalInfos"], "eps"))
}

/// 토스 해외 티커 → 네이버에서 시도할 로이터코드 후보
pub fn us_candidates(code: &str) -> Vec<String> {
    let base = match code.split_once(['.', '-']) {
        Some((a, b)) if !a.is_empty() && !b.is_empty() => format!("{a}{}", b.to_lowercase()),
        _ => code.to_string(),
    };
    vec![base.clone(), format!("{base}.O"), format!("{base}.K")]
}

/// 네이버 증권 JSON
pub async fn get_json(http: &reqwest::Client, url: &str) -> Result<Value> {
    get_public(http, Provider::Naver, url, &[], Retry::READ).await
}

/// 한 종목의 EPS. Ok(None)이면 네이버에 종목은 있으나 EPS가 없음(ETF·적자 표시 없음 등)
pub async fn fetch_eps(http: &reqwest::Client, code: &str) -> Result<Option<f64>> {
    if is_kr(code) {
        let v = get_json(http, &format!("https://m.stock.naver.com/api/stock/{code}/integration")).await?;
        return Ok(parse_eps(&v));
    }
    let mut last_err = anyhow!("네이버에서 {code}를 찾지 못함");
    for c in us_candidates(code) {
        match get_json(http, &format!("https://api.stock.naver.com/stock/{c}/basic")).await {
            // 없는 코드면 {"code":"StockConflict"}
            Ok(v) if v["reutersCode"].is_string() => return Ok(parse_eps(&v)),
            Ok(_) => {}
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// 응답 JSON → Snapshot. 국내는 integration + basic(현재가) 두 응답, 해외는 basic 하나
pub fn parse_snapshot(info: &Value, basic: &Value) -> Snapshot {
    let list = if info["totalInfos"].is_array() { &info["totalInfos"] } else { &info["stockItemTotalInfos"] };
    Snapshot {
        name: info["stockName"].as_str().or(basic["stockName"].as_str()).unwrap_or_default().to_string(),
        price: basic["closePrice"].as_str().and_then(parse_value),
        eps: find_info(list, "eps"),
        cns_eps: find_info(list, "cnsEps"),
    }
}

/// 한 종목의 이름·현재가·EPS·추정EPS
pub async fn fetch_snapshot(http: &reqwest::Client, code: &str) -> Result<Snapshot> {
    if is_kr(code) {
        let (info_url, basic_url) = (
            format!("https://m.stock.naver.com/api/stock/{code}/integration"),
            format!("https://m.stock.naver.com/api/stock/{code}/basic"),
        );
        let (info, basic) = tokio::join!(get_json(http, &info_url), get_json(http, &basic_url));
        return Ok(parse_snapshot(&info?, &basic.unwrap_or(Value::Null)));
    }
    let mut last_err = anyhow!("네이버에서 {code}를 찾지 못함");
    for c in us_candidates(code) {
        match get_json(http, &format!("https://api.stock.naver.com/stock/{c}/basic")).await {
            Ok(v) if v["reutersCode"].is_string() => return Ok(parse_snapshot(&v, &v)),
            Ok(_) => {}
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// "1,075조 1,306억", "3조 4,039억 USD" → 숫자
pub fn parse_korean_amount(s: &str) -> Option<f64> {
    let (mut total, mut digits) = (0.0, String::new());
    for c in s.chars() {
        let unit = match c {
            '0'..='9' | '.' => {
                digits.push(c);
                continue;
            }
            '조' => 1e12,
            '억' => 1e8,
            '만' => 1e4,
            _ => continue,
        };
        total += digits.parse::<f64>().ok()? * unit;
        digits.clear();
    }
    (total > 0.0).then_some(total)
}

/// 네이버 국내 업종 코드 중 은행·증권·손해보험·생명보험·카드
const KR_FINANCIAL: [&str; 5] = ["301", "321", "315", "330", "337"];

/// 국내는 integration + basic, 해외는 basic을 둘 다 넘긴다
pub fn parse_info(info: &Value, basic: &Value) -> Info {
    let kr = info["totalInfos"].is_array();
    let list = if kr { &info["totalInfos"] } else { &info["stockItemTotalInfos"] };
    let currency = if kr { Some("KRW") } else { info["currencyType"]["code"].as_str() };
    let cap = find_info_str(list, "marketValue").and_then(parse_korean_amount);
    let financial = match info["industryCode"].as_str() {
        Some(c) => KR_FINANCIAL.contains(&c),
        None => info["industryCodeType"]["industryGroupKor"]
            .as_str()
            .is_some_and(|g| ["은행", "보험", "증권", "투자", "대출"].iter().any(|k| g.contains(k))),
    };
    Info {
        name: info["stockName"].as_str().or(basic["stockName"].as_str()).unwrap_or_default().to_string(),
        cap: cap.zip(currency.map(String::from)),
        financial,
        kosdaq: basic["stockExchangeType"]["code"].as_str() == Some("KQ"),
    }
}

/// 한 종목의 이름·시가총액·업종. 못 받으면 빈 값
pub async fn fetch_info(http: &reqwest::Client, code: &str) -> Info {
    if is_kr(code) {
        let base = format!("https://m.stock.naver.com/api/stock/{code}");
        let (info_url, basic_url) = (format!("{base}/integration"), format!("{base}/basic"));
        let (info, basic) = tokio::join!(get_json(http, &info_url), get_json(http, &basic_url));
        return parse_info(&info.unwrap_or(Value::Null), &basic.unwrap_or(Value::Null));
    }
    for c in us_candidates(code) {
        if let Ok(v) = get_json(http, &format!("https://api.stock.naver.com/stock/{c}/basic")).await {
            if v["reutersCode"].is_string() {
                return parse_info(&v, &v);
            }
        }
    }
    Info::default()
}

/// 여러 종목 EPS를 동시에 조회. 조회에 성공한 종목만 (코드, EPS) 돌려줌
pub async fn fetch_many(http: &reqwest::Client, codes: &[String]) -> Vec<(String, Option<f64>)> {
    stream::iter(codes.iter().cloned())
        .map(|c| async move {
            let r = fetch_eps(http, &c).await;
            (c, r)
        })
        .buffer_unordered(CONCURRENCY)
        .filter_map(|(c, r)| async move { r.ok().map(|e| (c, e)) })
        .collect()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_kr_and_us_responses() {
        let kr = json!({"totalInfos": [
            {"code": "per", "key": "PER", "value": "5.50배"},
            {"code": "eps", "key": "EPS", "value": "31,809원", "valueDesc": "2026.09."},
            {"code": "cnsEps", "key": "추정EPS", "value": "45,394원"}
        ]});
        assert_eq!(parse_eps(&kr), Some(31809.0));
        let us = json!({"reutersCode": "AAPL.O", "stockItemTotalInfos": [
            {"code": "eps", "key": "EPS", "value": "8.97"}
        ]});
        assert_eq!(parse_eps(&us), Some(8.97));
        assert_eq!(parse_eps(&json!({"totalInfos": [{"code": "eps", "value": "N/A"}]})), None);
        assert_eq!(parse_value("-1,234원"), Some(-1234.0));
        assert_eq!(parse_value("56,209.28"), Some(56209.28));
    }

    #[test]
    fn snapshot_from_kr_and_us() {
        let info = json!({"stockName": "삼성전자", "totalInfos": [
            {"code": "eps", "value": "31,809원"}, {"code": "cnsEps", "value": "45,308원"}
        ]});
        let basic = json!({"closePrice": "177,800"});
        let s = parse_snapshot(&info, &basic);
        assert_eq!(
            s,
            Snapshot { name: "삼성전자".into(), price: Some(177800.0), eps: Some(31809.0), cns_eps: Some(45308.0) }
        );
        let us = json!({"reutersCode": "NVDA.O", "stockName": "엔비디아", "closePrice": "137.91",
            "stockItemTotalInfos": [{"code": "eps", "value": "9.38"}]});
        let s = parse_snapshot(&us, &us);
        assert_eq!((s.price, s.eps, s.cns_eps), (Some(137.91), Some(9.38), None));
        assert_eq!(parse_snapshot(&info, &Value::Null).price, None);
    }

    #[test]
    fn us_ticker_candidates() {
        assert_eq!(us_candidates("JPM"), ["JPM", "JPM.O", "JPM.K"]);
        assert_eq!(us_candidates("BRK.B")[0], "BRKb");
    }

    #[test]
    fn parses_naver_info() {
        assert_eq!(parse_korean_amount("1,075조 1,306억"), Some(1075.1306e12));
        assert_eq!(parse_korean_amount("3조 4,039억 USD"), Some(3.4039e12));
        assert_eq!(parse_korean_amount("-"), None);
        let kr = json!({"stockName": "KB금융", "industryCode": "301",
            "totalInfos": [{"code": "marketValue", "value": "50조 9,686억"}]});
        let i = parse_info(&kr, &json!({"stockExchangeType": {"code": "KS"}}));
        assert_eq!((i.name.as_str(), i.financial, i.kosdaq), ("KB금융", true, false));
        assert_eq!(i.cap, Some((50.9686e12, "KRW".into())));
        let us = json!({"stockName": "엔비디아", "currencyType": {"code": "USD"},
            "industryCodeType": {"industryGroupKor": "반도체"},
            "stockItemTotalInfos": [{"code": "marketValue", "value": "3조 4,039억 USD"}]});
        let i = parse_info(&us, &us);
        assert_eq!((i.financial, i.cap), (false, Some((3.4039e12, "USD".into()))));
    }
}

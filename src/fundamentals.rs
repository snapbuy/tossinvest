//! EPS(주당순이익) 조회 — 토스 Open API에는 재무 지표가 없어서 네이버 증권에서 받는다.
//!
//! 국내: GET https://m.stock.naver.com/api/stock/{코드}/integration → totalInfos[code=eps]
//! 미국: GET https://api.stock.naver.com/stock/{로이터코드}/basic → stockItemTotalInfos[code=eps]
//!   로이터코드는 거래소마다 접미사가 달라서(NYSE는 없음, 나스닥 .O, 아멕스 .K) 차례로 시도한다.
//!   BRK.B 같은 클래스주는 네이버에서 BRKb로 쓴다.
//! PER은 받은 EPS와 화면의 현재가로 계산한다(현재가 ÷ EPS) — 실시간 체결에 맞춰 같이 바뀜.

use anyhow::{anyhow, Result};
use futures_util::{stream, StreamExt};
use serde_json::Value;
use toss_ticker::is_kr;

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

pub async fn get_json(http: &reqwest::Client, url: &str) -> Result<Value> {
    let resp = http.get(url).send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("HTTP {status}"));
    }
    Ok(resp.json().await?)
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

/// `per`·`eps` 명령에 쓰는 한 종목의 네이버 지표
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub name: String,
    /// 네이버 현재가 (토스 현재가를 못 받을 때 씀)
    pub price: Option<f64>,
    pub eps: Option<f64>,
    /// 추정 EPS (국내 컨센서스, 해외는 없음)
    pub cns_eps: Option<f64>,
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

/// PER = 현재가 ÷ EPS. EPS가 0 이하(적자)면 의미가 없어 None
pub fn per(price: Option<f64>, eps: Option<f64>) -> Option<f64> {
    let (p, e) = (price?, eps?);
    (e > 0.0).then_some(p / e)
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
    fn per_from_price_and_eps() {
        assert!((per(Some(174800.0), Some(31809.0)).unwrap() - 5.495).abs() < 0.01);
        assert_eq!(per(Some(100.0), Some(-3.0)), None);
        assert_eq!(per(None, Some(3.0)), None);
    }
}

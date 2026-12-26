//! 증권사 추천 종목 (`toss-ticker watch pick`)
//!
//! 국내: 네이버 증권에 올라온 최근 종목분석 리포트에서 여러 증권사가 매수 의견을 낸 종목
//!   목록: GET https://m.stock.naver.com/api/research/COMPANY?page=N&pageSize=100 (최신순)
//!   의견·목표가: GET https://m.stock.naver.com/api/research/COMPANY/{리포트 번호}
//! 미국: 시가총액 상위 종목 중 월가 애널리스트 평균 의견(5점 만점)이 매수 이상인 종목
//!   GET https://api.stock.naver.com/stock/{로이터코드}/integration → consensusInfo
//!   종목별 리포트 목록은 국내 종목만 있어 미국은 평균만 쓴다.

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use futures_util::{stream, StreamExt};
use serde_json::Value;
use tossinvest_core::date::kst_ymd;
use tossinvest_core::picks::{Pick, Picks, Source};
use tossinvest_core::symbol::is_kr;
use tossinvest_core::watchlist::Market;

use super::marketcap::{self, Stock};
use super::naver::{fetch_snapshot, get_json, parse_value};

/// 국내: 최근 며칠 안의 리포트를 볼지
pub const KR_DAYS: i64 = 30;
/// 국내: 매수 의견을 낸 증권사가 이만큼은 있어야 추천
pub const KR_MIN_BROKERS: usize = 2;
/// 미국: 시가총액 상위 몇 종목에서 고를지
pub const US_UNIVERSE: usize = 100;
/// 미국: 평균 의견 하한 (5 적극 매수, 4 매수, 3 중립)
pub const US_MIN_SCORE: f64 = 4.0;
/// 목표가가 현재가보다 이만큼은 높아야 추천
pub const MIN_UPSIDE: f64 = 0.15;
/// 이보다 크면 주식 분할 등으로 목표가와 현재가의 기준이 어긋났다고 보고 뺀다
const MAX_UPSIDE: f64 = 1.5;

const CONCURRENCY: usize = 8;
const PAGE: usize = 100;
const MAX_PAGES: usize = 10;

/// 한 종목의 조회 결과: (점수, 추천). 조건에 안 맞으면 None
type Scored = Result<Option<(f64, Pick)>>;

/// 리포트 목록의 한 줄
#[derive(Debug, Clone, PartialEq)]
struct Report {
    id: u64,
    code: String,
    broker: String,
    title: String,
    /// "2026-12-24"
    date: String,
}

fn parse_report(v: &Value) -> Option<Report> {
    let s = |k: &str| v[k].as_str().map(|x| x.trim().to_string());
    Some(Report {
        id: v["researchId"].as_u64()?,
        code: s("itemCode").filter(|c| is_kr(c))?,
        broker: s("brokerName")?,
        title: s("title").unwrap_or_default(),
        date: s("writeDate")?,
    })
}

/// 투자의견이 매수 쪽인지. "Buy", "매수", "Trading Buy", "OutPerform" 등
fn is_buy(opinion: &str) -> bool {
    let o = opinion.to_lowercase();
    ["buy", "매수", "outperform", "overweight", "비중확대"].iter().any(|k| o.contains(k))
}

/// 여러 증권사가 리포트를 낸 종목만 (의견을 하나씩 조회해야 해서 먼저 거른다)
fn covered(reports: Vec<Report>, min: usize) -> BTreeMap<String, Vec<Report>> {
    let mut by_code: BTreeMap<String, Vec<Report>> = BTreeMap::new();
    for r in reports {
        let list = by_code.entry(r.code.clone()).or_default();
        // 조회 중에 새 리포트가 올라오면 같은 리포트가 다음 쪽에 또 나온다
        if !list.iter().any(|x| x.id == r.id) {
            list.push(r);
        }
    }
    by_code.retain(|_, rs| {
        let mut b: Vec<&str> = rs.iter().map(|r| r.broker.as_str()).collect();
        b.sort_unstable();
        b.dedup();
        b.len() >= min
    });
    by_code
}

/// 한 종목의 리포트와 본문 → (매수 의견을 낸 리포트들, 그 평균 목표가).
/// 증권사마다 의견이 있는 가장 최근 리포트 하나만 본다
fn buy_votes(mut reports: Vec<(Report, Value)>) -> Option<(Vec<Source>, f64)> {
    reports.sort_by(|(a, _), (b, _)| (&b.date, b.id).cmp(&(&a.date, a.id)));
    let mut seen: Vec<String> = Vec::new();
    let mut buys: Vec<Source> = Vec::new();
    for (r, body) in reports {
        let c = &body["researchContent"];
        let Some(opinion) = c["opinion"].as_str().filter(|o| !o.is_empty() && *o != "없음") else { continue };
        if seen.contains(&r.broker) {
            continue;
        }
        seen.push(r.broker.clone());
        if is_buy(opinion) {
            buys.push(Source {
                url: format!("https://m.stock.naver.com/research/company/{}", r.id),
                publisher: r.broker,
                title: r.title,
                date: r.date,
                target: c["goalPrice"].as_str().and_then(parse_value).filter(|t| *t > 0.0),
            });
        }
    }
    let targets: Vec<f64> = buys.iter().filter_map(|s| s.target).collect();
    (!targets.is_empty()).then(|| (buys, targets.iter().sum::<f64>() / targets.len() as f64))
}

/// 목표가까지 남은 폭이 추천할 만한지
fn worth(p: &Pick) -> bool {
    p.price > 0.0 && (MIN_UPSIDE..=MAX_UPSIDE).contains(&p.upside())
}

/// 점수가 높은 순, 같으면 목표가까지 많이 남은 순으로 n종목
fn best(mut scored: Vec<(f64, Pick)>, n: usize) -> Vec<Pick> {
    scored.retain(|(_, p)| worth(p));
    scored.sort_by(|(a, x), (b, y)| b.total_cmp(a).then(y.upside().total_cmp(&x.upside())));
    scored.into_iter().take(n).map(|(_, p)| p).collect()
}

/// 종목별 결과를 모은다. 실패가 5분의 1을 넘으면 추천을 믿을 수 없으므로 전체를 실패로 본다
fn collect(got: Vec<(String, Scored)>, n: usize) -> Result<Picks> {
    let total = got.len();
    let (mut scored, mut unknown, mut last) = (Vec::new(), Vec::new(), None);
    for (code, r) in got {
        match r {
            Ok(p) => scored.extend(p),
            Err(e) => {
                unknown.push(code);
                last = Some(e);
            }
        }
    }
    if let Some(e) = last.filter(|_| unknown.len() * 5 > total) {
        return Err(e.context(format!("{total}종목 중 {}종목의 증권사 의견 조회 실패", unknown.len())));
    }
    Ok(Picks { picks: best(scored, n), unknown })
}

async fn recent_reports(http: &reqwest::Client) -> Result<Vec<Report>> {
    let d = kst_ymd(KR_DAYS);
    let since = format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..]);
    let mut out = Vec::new();
    for page in 1..=MAX_PAGES {
        let url = format!("https://m.stock.naver.com/api/research/COMPANY?page={page}&pageSize={PAGE}");
        let v = get_json(http, &url).await.context("증권사 리포트 목록 조회 실패")?;
        let rows = v.as_array().context("증권사 리포트 목록 형식이 바뀌었습니다")?;
        let got: Vec<Report> = rows.iter().filter_map(parse_report).collect();
        if got.is_empty() && !rows.is_empty() {
            bail!("증권사 리포트 목록 형식이 바뀌었습니다");
        }
        let done = rows.is_empty() || got.iter().any(|r| r.date < since);
        out.extend(got.into_iter().filter(|r| r.date >= since));
        if done {
            break;
        }
    }
    Ok(out)
}

async fn kr_pick(http: &reqwest::Client, code: &str, reports: Vec<Report>) -> Scored {
    let mut bodies = Vec::new();
    for r in reports {
        let v = get_json(http, &format!("https://m.stock.naver.com/api/research/COMPANY/{}", r.id)).await?;
        bodies.push((r, v));
    }
    let Some((sources, target)) = buy_votes(bodies).filter(|(b, _)| b.len() >= KR_MIN_BROKERS) else { return Ok(None) };
    let s = fetch_snapshot(http, code).await?;
    let price = s.price.with_context(|| format!("{code} 현재가 없음"))?;
    let buys = sources.len();
    let basis = format!("매수 {buys}곳");
    Ok(Some((buys as f64, Pick { code: code.into(), name: s.name, basis, price, target, sources })))
}

/// 응답의 consensusInfo → (평균 의견, 평균 목표가)
fn parse_consensus(v: &Value) -> Option<(f64, f64)> {
    let f = |k: &str| v["consensusInfo"][k].as_str().and_then(parse_value);
    Some((f("recommMean")?, f("priceTargetMean")?))
}

fn us_pick(s: &Stock, v: &Value) -> Option<(f64, Pick)> {
    // 만점이면 뺀다: 여러 곳의 평균이 만점이기는 어려워 응답이 한두 곳뿐인 값으로 본다 (응답 수는 오지 않음)
    let (score, target) = parse_consensus(v).filter(|(s, _)| (US_MIN_SCORE..5.0).contains(s))?;
    let basis = format!("의견 {score:.2}/5");
    let sources = vec![Source {
        publisher: "네이버 증권".into(),
        title: "월가 애널리스트 평균 의견".into(),
        date: v["consensusInfo"]["createDate"].as_str().unwrap_or_default().into(),
        url: format!("https://m.stock.naver.com/worldstock/stock/{}/total", s.reuters),
        target: Some(target),
    }];
    Some((score, Pick { code: s.code.clone(), name: s.name.clone(), basis, price: s.price?, target, sources }))
}

/// 추천 종목 상위 n개
pub async fn fetch(http: &reqwest::Client, m: Market, n: usize) -> Result<Picks> {
    let got = match m {
        Market::Kr => {
            stream::iter(covered(recent_reports(http).await?, KR_MIN_BROKERS))
                .map(|(code, rs)| async move {
                    let r = kr_pick(http, &code, rs).await;
                    (code, r)
                })
                .buffer_unordered(CONCURRENCY)
                .collect()
                .await
        }
        Market::Us => {
            stream::iter(marketcap::fetch(http, m, US_UNIVERSE).await.context("시가총액 순위 조회 실패")?)
                .map(|s| async move {
                    let url = format!("https://api.stock.naver.com/stock/{}/integration", s.reuters);
                    let r = get_json(http, &url).await.map(|v| us_pick(&s, &v));
                    (s.code, r)
                })
                .buffer_unordered(CONCURRENCY)
                .collect()
                .await
        }
    };
    collect(got, n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use serde_json::json;

    fn report(id: u64, code: &str, broker: &str, date: &str) -> Report {
        Report { id, code: code.into(), broker: broker.into(), title: "제목".into(), date: date.into() }
    }
    fn body(opinion: &str, goal: Option<&str>) -> Value {
        json!({"researchContent": {"opinion": opinion, "goalPrice": goal}})
    }
    fn pick(code: &str, price: f64, target: f64) -> Pick {
        Pick { code: code.into(), name: code.into(), basis: String::new(), price, target, sources: vec![] }
    }

    #[test]
    fn keeps_stocks_covered_by_several_brokers() {
        let v = json!({"itemCode": "090460", "itemName": "비에이치", "researchId": 98915, "title": "제목", "brokerName": "대신증권", "writeDate": "2026-12-24"});
        assert_eq!(parse_report(&v), Some(report(98915, "090460", "대신증권", "2026-12-24")));
        let c = covered(
            vec![
                report(1, "005930", "가", "2026-12-24"),
                report(1, "005930", "가", "2026-12-24"),
                report(2, "005930", "나", "2026-12-23"),
                report(3, "000660", "가", "2026-12-23"),
                report(4, "000660", "가", "2026-12-22"),
            ],
            2,
        );
        assert_eq!(c.keys().collect::<Vec<_>>(), ["005930"]);
        assert_eq!(c["005930"].len(), 2);
    }

    #[test]
    fn counts_latest_opinion_of_each_broker() {
        let r = |id, broker: &str, date: &str, b| (report(id, "005930", broker, date), b);
        let got = buy_votes(vec![
            r(1, "가", "2026-12-01", body("Buy", Some("300"))),
            r(2, "가", "2026-12-20", body("매수", Some("100"))), // 가의 최근 의견
            r(3, "나", "2026-12-10", body("OutPerform", Some("200"))),
            r(4, "나", "2026-12-21", body("없음", None)), // 의견 없는 짧은 글은 건너뜀
            r(5, "다", "2026-12-01", body("Buy", Some("900"))),
            r(6, "다", "2026-12-22", body("Hold", Some("50"))), // 매수에서 내려감
        ]);
        let (sources, target) = got.unwrap();
        assert_eq!(target, 150.0);
        let s: Vec<_> = sources.iter().map(|s| (s.publisher.as_str(), s.target, s.url.as_str())).collect();
        assert_eq!(
            s,
            [
                ("가", Some(100.0), "https://m.stock.naver.com/research/company/2"),
                ("나", Some(200.0), "https://m.stock.naver.com/research/company/3"),
            ]
        );
        assert_eq!(buy_votes(vec![r(1, "가", "2026-12-01", body("없음", None))]), None);
    }

    #[test]
    fn ranks_by_score_then_upside() {
        let got = best(
            vec![
                (2.0, pick("A", 100.0, 120.0)),
                (3.0, pick("B", 100.0, 116.0)),
                (2.0, pick("C", 100.0, 150.0)),
                (4.0, pick("LOW", 100.0, 110.0)),
                (4.0, pick("SPLIT", 100.0, 1000.0)),
            ],
            3,
        );
        assert_eq!(got.iter().map(|p| p.code.as_str()).collect::<Vec<_>>(), ["B", "C", "A"]);
    }

    #[test]
    fn us_needs_buy_consensus() {
        let v = |mean: &str| json!({"consensusInfo": {"recommMean": mean, "priceTargetMean": "1,375.36"}});
        let page = json!({"stocks": [{"symbolCode": "MU", "reutersCode": "MU.O", "stockName": "마이크론",
            "stockEndType": "stock", "marketValueRaw": "1", "closePrice": "760.19"}]});
        let mu = marketcap::pick(&[page], Market::Us, 1).remove(0);
        let (score, p) = us_pick(&mu, &v("4.22")).unwrap();
        assert_eq!((score, p.code.as_str(), p.price, p.target), (4.22, "MU", 760.19, 1375.36));
        assert!(us_pick(&mu, &v("3.99")).is_none() && us_pick(&mu, &v("5.00")).is_none());
        assert_eq!(parse_consensus(&json!({"consensusInfo": null})), None);
    }

    #[test]
    fn few_failures_are_unknown_many_are_an_error() {
        let ok = |c: &str| (c.to_string(), Ok(Some((1.0, pick(c, 100.0, 130.0)))));
        let bad = |c: &str| (c.to_string(), Err(anyhow!("시간 초과")));
        let p = collect(vec![ok("A"), ok("B"), ok("C"), ok("D"), bad("E")], 10).unwrap();
        assert_eq!((p.picks.len(), p.unknown), (4, vec!["E".to_string()]));
        assert!(collect(vec![ok("A"), ok("B"), ok("C"), bad("D")], 10).is_err());
    }
}

//! `toss-ticker per`·`eps` 실행: 네이버에서 EPS를, 토스에서 이름과 현재가를 받아 표를 출력. 옵션과 표는 `tossinvest-tui`의 `valuation`

use std::{collections::HashMap, io::IsTerminal};

use anyhow::Result;
use futures_util::{stream, StreamExt};
use tossinvest_brokers::auth::{load_credentials, TokenCache};
use tossinvest_brokers::public::naver;
use tossinvest_brokers::toss::api_get;
use tossinvest_core::finance::Snapshot;
use tossinvest_core::symbol::normalize_code;
use tossinvest_core::value::num;
use tossinvest_tui::valuation::{render, Line, Opts};

const CONCURRENCY: usize = 8;

/// 토스 종목명·현재가. 자격증명이 없거나 실패하면 빈 표
async fn toss_names_prices(
    http: &reqwest::Client,
    symbols: &[String],
) -> (HashMap<String, String>, HashMap<String, f64>) {
    let (mut names, mut prices) = (HashMap::new(), HashMap::new());
    let Ok((id, secret)) = load_credentials() else {
        return (names, prices);
    };
    let mut auth = TokenCache::new(id, secret);
    let joined = symbols.join(",");
    if let Ok(list) = api_get(http, &mut auth, "/api/v1/stocks", &[("symbols", &joined)]).await {
        for s in list.as_array().into_iter().flatten() {
            if let (Some(sym), Some(name)) = (s["symbol"].as_str(), s["name"].as_str()) {
                names.insert(normalize_code(sym), name.to_string());
            }
        }
    }
    if let Ok(list) = api_get(http, &mut auth, "/api/v1/prices", &[("symbols", &joined)]).await {
        for p in list.as_array().into_iter().flatten() {
            if let (Some(sym), Some(v)) = (p["symbol"].as_str(), num(&p["lastPrice"])) {
                prices.insert(normalize_code(sym), v);
            }
        }
    }
    (names, prices)
}

pub async fn run(o: Opts) -> Result<()> {
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    let http_ref = &http;
    let naver = stream::iter(o.symbols.iter().cloned())
        .map(|c| async move {
            let r = naver::fetch_snapshot(http_ref, &c).await;
            (c, r)
        })
        .buffer_unordered(CONCURRENCY)
        .collect::<HashMap<String, Result<Snapshot>>>();
    let (mut snaps, (names, prices)) = tokio::join!(naver, toss_names_prices(&http, &o.symbols));

    let mut lines = Vec::new();
    for sym in &o.symbols {
        let (snap, err) = match snaps.remove(sym) {
            Some(Ok(s)) => (s, None),
            Some(Err(e)) => (Snapshot::default(), Some(format!("네이버 조회 실패: {e:#}"))),
            None => (Snapshot::default(), Some("네이버 조회 실패".into())),
        };
        let err = err.or_else(|| snap.eps.is_none().then(|| "EPS 없음: ETF 등".into()));
        lines.push(Line {
            code: sym.clone(),
            name: names.get(sym).cloned().unwrap_or_else(|| snap.name.clone()),
            price: prices.get(sym).copied().or(snap.price),
            snap,
            err,
        });
    }
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", render(&lines, o.kind, color));
    Ok(())
}

//! `toss-ticker ma <N...> [종목...]`: 종목별 N일 종가 이동평균을 한 줄씩 출력
//!
//! 토스 일봉과 현재가(GET /api/v1/prices)를 쓴다. 종목을 생략하면 관심종목(toss-ticker watch kr 목록).
//! 옵션·계산·표 출력은 [`toss_ticker::ma`] (kiwoom-ticker ma와 공용).

use std::{io::IsTerminal, time::Duration};

use anyhow::{bail, Result};
use serde_json::Value;
use toss_ticker::ma::{self, render, Cmd, Line, Opts};
use toss_ticker::{api_get, is_kr, normalize_code, TokenCache};

use crate::watch;

/// 일봉을 동시에 받는 종목 수
const FETCH_CONCURRENCY: usize = 8;

pub fn usage() -> String {
    ma::usage(
        "toss-ticker ma",
        "국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.\n        \
         생략하면 관심종목(toss-ticker watch 목록).",
    )
}

pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let symbol = |s: &str| Some(normalize_code(s)).filter(|c| watch::valid_code(c));
    ma::parse_args(args, &Cmd { usage: usage(), symbol })
}

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64())
}

pub async fn run(mut o: Opts, mut auth: TokenCache) -> Result<()> {
    if o.symbols.is_empty() {
        o.symbols = watch::load()?;
        if o.symbols.is_empty() {
            bail!("관심종목이 비어 있습니다. 종목을 적어 주세요\n\n{}", usage());
        }
    }
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let joined = o.symbols.join(",");
    let price_q = [("symbols", joined.as_str())];
    let count = o.periods.iter().copied().max().unwrap_or(1);
    // 이름·현재가·일봉은 서로 기다리지 않게 동시에 받는다 (토큰을 먼저 받아 두면 갈래마다 다시 발급하지 않음)
    let _ = auth.get().await;
    let (mut auth_names, mut auth_prices) = (auth.fork(), auth.fork());
    let (names, price_list, daily) = tokio::join!(
        toss_ticker::fetch_names(&http, &mut auth_names, &o.symbols),
        api_get(&http, &mut auth_prices, "/api/v1/prices", &price_q),
        toss_ticker::candles::fetch_daily_many(&http, &mut auth, &o.symbols, count, FETCH_CONCURRENCY),
    );
    let mut prices = std::collections::HashMap::new();
    if let Ok(list) = price_list {
        for p in list.as_array().into_iter().flatten() {
            if let (Some(sym), Some(v)) = (p["symbol"].as_str(), num(&p["lastPrice"])) {
                prices.insert(normalize_code(sym), v);
            }
        }
    }
    let mut lines = Vec::new();
    for (sym, result) in daily {
        let mut line = Line {
            name: names.get(&sym).cloned().unwrap_or_default(),
            price: prices.get(&sym).copied(),
            krw: is_kr(&sym),
            code: sym,
            mas: vec![None; o.periods.len()],
            err: None,
        };
        match result {
            Ok(cs) => line.fill(&cs.iter().map(|c| c.c).collect::<Vec<_>>(), &o.periods),
            Err(e) => line.err = Some(format!("일봉 조회 실패: {e:#}")),
        }
        lines.push(line);
    }
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", render(&lines, &o.periods, color));
    Ok(())
}

//! `toss-ticker ma <N...> [종목...]`: 종목별 N일 종가 이동평균을 한 줄씩 출력
//!
//! 토스 일봉과 현재가(GET /api/v1/prices)를 쓴다. 종목을 생략하면 관심종목(toss-ticker watch kr 목록).
//! 옵션·계산·표 출력은 [`tossinvest_tui::ma`] (kiwoom-ticker ma와 공용).

use std::io::IsTerminal;

use anyhow::{bail, Result};
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::toss::api_get;
use tossinvest_core::symbol::{is_kr, normalize_code};
use tossinvest_core::value::num;
use tossinvest_tui::ma::{self, render, Cmd, Line, Opts};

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

pub async fn run(mut o: Opts, mut auth: TokenCache) -> Result<()> {
    if o.symbols.is_empty() {
        o.symbols = watch::load()?;
        if o.symbols.is_empty() {
            bail!("관심종목이 비어 있습니다. 종목을 적어 주세요\n\n{}", usage());
        }
    }
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    let joined = o.symbols.join(",");
    let price_q = [("symbols", joined.as_str())];
    let count = o.periods.iter().copied().max().unwrap_or(1);
    // 이름·현재가·일봉은 서로 기다리지 않게 동시에 받는다 (토큰을 먼저 받아 두면 갈래마다 다시 발급하지 않음)
    let _ = auth.get().await;
    let (mut auth_names, mut auth_prices) = (auth.fork(), auth.fork());
    let (names, price_list, daily) = tokio::join!(
        tossinvest_brokers::toss::fetch_names(&http, &mut auth_names, &o.symbols),
        api_get(&http, &mut auth_prices, "/api/v1/prices", &price_q),
        tossinvest_brokers::candles::fetch_daily_many(&http, &mut auth, &o.symbols, count, FETCH_CONCURRENCY),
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

//! `toss-ticker rsi` 실행: 일봉과 현재가를 받아 표를 출력. 옵션과 표는 `tossinvest-tui`의 `rsi`

use std::io::IsTerminal;

use anyhow::Result;
use tossinvest_analytics::tech::Tech;
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::toss::api_get;
use tossinvest_core::symbol::normalize_code;
use tossinvest_core::value::num;
use tossinvest_tui::rsi::{candle_count, render, Line, Opts};

/// 일봉을 동시에 받는 종목 수
const FETCH_CONCURRENCY: usize = 8;

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    let joined = o.symbols.join(",");
    let price_q = [("symbols", joined.as_str())];
    // 이름·현재가·일봉은 서로 기다리지 않게 동시에 받는다 (토큰을 먼저 받아 두면 갈래마다 다시 발급하지 않음)
    let _ = auth.get().await;
    let (mut auth_names, mut auth_prices) = (auth.fork(), auth.fork());
    let (names, price_list, daily) = tokio::join!(
        tossinvest_brokers::toss::fetch_names(&http, &mut auth_names, &o.symbols),
        api_get(&http, &mut auth_prices, "/api/v1/prices", &price_q),
        tossinvest_brokers::candles::fetch_daily_many(
            &http,
            &mut auth,
            &o.symbols,
            candle_count(o.period),
            FETCH_CONCURRENCY
        ),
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
        let mut line =
            Line { name: names.get(&sym).cloned().unwrap_or_default(), code: sym, price: None, tech: None, err: None };
        match result {
            Ok(cs) => {
                let closes: Vec<f64> = cs.iter().map(|c| c.c).collect();
                // 현재가가 없으면(휴장·조회 실패) 최근 종가 그대로
                line.price = prices.get(&line.code).copied().or(closes.last().copied());
                line.tech = Tech::with_period(&closes, o.period);
                if line.rsi().is_none() {
                    line.err = Some(format!("일봉 {}개로는 RSI({}) 계산 불가", closes.len(), o.period));
                }
            }
            Err(e) => line.err = Some(format!("일봉 조회 실패: {e:#}")),
        }
        lines.push(line);
    }
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", render(&lines, o.period, color));
    Ok(())
}

//! `toss-ticker sd [기간] <종목...>`: 최근 N거래일 일간 수익률 표준편차(σ)와 σ 익절 목표를 종목마다 한 줄씩 출력
//!
//! 주문은 내지 않는다 (예전 `toss-order sd <종목>`의 조회 기능). σ로 실제 주문을 내는 것은
//! `toss-order sd <종목> <수량>`·`sdma`이고, σ는 같은 정의([`tossinvest_analytics::sigma`])·같은 일봉(끝난 봉만)으로 계산한다.
//! 옵션·표 출력은 [`tossinvest_tui::sd`] (kiwoom-ticker sd와 공용).

use std::io::IsTerminal;

use anyhow::{bail, Result};
use tossinvest_analytics::strategy::completed;
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::toss::api_get;
use tossinvest_core::symbol::{is_kr, normalize_code};
use tossinvest_core::value::num;
use tossinvest_tui::sd::{render, Cmd, Line, Opts};
use tossinvest_tui::{prob, sd};

use crate::watch;

const FETCH_CONCURRENCY: usize = 8;

pub fn usage() -> String {
    sd::usage(
        "toss-ticker sd",
        "국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.\n            \
         생략하면 관심종목(toss-ticker watch 목록).",
        "toss-order sd <종목> <수량> [-p 가격]  /  toss-order sdma <종목> [수량|all]",
    )
}

pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let symbol = |s: &str| Some(normalize_code(s)).filter(|c| watch::valid_code(c));
    sd::parse_args(args, &Cmd { usage: usage(), symbol })
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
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
    // 이름·현재가·일봉은 서로 기다리지 않게 동시에 받는다 (토큰을 먼저 받아 두면 갈래마다 다시 발급하지 않음)
    let _ = auth.get().await;
    let (mut auth_names, mut auth_prices) = (auth.fork(), auth.fork());
    // 끝난 봉 days+1개가 필요하고, 오늘 봉이 섞여 있으면 하나 빠지므로 하나 더 받는다 (toss-order와 같음)
    let (names, price_list, daily) = tokio::join!(
        tossinvest_brokers::toss::fetch_names(&http, &mut auth_names, &o.symbols),
        api_get(&http, &mut auth_prices, "/api/v1/prices", &price_q),
        tossinvest_brokers::candles::fetch_daily_many(&http, &mut auth, &o.symbols, o.days + 2, FETCH_CONCURRENCY),
    );
    let mut prices = std::collections::HashMap::new();
    if let Ok(list) = price_list {
        for p in list.as_array().into_iter().flatten() {
            if let (Some(sym), Some(v)) = (p["symbol"].as_str(), num(&p["lastPrice"])) {
                if v > 0.0 {
                    prices.insert(normalize_code(sym), v);
                }
            }
        }
    }
    let now = now_secs();
    let mut lines = Vec::new();
    for (sym, result) in daily {
        let fee = o.fee.unwrap_or_else(|| prob::default_fee(is_kr(&sym)));
        let mut line = Line {
            name: names.get(&sym).cloned().unwrap_or_default(),
            price: prices.get(&sym).copied(),
            krw: is_kr(&sym),
            code: sym,
            sigma: None,
            fee,
            err: None,
        };
        match result {
            Ok(cs) => line.fill(&completed(cs, now), o.days),
            Err(e) => line.err = Some(format!("일봉 조회 실패: {e:#}")),
        }
        lines.push(line);
    }
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", render(&lines, o.days, o.k, color));
    Ok(())
}

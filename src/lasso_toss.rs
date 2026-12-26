//! `toss-ticker lasso` 실행: 대상과 후보의 일봉을 받아 표를 출력. 옵션과 표는 `tossinvest-tui`의 `lasso`

use std::io::IsTerminal;

use anyhow::{Context, Result};
use tossinvest_analytics::returns::Stock;
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::candles::fetch_daily_many;
use tossinvest_brokers::public::marketcap;
use tossinvest_core::symbol::is_kr;
use tossinvest_tui::lasso::{market_of, report, Opts};

use crate::covcorl_toss::FETCH_CONCURRENCY;

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    // 대상, 시장 ETF, 직접 적은 후보, 시가총액 상위 순서
    let etf = market_of(&o.target);
    let use_etf = o.symbols.iter().any(|c| c == etf);
    let mut codes = vec![o.target.clone(), etf.to_string()];
    codes.extend(o.symbols);
    if let Some((market, n)) = o.top {
        codes.extend(marketcap::top(&http, market, n).await?);
    }
    let mut seen = std::collections::HashSet::new();
    codes.retain(|c| seen.insert(c.clone()));
    // 휴장일이 다른 국내·해외를 섞으면 공통 거래일이 줄어드므로 여유 있게 받는다
    let mixed = codes.iter().any(|c| is_kr(c) != is_kr(&o.target));
    let count = o.days + 1 + if mixed { o.days / 10 + 10 } else { 0 };
    let _ = auth.get().await;
    let mut auth_names = auth.fork();
    let (names, daily) = tokio::join!(
        tossinvest_brokers::toss::fetch_names(&http, &mut auth_names, &codes),
        fetch_daily_many(&http, &mut auth, &codes, count, FETCH_CONCURRENCY),
    );
    let mut stocks: Vec<Stock> = Vec::new();
    let mut skipped: Vec<(String, String)> = Vec::new();
    for (code, r) in daily {
        match r {
            Ok(cs) => stocks.push((code, cs)),
            Err(e) if code == o.target => return Err(e).with_context(|| format!("{code} 일봉 조회 실패")),
            Err(e) => skipped.push((code, format!("일봉 조회 실패: {e:#}"))),
        }
    }
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", report(&stocks, use_etf, o.days, &names, &skipped, color)?);
    Ok(())
}

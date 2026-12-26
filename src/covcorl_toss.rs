//! `toss-ticker cov`·`corl`·`frontier` 실행: 일봉을 받아 표를 출력. 옵션과 표는 `tossinvest-tui`의 `covcorl`

use std::io::IsTerminal;

use anyhow::Result;
use tossinvest_analytics::returns::{drop_short, Stock};
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::candles::fetch_daily_many;
use tossinvest_brokers::public::marketcap;
use tossinvest_core::symbol::is_kr;
use tossinvest_tui::book_box;
use tossinvest_tui::covcorl::{report, Opts, DEFAULT_DAYS, MIN_DAYS};

/// 일봉을 동시에 받는 종목 수
pub const FETCH_CONCURRENCY: usize = 8;

pub async fn run(mut o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    if let Some((market, n)) = o.top {
        let mut list = marketcap::top(&http, market, n).await?;
        list.extend(o.symbols.into_iter().filter(|s| !list.contains(s)).collect::<Vec<_>>());
        o.symbols = list;
    }
    // 휴장일이 다른 국내·해외를 섞으면 공통 거래일이 줄어드므로 여유 있게 받는다
    let mixed = o.symbols.iter().any(|s| is_kr(s)) && o.symbols.iter().any(|s| !is_kr(s));
    let max = o.days.iter().copied().max().unwrap_or(DEFAULT_DAYS);
    let count = max + 1 + if mixed { max / 10 + 10 } else { 0 };
    // 이름과 일봉은 서로 기다리지 않게 동시에 받는다 (토큰을 먼저 받아 두면 갈래마다 다시 발급하지 않음)
    let _ = auth.get().await;
    let mut auth_names = auth.fork();
    let (names, daily) = tokio::join!(
        tossinvest_brokers::toss::fetch_names(&http, &mut auth_names, &o.symbols),
        fetch_daily_many(&http, &mut auth, &o.symbols, count, FETCH_CONCURRENCY),
    );
    let mut ok: Vec<Stock> = Vec::new();
    let mut skipped: Vec<(String, String)> = Vec::new();
    for (code, r) in daily {
        match r {
            // 상위 목록에 갓 상장한 종목이 끼어도 기간별로 거르므로(report) 여기서는 남긴다
            Ok(cs) if cs.len() > MIN_DAYS || o.top.is_some() => ok.push((code, cs)),
            Ok(cs) => skipped.push((code, format!("일봉이 {}개뿐입니다", cs.len()))),
            Err(e) => skipped.push((code, format!("일봉 조회 실패: {e:#}"))),
        }
    }
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let width = if tty { book_box::term_size().0 } else { usize::MAX };
    let tables = o.days.iter().map(|&n| {
        let (stocks, short) = if o.top.is_some() { drop_short(&ok, n) } else { (ok.clone(), vec![]) };
        report(o.kind, n, &stocks, &names, &[skipped.as_slice(), &short].concat(), width, color)
    });
    let tables: Vec<String> = tables.collect::<Result<_>>()?;
    print!("{}", tables.join("\n"));
    Ok(())
}

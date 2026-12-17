//! `toss-ticker prob`: 토스 일봉으로 [`toss_ticker::prob`] 계산·화면을 돌린다

use std::{io::IsTerminal, time::Duration};

use anyhow::{anyhow, Result};
use toss_ticker::{
    is_kr, normalize_code,
    prob::{self, View},
    TokenCache,
};

pub fn parse_args(args: &[String]) -> Result<prob::Opts> {
    let mut o = prob::parse_args(args, "toss-ticker prob")?;
    let mut syms: Vec<String> = Vec::new();
    for s in o.symbols.drain(..).map(|s| normalize_code(&s)) {
        if !syms.contains(&s) {
            syms.push(s);
        }
    }
    o.symbols = syms;
    Ok(o)
}

// ───────────────────────── 실행 ─────────────────────────

async fn fetch_name(http: &reqwest::Client, auth: &mut TokenCache, symbol: &str) -> Option<String> {
    let list = toss_ticker::api_get(http, auth, "/api/v1/stocks", &[("symbols", symbol)]).await.ok()?;
    list.as_array()?
        .iter()
        .find(|s| s["symbol"].as_str() == Some(symbol))
        .and_then(|s| s["name"].as_str())
        .map(String::from)
}

pub async fn run(o: prob::Opts, mut auth: TokenCache) -> Result<()> {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    for (i, sym) in o.symbols.iter().enumerate() {
        let krw = is_kr(sym);
        let fee = o.fee.unwrap_or(prob::default_fee(krw));
        let name = fetch_name(&http, &mut auth, sym).await;
        let cs = toss_ticker::candles::fetch_daily(&http, &mut auth, sym, o.days)
            .await
            .map_err(|e| anyhow!("{sym} 일봉 조회 실패: {e}"))?;
        let within = if o.hold == 1 { "1거래일".to_string() } else { format!("{}거래일", o.hold) };
        let title = format!(
            "{}{sym} · 지금 사면 {within} 안에 수익 낼 확률",
            name.map(|n| format!("{n} ")).unwrap_or_default()
        );
        if i > 0 {
            println!();
        }
        print!("{}", prob::render(&title, &cs, &o.targets, &o.stops, o.hold, fee, &View { krw, color }));
    }
    Ok(())
}

//! 재무 명령(`cash`·`cpx`·`np`·`rev`·`inc`·`bal`·`fds`) 실행: 야후·네이버에서 받아 종목마다 표를 출력. 토스 자격증명은 필요 없다
//!
//! 옵션과 표는 `tossinvest-tui`의 `finance`, 조회는 `tossinvest-brokers`의 `public`에 있다.

use std::io::IsTerminal;

use anyhow::{bail, Result};
use futures_util::{stream, StreamExt};
use serde_json::Value;
use tossinvest_brokers::public::naver::fetch_info;
use tossinvest_brokers::public::yahoo::{fetch_series, flow_types, parse_items, parse_statement, series_types};
use tossinvest_core::finance::{Info, Statement};
use tossinvest_tui::finance::{balance, capex, cashflow, income, netprofit, overview, revenue};

const CONCURRENCY: usize = 4;

pub async fn cashflow(o: cashflow::Opts) -> Result<()> {
    show(&o.symbols, |code, info, s, color| cashflow::render(code, info, s, o.quarter, color)).await
}

/// 종목마다 현금흐름·손익 자료를 받아 `render` 결과를 출력 (`cpx`·`np`·`rev`도 같이 씀)
async fn show(symbols: &[String], render: impl Fn(&str, &Info, &Statement, bool) -> Result<String>) -> Result<()> {
    show_with(symbols, &flow_types(), parse_statement, render).await
}

/// 종목마다 야후 `types` 항목을 받아 `render` 결과를 입력 순서대로 출력
async fn show_with<T>(
    symbols: &[String],
    types: &str,
    parse: impl Fn(&Value) -> Option<T> + Copy,
    render: impl Fn(&str, &Info, &T, bool) -> Result<String>,
) -> Result<()> {
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    let http = &http;
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let mut results = stream::iter(symbols.iter())
        .map(|c| async move {
            let info = fetch_info(http, c).await;
            let s = fetch_series(http, c, info.kosdaq, types, parse).await;
            (c, info, s)
        })
        .buffered(CONCURRENCY);
    let (mut shown, mut failed) = (0, Vec::new());
    while let Some((code, info, s)) = results.next().await {
        match s.and_then(|s| render(code, &info, &s, color)) {
            Ok(text) => {
                if shown > 0 {
                    println!("\n{}\n", "═".repeat(77));
                }
                shown += 1;
                print!("{text}");
            }
            Err(e) => failed.push(format!("{code}: {e:#}")),
        }
    }
    if shown == 0 {
        bail!("{}", failed.join("\n"));
    }
    for f in failed {
        eprintln!("{f}");
    }
    Ok(())
}

pub async fn capex(symbols: Vec<String>) -> Result<()> {
    show(&symbols, capex::render).await
}

pub async fn netprofit(symbols: Vec<String>) -> Result<()> {
    show(&symbols, netprofit::render).await
}

pub async fn revenue(symbols: Vec<String>) -> Result<()> {
    show(&symbols, revenue::render).await
}

pub async fn income(symbols: Vec<String>) -> Result<()> {
    let types = series_types(&["annual", "quarterly", "trailing"], income::FIELDS.iter().copied());
    show_with(&symbols, &types, |v| parse_items(v, income::REVENUE), income::render).await
}

pub async fn balance(symbols: Vec<String>) -> Result<()> {
    // 대차대조표는 시점 값이라 4분기 합(trailing)이 없다
    let types = series_types(&["annual", "quarterly"], balance::FIELDS.iter().copied());
    show_with(&symbols, &types, |v| parse_items(v, balance::ASSETS), balance::render).await
}

pub async fn overview(symbols: Vec<String>) -> Result<()> {
    let fields = overview::FLOWS.iter().chain(&balance::FIELDS).copied();
    let types = series_types(&["annual", "quarterly", "trailing"], fields);
    show_with(&symbols, &types, |v| parse_items(v, income::REVENUE), overview::render).await
}

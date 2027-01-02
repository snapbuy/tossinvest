//! `toss-ticker prd` 실행: 야후에서 수정 종가를 받아 앞으로의 주가 예측을 출력. 토스 자격증명은 필요 없다
//!
//! 계산은 `tossinvest-analytics`의 `prd`, 옵션과 그리기는 `tossinvest-tui`의 `prd`에 있다.

use std::io::IsTerminal;

use anyhow::{anyhow, bail, Result};
use futures_util::StreamExt;
use tossinvest_analytics::prd::{forecast, CLOSES};
use tossinvest_brokers::public::adjusted::{fetch_live, Live};
use tossinvest_brokers::public::naver::fetch_info;
use tossinvest_brokers::public::yahoo::yahoo_symbols;
use tossinvest_tui::prd::{footer, render, too_short, Opts, Stock, View};

use crate::beta::{calendar_days, CONCURRENCY};
use crate::chart::term_size;

/// 같은 일봉이면 같은 결과가 나오게 고정한 난수 시드
const SEED: u64 = 1;

/// 이름과 일봉. 첫 심볼에서 받지 못하면 다음 심볼로
async fn fetch(http: &reqwest::Client, code: String) -> (String, String, Result<Live>) {
    let info = fetch_info(http, &code).await;
    let name = if info.name.is_empty() { code.clone() } else { info.name };
    let mut got = Err(anyhow!("조회할 심볼이 없음"));
    for (i, s) in yahoo_symbols(&code, info.kosdaq).iter().enumerate() {
        match fetch_live(http, s, calendar_days(CLOSES)).await {
            Ok(live) => {
                got = Ok(live);
                break;
            }
            Err(e) if i == 0 => got = Err(e),
            Err(_) => {}
        }
    }
    (name, code, got)
}

pub async fn run(o: Opts) -> Result<()> {
    let http = &tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let (width, rows) = term_size();
    // 그림 아래의 표와 설명까지 한 화면에 들어오게
    let view = View { width, height: rows.saturating_sub(24).clamp(12, 24), color };
    let stocks: Vec<_> =
        futures_util::stream::iter(o.symbols).map(|c| fetch(http, c)).buffered(CONCURRENCY).collect().await;
    let (mut shown, mut errors) = (Vec::new(), Vec::new());
    for (name, code, live) in stocks {
        let live = match live {
            Ok(live) => live,
            Err(e) => {
                errors.push(format!("{code} 일봉 조회 실패: {e:#}"));
                continue;
            }
        };
        let closes: Vec<f64> = live.candles.iter().map(|c| c.c).collect();
        let date = live.candles.last().map_or("", |c| c.ts.as_str());
        let stock = Stock { name: &name, code: &code, closes: &closes, date, running: live.running };
        shown.push(match forecast(&closes, o.days, SEED) {
            Some(f) => render(&stock, &f, &view),
            None => too_short(&name, &code, closes.len()),
        });
    }
    if shown.is_empty() {
        bail!("{}", errors.join("\n"));
    }
    print!("{}{}", shown.join("\n"), footer(color));
    for e in errors {
        eprintln!("{e}");
    }
    Ok(())
}

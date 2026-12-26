//! `toss-ticker histo` 실행: 일봉을 받아 수익률 분포를 출력. 옵션과 그리기는 `tossinvest-tui`의 `histo`

use std::io::IsTerminal;

use anyhow::{anyhow, Result};
use tossinvest_analytics::histo::daily_returns;
use tossinvest_brokers::auth::TokenCache;
use tossinvest_core::symbol::is_kr;
use tossinvest_tui::histo::{render, Opts, View, DEFAULT_HEIGHT};

use crate::chart;

const FETCH_CONCURRENCY: usize = 8;

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    let tty = std::io::stdout().is_terminal();
    let (cols, rows) = chart::term_size();
    // 제목 3줄 + x축·라벨·최근·범례 4줄 + 통계 6줄 + 프롬프트 1줄을 뺀 높이
    let height = o.height.unwrap_or_else(|| rows.saturating_sub(14).clamp(6, DEFAULT_HEIGHT));
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    // 이름은 한 번에, 일봉은 종목별로, 둘은 서로 기다리지 않게 동시에 받는다
    let _ = auth.get().await;
    let mut auth_names = auth.fork();
    let (names, daily) = tokio::join!(
        tossinvest_brokers::toss::fetch_names(&http, &mut auth_names, &o.symbols),
        tossinvest_brokers::candles::fetch_daily_many(&http, &mut auth, &o.symbols, o.days + 1, FETCH_CONCURRENCY),
    );
    for (i, (sym, result)) in daily.into_iter().enumerate() {
        let view = View { width: cols, krw: is_kr(&sym), height, color, normal: o.normal };
        let name = names.get(&sym);
        let cs = result.map_err(|e| anyhow!("{sym} 일봉 조회 실패: {e}"))?;
        let rs = daily_returns(&cs);
        let title = format!(
            "{}{sym} · 최근 {}거래일 전일 대비 종가 수익률 분포",
            name.map(|n| format!("{n} ")).unwrap_or_default(),
            rs.len(),
        );
        if i > 0 {
            println!();
        }
        print!("{}", render(&title, &rs, o.bin, &view));
    }
    Ok(())
}

//! 키움 실시간 업종지수(0J) 확인: 코스피(001)·코스닥(101)·코스피200(201)
//!
//!   KIWOOM_APP_KEY=... KIWOOM_SECRET_KEY=... cargo run --example kiwoom_index
//!   (모의투자: KIWOOM_MOCK=1)

use toss_ticker::kiwoom::{Config, Event, Realtime, TokenManager};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cfg = Config::from_env()?;
    let tokens = TokenManager::new(cfg.clone());
    let (rt, mut rx) = Realtime::spawn(tokens.clone(), cfg.ws_url());
    rt.register("1", &["001", "101", "201"], &["0J"]);

    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(Event::Connected) => eprintln!("[연결됨]"),
                Some(Event::Disconnected(r)) => eprintln!("[끊김, 다시 접속] {r}"),
                Some(Event::Notice(n)) => eprintln!("[알림] {n}"),
                Some(Event::Real(r)) => {
                    let g = |k: &str| r.values.get(k).map(String::as_str).unwrap_or("-");
                    println!("{} {} {} 현재 {} 대비 {} 등락률 {}%", g("20"), r.kind, r.item, g("10"), g("11"), g("12"));
                }
                None => break,
            },
            _ = tokio::signal::ctrl_c() => {
                rt.shutdown();
                if let Err(e) = tokens.revoke().await {
                    eprintln!("토큰 폐기 실패: {e:#}");
                }
                break;
            }
        }
    }
    Ok(())
}

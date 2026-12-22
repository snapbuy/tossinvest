//! `toss-ticker sml`: 토스 일봉·웹소켓 체결로 증권시장선을 그린다 (계산·그래프는 [`toss_ticker::sml`])

use std::{
    collections::HashMap,
    io::IsTerminal,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Result};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::interval;
use toss_ticker::candles::{fetch_daily_cached, Candle};
use toss_ticker::kiwoom;
use toss_ticker::live::{Background, Event, Live};
use toss_ticker::sml::{
    self, apply_key, collect_results, draw, pick_symbols, screen, specs, Group, Notes, Opts, Spec, TtyKeys, Window,
    FRAME_MS,
};
use toss_ticker::{api_get, fetch_all, is_kr, normalize_code, trade_declaration, TokenCache, MAX_SUBS_PER_CONN};

use crate::{chart::term_size, quotes, watch};

const FETCH_CONCURRENCY: usize = 8;

const NOTES: Notes = Notes {
    us_note: "         us는 맨 아래에 토스 원/달러 환율 상자(매매기준율·매수 환율, 1분마다 갱신)도 붙입니다
",
    source: "    토스 Open API에 지수 시세가 없어 지수 추종 ETF를 시장으로 씁니다.

  시세 상자: 토스 Open API에 지수·선물 시세가 없어 네이버 금융 공개 시세를 10초마다 받습니다.
            선물은 거래소 규정상 지연 시세(코스피200 보통 20분, CME 나스닥100 10분)이며
            체결 시각(한국 시각)을 함께 표시합니다.",
};

pub fn usage() -> String {
    sml::usage("toss-ticker sml", &NOTES)
}

/// `sml` 뒤의 인자 해석. 도움말이면 출력하고 끝낸다
pub fn parse_args(args: &[String]) -> Result<Opts> {
    let cmd = sml::Cmd { usage: usage(), symbol: |s| Some(normalize_code(s)) };
    match sml::parse_args(args, &cmd)? {
        Some(o) => Ok(o),
        None => {
            println!("{}", cmd.usage);
            std::process::exit(0);
        }
    }
}

/// 토스 원/달러 환율 (시세 상자용)
async fn fetch_fx(http: &reqwest::Client, auth: &mut TokenCache) -> Result<quotes::Fx> {
    let v = api_get(http, auth, quotes::FX_PATH, quotes::FX_QUERY).await?;
    quotes::parse_fx(&v).ok_or_else(|| anyhow!("토스 환율 응답 형식이 바뀜"))
}

async fn load_group(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    spec: &Spec,
    w: Window,
    prev: Option<&Group>,
) -> Result<(Group, Vec<String>)> {
    let mcode = &spec.mcode;
    let count = w.fetch_count();
    let token = auth.get().await?;
    let market = match fetch_daily_cached(http, &token, mcode, count).await {
        Err(e) if toss_ticker::is_unauthorized(&e) => {
            auth.invalidate();
            let token = auth.get().await?;
            fetch_daily_cached(http, &token, mcode, count).await?
        }
        r => r?,
    };
    let mut g = Group::new(spec, market, w)?;
    let results = fetch_all(auth, spec.stocks.clone(), FETCH_CONCURRENCY, |code, token| async move {
        fetch_daily_cached(http, &token, &code, count).await
    })
    .await;
    let stale = collect_results(&mut g, results, prev);
    Ok((g, stale))
}

pub async fn load_all(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    specs: &[Spec],
    w: Window,
    progress: bool,
) -> Result<Vec<Group>> {
    // 시장(국내·해외)과 시장 대용 ETF를 따로 차례로 받지 않고, 모든 종목을 한 번에 동시에 받는다
    let mut codes: Vec<String> = Vec::new();
    for spec in specs {
        for c in std::iter::once(&spec.mcode).chain(&spec.stocks) {
            if !codes.contains(c) {
                codes.push(c.clone());
            }
        }
    }
    if progress {
        eprint!("일봉 받는 중… ({}종목)\x1b[K\r", codes.len());
    }
    let count = w.fetch_count();
    let results = fetch_all(auth, codes, FETCH_CONCURRENCY, |code, token| async move {
        fetch_daily_cached(http, &token, &code, count).await
    })
    .await;
    if progress {
        eprint!("\x1b[K");
    }
    let by: HashMap<String, std::result::Result<Vec<Candle>, String>> =
        results.into_iter().map(|(c, r)| (c, r.map_err(|e| format!("{e:#}")))).collect();
    let get = |c: &str| by.get(c).cloned().unwrap_or_else(|| Err("결과 없음".into()));
    let mut groups = Vec::new();
    for spec in specs {
        let market = get(&spec.mcode).map_err(|e| anyhow!("시장 대용 {} 일봉 조회 실패: {e}", spec.mcode))?;
        let mut g = Group::new(spec, market, w)?;
        let rs = spec.stocks.iter().map(|c| (c.clone(), get(c).map_err(|e| anyhow!(e)))).collect();
        collect_results(&mut g, rs, None);
        groups.push(g);
    }
    Ok(groups)
}

/// 주기적 재동기화. 시장 하나가 통째로 실패하면 그 시장은 이전 화면을 그대로 두고, 종목 하나가 실패하면
/// 그 종목만 이전 일봉을 쓴다. (새 그룹들, 상태줄에 보일 문구 — 문제가 없으면 빈 문자열)
async fn resync_groups(
    http: &reqwest::Client,
    auth: &mut TokenCache,
    specs: &[Spec],
    w: Window,
    prev: &[Group],
) -> (Vec<Group>, String) {
    let mut groups = Vec::new();
    let mut notes = Vec::new();
    for (i, spec) in specs.iter().enumerate() {
        let old = prev.get(i);
        match load_group(http, auth, spec, w, old).await {
            Ok((g, stale)) => {
                if !stale.is_empty() {
                    notes.push(format!("{} 조회 실패로 이전 일봉 유지", stale.join(", ")));
                }
                groups.push(g);
            }
            Err(e) => {
                notes.push(format!("{} 일봉 재동기화 실패: {e:#} — 이전 화면 유지", spec.label));
                if let Some(g) = old {
                    groups.push(g.clone());
                }
            }
        }
    }
    (groups, notes.join(" · "))
}

/// 키움 실시간 업종지수 작업이 보내는 일
enum KwEv {
    /// 연결 상태 문구 (헤더에 표시). `off`면 지수 상자를 네이버로 되돌림
    Status {
        text: String,
        off: bool,
    },
    Real(kiwoom::RealData),
}

/// 키움 키가 있으면 업종지수(`0J`) 실시간을 백그라운드에서 받는다. 키가 없거나
/// `TOSS_KIWOOM_INDEX=off`면 None (네이버만).
///
/// 키움은 앱키당 웹소켓 하나라, 같은 키로 두 번 접속하면 먼저 붙은 쪽이 끊긴다. 그래서
///   - kiwoom-ticker가 실행 중이면([`kiwoom::ticker_running`]) 접속하지 않고 네이버를 쓴다.
///   - 지수를 키움으로 받는 sml 창은 하나만 ([`kiwoom::try_index_lock`]). 나머지 창은 네이버.
///   - 접속해 있는 동안 kiwoom-ticker가 뜨면 서버가 이쪽을 닫는다(Replaced). 다시 붙지 않고 네이버로
///     돌아갔다가, kiwoom-ticker가 끝나면 [`KIWOOM_RETRY`]마다 확인해서 다시 붙는다.
fn spawn_kiwoom_index(codes: Vec<&'static str>) -> Option<mpsc::UnboundedReceiver<KwEv>> {
    if codes.is_empty() || std::env::var("TOSS_KIWOOM_INDEX").is_ok_and(|v| matches!(v.trim(), "off" | "0" | "false")) {
        return None;
    }
    let cfg = kiwoom::Config::from_env().ok()?;
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let status = |text: &str, off: bool| KwEv::Status { text: text.to_string(), off };
        let mut tokens: Option<kiwoom::TokenManager> = None;
        let mut _index_lock: Option<std::fs::File> = None;
        let mut first = true;
        loop {
            if !first {
                tokio::time::sleep(KIWOOM_RETRY).await;
                if tx.is_closed() {
                    return;
                }
            }
            first = false;
            if _index_lock.is_none() {
                _index_lock = kiwoom::try_index_lock();
                if _index_lock.is_none() {
                    let _ = tx.send(status("키움 지수는 다른 sml 창이 받는 중 · 이 창은 네이버", true));
                    continue;
                }
            }
            if kiwoom::ticker_running() {
                let _ =
                    tx.send(status("kiwoom-ticker 실행 중이라 키움 지수 쉼 (같은 키 연결 하나) · 네이버 사용", true));
                continue;
            }
            if tokens.is_none() {
                match kiwoom::TokenManager::start(cfg.clone()).await {
                    Ok(t) => tokens = Some(t),
                    Err(e) => {
                        let _ = tx.send(status(&format!("키움 지수 꺼짐 ({e:#}) · 네이버 사용"), true));
                        return;
                    }
                }
            }
            let t = tokens.clone().expect("위에서 받음");
            let (rt, mut ev) = kiwoom::Realtime::spawn(t.clone(), t.config().ws_url());
            rt.register("9", &codes, &[quotes::KIWOOM_INDEX_TYPE]);
            while let Some(e) = ev.recv().await {
                let msg = match e {
                    kiwoom::Event::Connected => status("키움 지수 실시간", false),
                    kiwoom::Event::Disconnected(r) => {
                        status(&format!("키움 지수 끊김, 다시 접속 중 ({r}) · 네이버 사용"), true)
                    }
                    kiwoom::Event::Notice(n) => status(&format!("키움 지수: {n}"), false),
                    kiwoom::Event::Replaced(_) => {
                        let _ =
                            tx.send(status("다른 프로그램이 같은 키움 키로 접속해 키움 지수 쉼 · 네이버 사용", true));
                        break;
                    }
                    kiwoom::Event::Real(r) => KwEv::Real(r),
                };
                if tx.send(msg).is_err() {
                    rt.shutdown();
                    return;
                }
            }
            rt.shutdown();
        }
    });
    Some(rx)
}

/// 키움 지수를 쉬는 동안(kiwoom-ticker 실행 중 등) 다시 확인하는 간격
const KIWOOM_RETRY: Duration = Duration::from_secs(60);

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let symbols = pick_symbols(&o, |m| watch::load_market(m).unwrap_or_default())?;
    let http = reqwest::Client::builder().timeout(Duration::from_secs(15)).build()?;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let once = o.once || !tty;

    let specs = specs(&o, &symbols);

    let mut all: Vec<String> = symbols.clone();
    all.extend(specs.iter().map(|g| g.mcode.clone()));
    let names = toss_ticker::fetch_names(&http, &mut auth, &all).await;

    // sml kr|us: 표 옆 지수·선물 시세 상자 (네이버 공개 시세, 토스 API에는 지수·선물이 없음)
    let mut board = o.list.map(|m| {
        let board = match m {
            watch::Market::Kr => quotes::Board::new(quotes::KR),
            watch::Market::Us => quotes::Board::new(quotes::US).with_fx(), // 환율 상자는 해외만
        };
        (m, board)
    });
    let quote_http = if board.is_some() { Some(quotes::client()?) } else { None };
    let mut fx_at = Instant::now();
    if let (Some(h), Some((_, b))) = (&quote_http, board.as_mut()) {
        b.refresh(h).await;
        if b.fx.is_some() {
            b.set_fx(fetch_fx(&http, &mut auth).await);
        }
    }

    let mut groups = load_all(&http, &mut auth, &specs, o.window(), tty).await?;
    if once {
        print!("{}", screen(&groups, &names, &o, color, board.as_ref().map(|(m, b)| (*m, b)), term_size(), 1, None));
        return Ok(());
    }
    // 국내 지수는 키움 키가 있으면 키움 실시간 업종지수로 (선물·미국 지수는 키움에 없음)
    let mut kw_rx = board.as_ref().and_then(|(_, b)| spawn_kiwoom_index(b.kiwoom_codes()));
    let mut kw_status = String::new();
    let mut quote_tick = interval(Duration::from_secs(quotes::POLL_SECS));
    quote_tick.tick().await; // 방금 받았으므로 첫 tick 소비

    // ── 실시간: 베타는 일봉으로 두고, 오늘 체결가로 마지막 종가를 고쳐 실현수익률·시장수익률·알파를 다시 그림 ──
    // 장이 닫혀 있으면 체결이 오지 않으므로 마지막 종가 그대로. 주기적으로 일봉 전체를 다시 받아 새 날 봉을 붙임.
    let mut live: Vec<String> = Vec::new();
    for g in &groups {
        for c in g.codes() {
            if !live.contains(c) {
                live.push(c.clone());
            }
        }
    }
    live.truncate(MAX_SUBS_PER_CONN);
    let (dim, rst) = if color { ("\x1b[2m", "\x1b[0m") } else { ("", "") };
    let mut rest_status = String::new();
    let mut last_trade: Option<String> = None;
    let mut rest = Background::new(auth);
    let mut live = Live::new(trade_declaration("sml-1", &live))
        .waiting_text("실시간 연결됨 · 체결 대기 중 (장이 닫혀 있으면 마지막 종가 기준)");
    let mut dirty = true;
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut resync = interval(Duration::from_secs(o.every));
    resync.tick().await; // 방금 받았으므로 첫 tick 소비

    // 터미널 크기는 stty를 띄워 읽으므로 매 프레임이 아니라 1초마다 확인. 바뀌면 지우고 다시 그림
    let mut size = term_size();
    let mut size_checked = Instant::now();
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    // 종목 기호 키로 강조할 종목 고르기 (_keys가 사라질 때 터미널 설정 복구)
    let (_keys, mut key_rx) = match TtyKeys::start() {
        Some((k, rx)) => (Some(k), Some(rx)),
        None => (None, None),
    };
    let mut sel: Option<usize> = None;

    loop {
        // REST 재동기화가 토큰 캐시를 빌려 간 동안에는 재연결을 미룬다 (조회가 끝나면 곧바로)
        if let Some(auth) = rest.state() {
            if live.ensure(auth).await.is_some() {
                dirty = true;
            }
        }

        tokio::select! {
            _ = frame.tick() => {
                if size_checked.elapsed() >= Duration::from_secs(1) {
                    let new = term_size();
                    if new != size {
                        size = new;
                        print!("\x1b[2J");
                        dirty = true;
                    }
                    size_checked = Instant::now();
                }
                if dirty {
                    let status = live.status();
                    let live_s = match &last_trade {
                        Some(t) if status == "실시간" => format!("● 실시간 · 마지막 체결 {}", t.get(11..19).unwrap_or(t)),
                        Some(t) => format!("○ {status} · 마지막 체결 {}", t.get(11..19).unwrap_or(t)),
                        None => format!("○ {status}"),
                    };
                    let mut scr = format!(
                        "{dim}{live_s} · 일봉 재동기화 {}초 · β는 일봉 기준, 오늘 체결가로 수익률·알파 갱신 · 기호 키로 종목 강조(Esc 해제) · Ctrl+C 종료{rst}\n",
                        o.every
                    );
                    if !rest_status.is_empty() {
                        scr += &format!("{dim}{rest_status}{rst}\n");
                    }
                    if !kw_status.is_empty() {
                        scr += &format!("{dim}{kw_status}{rst}\n");
                    }
                    let top = scr.lines().count();
                    scr += &screen(&groups, &names, &o, color, board.as_ref().map(|(m, b)| (*m, b)), size, top, sel);
                    draw(&scr, size);
                    dirty = false;
                }
            }
            Some(k) = async { key_rx.as_mut()?.recv().await }, if key_rx.is_some() => {
                sel = apply_key(sel, k);
                dirty = true;
            }
            _ = resync.tick() => {
                // 일봉 전체를 다시 받는 데 몇 초 걸리므로 별도 태스크에서 (그동안 체결 반영·화면 갱신은 계속)
                let (http, specs, w, prev) = (http.clone(), specs.clone(), o.window(), groups.clone());
                rest.start(move |mut auth| async move {
                    let r = resync_groups(&http, &mut auth, &specs, w, &prev).await;
                    (auth, r)
                });
            }
            (fresh, note) = rest.done() => {
                groups = fresh;
                rest_status = note;
                dirty = true;
            }
            e = async { kw_rx.as_mut()?.recv().await }, if kw_rx.is_some() => {
                match e {
                    Some(KwEv::Real(r)) => {
                        if let Some((_, b)) = board.as_mut() {
                            dirty |= b.apply_kiwoom(&r.kind, &r.item, &r.values);
                        }
                    }
                    Some(KwEv::Status { text, off }) => {
                        if off {
                            if let Some((_, b)) = board.as_mut() {
                                b.kiwoom_off();
                            }
                        }
                        kw_status = text;
                        dirty = true;
                    }
                    None => kw_rx = None, // 작업 끝남 (멈춤 등)
                }
            }
            _ = quote_tick.tick(), if quote_http.is_some() => {
                if let (Some(h), Some((_, b))) = (&quote_http, board.as_mut()) {
                    dirty |= b.refresh(h).await;
                    if b.fx.is_some() && fx_at.elapsed() >= Duration::from_secs(quotes::FX_POLL_SECS) {
                        // 재동기화가 토큰 캐시를 빌려 갔으면 다음 차례에
                        if let Some(auth) = rest.state() {
                            fx_at = Instant::now();
                            dirty |= b.set_fx(fetch_fx(&http, auth).await);
                        }
                    }
                }
            }
            ev = live.next() => {
                match ev {
                    Event::Message { topic, data } => {
                        if let Some((code, price, ts)) = parse_trade(&topic, &data) {
                            let mut hit = false;
                            for g in groups.iter_mut() {
                                hit |= g.apply(&code, price, &ts, is_kr(&code));
                            }
                            if hit {
                                last_trade = Some(ts);
                            }
                        }
                    }
                    Event::Rejected(rej) => {
                        rest_status = format!("일부 실시간 구독 거부: {} — 해당 종목은 재동기화 때만 갱신", Value::Array(rej));
                    }
                    Event::Idle => continue,
                    _ => {}
                }
                dirty = true;
            }
        }
    }
}

/// "trade:kr:005930" 체결 → (종목, 가격, 체결 시각)
pub fn parse_trade(topic: &str, data: &Value) -> Option<(String, f64, String)> {
    let mut parts = topic.splitn(3, ':');
    if parts.next()? != "trade" {
        return None;
    }
    let code = normalize_code(parts.nth(1)?);
    let price = data["price"].as_str().and_then(|s| s.parse().ok()).or_else(|| data["price"].as_f64())?;
    let ts = data["timestamp"].as_str()?.to_string();
    Some((code, price, ts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trade_messages() {
        let d = serde_json::json!({"price": "71200", "timestamp": "2026-12-11T10:00:00+09:00"});
        assert_eq!(
            parse_trade("trade:kr:005930", &d),
            Some(("005930".into(), 71200.0, "2026-12-11T10:00:00+09:00".into()))
        );
        assert_eq!(parse_trade("orderbook:kr:005930", &d), None);
        assert_eq!(parse_trade("trade:us:aapl", &d).map(|t| t.0), Some("AAPL".into()));
    }
}

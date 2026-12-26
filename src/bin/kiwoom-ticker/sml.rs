//! `kiwoom-ticker sml`: 키움 일봉·실시간 체결로 증권시장선을 그린다
//!
//! 옵션·계산·그래프는 [`tossinvest_tui::sml`] (toss-ticker sml과 공용). 일봉은 `ka10081`·`usa06012`,
//! 오늘 체결은 웹소켓 `0B`(국내)·`FE`(미국), `sml kr`의 지수 상자는 `0J`로 받는다.
//! 키움은 앱키당 웹소켓이 하나라 호가 창과 규칙이 같다: 나중에 뜬 쪽이 붙고, 밀려난 쪽은 Enter로 다시 붙는다.

use std::collections::{BTreeMap, HashMap};
use std::io::IsTerminal;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use tokio::sync::mpsc;
use tokio::time::interval;
use tossinvest_brokers::candles::Candle;
use tossinvest_brokers::kiwoom::{
    hold_ticker_lock, is_kr_code, split_us, ticker_running, try_index_lock, us_item, Config, Event, RealData, Realtime,
    TokenManager,
};
use tossinvest_brokers::kiwoom_rest::{daily, quote, short_err, Quote};
use tossinvest_brokers::public::quotes;
use tossinvest_core::date::{market_offset, ymd};
use tossinvest_core::file::{atomic_write, Kind};
use tossinvest_core::quotes::Board;
use tossinvest_core::symbol::is_kr;
use tossinvest_core::watchlist::{load_market, Market};
use tossinvest_tui::book_box::{now_hms, term_size, DIM, RST};
use tossinvest_tui::sml::{
    self, apply_key, collect_results, draw, pick_symbols, screen, specs, Group, Key, Notes, Opts, Spec, TtyKeys,
    Window, FRAME_MS,
};

const NOTES: Notes = Notes {
    us_note: "",
    source:
        "    지수 추종 ETF를 시장으로 씁니다. 일봉과 실시간 체결은 키움에서 받습니다 (KIWOOM_APP_KEY·KIWOOM_SECRET_KEY).
    키움은 초당 조회 수가 적어 종목을 하나씩 차례로 받습니다 (30종목이면 처음에 30초 안팎).
    관심종목 목록은 toss-ticker watch와 같은 파일을 씁니다. 미국 종목은 NY:IBM처럼 거래소를 정할 수도 있습니다.
    키움은 같은 키로 실시간 연결을 하나만 둡니다. 다른 창에 밀려나면 Enter로 다시 접속합니다.

  시세 상자: sml kr의 코스피·코스피200·코스닥 지수는 키움 실시간, 선물과 미국 지수는 네이버·야후 공개 시세입니다.
            선물은 거래소 규정상 지연 시세이며 체결 시각(한국 시각)을 함께 표시합니다.",
};

pub fn is_cmd(cmd: &str) -> bool {
    cmd == "sml"
}

pub fn usage() -> String {
    sml::usage("kiwoom-ticker sml", &NOTES)
}

/// 국내는 숫자 6자리(시장별 종가가 섞이지 않게 _NX·_AL은 받지 않음), 미국은 티커 (ND:/NY:/NA: 가능)
fn symbol(s: &str) -> Option<String> {
    let c = s.trim().to_uppercase();
    (is_kr(&c) || (!is_kr_code(&c) && split_us(&c).is_some())).then_some(c)
}

/// `sml` 뒤의 인자. 도움말이면 Ok(None)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    sml::parse_args(args, &sml::Cmd { usage: usage(), symbol })
}

// ───────────────────────── 종목 정보 ─────────────────────────

/// 종목코드 → (이름, 미국 거래소. 국내면 ""). 잘 바뀌지 않으므로 디스크에 두고 다음 실행부터는 묻지 않는다
#[derive(Clone, Debug, Default, PartialEq)]
struct Infos(BTreeMap<String, (String, String)>);

impl Infos {
    fn path() -> Option<std::path::PathBuf> {
        Some(std::path::Path::new(&std::env::var_os("HOME")?).join(".cache/tossinvest/kiwoom-symbols.json"))
    }

    fn load() -> Self {
        let text = Self::path().and_then(|p| std::fs::read(p).ok());
        Self(text.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default())
    }

    /// 저장에 실패해도 다음에 다시 물으면 되므로 무시한다
    fn save(&self) {
        let (Some(path), Ok(body)) = (Self::path(), serde_json::to_vec(&self.0)) else { return };
        let _ = path.parent().map(std::fs::create_dir_all);
        let _ = atomic_write(&path, body, Kind::Cache);
    }

    fn quote(&self, code: &str) -> Option<Quote> {
        let (name, exch) = self.0.get(code)?;
        let us = if exch.is_empty() { None } else { Some((exch.clone(), split_us(code)?.1.to_string())) };
        Some(Quote { name: name.clone(), last: None, upper: None, us })
    }

    fn put(&mut self, code: &str, q: &Quote) {
        let exch = q.us.as_ref().map(|(x, _)| x.clone()).unwrap_or_default();
        self.0.insert(code.to_string(), (q.name.clone(), exch));
    }

    fn names(&self) -> HashMap<String, String> {
        self.0.iter().map(|(c, (n, _))| (c.clone(), n.clone())).collect()
    }
}

/// 종목 하나의 일봉. 저장해 둔 거래소로 받지 못하면(이전 상장 등) 거래소를 다시 찾는다
async fn candles(t: &TokenManager, infos: &mut Infos, code: &str, count: usize) -> Result<Vec<Candle>> {
    if let Some(q) = infos.quote(code) {
        match daily(t, code, &q, count).await {
            Ok(cs) if !cs.is_empty() => return Ok(cs),
            Err(e) if q.us.is_none() => return Err(e),
            _ => {}
        }
    }
    let q = quote(t, code).await?;
    infos.put(code, &q);
    daily(t, code, &q, count).await
}

/// 시장마다 일봉을 차례로 받는다. 실패한 종목·시장은 이전 화면(`prev`)이 있으면 그것을 쓴다.
/// (그룹들, 상태줄에 보일 문구)
async fn load(
    t: &TokenManager,
    infos: &mut Infos,
    specs: &[Spec],
    w: Window,
    prev: &[Group],
    progress: bool,
) -> Result<(Vec<Group>, String)> {
    let total: usize = specs.iter().map(|s| s.stocks.len() + 1).sum();
    let mut done = 0;
    let mut step = |code: &str| {
        done += 1;
        if progress {
            eprint!("키움 일봉 받는 중… {done}/{total} {code}\x1b[K\r");
        }
    };
    let short = |e: anyhow::Error| anyhow!(short_err(&format!("{e:#}")));
    let (mut groups, mut notes) = (Vec::new(), Vec::new());
    for spec in specs {
        let old = prev.iter().find(|g| g.mcode == spec.mcode);
        step(&spec.mcode);
        let market = candles(t, infos, &spec.mcode, w.fetch_count()).await.map_err(short);
        let mut g = match market.and_then(|m| Group::new(spec, m, w)) {
            Ok(g) => g,
            Err(e) => match old {
                Some(g) => {
                    notes.push(format!("{} 일봉 재동기화 실패: {e:#} — 이전 화면 유지", spec.label));
                    groups.push(g.clone());
                    continue;
                }
                None => return Err(e.context(format!("시장 대용 {} 일봉 조회 실패", spec.mcode))),
            },
        };
        let mut results = Vec::new();
        for code in &spec.stocks {
            step(code);
            // 시장 대용 종목 자체는 그리지 않으므로(β=1) 다시 받지 않는다
            let r = if *code == spec.mcode { Ok(Vec::new()) } else { candles(t, infos, code, w.fetch_count()).await };
            results.push((code.clone(), r.map_err(short)));
        }
        let stale = collect_results(&mut g, results, old);
        if !stale.is_empty() {
            notes.push(format!("{} 조회 실패로 이전 일봉 유지", stale.join(", ")));
        }
        groups.push(g);
    }
    if progress {
        eprint!("\x1b[K");
    }
    Ok((groups, notes.join(" · ")))
}

// ───────────────────────── 실시간 ─────────────────────────

/// 실시간 데이터의 미국 종목 이름 → 티커. 거래소가 붙어 올 수 있어(`ND:NVDA`, `NDNVDA`) 떼고도 맞춰 본다
fn us_code<'a>(codes: &'a [String], item: &str) -> Option<&'a String> {
    let item = item.trim();
    let find = |s: &str| codes.iter().find(|c| split_us(c).is_some_and(|(_, sym)| sym == s));
    let bare = ["ND", "NY", "NA"].iter().find_map(|x| item.strip_prefix(x)).map(|s| s.trim_start_matches([':', '_']));
    find(item).or_else(|| find(bare?))
}

/// 체결 한 건 → (종목, 가격). 체결이 아니거나 화면에 없는 종목이면 None
fn trade(codes: &[String], r: &RealData) -> Option<(String, f64)> {
    let code = match r.kind.as_str() {
        "0B" => codes.iter().find(|c| *c == r.item.trim())?,
        "FE" => us_code(codes, &r.item)?,
        _ => return None,
    };
    let price = r.values.get("10").and_then(|s| tossinvest_brokers::kiwoom::num(s))?.abs();
    (price > 0.0).then(|| (code.clone(), price))
}

/// 체결에 붙일 날짜 (키움 일봉과 같은 거래소 현지 날짜). 주말이면 None: 미국 주간거래가 일요일 봉을 만들지 않게
fn trade_day(kr: bool, now: i64) -> Option<String> {
    let local = now + market_offset(kr, now);
    let dow = (local.div_euclid(86_400) + 4).rem_euclid(7);
    (dow != 0 && dow != 6).then(|| ymd(local))
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// 웹소켓 연결 하나 (국내·미국 주소가 다름)
struct Conn {
    label: &'static str,
    rt: Realtime,
    status: String,
    /// 같은 키로 다른 프로그램이 접속해 멈춤
    paused: bool,
}

pub async fn run(o: Opts) -> Result<()> {
    let symbols = pick_symbols(&o, |m| load_market(m).unwrap_or_default())?;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let once = o.once || !tty;
    let tokens = TokenManager::start(Config::from_env()?).await?;
    // 같은 키를 쓰는 다른 창이 있으면 토큰을 같이 쓰고 있을 수 있어 끝날 때 폐기하지 않는다
    let shared = ticker_running() || try_index_lock().is_none();
    let result = tokio::select! {
        r = show(&o, &symbols, &tokens, tty, color, once) => r,
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    if !once {
        println!("\x1b[?25h");
    }
    if !shared {
        let _ = tokens.revoke().await;
    }
    result
}

async fn show(o: &Opts, symbols: &[String], tokens: &TokenManager, tty: bool, color: bool, once: bool) -> Result<()> {
    let specs = specs(o, symbols);
    let mut infos = Infos::load();
    let saved = infos.clone();
    let loaded = load(tokens, &mut infos, &specs, o.window(), &[], tty).await;
    if infos != saved {
        infos.save();
    }
    let (mut groups, mut rest_status) = loaded?;
    let mut names = infos.names();

    // sml kr|us: 표 옆 지수·선물 시세 상자
    let mut board = o.list.map(|m| {
        let items = match m {
            Market::Kr => quotes::KR,
            Market::Us => quotes::US,
        };
        (m, Board::new(items))
    });
    let quote_http = quotes::client()?;
    if let Some((_, b)) = board.as_mut() {
        quotes::refresh(b, &quote_http).await;
    }
    if once {
        print!("{}", screen(&groups, &names, o, color, board.as_ref().map(|(m, b)| (*m, b)), term_size(), 1, None));
        return Ok(());
    }

    // ── 실시간: β는 일봉으로 두고, 오늘 체결가로 마지막 종가를 고쳐 다시 그림 ──
    hold_ticker_lock();
    let mut codes: Vec<String> = groups.iter().flat_map(|g| g.codes().cloned()).collect();
    codes.sort();
    codes.dedup();
    let kr: Vec<&String> = codes.iter().filter(|c| is_kr(c)).collect();
    let us: Vec<String> = codes
        .iter()
        .filter(|c| !is_kr(c))
        .filter_map(|c| infos.quote(c)?.us)
        .map(|(x, sym)| us_item(&x, &sym))
        .collect();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<(usize, Event)>();
    let mut conns: Vec<Conn> = Vec::new();
    let mut connect = |label: &'static str, url: &str| -> Realtime {
        let (rt, mut rx) = Realtime::spawn(tokens.clone(), url);
        let (i, tx) = (conns.len(), ev_tx.clone());
        tokio::spawn(async move {
            while let Some(e) = rx.recv().await {
                if tx.send((i, e)).is_err() {
                    break;
                }
            }
        });
        conns.push(Conn { label, rt: rt.clone(), status: "접속 중".into(), paused: false });
        rt
    };
    if !kr.is_empty() {
        let rt = connect("국내", tokens.config().ws_url());
        rt.register("1", &kr, &["0B"]);
        if let Some((_, b)) = board.as_ref().filter(|(_, b)| !b.kiwoom_codes().is_empty()) {
            rt.register("9", &b.kiwoom_codes(), &[quotes::KIWOOM_INDEX_TYPE]);
        }
    }
    if !us.is_empty() {
        connect("미국", tokens.config().us_ws_url()).register("1", &us, &["FE"]);
    }

    let (dim, rst) = if color { (DIM, RST) } else { ("", "") };
    let server = if tokens.config().mock { "모의투자" } else { "실전" };
    let mut notice = String::new();
    let mut last_trade = String::new();
    // 재동기화를 시작한 뒤에 온 체결: 새로 받은 일봉에 다시 얹는다
    let mut recent: HashMap<String, (f64, String)> = HashMap::new();
    let (sync_tx, mut sync_rx) = mpsc::unbounded_channel();
    let mut syncing = false;
    let mut resync = interval(Duration::from_secs(o.every));
    resync.tick().await; // 방금 받았으므로 첫 tick 소비
    let mut quote_tick = interval(Duration::from_secs(quotes::POLL_SECS));
    quote_tick.tick().await;
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut size = term_size();
    let mut size_checked = Instant::now();
    let mut dirty = true;
    let mut sel: Option<usize> = None;
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (끝날 때 run에서 복구)
    let (_keys, mut key_rx) = match TtyKeys::start() {
        Some((k, rx)) => (Some(k), Some(rx)),
        None => (None, None),
    };

    loop {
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
                if !dirty {
                    continue;
                }
                dirty = false;
                let conn: Vec<String> = conns.iter().map(|c| format!("{} {}", c.label, c.status)).collect();
                let traded = if last_trade.is_empty() {
                    "체결 대기 중 (장이 닫혀 있으면 마지막 종가 기준)".to_string()
                } else {
                    format!("마지막 체결 {last_trade}")
                };
                let mut scr = format!(
                    "{dim}키움 ({server}) · {} · {traded} · 일봉 재동기화 {}초 · 기호 키로 종목 강조(Esc 해제) · Ctrl+C 종료{rst}\n",
                    conn.join(" · "),
                    o.every
                );
                for s in [&rest_status, &notice] {
                    if !s.is_empty() {
                        scr += &format!("{dim}{s}{rst}\n");
                    }
                }
                let top = scr.lines().count();
                scr += &screen(&groups, &names, o, color, board.as_ref().map(|(m, b)| (*m, b)), size, top, sel);
                draw(&scr, size);
            }
            Some(k) = async { key_rx.as_mut()?.recv().await }, if key_rx.is_some() => {
                if k == Key::Enter {
                    for c in conns.iter_mut().filter(|c| c.paused) {
                        c.rt.reconnect();
                        c.paused = false;
                        c.status = "다시 접속 중".into();
                    }
                }
                sel = apply_key(sel, k);
                dirty = true;
            }
            Some((i, ev)) = ev_rx.recv() => {
                let mut index_off = false;
                match ev {
                    Event::Connected => conns[i].status = "실시간".into(),
                    Event::Disconnected(r) => {
                        conns[i].status = format!("끊김, 다시 접속 중 ({r})");
                        index_off = true;
                    }
                    Event::Replaced(_) => {
                        conns[i].status = "멈춤: 같은 키로 다른 프로그램이 접속 (Enter로 다시 접속)".into();
                        conns[i].paused = true;
                        index_off = true;
                    }
                    Event::Notice(n) => notice = format!("{}: {n}", conns[i].label),
                    Event::Real(r) => {
                        if let Some((code, price)) = trade(&codes, &r) {
                            let Some(day) = trade_day(is_kr(&code), unix_now()) else { continue };
                            for g in groups.iter_mut() {
                                g.apply(&code, price, &day, true);
                            }
                            recent.insert(code, (price, day));
                            last_trade = now_hms();
                        } else if !board.as_mut().is_some_and(|(_, b)| quotes::apply_kiwoom(b, &r.kind, &r.item, &r.values)) {
                            continue;
                        }
                    }
                }
                if let Some((_, b)) = board.as_mut().filter(|_| index_off) {
                    b.kiwoom_off();
                }
                dirty = true;
            }
            _ = resync.tick(), if !syncing => {
                // 종목마다 차례로 받아 오래 걸리므로 따로 돌린다 (그동안 체결 반영·화면 갱신은 계속)
                syncing = true;
                recent.clear();
                let (t, specs, w, prev, tx) = (tokens.clone(), specs.clone(), o.window(), groups.clone(), sync_tx.clone());
                let mut infos = infos.clone();
                tokio::spawn(async move {
                    let r = load(&t, &mut infos, &specs, w, &prev, false).await;
                    let _ = tx.send((r, infos));
                });
            }
            Some((r, fresh)) = sync_rx.recv() => {
                syncing = false;
                if fresh != infos {
                    infos = fresh;
                    infos.save();
                    names = infos.names();
                }
                match r {
                    Ok((g, note)) => {
                        groups = g;
                        rest_status = note;
                        for (code, (price, day)) in &recent {
                            for g in groups.iter_mut() {
                                g.apply(code, *price, day, true);
                            }
                        }
                    }
                    Err(e) => rest_status = format!("일봉 재동기화 실패: {e:#}"),
                }
                dirty = true;
            }
            _ = quote_tick.tick(), if board.is_some() => {
                if let Some((_, b)) = board.as_mut() {
                    dirty |= quotes::refresh(b, &quote_http).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Result<Option<Opts>> {
        parse_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn parses_kiwoom_symbols() {
        let o = args("005930 nvda,ny:ibm -n 100 --market-us na:spy").unwrap().unwrap();
        assert_eq!(o.symbols, ["005930", "NVDA", "NY:IBM"]);
        assert_eq!((o.days, o.market_us.as_str()), (100, "NA:SPY"));
        assert_eq!(args("kr").unwrap().unwrap().list, Some(Market::Kr));
        assert!(args("005930_AL").is_err());
        assert!(args("XX:IBM").is_err());
        assert!(args("--help").unwrap().is_none());
        let u = usage();
        assert!(u.contains("kiwoom-ticker sml kr") && !u.contains("toss-ticker sml") && !u.contains("토스 Open API"));
    }

    fn real(kind: &str, item: &str, price: &str) -> RealData {
        RealData {
            kind: kind.into(),
            name: String::new(),
            item: item.into(),
            values: [("10".to_string(), price.to_string())].into(),
        }
    }

    #[test]
    fn trades_match_symbols() {
        let codes: Vec<String> = ["005930", "NVDA", "NY:IBM", "V", "DA"].map(String::from).into();
        let t = |k: &str, i: &str, p: &str| trade(&codes, &real(k, i, p));
        assert_eq!(t("0B", "005930", "-70100"), Some(("005930".into(), 70100.0))); // 부호는 등락 표시
        assert_eq!(t("FE", "NVDA", "+180.5"), Some(("NVDA".into(), 180.5)));
        assert_eq!(t("FE", "IBM", "300"), Some(("NY:IBM".into(), 300.0)));
        assert_eq!(t("FE", "NYV", "350").map(|x| x.0).as_deref(), Some("V"));
        assert_eq!(t("FE", "AAPL", "1"), None);
        assert_eq!(t("0D", "005930", "70100"), None); // 호가
        assert_eq!(t("0B", "005930", "0"), None);
    }

    #[test]
    fn trade_day_is_exchange_local_and_skips_weekend() {
        // 2026-12-22 23:00 UTC(화) = 한국 23일 08:00, 뉴욕 22일 18:00
        let now = 1_797_980_400;
        assert_eq!(trade_day(true, now).as_deref(), Some("2026-12-23"));
        assert_eq!(trade_day(false, now).as_deref(), Some("2026-12-22"));
        // 이틀 앞: 한국 월요일, 뉴욕은 아직 일요일 (미국 주간거래)
        assert_eq!(trade_day(true, now - 2 * 86_400).as_deref(), Some("2026-12-21"));
        assert_eq!(trade_day(false, now - 2 * 86_400), None);
    }

    #[test]
    fn infos_keep_exchange() {
        let mut i = Infos::default();
        let us = Some(("NY".to_string(), "IBM".to_string()));
        i.put("IBM", &Quote { name: "IBM".into(), last: None, upper: None, us: us.clone() });
        i.put("005930", &Quote { name: "삼성전자".into(), last: None, upper: None, us: None });
        assert_eq!(i.quote("IBM").unwrap().us, us);
        assert_eq!(i.quote("005930").unwrap().us, None);
        assert_eq!(i.names()["005930"], "삼성전자");
        assert!(i.quote("NVDA").is_none());
    }
}

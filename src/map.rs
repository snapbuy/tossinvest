//! `toss-ticker map` 실행: 시가총액 순위를 받아 지도로 그리고 현재가를 계속 갱신
//!
//! 순위·이름·칸 크기는 네이버 증권, 현재가는 토스 REST GET /api/v1/prices 한 번(최대 200종목)으로 1초마다 받는다.
//! 웹소켓을 쓰지 않는 까닭: 계정당 연결 2개, 연결당 구독 100건을 모든 토스 프로그램이 나눠 쓰는데
//! 지도 하나가 수십 건을 차지하면 watch와 함께 켤 수 없다.
//! 등락 기준은 `watch`와 같은 규칙(최근 일봉의 직전 종가)이다. 토스 값이 없으면 네이버의 등락률을 쓴다.
//!
//! 증권사 추천은 `watch pick`과 같은 조회(`public::analyst`)를 쓰되 관심종목 파일은 읽지도 고치지도 않는다.
//!
//! 배치 계산은 `tossinvest-analytics`의 `treemap`, 옵션과 그리기는 `tossinvest-tui`의 `market_map`에 있다.

use std::{
    collections::HashMap,
    io::{IsTerminal, Write},
    time::{Duration, Instant},
};

use anyhow::Result;
use serde_json::Value;
use tokio::time::{interval, MissedTickBehavior};
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::live::Background;
use tossinvest_brokers::public::{analyst, marketcap};
use tossinvest_brokers::toss::{api_get, api_get_token, fetch_all};
use tossinvest_core::date;
use tossinvest_core::picks::{Pick, Picks};
use tossinvest_core::symbol::normalize_code;
use tossinvest_core::watchlist::Market;
use tossinvest_tui::market_map::{render, table, title, Opts, PickBar, PickTile, Tile};
use tossinvest_tui::picks;
use tossinvest_tui::text::fit_screen;

use crate::chart::term_size;
use crate::watch::{build_row, new_session, parse_daily, Daily};

/// 토스 현재가 조회 간격. MARKET_DATA 한도(초당 15회) 중 1회만 쓴다
pub(crate) const PRICE_SECS: u64 = 1;
/// 토스 조회가 실패했을 때 다시 시도하기까지
pub(crate) const RETRY: Duration = Duration::from_secs(10);
/// 토스를 못 쓸 때의 네이버 조회 간격
pub(crate) const NAVER: Duration = Duration::from_secs(10);
/// 시가총액 순위와 칸 크기를 다시 정하는 간격. 자주 바꾸면 칸이 자리를 옮겨 다녀 읽기 어렵다
pub(crate) const RANK: Duration = Duration::from_secs(600);
/// 새 거래일의 일봉을 다시 확인하는 간격
const DAILY: Duration = Duration::from_secs(300);
/// 증권사 추천을 다시 받는 간격. 종목마다 따로 조회해 요청이 많고, 리포트는 하루에 몇 번만 바뀐다
const PICKS: Duration = Duration::from_secs(3600);
/// 추천 조회가 실패했을 때 다시 시도하기까지
const PICKS_RETRY: Duration = Duration::from_secs(300);
const DAILY_CONCURRENCY: usize = 8;

pub(crate) type Client = (reqwest::Client, TokenCache);

#[derive(Default)]
pub(crate) struct Board {
    stocks: Vec<marketcap::Stock>,
    pub(crate) ranked_at: Option<Instant>,
    prices: HashMap<String, Value>,
    pub(crate) daily: HashMap<String, (Daily, Instant)>,
    /// 마지막 토스 현재가 조회가 성공했는지
    pub(crate) toss_ok: bool,
    toss_err: String,
    pub(crate) naver_err: String,
    /// 증권사 추천 (추천 순)과 그 종목들의 네이버 시세
    picks: Vec<Pick>,
    pick_stocks: Vec<marketcap::Stock>,
    pick_note: String,
}

impl Board {
    pub(crate) fn codes(&self) -> Vec<String> {
        let mut out: Vec<String> = self.stocks.iter().map(|s| s.code.clone()).collect();
        for p in &self.picks {
            if !out.contains(&p.code) {
                out.push(p.code.clone());
            }
        }
        out
    }

    /// 추천 조회 결과 반영. 실패하면 받아 둔 추천을 그대로 둔다
    fn set_picks(&mut self, r: Result<(Picks, Vec<marketcap::Stock>)>, m: Market) {
        match r {
            Ok((got, stocks)) => {
                let rule = match m {
                    Market::Kr => format!("최근 {}일 매수 의견 {}곳 이상", analyst::KR_DAYS, analyst::KR_MIN_BROKERS),
                    Market::Us => format!("월가 평균 의견 {:.1}점 이상", analyst::US_MIN_SCORE),
                };
                self.pick_note = format!("{rule}, 목표가 여력 {:.0}% 이상", analyst::MIN_UPSIDE * 100.0);
                if got.picks.is_empty() {
                    self.pick_note += " · 조건에 맞는 종목 없음";
                }
                if !got.unknown.is_empty() {
                    self.pick_note += &format!(" · {}종목은 의견 조회 실패", got.unknown.len());
                }
                self.picks = got.picks;
                self.pick_stocks = stocks;
            }
            Err(e) => self.pick_note = format!("추천 조회 실패({e:#})"),
        }
    }

    fn set_pick_stocks(&mut self, fresh: Vec<marketcap::Stock>) {
        for f in fresh {
            if let Some(s) = self.pick_stocks.iter_mut().find(|s| s.code == f.code) {
                *s = f;
            }
        }
    }

    /// 네이버 순위 반영. 종목이 그대로이고 [`RANK`]가 지나지 않았으면 순서와 칸 크기는 두고 시세만 바꾼다
    pub(crate) fn set_stocks(&mut self, fresh: Vec<marketcap::Stock>, now: Instant) {
        let keep = self.ranked_at.is_some_and(|t| now.duration_since(t) < RANK)
            && fresh.len() == self.stocks.len()
            && fresh.iter().all(|f| self.stocks.iter().any(|s| s.code == f.code));
        if !keep {
            self.stocks = fresh;
            self.ranked_at = Some(now);
            return;
        }
        for f in fresh {
            if let Some(s) = self.stocks.iter_mut().find(|s| s.code == f.code) {
                let cap = s.cap;
                *s = f;
                s.cap = cap;
            }
        }
    }

    pub(crate) fn set_prices(&mut self, r: Result<Value>) {
        self.toss_ok = r.is_ok();
        match r {
            Ok(v) => {
                self.toss_err.clear();
                for item in v.as_array().into_iter().flatten() {
                    if let Some(sym) = item["symbol"].as_str() {
                        self.prices.insert(normalize_code(sym), item.clone());
                    }
                }
            }
            Err(e) => self.toss_err = format!("토스 조회 실패({e:#})"),
        }
    }

    /// 일봉을 받아야 할 종목: 아직 없거나, 받은 뒤 새 거래일이 시작된 종목
    pub(crate) fn daily_due(&self) -> Vec<String> {
        let due = |c: &String| match self.daily.get(c) {
            None => true,
            Some((d, at)) => at.elapsed() >= DAILY && new_session(d, self.prices.get(c)),
        };
        self.codes().into_iter().filter(due).collect()
    }

    /// 토스 현재가와 등락률(%). 등락 기준(일봉)까지 있을 때만 쓴다
    fn toss(&self, code: &str) -> Option<(f64, f64)> {
        let (d, _) = self.daily.get(code).filter(|_| self.toss_ok)?;
        let r = build_row(code, None, self.prices.get(code), Some(d));
        Some((r.price?, r.change()?.1 * 100.0))
    }

    /// 현재가와 등락률: 토스, 없으면 네이버
    fn quote(&self, code: &str, naver: Option<&marketcap::Stock>) -> (Option<f64>, Option<f64>) {
        match self.toss(code) {
            Some((p, c)) => (Some(p), Some(c)),
            None => naver.map_or((None, None), |s| (s.price, s.change)),
        }
    }

    pub(crate) fn tiles(&self) -> Vec<Tile> {
        let tile = |s: &marketcap::Stock| {
            let (price, pct) = self.quote(&s.code, Some(s));
            let pick = self.picks.iter().any(|p| p.code == s.code);
            Tile { code: s.code.clone(), name: s.name.clone(), cap: s.cap, price, pct, pick }
        };
        self.stocks.iter().map(tile).collect()
    }

    /// 추천 종목에 지금 가격을 넣은 것. 여력도 이 가격으로 계산된다
    fn live_picks(&self) -> Vec<(Pick, Option<f64>)> {
        let live = |p: &Pick| {
            let (price, pct) = self.quote(&p.code, self.pick_stocks.iter().find(|s| s.code == p.code));
            (Pick { price: price.filter(|x| *x > 0.0).unwrap_or(p.price), ..p.clone() }, pct)
        };
        self.picks.iter().map(live).collect()
    }

    fn pick_bar(&self) -> PickBar {
        let tile = |(p, pct): (Pick, Option<f64>)| PickTile {
            upside: Some(p.upside() * 100.0),
            basis: p.basis,
            tile: Tile { code: p.code, name: p.name, cap: 0.0, price: Some(p.price), pct, pick: true },
        };
        PickBar { note: self.pick_note.clone(), tiles: self.live_picks().into_iter().map(tile).collect() }
    }

    /// 지금 칠한 값이 어디서 온 언제 시세인지
    pub(crate) fn status(&self, today: &str) -> String {
        let toss = self.stocks.iter().filter(|s| self.toss(&s.code).is_some()).count();
        let toss_at = self.prices.values().filter_map(|v| date::unix(v["timestamp"].as_str()?)).max();
        // 국내 장이 열리기 전에는 체결 시각이 오늘 0시로 온다
        let traded = self.stocks.iter().filter(|s| s.at.get(10..19) != Some("T00:00:00"));
        let naver_at = traded.filter_map(|s| date::unix(&s.at)).max();
        let (source, at) =
            if toss > 0 { ("토스 실시간", toss_at.or(naver_at)) } else { ("네이버 증권", naver_at) };
        let mut out = source.to_string();
        if toss > 0 && toss < self.stocks.len() {
            out += &format!(" ({}종목은 네이버)", self.stocks.len() - toss);
        }
        if let Some(t) = at {
            out += &format!(" · 마지막 체결 {}", kst(t, today));
        }
        for e in [&self.toss_err, &self.naver_err].into_iter().filter(|e| !e.is_empty()) {
            out += &format!(" · {e}");
        }
        out
    }
}

/// 유닉스 초 → 한국 시각. 오늘이면 시각만, 아니면 날짜도
pub(crate) fn kst(t: i64, today: &str) -> String {
    let ymd = date::ymd(t + 9 * 3600);
    let hms = date::market_hms(true, t);
    if ymd == today {
        hms
    } else {
        format!("{} {hms}", ymd.get(5..).unwrap_or(&ymd))
    }
}

pub(crate) fn today() -> String {
    let ymd = date::kst_ymd(0);
    format!("{}-{}-{}", &ymd[..4], &ymd[4..6], &ymd[6..])
}

/// 추천 종목 상위 n개와 그 종목들의 시세. 시세만 실패하면 추천은 그대로 쓴다
async fn fetch_picks(http: &reqwest::Client, m: Market, n: usize) -> Result<(Picks, Vec<marketcap::Stock>)> {
    let got = analyst::fetch(http, m, n).await?;
    let codes: Vec<String> = got.picks.iter().map(|p| p.code.clone()).collect();
    let stocks = match m {
        Market::Kr => marketcap::quotes(http, m, &codes).await,
        // 네이버의 미국 종목 주소(로이터 코드)는 추천을 고른 순위에서 얻는다
        Market::Us => marketcap::fetch(http, m, analyst::US_UNIVERSE)
            .await
            .map(|v| v.into_iter().filter(|s| codes.contains(&s.code)).collect()),
    };
    Ok((got, stocks.unwrap_or_default()))
}

pub(crate) async fn fetch_prices((http, mut auth): Client, codes: Vec<String>) -> (Client, Result<Value>) {
    let r = api_get(&http, &mut auth, "/api/v1/prices", &[("symbols", &codes.join(","))]).await;
    ((http, auth), r)
}

pub(crate) async fn fetch_daily((http, mut auth): Client, codes: Vec<String>) -> (Client, Vec<(String, Daily)>) {
    let client = &http;
    let got = fetch_all(&mut auth, codes, DAILY_CONCURRENCY, |code, token| async move {
        let q = [("symbol", code.as_str()), ("interval", "1d"), ("count", "2"), ("adjusted", "true")];
        api_get_token(client, &token, "/api/v1/candles", &q).await
    })
    .await;
    let ok = got.into_iter().filter_map(|(c, r)| Some((c, parse_daily(&r.ok()?)))).filter(|(_, d)| d.last.is_some());
    let ok = ok.collect();
    ((http, auth), ok)
}

pub async fn run(o: Opts, auth: Option<TokenCache>) -> Result<()> {
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let mut b = Board::default();
    b.set_stocks(marketcap::fetch(&http, o.market, o.top).await?, Instant::now());
    let name = title(o.market, o.top);

    if o.once || !color {
        if o.picks > 0 {
            b.set_picks(fetch_picks(&http, o.market, o.picks).await, o.market);
        }
        if let Some(mut auth) = auth {
            let _ = auth.get().await; // 먼저 받아 두면 두 조회가 토큰을 따로 발급하지 않는다
            let other = (http.clone(), auth.fork());
            let ((_, prices), (_, daily)) =
                tokio::join!(fetch_prices((http, auth), b.codes()), fetch_daily(other, b.codes()));
            b.set_prices(prices);
            b.daily.extend(daily.into_iter().map(|(c, d)| (c, (d, Instant::now()))));
        }
        let (tiles, status) = (b.tiles(), b.status(&today()));
        if color {
            let (cols, rows) = term_size();
            let bar = (o.picks > 0).then(|| b.pick_bar());
            // 끝난 뒤 프롬프트가 한 줄을 쓴다
            print!("{}", render(&name, &status, &tiles, bar.as_ref(), o.market, (cols, rows.saturating_sub(1))));
        } else {
            print!("{}", table(&name, &status, &tiles, o.market));
            if o.picks > 0 {
                let list: Vec<Pick> = b.live_picks().into_iter().map(|x| x.0).collect();
                print!("\n증권사 추천  {}\n{}", b.pick_note, picks::render(&list, &[], &[], false));
            }
        }
        return Ok(());
    }

    let has_key = auth.is_some();
    // 키가 없으면 아래 토스 조회를 시작하지 않으므로 빈 자격증명은 쓰이지 않는다
    let mut auth = auth.unwrap_or_else(|| TokenCache::new(String::new(), String::new()));
    if has_key {
        let _ = auth.get().await;
    }
    // 일봉 수십 개를 받는 몇 초 동안에도 현재가가 멈추지 않게 조회를 나눈다
    let mut price_bg = Background::new((http.clone(), auth.fork()));
    let mut daily_bg = Background::new((http.clone(), auth));
    let mut naver_bg = Background::new(http.clone());
    let mut picks_bg = Background::new(http);
    b.pick_note = "불러오는 중...".into();
    let start = Instant::now();
    let (mut price_at, mut daily_at, mut naver_at, mut picks_at) = (start, start, start + NAVER, start);
    let mut tick = interval(Duration::from_secs(PRICE_SECS)); // 첫 tick 즉시
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let (mut drawn, mut size) = (String::new(), (0, 0));
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    loop {
        let new_size = term_size();
        if new_size != size {
            size = new_size;
            drawn.clear();
            print!("\x1b[2J");
        }
        let status = format!("{} · Ctrl-C 종료", b.status(&today()));
        let bar = (o.picks > 0).then(|| b.pick_bar());
        let screen = render(&name, &status, &b.tiles(), bar.as_ref(), o.market, size);
        let screen = fit_screen(&screen, size.0, size.1);
        if screen != drawn {
            let mut out = std::io::stdout().lock();
            let _ = write!(out, "\x1b[?2026h\x1b[H{screen}\x1b[J\x1b[?2026l");
            let _ = out.flush();
            drawn = screen;
        }
        tokio::select! {
            _ = tick.tick() => {
                let now = Instant::now();
                if has_key && now >= price_at {
                    let codes = b.codes();
                    price_bg.start(move |c| fetch_prices(c, codes));
                }
                let due = if b.toss_ok && now >= daily_at { b.daily_due() } else { vec![] };
                if !due.is_empty() && daily_bg.start(move |c| fetch_daily(c, due)) {
                    daily_at = now + RETRY;
                }
                // 토스가 되는 동안에는 순위를 다시 정할 때만 네이버를 부른다
                let ranked = b.ranked_at.is_some_and(|t| now.duration_since(t) < RANK);
                if now >= naver_at && !(b.toss_ok && ranked) {
                    let (m, n) = (o.market, o.top);
                    let codes: Vec<String> = b.pick_stocks.iter().map(|s| s.reuters.clone()).collect();
                    if naver_bg.start(move |http| async move {
                        let r = tokio::join!(marketcap::fetch(&http, m, n), marketcap::quotes(&http, m, &codes));
                        (http, r)
                    }) {
                        naver_at = now + NAVER;
                    }
                }
                if o.picks > 0 && now >= picks_at {
                    let (m, n) = (o.market, o.picks);
                    if picks_bg.start(move |http| async move {
                        let r = fetch_picks(&http, m, n).await;
                        (http, r)
                    }) {
                        picks_at = now + PICKS;
                    }
                }
            }
            r = price_bg.done() => {
                if r.is_err() {
                    price_at = Instant::now() + RETRY;
                }
                b.set_prices(r);
            }
            got = daily_bg.done() => {
                b.daily.extend(got.into_iter().map(|(c, d)| (c, (d, Instant::now()))));
            }
            r = picks_bg.done() => {
                if r.is_err() {
                    picks_at = Instant::now() + PICKS_RETRY;
                }
                b.set_picks(r, o.market);
            }
            (r, quotes) = naver_bg.done() => {
                b.set_pick_stocks(quotes.unwrap_or_default());
                match r {
                Ok(v) => { b.naver_err.clear(); b.set_stocks(v, Instant::now()) }
                Err(e) => b.naver_err = format!("네이버 조회 실패({e:#})"),
            }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stock(code: &str, cap: f64, price: f64, change: f64) -> marketcap::Stock {
        let page = json!({"stocks": [{
            "itemCode": code, "stockName": code, "stockEndType": "stock", "marketValueRaw": cap.to_string(),
            "closePrice": price.to_string(), "fluctuationsRatio": change.to_string(),
            "localTradedAt": "2026-12-24T15:30:00+09:00",
        }]});
        marketcap::pick(&[page], Market::Kr, 1).remove(0)
    }

    fn board() -> Board {
        let mut b = Board::default();
        b.set_stocks(vec![stock("005930", 200.0, 110.0, 10.0), stock("000660", 100.0, 90.0, -10.0)], Instant::now());
        b
    }

    fn day(last: &str, prev: &str) -> Daily {
        parse_daily(&json!({"candles": [
            {"closePrice": last, "timestamp": "2026-12-28T00:00:00+09:00"}, {"closePrice": prev},
        ]}))
    }

    fn pct(b: &Board) -> Vec<Option<f64>> {
        b.tiles().iter().map(|t| t.pct.map(f64::round)).collect()
    }

    #[test]
    fn toss_price_replaces_naver_once_the_base_is_known() {
        let mut b = board();
        assert_eq!(pct(&b), [Some(10.0), Some(-10.0)]);
        assert!(b.status("2026-12-24").starts_with("네이버 증권 · 마지막 체결 15:30:00"), "{}", b.status("2026-12-24"));

        let price = json!([{"symbol": "005930", "lastPrice": "120", "timestamp": "2026-12-28T10:00:05.000+09:00"}]);
        b.set_prices(Ok(price));
        // 기준이 되는 일봉이 아직 없으면 네이버의 가격·등락률을 짝지어 쓴다
        assert_eq!(pct(&b), [Some(10.0), Some(-10.0)]);
        b.daily.insert("005930".into(), (day("110", "100"), Instant::now()));
        assert_eq!(pct(&b), [Some(20.0), Some(-10.0)]);
        let s = b.status("2026-12-29");
        assert_eq!(s, "토스 실시간 (1종목은 네이버) · 마지막 체결 12-28 10:00:05");
        assert_eq!(b.daily_due(), ["000660"]);
    }

    #[test]
    fn picks_use_live_price_for_upside_and_mark_the_map() {
        let pick = |code: &str| Pick {
            code: code.into(),
            name: code.into(),
            basis: "매수 3곳".into(),
            price: 100.0,
            target: 150.0,
            sources: vec![],
        };
        let mut b = board();
        let got = Picks { picks: vec![pick("042700"), pick("000660")], unknown: vec![] };
        b.set_picks(Ok((got, vec![stock("042700", 1.0, 100.0, 2.0)])), Market::Kr);
        // 지도에 없는 추천 종목도 시세를 받는다
        assert_eq!(b.codes(), ["005930", "000660", "042700"]);
        assert_eq!(b.tiles().iter().map(|t| t.pick).collect::<Vec<_>>(), [false, true]);
        let show = |b: &Board| -> Vec<_> {
            b.pick_bar().tiles.iter().map(|p| (p.upside.map(f64::round), p.tile.pct.map(f64::round))).collect()
        };
        assert_eq!(show(&b), [(Some(50.0), Some(2.0)), (Some(50.0), None)]);
        b.set_prices(Ok(json!([{"symbol": "042700", "lastPrice": "120"}])));
        b.daily.insert("042700".into(), (day("110", "100"), Instant::now()));
        assert_eq!(show(&b)[0], (Some(25.0), Some(20.0)));
        // 다시 받다가 실패하면 있던 추천을 남긴다
        b.set_picks(Err(anyhow::anyhow!("끊김")), Market::Kr);
        assert!(b.pick_bar().tiles.len() == 2 && b.pick_note.contains("추천 조회 실패(끊김)"));
    }

    #[test]
    fn failed_toss_query_falls_back_to_naver() {
        let mut b = board();
        b.set_prices(Ok(json!([{"symbol": "005930", "lastPrice": "120"}])));
        b.daily.insert("005930".into(), (day("110", "100"), Instant::now()));
        b.set_prices(Err(anyhow::anyhow!("끊김")));
        assert_eq!(pct(&b), [Some(10.0), Some(-10.0)]);
        assert!(b.status("2026-12-24").contains("토스 조회 실패(끊김)"));
    }

    #[test]
    fn tiles_keep_their_place_between_rankings() {
        let mut b = board();
        let t0 = b.ranked_at.unwrap();
        let fresh = || vec![stock("000660", 300.0, 95.0, -5.0), stock("005930", 200.0, 111.0, 11.0)];
        b.set_stocks(fresh(), t0 + Duration::from_secs(10));
        assert_eq!(b.codes(), ["005930", "000660"]);
        assert_eq!((b.stocks[1].cap, b.stocks[1].change), (100.0, Some(-5.0)));
        b.set_stocks(fresh(), t0 + RANK);
        assert_eq!(b.codes(), ["000660", "005930"]);
        // 상위 목록이 바뀌면 바로 다시 정한다
        b.set_stocks(vec![stock("005930", 200.0, 111.0, 11.0)], t0 + RANK);
        assert_eq!(b.codes(), ["005930"]);
    }
}

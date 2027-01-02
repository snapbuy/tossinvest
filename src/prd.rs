//! `toss-ticker prd` 실행: 야후의 수정 종가로 주가를 예측하고, 현재가가 바뀔 때마다 다시 그린다
//!
//! 현재가는 토스 REST GET /api/v1/prices 한 번으로 1초마다 받는다 (웹소켓을 쓰지 않는 까닭은 `map`과 같다: 계정당 구독 수를
//! 모든 토스 프로그램이 나눠 쓴다). 키가 없거나 토스 조회가 실패하면 네이버를 10초마다, 그것도 안 되면 야후 일봉의 마지막 값을 쓴다.
//!
//! 계산은 `tossinvest-analytics`의 `prd`, 옵션과 그리기는 `tossinvest-tui`의 `prd`에 있다. 모형은 지난 종가가 바뀔 때만
//! 새로 맞추고(1초쯤), 현재가가 바뀌면 그 모형에 가격만 넣는다(0.1초쯤). 둘 다 화면과 키가 멈추지 않게 따로 돌린다.

use std::{
    collections::HashMap,
    io::IsTerminal,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use futures_util::StreamExt;
use serde_json::Value;
use tokio::time::{interval, MissedTickBehavior};
use tossinvest_analytics::prd::{forecast, Forecast, Model, CLOSES};
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::live::Background;
use tossinvest_brokers::public::adjusted::{fetch_live, Live};
use tossinvest_brokers::public::marketcap::by_codes;
use tossinvest_brokers::public::naver::fetch_info;
use tossinvest_brokers::public::yahoo::yahoo_symbols;
use tossinvest_core::date::{market_hms, market_offset, unix, ymd};
use tossinvest_core::symbol::{is_kr, normalize_code};
use tossinvest_core::value::num;
use tossinvest_core::watchlist::Market;
use tossinvest_tui::book_box::draw;
use tossinvest_tui::prd::{bar_time, footer, parse_keys, render, tabs, too_short, DaysInput, Key, Opts, Stock, View};
use tossinvest_tui::sml::{TtyKeys, FRAME_MS};

use crate::beta::{calendar_days, CONCURRENCY};
use crate::chart::term_size;
use crate::map::{fetch_prices, kst, today, NAVER, PRICE_SECS, RETRY};

/// 같은 일봉과 현재가면 같은 결과가 나오게 고정한 난수 시드
const SEED: u64 = 1;
/// 일봉을 다시 받는 간격. 날이 바뀌거나 배당·분할이 반영될 때만 달라진다
const DAILY: Duration = Duration::from_secs(600);
/// 일봉 조회가 실패했을 때 다시 시도하기까지
const DAILY_RETRY: Duration = Duration::from_secs(60);
/// 지난 종가가 이 비율 넘게 달라졌을 때만 모형을 다시 맞춘다. 야후의 수정 종가는 받을 때마다 천만분의 몇씩 다르다
const SAME: f64 = 1e-4;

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

async fn fetch_all(http: &reqwest::Client, codes: Vec<String>) -> Vec<(String, String, Result<Live>)> {
    futures_util::stream::iter(codes).map(|c| fetch(http, c)).buffered(CONCURRENCY).collect().await
}

fn has_color() -> bool {
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

/// 실시간 화면으로 띄울지: 터미널이고 `--once`가 아닐 때
pub fn is_live(o: &Opts) -> bool {
    !o.once && std::io::stdout().is_terminal()
}

/// 한 번만 계산해 차례로 출력
pub async fn once(o: Opts) -> Result<()> {
    let http = &tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    let color = has_color();
    let (width, rows) = term_size();
    // 그림 아래의 표와 설명까지 한 화면에 들어오게
    let view = View { width, height: rows.saturating_sub(24).clamp(12, 24), color };
    let (mut shown, mut errors) = (Vec::new(), Vec::new());
    for (name, code, live) in fetch_all(http, o.symbols).await {
        let live = match live {
            Ok(live) => live,
            Err(e) => {
                errors.push(format!("{code} 일봉 조회 실패: {e:#}"));
                continue;
            }
        };
        let closes: Vec<f64> = live.candles.iter().map(|c| c.c).collect();
        let when = bar_time(live.candles.last().map_or("", |c| c.ts.as_str()), live.running);
        let stock = Stock { name: &name, code: &code, closes: &closes, when: &when };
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

/// 마지막 체결 가격과 시각(유닉스 초)
#[derive(Clone, Copy, Debug, PartialEq)]
struct Quote {
    price: f64,
    at: i64,
}

/// 국내 장이 열리기 전에는 체결 시각이 오늘 0시로 오는데, 그 가격은 어제 것이라 쓰지 않는다
fn quote(code: &str, price: Option<f64>, at: &str) -> Option<(String, Quote)> {
    let (price, at) = (price.filter(|p| *p > 0.0)?, unix(at)?);
    (!is_kr(code) || market_hms(true, at) != "00:00:00").then(|| (code.to_string(), Quote { price, at }))
}

fn toss_quotes(v: &Value) -> HashMap<String, Quote> {
    let one = |x: &Value| {
        let code = normalize_code(x["symbol"].as_str()?);
        quote(&code, num(&x["lastPrice"]), x["timestamp"].as_str()?)
    };
    v.as_array().into_iter().flatten().filter_map(one).collect()
}

async fn naver_quotes(http: &reqwest::Client, codes: &[String]) -> Result<HashMap<String, Quote>> {
    let (kr, us): (Vec<String>, Vec<String>) = codes.iter().cloned().partition(|c| is_kr(c));
    let (kr, us) = tokio::try_join!(by_codes(http, Market::Kr, &kr), by_codes(http, Market::Us, &us))?;
    Ok(kr.into_iter().chain(us).filter_map(|s| quote(&s.code, s.price, &s.at)).collect())
}

/// 예측에 넣을 값: 지난 종가와 현재가
#[derive(Clone, Debug, PartialEq)]
struct Input {
    past: Vec<f64>,
    price: f64,
}

/// 일봉의 마지막 날 체결이면 그날 값을 바꾸고, 더 뒤의 체결이면 새 날로 본다.
/// 체결이 일봉보다 오래됐으면 일봉의 마지막 값을 그대로 쓴다 (이때는 둘째 값이 false)
fn input(live: &Live, q: Option<Quote>, kr: bool) -> Option<(Input, bool)> {
    let (last, before) = live.candles.split_last()?;
    let day = q.map(|q| (q.price, ymd(q.at + market_offset(kr, q.at))));
    let (bars, price, used) = match &day {
        Some((p, d)) if *d > last.ts => (&live.candles[..], *p, true),
        Some((p, d)) if *d == last.ts => (before, *p, true),
        _ => (before, last.c, false),
    };
    Some((Input { past: bars.iter().map(|c| c.c).collect(), price }, used))
}

/// 모형을 다시 맞출 만큼 지난 종가가 달라졌는지
fn changed(a: &[f64], b: &[f64]) -> bool {
    a.len() != b.len() || a.iter().zip(b).any(|(a, b)| (a / b - 1.0).abs() > SAME)
}

type Fitted = (Vec<f64>, Option<Arc<Model>>);

/// 계산이 끝난 예측 하나. 그림의 가격과 범위가 어긋나지 않게 계산에 넣은 값과 함께 둔다
struct Done {
    input: Input,
    days: usize,
    when: String,
    forecast: Option<Forecast>,
}

struct Item {
    code: String,
    name: String,
    live: Result<Live>,
    fitted: Option<Fitted>,
    done: Option<Done>,
}

/// 모든 종목의 지금 시세
#[derive(Default)]
struct Quotes {
    toss: HashMap<String, Quote>,
    toss_err: String,
    naver: HashMap<String, Quote>,
    naver_err: String,
}

impl Quotes {
    fn get(&self, code: &str) -> (Option<Quote>, &'static str) {
        match self.toss.get(code).filter(|_| self.toss_err.is_empty()) {
            Some(q) => (Some(*q), "토스 실시간"),
            None => (self.naver.get(code).copied(), "네이버 증권"),
        }
    }
}

impl Item {
    /// 지금 값으로 계산해야 할 것과 시세의 출처
    fn now(&self, quotes: &Quotes) -> Option<(Input, String)> {
        let live = self.live.as_ref().ok()?;
        let (q, source) = quotes.get(&self.code);
        let (input, used) = input(live, q, is_kr(&self.code))?;
        let when = match q.filter(|_| used) {
            Some(q) => format!("{source} · 마지막 체결 {}", kst(q.at, &today())),
            None => format!("야후 {}", bar_time(&live.candles.last()?.ts, live.running)),
        };
        Some((input, when))
    }

    fn text(&self, size: (usize, usize), color: bool) -> String {
        if let Err(e) = &self.live {
            return format!("{} 일봉 조회 실패: {e:#}\n", self.code);
        }
        let Some(d) = &self.done else { return format!("{} {} 계산 중...\n", self.name, self.code) };
        let mut closes = d.input.past.clone();
        closes.push(d.input.price);
        let Some(f) = &d.forecast else { return too_short(&self.name, &self.code, closes.len()) };
        // 그림 위아래의 글까지 한 화면에 들어오게
        let view = View { width: size.0.saturating_sub(1), height: size.1.saturating_sub(27).clamp(8, 24), color };
        render(&Stock { name: &self.name, code: &self.code, closes: &closes, when: &d.when }, f, &view)
    }
}

/// 지난 종가가 그대로면 맞춰 둔 모형을 쓰고, 아니면 새로 맞춰 예측한다
fn compute(fitted: Option<Fitted>, input: &Input, days: usize) -> (Fitted, Option<Forecast>) {
    let (past, model) = match fitted {
        Some(f) if !changed(&f.0, &input.past) => f,
        _ => (input.past.clone(), Model::fit(&input.past, SEED).map(Arc::new)),
    };
    let f = model.as_ref().and_then(|m| m.at(input.price, days));
    ((past, model), f)
}

/// 현재가에 맞춰 계속 다시 그린다. 여러 종목이면 한 번에 하나씩, Tab으로 넘긴다. 거래일은 숫자와 Enter로 바꾼다
pub async fn live(o: Opts, auth: Option<TokenCache>) -> Result<()> {
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    let color = has_color();
    let (dim, rst) = if color { ("\x1b[2m", "\x1b[0m") } else { ("", "") };
    let codes = o.symbols.clone();
    eprintln!("일봉을 받는 중...");
    let got = fetch_all(&http, codes.clone()).await;
    let item = |(name, code, live)| Item { code, name, live, fitted: None, done: None };
    let mut items: Vec<Item> = got.into_iter().map(item).collect();
    if items.iter().all(|i| i.live.is_err()) {
        let all: Vec<String> = items.iter().map(|i| i.text((0, 0), false).trim_end().to_string()).collect();
        bail!("{}", all.join("\n"));
    }

    let has_key = auth.is_some();
    // 키가 없으면 토스 조회를 시작하지 않으므로 빈 자격증명은 쓰이지 않는다
    let auth = auth.unwrap_or_else(|| TokenCache::new(String::new(), String::new()));
    let mut toss_bg = Background::new((http.clone(), auth));
    let mut naver_bg = Background::new(http.clone());
    let mut daily_bg = Background::new(http);
    let mut calc_bg = Background::new(());
    let mut quotes = Quotes::default();
    let start = Instant::now();
    let (mut toss_at, mut naver_at, mut daily_at) = (start, start, start + DAILY);
    if items.iter().any(|i| i.live.is_err()) {
        daily_at = start + DAILY_RETRY;
    }

    let (_keys, mut key_rx) = match TtyKeys::start_with(parse_keys) {
        Some((k, rx)) => (Some(k), Some(rx)),
        None => (None, None),
    };
    let mut tick = interval(Duration::from_secs(PRICE_SECS)); // 첫 tick 즉시
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    frame.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let (mut size, mut dirty, mut shown) = (term_size(), true, 0);
    let (mut days, mut typing) = (o.days, DaysInput::default());
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    loop {
        // 보고 있는 종목만 계산한다. 계산하는 동안 값이 또 바뀌면 끝난 뒤 마지막 값으로 다시 한다
        if !calc_bg.busy() {
            let it = &mut items[shown];
            if let Some((input, when)) = it.now(&quotes) {
                match &mut it.done {
                    // 가격은 그대로이고 체결 시각이나 출처만 바뀜
                    Some(d)
                        if d.days == days && d.input.price == input.price && !changed(&d.input.past, &input.past) =>
                    {
                        dirty |= d.when != when;
                        d.when = when;
                    }
                    _ => {
                        let (fitted, i) = (it.fitted.clone(), shown);
                        calc_bg.start(move |()| async move {
                            let job = tokio::task::spawn_blocking(move || {
                                let (fitted, forecast) = compute(fitted, &input, days);
                                (i, fitted, Done { input, days, when, forecast })
                            });
                            ((), job.await)
                        });
                    }
                }
            }
        }

        tokio::select! {
            _ = frame.tick(), if dirty => {
                dirty = false;
                let names: Vec<&str> = codes.iter().map(String::as_str).collect();
                let mut scr = tabs(&names, shown, &typing, color);
                for e in [&quotes.toss_err, &quotes.naver_err].into_iter().filter(|e| !e.is_empty()) {
                    scr += &format!("{dim}{e}{rst}\n");
                }
                draw(&(scr + &items[shown].text(size, color) + &footer(color)), size);
            }
            Some(k) = async { key_rx.as_mut()?.recv().await }, if key_rx.is_some() => {
                if k == Key::Next {
                    shown = (shown + 1) % items.len();
                }
                days = typing.key(k).unwrap_or(days);
                dirty = true;
            }
            r = calc_bg.done() => {
                let (i, fitted, done) = r?;
                items[i].fitted = Some(fitted);
                items[i].done = Some(done);
                dirty = true;
            }
            _ = tick.tick() => {
                let now = Instant::now();
                let new = term_size();
                if new != size {
                    size = new;
                    dirty = true;
                    print!("\x1b[2J");
                }
                if has_key && now >= toss_at {
                    let codes = codes.clone();
                    toss_bg.start(move |c| fetch_prices(c, codes));
                }
                // 토스에서 받지 못한 종목이 있을 때만 네이버를 부른다. 첫 토스 응답은 기다린다
                let asked = !has_key || !quotes.toss.is_empty() || !quotes.toss_err.is_empty();
                let missing = !quotes.toss_err.is_empty() || codes.iter().any(|c| !quotes.toss.contains_key(c));
                if asked && missing && now >= naver_at {
                    let codes = codes.clone();
                    if naver_bg.start(move |http| async move {
                        let r = naver_quotes(&http, &codes).await;
                        (http, r)
                    }) {
                        naver_at = now + NAVER;
                    }
                }
                if now >= daily_at {
                    let codes = codes.clone();
                    if daily_bg.start(move |http| async move {
                        let r = fetch_all(&http, codes).await;
                        (http, r)
                    }) {
                        daily_at = now + DAILY;
                    }
                }
            }
            r = toss_bg.done() => {
                match r {
                    Ok(v) => {
                        quotes.toss = toss_quotes(&v);
                        quotes.toss_err.clear();
                    }
                    Err(e) => {
                        quotes.toss_err = format!("토스 조회 실패({e:#})");
                        toss_at = Instant::now() + RETRY;
                    }
                }
                dirty = true;
            }
            r = naver_bg.done() => {
                match r {
                    Ok(v) => {
                        quotes.naver = v;
                        quotes.naver_err.clear();
                    }
                    Err(e) => quotes.naver_err = format!("네이버 조회 실패({e:#})"),
                }
                dirty = true;
            }
            got = daily_bg.done() => {
                if got.iter().any(|g| g.2.is_err()) {
                    daily_at = Instant::now() + DAILY_RETRY;
                }
                for (it, (name, _, live)) in items.iter_mut().zip(got) {
                    // 실패하면 받아 둔 일봉을 계속 쓴다
                    if live.is_ok() || it.live.is_err() {
                        (it.name, it.live) = (name, live);
                    }
                }
                dirty = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tossinvest_core::candle::Candle;

    fn bars(last: &str) -> Live {
        let bar = |ts: &str, c: f64| Candle { ts: ts.into(), o: c, h: c, l: c, c, v: 0.0 };
        Live { candles: vec![bar("2026-12-28", 10.0), bar(last, 11.0)], running: false }
    }

    fn at(ts: &str) -> Option<Quote> {
        Some(Quote { price: 12.0, at: unix(ts).unwrap() })
    }

    #[test]
    fn price_replaces_the_same_day_or_starts_a_new_one() {
        let l = bars("2026-12-29");
        let got = |q, kr| input(&l, q, kr).map(|(i, used)| (i.past, i.price, used)).unwrap();
        assert_eq!(got(None, true), (vec![10.0], 11.0, false));
        assert_eq!(got(at("2026-12-29T19:00:00+09:00"), true), (vec![10.0], 12.0, true));
        assert_eq!(got(at("2026-12-30T09:00:01+09:00"), true), (vec![10.0, 11.0], 12.0, true));
        // 일봉보다 오래된 체결은 쓰지 않는다
        assert_eq!(got(at("2026-12-28T15:30:00+09:00"), true), (vec![10.0], 11.0, false));
        // 미국 종목은 미국 날짜로: 한국 시각 30일 새벽은 29일 장
        assert_eq!(got(at("2026-12-30T05:00:00+09:00"), false), (vec![10.0], 12.0, true));
        assert_eq!(got(at("2026-12-30T23:30:00+09:00"), false), (vec![10.0, 11.0], 12.0, true));
    }

    #[test]
    fn reads_toss_prices_and_skips_untraded() {
        let v = json!([
            {"symbol": "005930", "lastPrice": "70000", "timestamp": "2026-12-30T10:00:00.000+09:00"},
            {"symbol": "000660", "lastPrice": "90000", "timestamp": "2026-12-30T00:00:00.000+09:00"},
            {"symbol": "NVDA", "lastPrice": "0", "timestamp": "2026-12-30T10:00:00.000+09:00"}
        ]);
        let got = toss_quotes(&v);
        assert_eq!(got.len(), 1);
        assert_eq!(got["005930"], Quote { price: 70000.0, at: unix("2026-12-30T10:00:00+09:00").unwrap() });
    }

    #[test]
    fn falls_back_to_naver_while_toss_fails() {
        let one = |p| HashMap::from([("NVDA".to_string(), Quote { price: p, at: 0 })]);
        let mut q = Quotes { toss: one(1.0), naver: one(2.0), ..Default::default() };
        assert_eq!(q.get("NVDA").0.unwrap().price, 1.0);
        q.toss_err = "오류".into();
        assert_eq!(q.get("NVDA"), (Some(Quote { price: 2.0, at: 0 }), "네이버 증권"));
        assert_eq!(q.get("AAPL").0, None);
    }

    #[test]
    fn refits_only_when_past_closes_change() {
        assert!(!changed(&[1.0, 2.0], &[1.0, 2.0 * (1.0 + 1e-7)]));
        assert!(changed(&[1.0, 2.0], &[1.0, 2.01]));
        assert!(changed(&[1.0], &[1.0, 2.0]));
    }
}

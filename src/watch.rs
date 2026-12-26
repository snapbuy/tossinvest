//! `toss-ticker watch`: 관심종목 워치리스트를 저장해 두고 시세를 한 번에 조회
//!
//! 목록은 텍스트 파일 한 줄에 한 종목 ($TOSS_WATCHLIST_FILE, 없으면 ~/.config/toss/watchlist).
//! 현재가는 REST GET /api/v1/prices 한 번(최대 200종목)으로 받고, 응답에 전일 대비가 없어서
//! 종목별 일봉 2개(GET /api/v1/candles)로 직전 종가를 구해 등락을 계산한다(10분마다 다시 받음).
//! 휴장·장 마감 등으로 현재가가 안 오면 최근 일봉 종가로 대신 표시한다.
//! 터미널에서는 웹소켓 체결(trade)을 구독해 현재가를 실시간으로 고치고, REST로 주기적으로 다시 맞춘다.
//! 종목명은 GET /api/v1/stocks로 한 번만 조회.
//! EPS는 토스 API에 없어서 네이버 증권에서 받고(1시간마다 다시 받음), PER은 현재가 ÷ EPS로 계산한다.
//! RSI(14·30, Wilder)와 200일 이동평균은 같은 일봉 200개로 계산하고, 오늘 봉 종가 자리에 현재가를 넣어 체결마다 다시 계산한다.

use std::{
    collections::HashMap,
    io::{IsTerminal, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use tokio::time::interval;
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::live::{Background, Event, Live};
use tossinvest_brokers::public::{naver, quotes};
use tossinvest_brokers::toss::{api_get, api_get_token, fetch_all};
use tossinvest_brokers::ws::{trade_declaration, MAX_SUBS_PER_CONN};
use tossinvest_core::file::{atomic_write, Kind};
use tossinvest_core::symbol::normalize_code;
use tossinvest_tui::text::fit_screen;

use crate::chart::term_size;

pub use tossinvest_core::watchlist::{
    load, load_market, market_path, split_codes, split_market, valid_code, Market, MAX_TOTAL,
};

mod pick_live;
mod pick_notify;
pub mod picks;
mod row;

pub use row::{apply_trade, build_row, merge_rest, new_session, parse_daily, sort_rows, Daily};
pub use tossinvest_analytics::tech::{Tech, MA_PERIOD};
pub use tossinvest_tui::watch::{fit_height, footnote, render_table, Row};

const MAX_PRICE_SYMBOLS: usize = 200; // GET /api/v1/prices 다건 조회 한도
const DEFAULT_EVERY_SECS: u64 = 60;
const MIN_EVERY_SECS: u64 = 5;
const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만
const BASE_REFRESH_SECS: u64 = 600;
const CANDLE_FETCH_CONCURRENCY: usize = 8;
const EPS_REFRESH_SECS: u64 = 3600; // EPS는 분기마다 바뀌므로 자주 받을 필요 없음
/// 일봉 요청 개수: 200일선에 필요한 만큼 (한 페이지 한도와 같음)
const DAILY_COUNT: usize = MA_PERIOD;
const DEFAULT_PICKS: usize = 10;
const MAX_PICKS: usize = 30;

pub const USAGE: &str = "\
사용법: toss-ticker watch [kr|us] [명령] [옵션]

  목록:
    kr (기본)                국내 시가총액 상위 30종목 (add/rm 하면 저장한 목록을 씀)
    us                       미국 시가총액 상위 30종목 (add/rm 하면 따로 저장됨)

  명령:
    (없음), show [종목...]   저장된 관심종목(또는 지정한 종목)의 시세를 한 번에 표시
    add <종목...>            관심종목에 추가 (이미 있으면 건너뜀)
    rm <종목...>             관심종목에서 삭제 (remove, del 도 가능)
    list                     저장된 종목만 출력 (시세 조회 안 함)
    clear                    목록 비우기
    reset                    저장한 목록을 지우고 기본 시가총액 상위 30으로 되돌림
    pick [--top N] [--dry-run] [--once]
                             증권사 추천 종목으로 관심종목 자동 편집 (네이버 증권 기준).
                             kr/us를 생략하면 국내·미국 목록을 모두 고침

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.

  옵션 (시세 표시):
    -s, --sort K     정렬: rate(등락률 높은 순) | code | name. 기본은 저장한 순서
    -e, --every S    REST로 전체를 다시 맞추는 주기(초, 기본 60, 최소 5)
    --once           한 번만 표시하고 끝냄 (파이프 출력이면 자동으로 한 번만)

  옵션 (pick):
    --top N          목록마다 추천 상위 N종목 (기본 10, 최대 30)
    --dry-run        무엇이 바뀌는지만 보고 저장하지 않음
    --once           한 번만 표시하고 끝냄 (파이프·예약 실행이면 자동으로 한 번만)
    --on-new 프로그램  새로 추천된 종목이 있으면 출처와 함께 그 프로그램의 표준 입력으로 넘김 (첫 줄 제목, 메일 발송 등)
    터미널에서는 현재가와 여력을 실시간 체결로 갱신합니다 (토스 키가 없으면 한 번만 표시)

  추천 기준: 국내는 최근 30일 리포트에서 증권사 2곳 이상이 매수 의견을 낸 종목 (많은 순),
           미국은 시가총액 상위 100종목 중 월가 평균 의견이 4점(매수) 이상인 종목 (높은 순).
           둘 다 평균 목표가가 현재가보다 15% 이상 높아야 함
  pick은 자기가 넣은 종목만 추천에서 빠질 때 지웁니다. 직접 add한 종목은 지우지 않고,
  rm으로 뺀 종목은 다시 추천돼도 넣지 않습니다 (다시 add하면 풀림. clear·reset은 이 기록도 지움)

  관심종목은 국내·미국을 합쳐 최대 90개입니다. add는 넘으면 거절하고, pick은 90개까지만 넣습니다

  EPS·PER: EPS는 네이버 증권에서 받은 최근 결산 기준, PER은 현재가 ÷ EPS (적자면 -)
  RSI(14)·RSI(30): 일봉 종가 14·30일 RSI (Wilder), 오늘 종가 자리에 현재가를 넣어 실시간 계산.
           현재가가 200일 이동평균보다 위면 빨간색, 아래면 파란색 (일봉이 200개 미만이면 색 없음)
  MA(5)·MA(30): 5일·30일 종가 이동평균 (오늘 종가 자리에 현재가). 현재가가 선 위면 빨강, 아래면 파랑

  실시간: 터미널에서 실행하면 웹소켓 체결을 받아 현재가·등락률·지표를 바로 고칩니다(최대 100종목).
          장 마감·휴장이면 체결이 오지 않으므로 최근 종가를 보여 줍니다.

  목록 파일: $TOSS_WATCHLIST_FILE 또는 ~/.config/toss/watchlist (한 줄에 한 종목, # 주석)
  호가까지 보려면 종목 없이 `toss-ticker`를 실행하세요 (관심종목의 체결·호가를 구독).

  예: toss-ticker watch add 005930 000660 AAPL NVDA
      toss-ticker watch -s rate
      toss-ticker watch show TSLA 035420 --once
      toss-ticker watch us -s rate";

// ───────────────────────── 목록 파일 ─────────────────────────

fn save(m: Market, codes: &[String]) -> Result<PathBuf> {
    let path = market_path(m).context("HOME을 알 수 없어 관심종목 파일 경로를 정할 수 없습니다")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("{} 만들기 실패", dir.display()))?;
    }
    let mut text = format!("# toss-ticker {} (한 줄에 한 종목)\n", m.title());
    for c in codes {
        text.push_str(c);
        text.push('\n');
    }
    atomic_write(&path, text, Kind::Data)?;
    Ok(path)
}

/// 추가: (새 목록, 실제로 추가된 종목)
pub fn add_codes(list: &[String], new: &[String]) -> (Vec<String>, Vec<String>) {
    let mut out = list.to_vec();
    let mut added = Vec::new();
    for c in new {
        if !out.contains(c) {
            out.push(c.clone());
            added.push(c.clone());
        }
    }
    (out, added)
}

/// 삭제: (새 목록, 실제로 삭제된 종목)
pub fn remove_codes(list: &[String], del: &[String]) -> (Vec<String>, Vec<String>) {
    let removed: Vec<String> = list.iter().filter(|c| del.contains(c)).cloned().collect();
    let out = list.iter().filter(|c| !del.contains(c)).cloned().collect();
    (out, removed)
}

// ───────────────────────── 옵션 ─────────────────────────

#[derive(Debug, PartialEq)]
pub enum Sort {
    Saved,
    Rate,
    Code,
    Name,
}

#[derive(Debug, PartialEq)]
pub enum Cmd {
    Show { codes: Vec<String>, sort: Sort, every: u64, once: bool },
    Add(Vec<String>),
    Remove(Vec<String>),
    List,
    Clear,
    Reset,
    Pick { top: usize, dry_run: bool, once: bool, on_new: Option<String> },
}

pub fn parse_args(args: &[String]) -> Result<Cmd> {
    let (sub, rest) = match args.first().map(String::as_str) {
        Some(
            s @ ("show" | "add" | "rm" | "remove" | "del" | "delete" | "list" | "ls" | "clear" | "reset" | "pick"),
        ) => (s, &args[1..]),
        _ => ("show", args),
    };
    let mut sort = Sort::Saved;
    let mut every = DEFAULT_EVERY_SECS;
    let mut once = false;
    let (mut top, mut dry_run, mut on_new) = (None, false, None);
    let mut codes: Vec<String> = Vec::new();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-s" | "--sort" => {
                sort = match value(a)?.to_lowercase().as_str() {
                    "rate" | "change" | "등락률" => Sort::Rate,
                    "code" | "symbol" | "종목" => Sort::Code,
                    "name" | "종목명" => Sort::Name,
                    "saved" | "none" => Sort::Saved,
                    s => bail!("--sort는 rate, code, name 중 하나: {s}"),
                }
            }
            "-e" | "--every" => {
                let s: u64 = value(a)?.parse().map_err(|_| anyhow!("--every는 숫자(초)"))?;
                every = s.max(MIN_EVERY_SECS);
            }
            "--once" => once = true,
            "--top" if sub == "pick" => {
                let n: usize = value(a)?.parse().map_err(|_| anyhow!("--top은 숫자"))?;
                if !(1..=MAX_PICKS).contains(&n) {
                    bail!("--top은 1~{MAX_PICKS}: {n}");
                }
                top = Some(n);
            }
            "--dry-run" if sub == "pick" => dry_run = true,
            "--on-new" if sub == "pick" => on_new = Some(value(a)?),
            s if s.starts_with('-') && s.len() > 1 => bail!("알 수 없는 옵션: {s}\n\n{USAGE}"),
            s => codes.extend(split_codes(s)),
        }
    }
    if let Some(bad) = codes.iter().find(|c| !valid_code(c)) {
        bail!("종목코드 형식이 아닙니다: {bad}");
    }
    let mut uniq: Vec<String> = Vec::new();
    for c in codes {
        if !uniq.contains(&c) {
            uniq.push(c);
        }
    }
    let codes = uniq;
    let needs_codes = |cmd: &str| -> Result<()> {
        if codes.is_empty() {
            bail!("{cmd}할 종목을 지정하세요\n\n{USAGE}");
        }
        Ok(())
    };
    let no_extra = || -> Result<()> {
        if let Some(c) = codes.first() {
            bail!("{sub}에는 종목을 쓰지 않습니다: {c}");
        }
        Ok(())
    };
    Ok(match sub {
        "show" => Cmd::Show { codes, sort, every, once },
        "add" => {
            needs_codes("추가")?;
            Cmd::Add(codes)
        }
        "list" | "ls" => {
            no_extra()?;
            Cmd::List
        }
        "clear" => {
            no_extra()?;
            Cmd::Clear
        }
        "reset" => {
            no_extra()?;
            Cmd::Reset
        }
        "pick" => {
            no_extra()?;
            Cmd::Pick { top: top.unwrap_or(DEFAULT_PICKS), dry_run, once: once || on_new.is_some(), on_new }
        }
        _ => {
            needs_codes("삭제")?;
            Cmd::Remove(codes)
        }
    })
}

// ───────────────────────── 시세 ─────────────────────────

struct Fetcher {
    http: reqwest::Client,
    auth: TokenCache,
    names: HashMap<String, String>,
    /// 종목별 일봉 요약과 받은 시각
    bases: HashMap<String, (Daily, Instant)>,
    /// 네이버 증권용 (토스 API 토큰을 쓰지 않음)
    naver: reqwest::Client,
    eps: HashMap<String, Option<f64>>,
    eps_at: Option<Instant>,
}

impl Fetcher {
    async fn fill_names(&mut self, codes: &[String]) {
        let missing: Vec<&str> = codes.iter().filter(|c| !self.names.contains_key(*c)).map(String::as_str).collect();
        if missing.is_empty() {
            return;
        }
        for chunk in missing.chunks(MAX_PRICE_SYMBOLS) {
            let joined = chunk.join(",");
            // 응답을 받았을 때만 없는 종목을 빈 이름으로 기록 (일시적 실패면 다음 갱신 때 다시 조회)
            if let Ok(list) = api_get(&self.http, &mut self.auth, "/api/v1/stocks", &[("symbols", &joined)]).await {
                for s in list.as_array().into_iter().flatten() {
                    if let (Some(sym), Some(name)) = (s["symbol"].as_str(), s["name"].as_str()) {
                        self.names.insert(normalize_code(sym), name.to_string());
                    }
                }
                for m in chunk {
                    self.names.entry(m.to_string()).or_default();
                }
            }
        }
    }

    /// 최근·직전 종가와 RSI·200일선용 일봉 200개.
    /// 일봉은 새 거래일이 시작될 때만 바뀌므로(오늘 봉 종가 자리는 현재가로 대신함) 받아 둔 일봉의 마지막 날짜보다
    /// 현재가 시각이 뒤인 종목만, 그것도 [`BASE_REFRESH_SECS`]가 지난 뒤에 다시 받는다.
    /// 다시 받다가 실패하면 이전 값을 그대로 둔다 (등락·RSI가 잠깐 비지 않게).
    async fn fill_bases(&mut self, codes: &[String], prices: &HashMap<String, Value>) {
        let refresh = Duration::from_secs(BASE_REFRESH_SECS);
        let due: Vec<String> = codes
            .iter()
            .filter(|c| match self.bases.get(*c) {
                None => true,
                Some((d, at)) => at.elapsed() >= refresh && new_session(d, prices.get(*c)),
            })
            .cloned()
            .collect();
        if due.is_empty() {
            return;
        }
        let http = &self.http;
        let results = fetch_all(&mut self.auth, due, CANDLE_FETCH_CONCURRENCY, |code, token| async move {
            let n = DAILY_COUNT.to_string();
            let q = [("symbol", code.as_str()), ("interval", "1d"), ("count", n.as_str()), ("adjusted", "true")];
            api_get_token(http, &token, "/api/v1/candles", &q).await
        })
        .await;
        let now = Instant::now();
        for (code, result) in results {
            if let Ok(r) = result {
                let d = parse_daily(&r);
                if d.last.is_some() {
                    self.bases.insert(code, (d, now));
                }
            }
        }
    }

    /// 다시 받을 EPS 목록. 1시간마다 전부, 그 사이에는 아직 못 받은 종목만.
    /// 다시 받다가 실패한 종목은 이전 값을 그대로 둔다
    fn eps_due(&mut self, codes: &[String]) -> Vec<String> {
        let all = self.eps_at.is_none_or(|t| t.elapsed() > Duration::from_secs(EPS_REFRESH_SECS));
        if all {
            self.eps_at = Some(Instant::now());
        }
        codes.iter().filter(|c| all || !self.eps.contains_key(*c)).cloned().collect()
    }

    /// 토스 API 쪽: 현재가 → 이름 → 일봉. (현재가 응답, 현재가 조회 에러)
    async fn fetch_toss(&mut self, codes: &[String]) -> (HashMap<String, Value>, Option<String>) {
        let mut prices: HashMap<String, Value> = HashMap::new();
        let mut price_err = None;
        for chunk in codes.chunks(MAX_PRICE_SYMBOLS) {
            let joined = chunk.join(",");
            match api_get(&self.http, &mut self.auth, "/api/v1/prices", &[("symbols", &joined)]).await {
                Ok(result) => {
                    for item in result.as_array().into_iter().flatten() {
                        if let Some(sym) = item["symbol"].as_str() {
                            prices.insert(normalize_code(sym), item.clone());
                        }
                    }
                }
                Err(e) => price_err = Some(format!("{e:#}")),
            }
        }
        self.fill_names(codes).await;
        self.fill_bases(codes, &prices).await;
        (prices, price_err)
    }

    /// (행, 현재가 조회 에러). 현재가가 없거나 조회가 실패한 종목은 최근 일봉 종가로 대신 채운다.
    async fn rows(&mut self, codes: &[String]) -> Result<(Vec<Row>, Option<String>)> {
        // EPS(네이버)는 토스 토큰과 상관없으므로 토스 조회와 동시에
        let eps_due = self.eps_due(codes);
        let naver = self.naver.clone();
        let eps_fut = async move {
            if eps_due.is_empty() {
                Vec::new()
            } else {
                naver::fetch_many(&naver, &eps_due).await
            }
        };
        let (eps, (prices, price_err)) = tokio::join!(eps_fut, self.fetch_toss(codes));
        self.eps.extend(eps);
        let rows: Vec<Row> = codes
            .iter()
            .map(|c| {
                let mut r = build_row(c, self.names.get(c), prices.get(c), self.bases.get(c).map(|(d, _)| d));
                r.eps = self.eps.get(c).copied().flatten();
                r
            })
            .collect();
        if rows.iter().all(|r| r.price.is_none()) {
            if let Some(e) = price_err {
                bail!("{e}");
            }
        }
        Ok((rows, price_err))
    }
}

// ───────────────────────── 실행 ─────────────────────────

/// 조회가 필요 없는 명령(add/rm/list/clear/reset)을 처리. 처리했으면 true
pub fn run_local(cmd: &Cmd, m: Market) -> Result<bool> {
    match cmd {
        Cmd::Show { codes, .. } => {
            if codes.is_empty() && load_market(m)?.is_empty() {
                bail!("관심종목이 비어 있습니다. `toss-ticker watch add 005930 AAPL`로 추가하세요.");
            }
            return Ok(false);
        }
        Cmd::Pick { .. } => return Ok(false),
        Cmd::Add(codes) => {
            let list = load_market(m)?;
            let other = load_market(m.other())?.len();
            let (after, added) = add_codes(&list, codes);
            if !added.is_empty() && after.len() + other > MAX_TOTAL {
                bail!(
                    "관심종목은 국내·미국을 합쳐 최대 {MAX_TOTAL}개입니다 (지금 {}개, 추가하려는 종목 {}개). `watch rm`으로 줄인 뒤 다시 추가하세요",
                    list.len() + other,
                    added.len()
                );
            }
            let list = after;
            let path = save(m, &list)?;
            picks::note_user_edit(m, |s| s.user_added(codes))?;
            if added.is_empty() {
                println!("이미 모두 관심종목에 있습니다.");
            } else {
                println!("추가: {}", added.join(", "));
            }
            println!("관심종목 {}개 ({})", list.len(), path.display());
        }
        Cmd::Remove(codes) => {
            let list = load_market(m)?;
            let (list, removed) = remove_codes(&list, codes);
            if removed.is_empty() {
                println!("관심종목에 없는 종목입니다: {}", codes.join(", "));
                return Ok(true);
            }
            let path = save(m, &list)?;
            picks::note_user_edit(m, |s| s.user_removed(&removed))?;
            println!("삭제: {}", removed.join(", "));
            println!("관심종목 {}개 ({})", list.len(), path.display());
        }
        Cmd::List => {
            let list = load_market(m)?;
            if list.is_empty() {
                println!("관심종목이 비어 있습니다. `toss-ticker watch add 005930 AAPL`로 추가하세요.");
            } else {
                for c in &list {
                    println!("{c}");
                }
            }
        }
        Cmd::Clear => {
            let path = save(m, &[])?;
            picks::forget(m)?;
            println!("관심종목을 비웠습니다 ({})", path.display());
        }
        Cmd::Reset => {
            let path = market_path(m).context("HOME을 알 수 없어 관심종목 파일 경로를 정할 수 없습니다")?;
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("{} 삭제 실패", path.display())),
            }
            picks::forget(m)?;
            println!(
                "기본 목록(시가총액 상위 {}종목)으로 되돌렸습니다 ({} 삭제)",
                load_market(m)?.len(),
                path.display()
            );
        }
    }
    Ok(true)
}

pub async fn run(cmd: Cmd, m: Market, auth: TokenCache) -> Result<()> {
    let Cmd::Show { codes, sort, every, once } = cmd else { return Ok(()) };
    let codes = if codes.is_empty() { load_market(m)? } else { codes };
    let title = m.title();
    if codes.is_empty() {
        bail!("관심종목이 비어 있습니다. `toss-ticker watch add 005930 AAPL`로 추가하세요.");
    }
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let once = once || !tty;
    let mut f = Fetcher {
        http: tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?,
        auth,
        names: HashMap::new(),
        bases: HashMap::new(),
        naver: quotes::client()?,
        eps: HashMap::new(),
        eps_at: None,
    };
    let (dim, bold, rst) = if color { ("\x1b[2m", "\x1b[1m", "\x1b[0m") } else { ("", "", "") };
    if once {
        let (mut rows, warn) = f.rows(&codes).await?;
        sort_rows(&mut rows, &sort);
        println!("{bold}{title} {}개{rst}\n", rows.len());
        print!("{}", render_table(&rows, color));
        print!("{}", footnote(&rows, warn.as_deref()));
        return Ok(());
    }

    // ── 실시간: REST로 시작값(장 마감이면 종가)을 채우고 웹소켓 체결로 바로 갱신 ──
    // 체결만 구독하므로 연결당 100종목까지. 나머지 종목과 등락 기준은 REST 재동기화로 갱신.
    let live_codes: Vec<String> = codes.iter().take(MAX_SUBS_PER_CONN).cloned().collect();
    let mut rows: Vec<Row> = Vec::new();
    let mut note = String::new();
    let mut rest_status = String::new();
    let mut sub_status = String::new();
    let mut last_trade: Option<String> = None;
    let mut live = Live::new(trade_declaration("watch-1", &live_codes))
        .waiting_text("실시간 연결됨 · 체결 대기 중 (장 시간이 아니면 체결이 오지 않음)")
        .fallback(format!(" (REST {every}초 갱신은 계속)"));
    let mut dirty = true;
    let mut frame = interval(Duration::from_millis(FRAME_MS));
    let mut resync = interval(Duration::from_secs(every)); // 첫 tick 즉시 → 시작값 조회
    let mut rest = Background::new(f);
    let mut size = term_size(); // SIGWINCH 때만 다시 읽으므로 프레임마다 물어도 됨
    print!("\x1b[?25l\x1b[2J"); // 커서 숨김 (종료 시 main에서 복구)

    loop {
        // REST 조회가 토큰 캐시를 빌려 간 동안에는 재연결을 미룬다 (조회가 끝나면 곧바로)
        if let Some(f) = rest.state() {
            if live.ensure(&mut f.auth).await.is_some() {
                dirty = true;
            }
        }

        tokio::select! {
            _ = frame.tick() => {
                if dirty {
                    let mut shown = rows.clone();
                    sort_rows(&mut shown, &sort);
                    let status = live.status();
                    let live_s = match &last_trade {
                        Some(t) => format!("● 실시간 · 마지막 체결 {}", t.get(11..19).unwrap_or(t)),
                        None => format!("○ {status}"),
                    };
                    let mut screen = format!(
                        "{bold}토스증권 {title} {}개{rst}   {dim}{live_s} · REST 재동기화 {every}초 · Ctrl+C 종료{rst}\n",
                        codes.len()
                    );
                    if last_trade.is_some() && !status.starts_with("실시간") {
                        screen += &format!("{dim}{status}{rst}\n");
                    }
                    for s in [&sub_status, &rest_status] {
                        if !s.is_empty() {
                            screen += &format!("{dim}{s}{rst}\n");
                        }
                    }
                    if codes.len() > live_codes.len() {
                        screen += &format!(
                            "{dim}앞의 {}종목만 실시간, 나머지는 REST {every}초 갱신 (연결당 구독 한도){rst}\n",
                            live_codes.len()
                        );
                    }
                    screen += "\n";
                    screen += &render_table(&shown, color);
                    screen += &note;
                    // 덮어쓰기로 다시 그리되, 터미널보다 넓거나 긴 줄은 잘라 자동 줄바꿈·스크롤이 없게 한다
                    // (줄바꿈·스크롤이 생기면 \x1b[H가 맨 위가 아니게 되어 화면이 겹겹이 쌓인다)
                    let new_size = term_size();
                    if new_size != size {
                        size = new_size;
                        print!("\x1b[2J");
                    }
                    let screen = fit_height(&screen, size.1, dim, rst);
                    let body = fit_screen(&screen, size.0, size.1);
                    let mut out = std::io::stdout().lock();
                    let _ = write!(out, "\x1b[?2026h\x1b[H{body}\x1b[J\x1b[?2026l");
                    let _ = out.flush();
                    dirty = false;
                }
            }
            _ = resync.tick() => {
                // 몇 초 걸릴 수 있으므로 별도 태스크에서 (그동안 체결 반영·화면 갱신은 계속). 이전 조회가 아직이면 건너뜀
                let codes = codes.clone();
                rest.start(move |mut f| async move {
                    let r = f.rows(&codes).await;
                    (f, r)
                });
            }
            r = rest.done() => {
                match r {
                    Ok((fresh, warn)) => {
                        rows = merge_rest(&rows, fresh);
                        note = footnote(&rows, warn.as_deref());
                        rest_status.clear();
                    }
                    Err(e) => rest_status = format!("REST 갱신 실패: {e:#}"),
                }
                dirty = true;
            }
            ev = live.next() => {
                match ev {
                    Event::Message { topic, data } => {
                        if let Some(ts) = apply_trade(&mut rows, &topic, &data) {
                            last_trade = Some(ts);
                            note = footnote(&rows, None);
                        }
                    }
                    Event::Rejected(rej) => {
                        sub_status = format!("일부 실시간 구독 거부: {} — 해당 종목은 REST로만 갱신", Value::Array(rej));
                    }
                    Event::Idle => continue,
                    _ => {}
                }
                dirty = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tossinvest_core::watchlist::{parse_list, KR_TOP30, US_TOP30};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }
    fn args(a: &str) -> Result<Cmd> {
        parse_args(&a.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn list_file_parses_comments_case_and_dups() {
        let t = "# 관심종목\n005930\naapl  # 애플\n\nNVDA, 000660\nAAPL\n";
        assert_eq!(parse_list(t), s(&["005930", "AAPL", "NVDA", "000660"]));
    }

    #[test]
    fn market_prefix_selects_list() {
        let a = s(&["US", "-s", "rate"]);
        assert_eq!(split_market(&a), (Market::Us, &a[1..]));
        let a = s(&["kr", "list"]);
        assert_eq!(split_market(&a), (Market::Kr, &a[1..]));
        let a = s(&["AAPL"]);
        assert_eq!(split_market(&a), (Market::Kr, &a[..]));
        assert_eq!(US_TOP30.len(), 30);
        assert_eq!(KR_TOP30.len(), 30);
        for list in [US_TOP30, KR_TOP30] {
            for (i, c) in list.iter().enumerate() {
                assert!(valid_code(c), "{c}");
                assert!(!list[..i].contains(c), "중복 {c}");
            }
        }
    }

    #[test]
    fn add_and_remove_keep_order() {
        let l = s(&["005930", "AAPL"]);
        let (l, added) = add_codes(&l, &s(&["AAPL", "TSLA"]));
        assert_eq!(l, s(&["005930", "AAPL", "TSLA"]));
        assert_eq!(added, s(&["TSLA"]));
        let (l, removed) = remove_codes(&l, &s(&["AAPL", "MSFT"]));
        assert_eq!(l, s(&["005930", "TSLA"]));
        assert_eq!(removed, s(&["AAPL"]));
    }

    #[test]
    fn args_default_to_show_and_split_commas() {
        assert_eq!(args("").unwrap(), Cmd::Show { codes: vec![], sort: Sort::Saved, every: 60, once: false });
        assert_eq!(
            args("show aapl,005930 -s rate -e 1 --once").unwrap(),
            Cmd::Show { codes: s(&["AAPL", "005930"]), sort: Sort::Rate, every: 5, once: true }
        );
        assert_eq!(args("add tsla 005930 TSLA").unwrap(), Cmd::Add(s(&["TSLA", "005930"])));
        assert_eq!(args("rm nvda").unwrap(), Cmd::Remove(s(&["NVDA"])));
        assert_eq!(args("list").unwrap(), Cmd::List);
        assert_eq!(args("pick").unwrap(), Cmd::Pick { top: 10, dry_run: false, once: false, on_new: None });
        assert_eq!(
            args("pick --top 5 --dry-run --once").unwrap(),
            Cmd::Pick { top: 5, dry_run: true, once: true, on_new: None }
        );
        assert_eq!(
            args("pick --on-new /bin/x").unwrap(),
            Cmd::Pick { top: 10, dry_run: false, once: true, on_new: Some("/bin/x".into()) }
        );
        assert!(args("pick NVDA").is_err() && args("pick --top 0").is_err() && args("show --top 5").is_err());
        assert!(args("add").is_err());
        assert!(args("clear AAPL").is_err());
        assert!(args("add AA$PL").is_err());
        assert!(args("-s bogus").is_err());
    }

    #[test]
    fn trade_declaration_has_only_trades() {
        let d = trade_declaration("watch-1", &s(&["005930", "AAPL"]));
        assert!(d.contains("trade:kr") && d.contains("trade:us"));
        assert!(!d.contains("orderbook"));
    }
}

//! `toss-ticker watch`: 관심종목 워치리스트를 저장해 두고 시세를 한 번에 조회
//!
//! 목록은 텍스트 파일 한 줄에 한 종목 ($TOSS_WATCHLIST_FILE, 없으면 ~/.config/toss/watchlist).
//! 현재가는 REST GET /api/v1/prices 한 번(최대 200종목)으로 받고, 응답에 전일 대비가 없어서
//! 종목별 일봉 2개(GET /api/v1/candles)로 직전 종가를 구해 등락을 계산한다(10분마다 다시 받음).
//! 휴장·장 마감 등으로 현재가가 안 오면 최근 일봉 종가로 대신 표시한다.
//! 종목명은 GET /api/v1/stocks로 한 번만 조회.

use std::{
    collections::HashMap,
    io::IsTerminal,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use tokio::time::sleep;
use toss_ticker::{is_kr, normalize_code, TokenCache};

use crate::chart::fmt_price;
use crate::rank::api_get;

const MAX_PRICE_SYMBOLS: usize = 200; // GET /api/v1/prices 다건 조회 한도
const MAX_WATCH: usize = 200;
const DEFAULT_EVERY_SECS: u64 = 10;
const MIN_EVERY_SECS: u64 = 3;
const BASE_REFRESH_SECS: u64 = 600;

pub const USAGE: &str = "\
사용법: toss-ticker watch [명령] [옵션]

  명령:
    (없음), show [종목...]   저장된 관심종목(또는 지정한 종목)의 시세를 한 번에 표시
    add <종목...>            관심종목에 추가 (이미 있으면 건너뜀)
    rm <종목...>             관심종목에서 삭제 (remove, del 도 가능)
    list                     저장된 종목만 출력 (시세 조회 안 함)
    clear                    목록 비우기

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.

  옵션 (시세 표시):
    -s, --sort K     정렬: rate(등락률 높은 순) | code | name. 기본은 저장한 순서
    -e, --every S    갱신 주기(초, 기본 10, 최소 3)
    --once           한 번만 표시하고 끝냄 (파이프 출력이면 자동으로 한 번만)

  목록 파일: $TOSS_WATCHLIST_FILE 또는 ~/.config/toss/watchlist (한 줄에 한 종목, # 주석)
  실시간 체결·호가로 보려면 종목 없이 `toss-ticker`를 실행하세요 (관심종목을 구독).

  예: toss-ticker watch add 005930 000660 AAPL NVDA
      toss-ticker watch -s rate
      toss-ticker watch show TSLA 035420 --once";

// ───────────────────────── 목록 파일 ─────────────────────────

pub fn watchlist_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TOSS_WATCHLIST_FILE") {
        if !p.is_empty() {
            return Some(p.into());
        }
    }
    std::env::var("HOME")
        .ok()
        .map(|h| std::path::Path::new(&h).join(".config/toss/watchlist"))
}

/// 파일 내용 → 종목 목록 (빈 줄·# 주석 무시, 정규화, 중복 제거, 순서 유지)
pub fn parse_list(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("");
        for c in split_codes(line) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

/// "005930,aapl  NVDA" → ["005930", "AAPL", "NVDA"]
pub fn split_codes(s: &str) -> Vec<String> {
    s.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|c| !c.is_empty())
        .map(normalize_code)
        .collect()
}

pub fn valid_code(c: &str) -> bool {
    !c.is_empty()
        && c.len() <= 20
        && c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '-')
}

/// 저장된 관심종목 (파일이 없으면 빈 목록)
pub fn load() -> Result<Vec<String>> {
    let Some(path) = watchlist_path() else { return Ok(Vec::new()) };
    match std::fs::read_to_string(&path) {
        Ok(t) => Ok(parse_list(&t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("{} 읽기 실패", path.display())),
    }
}

fn save(codes: &[String]) -> Result<PathBuf> {
    let path = watchlist_path().context("HOME을 알 수 없어 관심종목 파일 경로를 정할 수 없습니다")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("{} 만들기 실패", dir.display()))?;
    }
    let mut text = String::from("# toss-ticker 관심종목 (한 줄에 한 종목)\n");
    for c in codes {
        text.push_str(c);
        text.push('\n');
    }
    std::fs::write(&path, text).with_context(|| format!("{} 저장 실패", path.display()))?;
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
}

pub fn parse_args(args: &[String]) -> Result<Cmd> {
    let (sub, rest) = match args.first().map(String::as_str) {
        Some(s @ ("show" | "add" | "rm" | "remove" | "del" | "delete" | "list" | "ls" | "clear")) => {
            (s, &args[1..])
        }
        _ => ("show", args),
    };
    let mut sort = Sort::Saved;
    let mut every = DEFAULT_EVERY_SECS;
    let mut once = false;
    let mut codes: Vec<String> = Vec::new();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| anyhow!("{name} 값이 필요합니다\n\n{USAGE}"))
        };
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
        _ => {
            needs_codes("삭제")?;
            Cmd::Remove(codes)
        }
    })
}

// ───────────────────────── 시세 ─────────────────────────

#[derive(Debug, Clone, Default)]
pub struct Row {
    pub code: String,
    pub name: String,
    pub price: Option<f64>,
    pub base: Option<f64>,
    pub currency: String,
    pub ts: String,
    /// 현재가 API에 없어서 최근 일봉 종가로 대신 표시함
    pub from_close: bool,
}

impl Row {
    pub fn krw(&self) -> bool {
        if self.currency.is_empty() {
            is_kr(&self.code)
        } else {
            self.currency == "KRW"
        }
    }
    pub fn change(&self) -> Option<(f64, f64)> {
        let (p, b) = (self.price?, self.base?);
        if b == 0.0 {
            return None;
        }
        Some((p - b, (p - b) / b))
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64())
}

/// 일봉 2개(최신이 먼저)에서 얻는 값: 최근 종가·시각과 그 직전 거래일 종가
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Daily {
    pub last: Option<(f64, String)>,
    pub prev: Option<f64>,
}

pub fn parse_daily(candles_result: &Value) -> Daily {
    let c = &candles_result["candles"];
    Daily {
        last: num(&c[0]["closePrice"])
            .map(|p| (p, c[0]["timestamp"].as_str().unwrap_or("").to_string())),
        prev: num(&c[1]["closePrice"]),
    }
}

pub fn sort_rows(rows: &mut [Row], sort: &Sort) {
    match sort {
        Sort::Saved => {}
        Sort::Code => rows.sort_by(|a, b| a.code.cmp(&b.code)),
        Sort::Name => rows.sort_by(|a, b| {
            let k = |r: &Row| if r.name.is_empty() { r.code.clone() } else { r.name.clone() };
            k(a).cmp(&k(b))
        }),
        Sort::Rate => rows.sort_by(|a, b| {
            let r = |x: &Row| x.change().map(|c| c.1).unwrap_or(f64::NEG_INFINITY);
            r(b).partial_cmp(&r(a)).unwrap_or(std::cmp::Ordering::Equal)
        }),
    }
}

/// 한글은 터미널에서 2칸
fn width(s: &str) -> usize {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}
fn right(s: &str, n: usize) -> String {
    format!("{}{s}", " ".repeat(n.saturating_sub(width(s))))
}
fn left(s: &str, n: usize) -> String {
    format!("{s}{}", " ".repeat(n.saturating_sub(width(s))))
}
/// 폭을 넘는 이름은 자름
fn clip(s: &str, n: usize) -> String {
    if width(s) <= n {
        return s.to_string();
    }
    let mut out = String::new();
    for c in s.chars() {
        if width(&out) + width(&c.to_string()) > n.saturating_sub(1) {
            break;
        }
        out.push(c);
    }
    out + "…"
}

/// 표 본문 (제목줄 제외). color=false면 ANSI 코드 없음
pub fn render_table(rows: &[Row], color: bool) -> String {
    let (red, blue, rst) = if color { ("\x1b[31m", "\x1b[34m", "\x1b[0m") } else { ("", "", "") };
    let mut out = format!(
        "{} {} {} {} {}  {}\n",
        left("종목", 8),
        left("종목명", 20),
        right("현재가", 12),
        right("전일대비", 12),
        right("등락률", 9),
        "시각"
    );
    out += &"-".repeat(78);
    out += "\n";
    for r in rows {
        let krw = r.krw();
        let price = r.price.map(|p| fmt_price(p, krw)).unwrap_or_else(|| "-".into());
        let (chg, rate, c) = match r.change() {
            Some((d, rt)) => {
                let c = if d > 0.0 { red } else if d < 0.0 { blue } else { "" };
                let arrow = if d > 0.0 { "▲" } else if d < 0.0 { "▼" } else { " " };
                (format!("{arrow}{}", fmt_price(d.abs(), krw)), format!("{:+.2}%", rt * 100.0), c)
            }
            None => ("-".into(), "-".into(), ""),
        };
        let price = if !krw && r.price.is_some() { format!("${price}") } else { price };
        let ts = if r.from_close {
            format!("{} 종가", r.ts.get(..10).unwrap_or(&r.ts))
        } else {
            r.ts.get(11..19).unwrap_or(&r.ts).to_string()
        };
        out += &format!(
            "{} {} {c}{} {} {}{rst}  {ts}\n",
            left(&r.code, 8),
            left(&clip(&r.name, 20), 20),
            right(&price, 12),
            right(&chg, 12),
            right(&rate, 9),
        );
    }
    out
}

struct Fetcher {
    http: reqwest::Client,
    auth: TokenCache,
    names: HashMap<String, String>,
    bases: HashMap<String, Daily>,
    bases_at: Option<Instant>,
}

impl Fetcher {
    async fn fill_names(&mut self, codes: &[String]) {
        let missing: Vec<&str> =
            codes.iter().filter(|c| !self.names.contains_key(*c)).map(String::as_str).collect();
        if missing.is_empty() {
            return;
        }
        for chunk in missing.chunks(MAX_PRICE_SYMBOLS) {
            let joined = chunk.join(",");
            if let Ok(list) = api_get(&self.http, &mut self.auth, "/api/v1/stocks", &[("symbols", &joined)]).await {
                for s in list.as_array().into_iter().flatten() {
                    if let (Some(sym), Some(name)) = (s["symbol"].as_str(), s["name"].as_str()) {
                        self.names.insert(normalize_code(sym), name.to_string());
                    }
                }
            }
            for m in chunk {
                self.names.entry(m.to_string()).or_default();
            }
        }
    }

    /// 최근·직전 종가. 10분마다 다시 받음 (실패한 종목은 등락 없이 표시)
    async fn fill_bases(&mut self, codes: &[String]) {
        let stale = self.bases_at.map_or(true, |t| t.elapsed() > Duration::from_secs(BASE_REFRESH_SECS));
        if stale {
            self.bases.clear();
            self.bases_at = Some(Instant::now());
        }
        for c in codes {
            if self.bases.contains_key(c) {
                continue;
            }
            let q = [("symbol", c.as_str()), ("interval", "1d"), ("count", "2"), ("adjusted", "true")];
            if let Ok(r) = api_get(&self.http, &mut self.auth, "/api/v1/candles", &q).await {
                let d = parse_daily(&r);
                if d.last.is_some() {
                    self.bases.insert(c.clone(), d);
                }
            }
        }
    }

    /// (행, 현재가 조회 에러). 현재가가 없거나 조회가 실패한 종목은 최근 일봉 종가로 대신 채운다.
    async fn rows(&mut self, codes: &[String]) -> Result<(Vec<Row>, Option<String>)> {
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
        self.fill_bases(codes).await;
        let rows: Vec<Row> = codes
            .iter()
            .map(|c| {
                build_row(c, self.names.get(c), prices.get(c), self.bases.get(c))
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

/// 현재가 응답 항목 + 일봉 → 한 줄. 현재가가 없으면(휴장·조회 실패) 최근 종가로 대신 채움
pub fn build_row(code: &str, name: Option<&String>, price: Option<&Value>, daily: Option<&Daily>) -> Row {
    let mut r = Row {
        code: code.to_string(),
        name: name.cloned().unwrap_or_default(),
        price: price.and_then(|p| num(&p["lastPrice"])),
        currency: price.and_then(|p| p["currency"].as_str()).unwrap_or("").to_string(),
        ts: price.and_then(|p| p["timestamp"].as_str()).unwrap_or("").to_string(),
        ..Default::default()
    };
    if let Some(d) = daily {
        r.base = d.prev;
        if r.price.is_none() {
            if let Some((p, ts)) = &d.last {
                r.price = Some(*p);
                r.ts = ts.clone();
                r.from_close = true;
            }
        }
    }
    r
}

// ───────────────────────── 실행 ─────────────────────────

/// 시세 조회가 필요 없는 명령(add/rm/list/clear)을 처리. 처리했으면 true
pub fn run_local(cmd: &Cmd) -> Result<bool> {
    match cmd {
        Cmd::Show { codes, .. } => {
            if codes.is_empty() && load()?.is_empty() {
                bail!("관심종목이 비어 있습니다. `toss-ticker watch add 005930 AAPL`로 추가하세요.");
            }
            return Ok(false);
        }
        Cmd::Add(codes) => {
            let list = load()?;
            if list.len() + codes.len() > MAX_WATCH {
                let (after, _) = add_codes(&list, codes);
                if after.len() > MAX_WATCH {
                    bail!("관심종목은 최대 {MAX_WATCH}개까지 저장할 수 있습니다");
                }
            }
            let (list, added) = add_codes(&list, codes);
            let path = save(&list)?;
            if added.is_empty() {
                println!("이미 모두 관심종목에 있습니다.");
            } else {
                println!("추가: {}", added.join(", "));
            }
            println!("관심종목 {}개 ({})", list.len(), path.display());
        }
        Cmd::Remove(codes) => {
            let list = load()?;
            let (list, removed) = remove_codes(&list, codes);
            if removed.is_empty() {
                println!("관심종목에 없는 종목입니다: {}", codes.join(", "));
                return Ok(true);
            }
            let path = save(&list)?;
            println!("삭제: {}", removed.join(", "));
            println!("관심종목 {}개 ({})", list.len(), path.display());
        }
        Cmd::List => {
            let list = load()?;
            if list.is_empty() {
                println!("관심종목이 비어 있습니다. `toss-ticker watch add 005930 AAPL`로 추가하세요.");
            } else {
                for c in &list {
                    println!("{c}");
                }
            }
        }
        Cmd::Clear => {
            let path = save(&[])?;
            println!("관심종목을 비웠습니다 ({})", path.display());
        }
    }
    Ok(true)
}

/// 표 아래 안내: 종가로 대신한 종목, 시세를 못 받은 종목, 현재가 조회 에러
pub fn footnote(rows: &[Row], price_err: Option<&str>) -> String {
    let mut out = String::new();
    if rows.iter().any(|r| r.from_close) {
        out += "\n* 시각에 \"종가\"가 붙은 종목은 현재가가 없어 최근 일봉 종가로 표시 (휴장·장 마감)";
    }
    let missing: Vec<&str> = rows.iter().filter(|r| r.price.is_none()).map(|r| r.code.as_str()).collect();
    if !missing.is_empty() {
        out += &format!("\n* 시세를 받지 못한 종목: {} (종목코드 확인)", missing.join(", "));
    }
    if let Some(e) = price_err {
        out += &format!("\n* 현재가 조회 실패: {e}");
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

pub async fn run(cmd: Cmd, auth: TokenCache) -> Result<()> {
    let Cmd::Show { codes, sort, every, once } = cmd else { return Ok(()) };
    let codes = if codes.is_empty() { load()? } else { codes };
    if codes.is_empty() {
        bail!("관심종목이 비어 있습니다. `toss-ticker watch add 005930 AAPL`로 추가하세요.");
    }
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let once = once || !tty;
    let mut f = Fetcher {
        http: reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?,
        auth,
        names: HashMap::new(),
        bases: HashMap::new(),
        bases_at: None,
    };
    let (dim, bold, rst) = if color { ("\x1b[2m", "\x1b[1m", "\x1b[0m") } else { ("", "", "") };
    let mut last: Option<(Vec<Row>, String)> = None;
    loop {
        let result = f.rows(&codes).await;
        if once {
            let (mut rows, warn) = result?;
            sort_rows(&mut rows, &sort);
            println!("{bold}관심종목 {}개{rst}\n", rows.len());
            print!("{}", render_table(&rows, color));
            print!("{}", footnote(&rows, warn.as_deref()));
            return Ok(());
        }
        let status = match result {
            Ok((mut rows, warn)) => {
                sort_rows(&mut rows, &sort);
                let note = footnote(&rows, warn.as_deref());
                last = Some((rows, note));
                "갱신됨".to_string()
            }
            Err(e) => format!("조회 실패: {e:#}"),
        };
        let mut out = String::from("\x1b[2J\x1b[H");
        out += &format!(
            "{bold}토스증권 관심종목 {}개{rst}   {dim}{every}초마다 갱신 · {status} · Ctrl+C 종료{rst}\n\n",
            codes.len()
        );
        if let Some((rows, note)) = &last {
            out += &render_table(rows, color);
            out += note;
        }
        print!("{out}");
        sleep(Duration::from_secs(every)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(
            args("").unwrap(),
            Cmd::Show { codes: vec![], sort: Sort::Saved, every: 10, once: false }
        );
        assert_eq!(
            args("show aapl,005930 -s rate -e 1 --once").unwrap(),
            Cmd::Show { codes: s(&["AAPL", "005930"]), sort: Sort::Rate, every: 3, once: true }
        );
        assert_eq!(args("add tsla 005930 TSLA").unwrap(), Cmd::Add(s(&["TSLA", "005930"])));
        assert_eq!(args("rm nvda").unwrap(), Cmd::Remove(s(&["NVDA"])));
        assert_eq!(args("list").unwrap(), Cmd::List);
        assert!(args("add").is_err());
        assert!(args("clear AAPL").is_err());
        assert!(args("add AA$PL").is_err());
        assert!(args("-s bogus").is_err());
    }

    #[test]
    fn daily_has_last_and_prev_close() {
        let v = serde_json::json!({"candles": [
            {"closePrice": "56500", "timestamp": "2026-12-11T00:00:00+09:00"}, {"closePrice": "55800"}
        ]});
        let d = parse_daily(&v);
        assert_eq!(d.last, Some((56500.0, "2026-12-11T00:00:00+09:00".to_string())));
        assert_eq!(d.prev, Some(55800.0));
        assert_eq!(parse_daily(&serde_json::json!({"candles": [{"closePrice": "1"}]})).prev, None);
    }

    #[test]
    fn closed_market_falls_back_to_last_close() {
        let d = Daily { last: Some((56500.0, "2026-12-11T00:00:00+09:00".into())), prev: Some(55800.0) };
        let r = build_row("005930", None, None, Some(&d));
        assert_eq!(r.price, Some(56500.0));
        assert!(r.from_close);
        assert!(r.krw());
        let t = render_table(&[r.clone()], false);
        assert!(t.contains("2026-12-11 종가"), "{t}");
        assert!(t.contains("+1.25%"), "{t}");
        assert!(footnote(&[r], None).contains("종가"));
        // 현재가가 오면 그걸 쓰고 종가 표시는 안 함
        let p = serde_json::json!({"lastPrice": "57000", "currency": "KRW", "timestamp": "2026-12-14T09:00:01+09:00"});
        let r = build_row("005930", None, Some(&p), Some(&d));
        assert_eq!(r.price, Some(57000.0));
        assert!(!r.from_close);
        // 아무것도 없으면 빈 줄 + 안내
        let r = build_row("ZZZZ", None, None, None);
        assert!(footnote(&[r], Some("HTTP 500")).contains("ZZZZ"));
    }

    fn row(code: &str, price: f64, base: Option<f64>) -> Row {
        Row { code: code.into(), price: Some(price), base, ..Default::default() }
    }

    #[test]
    fn rate_sort_puts_unknown_last() {
        let mut rows = vec![row("A", 100.0, Some(100.0)), row("B", 90.0, None), row("C", 110.0, Some(100.0))];
        sort_rows(&mut rows, &Sort::Rate);
        let order: Vec<&str> = rows.iter().map(|r| r.code.as_str()).collect();
        assert_eq!(order, ["C", "A", "B"]);
    }

    #[test]
    fn table_formats_krw_and_usd() {
        let mut kr = row("005930", 56500.0, Some(55800.0));
        kr.name = "삼성전자".into();
        kr.currency = "KRW".into();
        kr.ts = "2026-12-12T15:30:00+09:00".into();
        let mut us = row("AAPL", 190.5, Some(195.0));
        us.currency = "USD".into();
        let t = render_table(&[kr, us, Row { code: "XYZ".into(), ..Default::default() }], false);
        assert!(t.contains("56,500"), "{t}");
        assert!(t.contains("▲700"), "{t}");
        assert!(t.contains("+1.25%"), "{t}");
        assert!(t.contains("15:30:00"), "{t}");
        assert!(t.contains("$190.50"), "{t}");
        assert!(t.contains("▼4.50"), "{t}");
        assert!(t.contains("-2.31%"), "{t}");
        assert!(!t.contains('\x1b'));
        // 한글 이름이 있어도 열이 맞는지: 각 데이터 줄에서 현재가 끝 위치가 같다
        let ends: Vec<usize> = t
            .lines()
            .skip(2)
            .take(2)
            .map(|l| {
                let before = &l[..l.find(if l.starts_with("AAPL") { "$190.50" } else { "56,500" }).unwrap()];
                width(before)
            })
            .collect();
        assert_eq!(ends[0] + "56,500".len(), ends[1] + "$190.50".len());
    }

    #[test]
    fn long_names_are_clipped() {
        let c = clip("아주아주아주긴종목이름입니다요", 20);
        assert!(width(&c) <= 20, "{c}");
        assert!(c.ends_with('…'));
    }
}

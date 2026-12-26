//! 실계좌 주문 공통 안전 규칙 (`toss-order`·`kiwoom-order` 공용). 정책 설명과 점검표는 `docs/order-safety.md`
//!
//! 두 CLI의 주문·취소는 모두 [`submit`]을 거친다:
//!
//! 1. 결과를 모르는 같은 종목·같은 방향의 주문이 기록에 남아 있으면 보내지 않는다
//! 2. 보내기 **전에** 주문 기록([`Journal`])에 남긴다. 못 남기면 주문하지 않는다 (취소는 진행)
//! 3. 한 번만 보낸다
//! 4. 결과([`Outcome`])를 접수·거절·미전송·불명으로 나눠 기록한다
//!
//! 불명으로 남은 주문은 사용자가 접수 여부를 확인하고 `resolve <번호>`로 풀어야 같은 주문을 다시 낼 수 있다.
//! 전송 도중 프로그램이 꺼져 결과 줄이 없는 주문도 불명과 똑같이 다룬다.

use std::future::Future;
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::order_lookup::{report, Lookup};

/// 지정가가 현재가와 이보다 더 차이나면 확인 화면에 경고
pub const MAX_PRICE_GAP: f64 = 0.10;

// ───────────────────────── 주문 전 검증 ─────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Buy,
    Sell,
    Cancel,
}

impl Action {
    pub fn ko(self) -> &'static str {
        match self {
            Action::Buy => "매수",
            Action::Sell => "매도",
            Action::Cancel => "취소",
        }
    }
}

/// 확인 화면에 경고를 띄울지 정하는 값. 조회하지 못한 값은 0이 아니라 None으로 둔다
#[derive(Debug, Clone, Copy)]
pub struct PreCheck {
    pub action: Action,
    /// 지정가 (시장가면 None)
    pub limit: Option<f64>,
    pub last: Option<f64>,
    /// 예상금액
    pub est: Option<f64>,
    /// 매수에 쓸 수 있는 금액
    pub cash: Option<f64>,
    /// 매도 수량 (금액 주문이면 None)
    pub qty: Option<f64>,
    /// 팔 수 있는 수량
    pub sellable: Option<f64>,
}

/// 확인 화면 경고: 가격 오입력, 금액·수량 초과, 그리고 확인에 필요한 값을 조회하지 못한 경우
pub fn warnings(c: &PreCheck) -> Vec<String> {
    let mut w = Vec::new();
    match (c.limit, c.last.filter(|l| *l > 0.0)) {
        (_, None) => w.push("현재가를 받지 못해 가격과 예상금액을 확인할 수 없습니다".into()),
        (Some(p), Some(l)) => {
            let gap = p / l - 1.0;
            if gap.abs() > MAX_PRICE_GAP {
                let how = if (c.action == Action::Buy) == (gap > 0.0) {
                    "바로 체결될 수 있습니다"
                } else {
                    "체결되지 않을 수 있습니다"
                };
                w.push(format!("지정가가 현재가와 {:+.1}% 차이납니다. {how} (가격 오입력 아닌지 확인)", gap * 100.0));
            }
        }
        _ => {}
    }
    match c.action {
        Action::Buy => match (c.est, c.cash) {
            (_, None) => w.push("주문가능금액을 조회하지 못했습니다".into()),
            (Some(e), Some(m)) if e > m => w.push("예상금액이 주문가능금액보다 큽니다".into()),
            _ => {}
        },
        Action::Sell => match (c.qty, c.sellable) {
            (_, None) => w.push("매도가능수량을 조회하지 못했습니다".into()),
            (Some(q), Some(h)) if q > h => w.push(format!("매도가능수량({h}주)보다 많이 팔려고 합니다")),
            _ => {}
        },
        Action::Cancel => {}
    }
    w
}

// ───────────────────────── 확인 ─────────────────────────

pub fn require_terminal() -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("표준입력이 터미널이 아니라 확인을 받을 수 없어 중단합니다. 터미널에서 직접 실행하세요.");
    }
    Ok(())
}

/// 터미널에서 `y`를 직접 입력해야 true. 확인을 생략하는 옵션은 일부러 두지 않는다
pub fn confirm(prompt: &str) -> Result<bool> {
    require_terminal()?;
    print!("\n{} [y/N] ", prompt.trim_start());
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(is_yes(&line))
}

fn is_yes(line: &str) -> bool {
    matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
}

// ───────────────────────── 결과 판정 ─────────────────────────

/// 주문 요청 하나의 결과. 확실한 근거가 없으면 `Unknown`이다
#[derive(Debug)]
pub enum Outcome {
    /// 접수됨 (주문번호. 취소처럼 번호가 없는 응답이면 빈 문자열)
    Accepted(String),
    /// 서버가 받아서 거절했다고 답함
    Rejected(Error),
    /// 서버에 닿지 않은 것이 확실함 (토큰 발급 실패, 연결 실패)
    NotSent(Error),
    /// 접수됐을 수 있음 (타임아웃, 끊김, 5xx, 해석할 수 없는 응답)
    Unknown(Error),
}

/// HTTP 오류 상태로 판정. `code`는 응답 본문의 오류 코드 (없으면 "").
/// 408과 5xx는 처리 도중 났을 수 있고, 409 `request-in-progress`는 앞 요청이 아직 처리 중이라는 뜻이다
pub fn from_status(status: u16, code: &str, e: Error) -> Outcome {
    match status {
        408 => Outcome::Unknown(e),
        409 if code == "request-in-progress" => Outcome::Unknown(e),
        400..=499 => Outcome::Rejected(e),
        _ => Outcome::Unknown(e),
    }
}

/// 응답을 받지 못한 오류로 판정. 연결 자체를 못 맺은 경우만 보내지 않은 것으로 본다
pub fn from_transport(e: Error) -> Outcome {
    let unsent = e.chain().filter_map(|c| c.downcast_ref::<reqwest::Error>()).any(|r| r.is_connect() || r.is_builder());
    if unsent {
        Outcome::NotSent(e)
    } else {
        Outcome::Unknown(e)
    }
}

// ───────────────────────── 주문 기록 ─────────────────────────

/// 보내려는 주문
#[derive(Debug, Clone)]
pub struct Intent {
    pub action: Action,
    /// 정규화한 종목코드 (거래소 표시 없이)
    pub symbol: String,
    /// 계좌를 구분할 수 있으면
    pub account: Option<i64>,
    /// 사람이 읽을 설명 ("지정가 70000 × 10주")
    pub summary: String,
    /// 보내는 본문 그대로 (인증 정보는 헤더에만 있어 들어가지 않음)
    pub body: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// 보내기 직전에 기록. 결과가 뒤따르지 않으면 불명으로 다룬다
    Sending,
    Accepted,
    Rejected,
    NotSent,
    Unknown,
    /// 사용자가 접수 여부를 확인하고 풀었음
    Resolved,
}

impl State {
    fn ko(self) -> &'static str {
        match self {
            State::Sending => "결과 기록 없음",
            State::Accepted => "접수",
            State::Rejected => "거절",
            State::NotSent => "미전송",
            State::Unknown => "불명",
            State::Resolved => "확인함",
        }
    }

    /// 접수됐는지 아직 모르는 상태
    fn is_open(self) -> bool {
        matches!(self, State::Sending | State::Unknown)
    }
}

/// 기록 파일 한 줄. 첫 줄(`sending`)에만 주문 내용이 있고, 뒤의 줄은 같은 `no`의 상태만 바꾼다
#[derive(Debug, Serialize, Deserialize)]
struct Line {
    no: u64,
    /// 유닉스 초
    at: u64,
    state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    order: Option<Order>,
    /// 주문번호 또는 오류
    #[serde(default, skip_serializing_if = "String::is_empty")]
    note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Order {
    action: Action,
    symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<i64>,
    summary: String,
    body: Value,
}

/// 접수 기록의 설명: 이 뒤에 주문번호가 온다
const ACCEPTED_NOTE: &str = "주문번호 ";

/// 주문 하나의 현재 상태
#[derive(Debug, Clone)]
pub struct Record {
    pub no: u64,
    pub at: u64,
    pub state: State,
    pub action: Action,
    pub symbol: String,
    pub account: Option<i64>,
    pub summary: String,
    pub body: Value,
    pub note: String,
}

impl Record {
    /// 접수된 주문이면 증권사 주문번호
    pub fn accepted_id(&self) -> Option<&str> {
        (self.state == State::Accepted).then(|| self.note.strip_prefix(ACCEPTED_NOTE)).flatten()
    }

    fn line(&self) -> String {
        let cid = self.body["clientOrderId"].as_str().map_or(String::new(), |c| format!("  clientOrderId {c}"));
        let note = if self.note.is_empty() { String::new() } else { format!("  {}", self.note.replace('\n', " ")) };
        format!(
            "#{}  {}  {} {} {}  [{}]{note}{cid}",
            self.no,
            kst(self.at),
            self.action.ko(),
            self.symbol,
            self.summary,
            self.state.ko()
        )
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// 유닉스 초 → 한국시간 "MM-DD hh:mm:ss"
fn kst(at: u64) -> String {
    let t = at as i64 + 9 * 3600;
    let (_, m, d) = crate::kiwoom::civil(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!("{m:02}-{d:02} {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// 주문 기록 파일 (JSON Lines, 덧붙이기만 함). 위치: `$ORDER_LOG_DIR`, 없으면 `~/.config/tossinvest/orders`
#[derive(Debug, Clone)]
pub struct Journal {
    /// 안내 문구에 쓰는 명령 이름 (`toss-order`)
    cmd: String,
    /// 접수 여부를 확인하는 방법
    check: String,
    path: PathBuf,
}

impl Journal {
    pub fn at(dir: &Path, cmd: &str, check: &str) -> Self {
        Self { cmd: cmd.into(), check: check.into(), path: dir.join(format!("{cmd}.jsonl")) }
    }

    pub fn from_env(cmd: &str, check: &str) -> Result<Self> {
        let dir = match std::env::var_os("ORDER_LOG_DIR").filter(|d| !d.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => {
                let home = std::env::var_os("HOME").context("HOME을 알 수 없습니다. ORDER_LOG_DIR을 지정하세요")?;
                Path::new(&home).join(".config/tossinvest/orders")
            }
        };
        Ok(Self::at(&dir, cmd, check))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 파일을 열고 잠근다. 두 창에서 동시에 주문해도 확인과 기록이 엇갈리지 않는다 (닫으면 풀림)
    fn open(&self) -> Result<std::fs::File> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).read(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        std::fs::create_dir_all(dir)
            .and_then(|_| opts.open(&self.path))
            .and_then(|f| f.lock().map(|_| f))
            .with_context(|| format!("주문 기록 파일 {}을(를) 열 수 없습니다", self.path.display()))
    }

    fn load(&self, f: &mut std::fs::File) -> Result<Vec<Record>> {
        let mut buf = Vec::new();
        f.seek(SeekFrom::Start(0))?;
        f.read_to_end(&mut buf).with_context(|| format!("{} 읽기 실패", self.path.display()))?;
        parse_records(&String::from_utf8_lossy(&buf))
            .with_context(|| format!("주문 기록 {}이(가) 손상됐습니다", self.path.display()))
    }

    fn append(&self, f: &mut std::fs::File, line: &Line) -> Result<()> {
        // 앞줄이 쓰다 만 채로 끝났으면 새 줄에서 시작한다
        let mut text = String::new();
        if f.seek(SeekFrom::End(0))? > 0 {
            f.seek(SeekFrom::End(-1))?;
            let mut last = [0u8];
            f.read_exact(&mut last)?;
            if last != *b"\n" {
                text.push('\n');
            }
        }
        text += &serde_json::to_string(line)?;
        text.push('\n');
        f.write_all(text.as_bytes())
            .and_then(|_| f.sync_data())
            .with_context(|| format!("주문 기록 {}에 쓰지 못했습니다", self.path.display()))
    }

    pub fn records(&self) -> Result<Vec<Record>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        self.load(&mut self.open()?)
    }

    /// 결과를 모르는 같은 종목·방향의 주문이 있으면 오류. 시세 조회나 확인 화면 전에 미리 불러 헛수고를 줄인다.
    /// 최종 확인은 [`submit`]이 잠금 안에서 다시 한다
    pub fn check(&self, account: Option<i64>, symbol: &str, actions: &[Action]) -> Result<()> {
        self.blocked(&self.records()?, account, symbol, actions)
    }

    fn blocked(&self, all: &[Record], account: Option<i64>, symbol: &str, actions: &[Action]) -> Result<()> {
        // 취소는 다시 보내도 주문이 늘지 않으므로 막지 않는다. 수량·가격이 달라도 중복일 수 있어 비교하지 않는다
        let open: Vec<&Record> = all
            .iter()
            .filter(|r| r.state.is_open() && r.action != Action::Cancel && actions.contains(&r.action))
            .filter(|r| r.symbol == symbol && r.account == account)
            .collect();
        let Some(first) = open.first() else { return Ok(()) };
        let list: String = open.iter().map(|r| format!("\n  {}", r.line())).collect();
        bail!(
            "결과를 확인하지 못한 같은 종목·방향의 주문이 있어 보내지 않았습니다.{list}\n  \
             1) 접수 여부 확인: {}\n  2) 확인했으면 기록 풀기: {} resolve {}",
            self.check,
            self.cmd,
            first.no
        )
    }

    /// 막힌 주문이 없는지 확인하고 '보내는 중'으로 기록. 기록 번호를 돌려준다
    fn begin(&self, i: &Intent) -> Result<u64> {
        let mut f = self.open()?;
        let all = self.load(&mut f)?;
        if i.action != Action::Cancel {
            self.blocked(&all, i.account, &i.symbol, &[i.action])?;
        }
        let no = all.iter().map(|r| r.no).max().unwrap_or(0) + 1;
        let order = Order {
            action: i.action,
            symbol: i.symbol.clone(),
            account: i.account,
            summary: i.summary.clone(),
            body: i.body.clone(),
        };
        self.append(&mut f, &Line { no, at: now(), state: State::Sending, order: Some(order), note: String::new() })?;
        Ok(no)
    }

    fn set(&self, no: u64, state: State, note: String) -> Result<()> {
        self.append(&mut self.open()?, &Line { no, at: now(), state, order: None, note })
    }

    /// `log [-n N]`: 최근 주문 기록
    pub fn print_log(&self, args: &[String]) -> Result<()> {
        let n = match args {
            [] => 20,
            [f, n] if f == "-n" => n.parse().map_err(|_| anyhow!("-n은 숫자: {n}"))?,
            _ => bail!("사용법: {} log [-n 개수]", self.cmd),
        };
        let all = self.records()?;
        println!("주문 기록 {}건 ({}, 한국시간)", all.len(), self.path.display());
        for r in &all[all.len().saturating_sub(n)..] {
            println!("  {}", r.line());
        }
        let open: Vec<_> = all.iter().filter(|r| r.state.is_open() && r.action != Action::Cancel).collect();
        if !open.is_empty() {
            println!("\n\x1b[33m접수 여부를 모르는 주문 {}건:\x1b[0m", open.len());
            for r in open {
                println!("  {}", r.line());
            }
            println!("  확인: {}\n  확인한 뒤: {} resolve <번호>", self.check, self.cmd);
        }
        Ok(())
    }

    /// `resolve <번호>`: 사용자가 접수 여부를 확인한 불명 주문을 푼다.
    ///
    /// `lookup`은 증권사 주문 내역 조회(읽기 전용)로, 결과를 기록 옆에 보여 주기만 한다. 조회가 실패해도
    /// 직접 확인한 사용자는 풀 수 있고, 맞는 주문을 찾아도 `ask`에 답하기 전에는 풀지 않는다
    pub async fn resolve(
        &self,
        args: &[String],
        lookup: impl AsyncFnOnce(Record) -> Result<Lookup>,
        ask: impl Fn(&str) -> Result<bool>,
    ) -> Result<()> {
        let [no] = args else {
            bail!("기록 번호가 필요합니다: {} resolve <번호> (`{} log`로 확인)", self.cmd, self.cmd)
        };
        let no: u64 = no.trim_start_matches('#').parse().map_err(|_| anyhow!("기록 번호는 숫자입니다: {no}"))?;
        let all = self.records()?;
        let r = all.iter().find(|r| r.no == no).ok_or_else(|| anyhow!("{no}번 기록이 없습니다"))?;
        if !r.state.is_open() {
            bail!("이미 결과가 있는 주문입니다: {}", r.line());
        }
        println!("  {}", r.line());
        println!("{}", report(r, &all, &lookup(r.clone()).await));
        println!("  직접 확인: {}", self.check);
        println!("  풀고 나면 같은 종목·방향의 주문을 다시 낼 수 있습니다. 이미 접수된 주문이면 중복 주문이 됩니다.");
        if !ask("접수됐는지 직접 확인했습니까?")? {
            println!("그대로 두었습니다.");
            return Ok(());
        }
        // 조회하고 묻는 사이 다른 창에서 결과가 기록됐을 수 있으므로, 잠근 채 다시 보고 쓴다
        let mut f = self.open()?;
        if let Some(r) = self.load(&mut f)?.iter().find(|r| r.no == no && !r.state.is_open()) {
            bail!("그 사이 결과가 기록됐습니다: {}", r.line());
        }
        self.append(&mut f, &Line { no, at: now(), state: State::Resolved, order: None, note: String::new() })?;
        println!("{no}번을 확인한 것으로 기록했습니다.");
        Ok(())
    }
}

fn parse_records(text: &str) -> Result<Vec<Record>> {
    let mut out: Vec<Record> = Vec::new();
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        // 쓰다 만 줄은 건너뛴다. '보내는 중' 줄이면 기록을 마치기 전이라 주문이 나가지 않았고,
        // 결과 줄이면 그 주문이 불명으로 남아 막힌다. 어느 쪽이든 안전하다
        let Ok(l) = serde_json::from_str::<Line>(l) else { continue };
        match (l.order, out.iter_mut().find(|r| r.no == l.no)) {
            (Some(o), None) => out.push(Record {
                no: l.no,
                at: l.at,
                state: l.state,
                action: o.action,
                symbol: o.symbol,
                account: o.account,
                summary: o.summary,
                body: o.body,
                note: l.note,
            }),
            (None, Some(r)) => {
                r.state = l.state;
                if !l.note.is_empty() {
                    r.note = l.note;
                }
            }
            (Some(_), Some(_)) => bail!("{}번이 두 번 나옵니다", l.no),
            (None, None) => bail!("{}번의 주문 내용이 없습니다", l.no),
        }
    }
    Ok(out)
}

// ───────────────────────── 전송 ─────────────────────────

/// 주문을 기록하고 한 번 보낸 뒤 결과를 기록한다. 접수되면 주문번호를 돌려준다.
///
/// `send`는 아직 시작하지 않은 요청이다. 막히거나 기록하지 못하면 한 번도 실행하지 않고 버린다
pub async fn submit(j: &Journal, intent: &Intent, send: impl Future<Output = Outcome>) -> Result<String> {
    let no = match j.begin(intent) {
        Ok(no) => Some(no),
        // 취소까지 막으면 남은 주문을 거둘 수 없으므로 알리기만 한다
        Err(e) if intent.action == Action::Cancel => {
            eprintln!("\x1b[33m주의: 취소를 기록하지 못했습니다 ({e:#})\x1b[0m");
            None
        }
        Err(e) => return Err(e.context("주문을 보내지 않았습니다")),
    };
    let outcome = send.await;
    let (state, note) = match &outcome {
        Outcome::Accepted(id) if id.is_empty() => (State::Accepted, String::new()),
        Outcome::Accepted(id) => (State::Accepted, format!("{ACCEPTED_NOTE}{id}")),
        Outcome::Rejected(e) => (State::Rejected, format!("{e:#}")),
        Outcome::NotSent(e) => (State::NotSent, format!("{e:#}")),
        Outcome::Unknown(e) => (State::Unknown, format!("{e:#}")),
    };
    if let Some(no) = no {
        if let Err(e) = j.set(no, state, note) {
            // 기록에는 '보내는 중'으로 남아 다음 같은 주문이 막힌다. 결과 자체는 아래에서 그대로 알린다
            eprintln!("\x1b[33m주의: 주문 결과({})를 기록하지 못했습니다 ({e:#})\x1b[0m", state.ko());
        }
    }
    let what = if intent.action == Action::Cancel { "취소 요청" } else { "주문" };
    match outcome {
        Outcome::Accepted(id) => Ok(id),
        Outcome::Rejected(e) => Err(e.context(format!("증권사가 {what}을 거절했습니다"))),
        Outcome::NotSent(e) => Err(e.context(format!("{what}을 보내지 않았습니다"))),
        Outcome::Unknown(e) => {
            let mut m = format!("{what} 결과를 확인하지 못했습니다. 접수됐을 수 있으니 먼저 확인하세요: {}", j.check);
            if let (Some(no), false) = (no, intent.action == Action::Cancel) {
                m += &format!(
                    "\n  확인하고 `{} resolve {no}`로 풀 때까지 {} {}은(는) 다시 보내지 않습니다",
                    j.cmd,
                    intent.symbol,
                    intent.action.ko()
                );
            }
            if let Some(c) = intent.body["clientOrderId"].as_str() {
                m += &format!("\n  clientOrderId: {c}");
            }
            Err(e.context(m))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 테스트마다 다른 빈 폴더의 기록
    fn journal(name: &str) -> Journal {
        let d = std::env::temp_dir().join(format!("order-safety-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        Journal::at(&d, "x-order", "x-order status")
    }

    fn intent(action: Action, symbol: &str, account: Option<i64>) -> Intent {
        Intent { action, symbol: symbol.into(), account, summary: "시장가 × 1주".into(), body: json!({"q": "1"}) }
    }

    async fn nothing(_: Record) -> Result<Lookup> {
        Ok(Lookup::default())
    }

    #[tokio::test]
    async fn crash_while_sending_blocks_the_next_order() {
        let j = journal("crash");
        let buy = intent(Action::Buy, "005930", Some(1));
        // 결과를 쓰기 전에 프로그램이 꺼진 상황
        assert_eq!(j.begin(&buy).unwrap(), 1);
        let e = format!("{:#}", j.begin(&buy).unwrap_err());
        assert!(e.contains("#1") && e.contains("x-order resolve 1") && e.contains("결과 기록 없음"), "{e}");
        assert!(j.check(Some(1), "005930", &[Action::Sell, Action::Buy]).is_err());
        assert!(j.check(Some(1), "005930", &[Action::Sell]).is_ok());
        assert!(j.check(Some(2), "005930", &[Action::Buy]).is_ok(), "다른 계좌");
        j.resolve(&["#1".into()], nothing, |_| Ok(true)).await.unwrap();
        assert_eq!(j.begin(&buy).unwrap(), 2);
        assert!(j.resolve(&["1".into()], nothing, |_| Ok(true)).await.is_err(), "이미 푼 기록");
        assert!(j.resolve(&["9".into()], nothing, |_| Ok(true)).await.is_err());
    }

    #[tokio::test]
    async fn lookup_never_resolves_by_itself() {
        let j = journal("lookup");
        j.begin(&intent(Action::Buy, "005930", None)).unwrap();
        let state = || j.records().unwrap()[0].state;
        j.resolve(&["1".into()], nothing, |_| Ok(false)).await.unwrap();
        assert_eq!(state(), State::Sending);
        // 조회하는 사이 다른 창에서 접수가 기록되면 덮어쓰지 않는다
        let late = async |r: Record| {
            j.set(r.no, State::Accepted, "주문번호 7".into())?;
            Ok(Lookup::default())
        };
        assert!(j.resolve(&["1".into()], late, |_| Ok(true)).await.is_err());
        assert_eq!((state(), j.records().unwrap()[0].accepted_id()), (State::Accepted, Some("7")));
        // 조회가 실패해도 직접 확인했으면 풀 수 있다
        j.begin(&intent(Action::Buy, "005930", None)).unwrap();
        j.resolve(&["2".into()], async |_| Err(anyhow!("끊김")), |_| Ok(true)).await.unwrap();
        assert_eq!(j.records().unwrap()[1].state, State::Resolved);
    }

    #[test]
    fn half_written_result_keeps_the_order_unclear() {
        let j = journal("torn");
        let buy = intent(Action::Buy, "005930", None);
        j.begin(&buy).unwrap();
        let mut f = std::fs::OpenOptions::new().append(true).open(j.path()).unwrap();
        f.write_all(b"{\"no\":1,\"at\":1,\"state\":\"acc").unwrap();
        drop(f);
        assert!(j.begin(&buy).is_err());
        // 다음 줄은 쓰다 만 줄에 이어 붙지 않는다
        assert_eq!(j.begin(&intent(Action::Buy, "000660", None)).unwrap(), 2);
        j.set(1, State::Accepted, "주문번호 7".into()).unwrap();
        assert_eq!(j.begin(&buy).unwrap(), 3);
        assert_eq!(j.records().unwrap()[0].note, "주문번호 7");
    }

    #[test]
    fn inconsistent_file_stops_new_orders() {
        let j = journal("bad");
        j.begin(&intent(Action::Buy, "005930", None)).unwrap();
        j.set(5, State::Accepted, String::new()).unwrap();
        assert!(format!("{:#}", j.begin(&intent(Action::Buy, "000660", None)).unwrap_err()).contains("손상"));
    }

    #[cfg(unix)]
    #[test]
    fn record_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let j = journal("mode");
        j.begin(&intent(Action::Buy, "005930", None)).unwrap();
        assert_eq!(std::fs::metadata(j.path()).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn only_clear_refusals_count_as_rejected() {
        let of = |s, code| match from_status(s, code, anyhow!("x")) {
            Outcome::Rejected(_) => "거절",
            Outcome::Unknown(_) => "불명",
            _ => "?",
        };
        for (s, code) in [(400, ""), (403, ""), (409, "already-filled"), (422, ""), (429, "")] {
            assert_eq!(of(s, code), "거절", "{s} {code}");
        }
        for (s, code) in [(302, ""), (408, ""), (409, "request-in-progress"), (500, "maintenance"), (504, "")] {
            assert_eq!(of(s, code), "불명", "{s} {code}");
        }
    }

    #[test]
    fn only_typed_yes_confirms() {
        assert!(is_yes("y\n") && is_yes(" YES "));
        assert!(!is_yes("") && !is_yes("\n") && !is_yes("yy") && !is_yes("ㅛ"));
    }

    #[test]
    fn warns_on_gap_limits_and_missing_data() {
        let base = PreCheck {
            action: Action::Buy,
            limit: Some(105.0),
            last: Some(100.0),
            est: Some(1050.0),
            cash: Some(5000.0),
            qty: Some(10.0),
            sellable: Some(10.0),
        };
        let sell = PreCheck { action: Action::Sell, ..base };
        let w = |c: PreCheck| warnings(&c).join("\n");
        assert_eq!(w(base), "");
        assert_eq!(w(sell), "");
        assert_eq!(w(PreCheck { limit: None, ..base }), "");
        assert!(w(PreCheck { limit: Some(150.0), ..base }).contains("+50.0% 차이납니다. 바로 체결"));
        assert!(w(PreCheck { limit: Some(50.0), ..base }).contains("체결되지 않을"));
        assert!(w(PreCheck { limit: Some(150.0), ..sell }).contains("체결되지 않을"));
        assert!(w(PreCheck { limit: Some(80.0), ..sell }).contains("바로 체결"));
        assert!(w(PreCheck { cash: Some(999.0), ..base }).contains("주문가능금액보다"));
        assert!(w(PreCheck { sellable: Some(9.0), ..sell }).contains("매도가능수량(9주)보다"));
        assert!(w(PreCheck { last: None, ..base }).contains("현재가를 받지 못해"));
        assert!(w(PreCheck { cash: None, ..base }).contains("주문가능금액을 조회하지"));
        assert!(w(PreCheck { sellable: None, ..sell }).contains("매도가능수량을 조회하지"));
    }
}

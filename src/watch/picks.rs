//! `watch pick`: 증권사 추천 종목을 받아 관심종목을 자동으로 고친다. 실시간 갱신 말고는 토스 자격증명이 필요 없다

use std::io::IsTerminal;

use anyhow::{bail, Context, Result};
use tossinvest_brokers::auth::TokenCache;
use tossinvest_brokers::public::analyst;
use tossinvest_core::http;
use tossinvest_core::picks::{merge, state_path, Pick, State};
use tossinvest_tui::picks::render;

use super::{load_market, pick_live, pick_notify, save, Market, MAX_TOTAL};

/// 목록 하나의 반영 결과: 추천 표와 그 앞뒤 안내
#[derive(Debug, Default)]
pub struct Section {
    pub title: String,
    pub picks: Vec<Pick>,
    pub added: Vec<String>,
    pub skipped: Vec<String>,
    pub notes: String,
    /// 바뀐 목록의 종목 수
    pub count: usize,
}

impl Section {
    pub fn text(&self, color: bool) -> String {
        format!("{}\n{}{}", self.title, render(&self.picks, &self.added, &self.skipped, color), self.notes)
    }
}

/// 목록마다 추천 종목을 반영하고 표를 보여 준다. 한 목록이 실패해도 나머지는 한다.
/// `auth`가 있으면 표를 띄워 둔 채 현재가를 실시간으로 갱신하고, 없으면 한 번 출력하고 끝낸다
pub async fn run(
    markets: &[Market],
    top: usize,
    dry_run: bool,
    on_new: Option<&str>,
    auth: Option<TokenCache>,
) -> Result<()> {
    let client = http::client(http::READ_TIMEOUT)?;
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let mut errors = Vec::new();
    let mut sections: Vec<(Market, Section)> = Vec::new();
    if auth.is_some() {
        eprintln!("증권사 추천 종목을 조회하는 중...");
    }
    for (i, &m) in markets.iter().enumerate() {
        // 미리 보기는 저장하지 않으므로 앞 목록의 바뀐 종목 수를 넘겨 줘야 한다
        let planned = sections.last().map(|(_, s)| s.count);
        match update(&client, m, top, dry_run, planned).await {
            Ok(s) => {
                if auth.is_none() {
                    print!("{}{}", if i > 0 { "\n" } else { "" }, s.text(color));
                }
                sections.push((m, s));
            }
            Err(e) => {
                let msg = format!("{} 추천 종목 반영 실패, 관심종목은 그대로입니다: {e:#}", label(m));
                eprintln!("{msg}");
                errors.push(msg);
            }
        }
    }
    if let Some(auth) = auth.filter(|_| !sections.is_empty()) {
        return pick_live::run(sections.into_iter().map(|(_, s)| s).collect(), errors, auth).await;
    }
    if let Some(cmd) = on_new {
        pick_notify::run(cmd, &sections, dry_run)?;
    }
    if !errors.is_empty() {
        bail!("목록 {}개 중 {}개를 반영하지 못했습니다", markets.len(), errors.len());
    }
    Ok(())
}

fn label(m: Market) -> &'static str {
    match m {
        Market::Kr => "국내",
        Market::Us => "미국",
    }
}

/// 추천을 받아 관심종목에 반영한다. `other`: 다른 목록의 종목 수 (None이면 저장된 목록에서 읽음)
async fn update(
    client: &reqwest::Client,
    m: Market,
    top: usize,
    dry_run: bool,
    other: Option<usize>,
) -> Result<Section> {
    let got = analyst::fetch(client, m, top).await?;
    if got.picks.is_empty() {
        // 응답 모양이 바뀌어도 이렇게 보이므로, 넣어 둔 종목을 모두 빼지 않는다
        bail!("조건에 맞는 추천 종목이 없습니다");
    }
    // 조회하는 동안 고친 내용을 덮어쓰지 않게 목록은 저장 직전에 읽는다
    let path = state_path(m).context("HOME을 알 수 없어 관심종목 파일 경로를 정할 수 없습니다")?;
    let (list, state) = (load_market(m)?, State::load(&path)?);
    let codes: Vec<String> = got.picks.iter().map(|p| p.code.clone()).collect();
    let other = match other {
        Some(n) => n,
        None => load_market(m.other())?.len(),
    };
    let c = merge(&list, &state, &codes, &got.unknown, MAX_TOTAL.saturating_sub(other));

    let rule = match m {
        Market::Kr => format!("최근 {}일 매수 의견 {}곳 이상", analyst::KR_DAYS, analyst::KR_MIN_BROKERS),
        Market::Us => {
            format!("시가총액 상위 {} 중 월가 평균 의견 {:.1}점 이상", analyst::US_UNIVERSE, analyst::US_MIN_SCORE)
        }
    };
    let title = format!("{} 증권사 추천 ({rule}, 목표가 여력 {:.0}% 이상)", label(m), analyst::MIN_UPSIDE * 100.0);
    let mut notes = String::new();
    if !got.unknown.is_empty() {
        notes += &format!("의견을 조회하지 못한 종목: {}\n", got.unknown.join(", "));
    }
    let join = |v: &[String]| if v.is_empty() { "없음".to_string() } else { v.join(", ") };
    notes += &format!("추가: {}\n삭제(추천에서 빠짐): {}\n", join(&c.added), join(&c.removed));
    let full: Vec<String> =
        codes.iter().filter(|c1| !c.list.contains(c1) && !c.state.skip.contains(c1)).cloned().collect();
    if !full.is_empty() {
        notes += &format!("합계 한도 {MAX_TOTAL}개가 차서 넣지 않음: {}\n", full.join(", "));
    }
    let total = c.list.len() + other;
    let count = c.list.len();
    if dry_run {
        notes += &format!(
            "미리 보기라 저장하지 않았습니다 (관심종목 {}개 → {}개, 국내·미국 합계 {total}개)\n",
            list.len(),
            c.list.len()
        );
        return Ok(Section { title, picks: got.picks, added: c.added, skipped: c.state.skip, notes, count });
    }
    // 목록을 먼저 저장한다. 도중에 멈춰도 새 종목이 직접 넣은 것으로 남을 뿐, 사용자가 뺀 것으로 오해하지 않는다
    if c.list != list {
        save(m, &c.list)?;
    }
    if c.state != state {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("{} 만들기 실패", dir.display()))?;
        }
        c.state.save(&path)?;
    }
    notes += &format!("관심종목 {count}개 (국내·미국 합계 {total}개)\n");
    Ok(Section { title, picks: got.picks, added: c.added, skipped: c.state.skip, notes, count })
}

/// add·rm으로 직접 고친 종목을 기록에 반영. `watch pick`을 쓴 적이 없으면 할 일이 없다
pub fn note_user_edit(m: Market, edit: impl FnOnce(&mut State)) -> Result<()> {
    let Some(path) = state_path(m).filter(|p| p.exists()) else { return Ok(()) };
    let mut state = State::load(&path)?;
    edit(&mut state);
    state.save(&path)
}

/// clear·reset으로 목록을 새로 시작하면 기록도 지운다
pub fn forget(m: Market) -> Result<()> {
    let Some(path) = state_path(m) else { return Ok(()) };
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("{} 삭제 실패", path.display()))
        }
        _ => Ok(()),
    }
}

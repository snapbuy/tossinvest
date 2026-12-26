//! 증권사 추천 종목을 관심종목에 반영하는 규칙과 그 기록 파일
//!
//! 관심종목 파일 옆의 `<파일>-picks`에 자동으로 넣은 종목과 사용자가 뺀 종목을 적어 둔다.
//! 사용자가 직접 넣은 종목은 이 기록에 없으므로 자동 편집이 지우지 않는다.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::file::{atomic_write, Kind};
use crate::symbol::is_kr;
use crate::watchlist::{market_path, parse_list, Market};

/// 추천의 출처 하나: 국내는 증권사 리포트, 미국은 평균 의견 페이지
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub publisher: String,
    pub title: String,
    /// "2026-12-24"
    pub date: String,
    pub url: String,
    pub target: Option<f64>,
}

/// 추천 종목 하나
#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    pub code: String,
    pub name: String,
    /// 추천 근거: 국내 "매수 3곳", 미국 "의견 4.33/5"
    pub basis: String,
    pub price: f64,
    pub target: f64,
    pub sources: Vec<Source>,
}

impl Pick {
    /// 목표가까지 남은 비율 (0.15 = +15%)
    pub fn upside(&self) -> f64 {
        self.target / self.price - 1.0
    }
    pub fn krw(&self) -> bool {
        is_kr(&self.code)
    }
}

/// 추천 조회 결과
#[derive(Debug, Default)]
pub struct Picks {
    /// 앞에 있을수록 우선
    pub picks: Vec<Pick>,
    /// 조회에 실패해 추천 여부를 모르는 종목. 이미 자동으로 넣은 것이면 빼지 않는다
    pub unknown: Vec<String>,
}

/// 자동 편집 기록
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// 자동으로 넣은 종목
    pub auto: Vec<String>,
    /// 사용자가 뺀 종목: 다시 추천돼도 넣지 않는다
    pub skip: Vec<String>,
}

/// 자동 편집 한 번의 결과
#[derive(Debug, PartialEq)]
pub struct Change {
    pub list: Vec<String>,
    pub state: State,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// 관심종목에 추천을 반영한다.
/// - 자동으로 넣었는데 목록에 없는 종목은 사용자가 뺀 것으로 보고 다시 넣지 않는다
/// - 자동으로 넣은 종목이 추천에서 빠지면 목록에서도 뺀다 (추천 여부를 모르면 둔다)
/// - 직접 넣은 종목은 추천 여부와 상관없이 그대로 둔다
/// - 목록이 `max`종목을 넘으면 더 넣지 않는다
pub fn merge(list: &[String], state: &State, picks: &[String], unknown: &[String], max: usize) -> Change {
    let mut skip = state.skip.clone();
    skip.extend(state.auto.iter().filter(|c| !list.contains(c)).cloned());
    let (mut auto, removed): (Vec<String>, Vec<String>) =
        state.auto.iter().filter(|c| list.contains(c)).cloned().partition(|c| picks.contains(c) || unknown.contains(c));
    let mut list: Vec<String> = list.iter().filter(|c| !removed.contains(c)).cloned().collect();
    let mut added = Vec::new();
    for c in picks {
        if list.len() < max && !list.contains(c) && !skip.contains(c) {
            list.push(c.clone());
            added.push(c.clone());
        }
    }
    auto.extend(added.iter().cloned());
    Change { list, state: State { auto, skip }, added, removed }
}

impl State {
    /// "005930"은 자동으로 넣은 종목, "-005930"은 사용자가 뺀 종목
    fn parse(text: &str) -> Self {
        let (skip, auto): (Vec<&str>, Vec<&str>) = text.lines().partition(|l| l.starts_with('-'));
        let skip: Vec<&str> = skip.iter().map(|l| &l[1..]).collect();
        Self { auto: parse_list(&auto.join("\n")), skip: parse_list(&skip.join("\n")) }
    }

    fn text(&self) -> String {
        let mut t = String::from("# toss-ticker watch pick 기록 (자동으로 넣은 종목, -는 사용자가 뺀 종목)\n");
        for c in &self.auto {
            t.push_str(&format!("{c}\n"));
        }
        for c in &self.skip {
            t.push_str(&format!("-{c}\n"));
        }
        t
    }

    /// 사용자가 직접 넣은 종목: 이제 자동 편집이 건드리지 않는다
    pub fn user_added(&mut self, codes: &[String]) {
        self.auto.retain(|c| !codes.contains(c));
        self.skip.retain(|c| !codes.contains(c));
    }

    /// 사용자가 뺀 종목: 추천돼도 다시 넣지 않는다
    pub fn user_removed(&mut self, codes: &[String]) {
        self.user_added(codes);
        self.skip.extend(codes.iter().cloned());
    }

    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(t) => Ok(Self::parse(&t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("{} 읽기 실패", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        atomic_write(path, self.text(), Kind::Data)
    }
}

/// 자동 편집 기록 파일
pub fn state_path(m: Market) -> Option<PathBuf> {
    let mut s = market_path(m)?.into_os_string();
    s.push("-picks");
    Some(s.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }
    fn st(auto: &[&str], skip: &[&str]) -> State {
        State { auto: s(auto), skip: s(skip) }
    }

    #[test]
    fn adds_new_and_drops_stale_picks_only() {
        // MINE은 직접 넣은 종목, OLD는 추천에서 빠진 종목, KEEP은 계속 추천되는 종목
        let c = merge(&s(&["MINE", "OLD", "KEEP"]), &st(&["OLD", "KEEP"], &[]), &s(&["KEEP", "NEW"]), &[], 200);
        assert_eq!(c.list, s(&["MINE", "KEEP", "NEW"]));
        assert_eq!((c.added, c.removed), (s(&["NEW"]), s(&["OLD"])));
        assert_eq!(c.state, st(&["KEEP", "NEW"], &[]));
    }

    #[test]
    fn user_listed_pick_is_never_taken_over() {
        let c = merge(&s(&["MINE"]), &State::default(), &s(&["MINE"]), &[], 200);
        assert_eq!((c.list.clone(), c.state.clone()), (s(&["MINE"]), State::default()));
        // 추천에서 빠져도 남는다
        assert_eq!(merge(&c.list, &c.state, &s(&["NEW"]), &[], 200).list, s(&["MINE", "NEW"]));
    }

    #[test]
    fn removed_by_user_stays_out() {
        // 파일을 직접 고쳐 뺀 경우: 기록에는 자동으로 남아 있고 목록에는 없다
        let c = merge(&s(&["A"]), &st(&["B"], &[]), &s(&["B", "C"]), &[], 200);
        assert_eq!((c.list.clone(), c.state.clone()), (s(&["A", "C"]), st(&["C"], &["B"])));
        let c = merge(&c.list, &c.state, &s(&["B", "C"]), &[], 200);
        assert_eq!(c.list, s(&["A", "C"]));
    }

    #[test]
    fn unknown_picks_are_kept_and_max_is_respected() {
        let c = merge(&s(&["A", "B"]), &st(&["A", "B"], &[]), &s(&["C", "D"]), &s(&["A"]), 2);
        assert_eq!((c.list, c.removed, c.added), (s(&["A", "C"]), s(&["B"]), s(&["C"])));
        assert_eq!(c.state.auto, s(&["A", "C"]));
    }

    #[test]
    fn state_round_trips_and_follows_user_edits() {
        let mut x = st(&["005930", "BRK.B"], &["NVDA"]);
        assert_eq!(State::parse(&x.text()), x);
        x.user_added(&s(&["005930", "NVDA"]));
        assert_eq!(x, st(&["BRK.B"], &[]));
        x.user_removed(&s(&["BRK.B"]));
        assert_eq!(x, st(&[], &["BRK.B"]));
    }
}

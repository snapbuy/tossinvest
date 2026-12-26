//! `watch pick --on-new`: 새로 추천된 종목과 그 출처를 정해 둔 프로그램에 넘긴다 (메일 발송 등)
//!
//! 관심종목 파일 옆 `<파일>-notified`에 추천된 종목과 마지막으로 추천된 날을 적어 두고, 거기 없는 종목을 새 추천으로 본다.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use tossinvest_core::date::kst_ymd;
use tossinvest_core::file::{atomic_write, Kind};
use tossinvest_core::picks::Pick;
use tossinvest_tui::picks::price;

use super::picks::Section;
use super::{market_path, Market};

/// 추천에서 빠졌다가 이 기간 안에 돌아온 종목은 새 추천으로 보지 않는다 (순위 경계의 종목이 매일 알림을 만들지 않게)
const FORGET_DAYS: i64 = 14;

/// (종목, 마지막으로 추천된 날 "YYYYMMDD")
type Seen = Vec<(String, String)>;

fn seen_path(m: Market) -> Result<PathBuf> {
    let mut s = market_path(m).context("HOME을 알 수 없어 알림 기록 경로를 정할 수 없습니다")?.into_os_string();
    s.push("-notified");
    Ok(s.into())
}

fn load(path: &Path) -> Result<Seen> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(parse(&t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("{} 읽기 실패", path.display())),
    }
}

fn parse(text: &str) -> Seen {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once(' '))
        .map(|(c, d)| (c.to_string(), d.trim().to_string()))
        .collect()
}

fn text(seen: &Seen) -> String {
    let mut t = String::from("# toss-ticker watch pick --on-new 기록 (종목, 마지막으로 추천된 날)\n");
    for (c, d) in seen {
        t += &format!("{c} {d}\n");
    }
    t
}

/// (새로 추천된 종목, 다음에 쓸 기록). `cutoff`보다 전에 마지막으로 추천된 종목은 잊는다
fn diff<'a>(seen: &Seen, picks: &'a [Pick], today: &str, cutoff: &str) -> (Vec<&'a Pick>, Seen) {
    let mut next: Seen = seen.iter().filter(|(_, d)| d.as_str() >= cutoff).cloned().collect();
    let mut new = Vec::new();
    for p in picks {
        match next.iter_mut().find(|(c, _)| *c == p.code) {
            Some((_, d)) => *d = today.to_string(),
            None => {
                new.push(p);
                next.push((p.code.clone(), today.to_string()));
            }
        }
    }
    (new, next)
}

/// 첫 줄은 제목, 한 줄 띄우고 본문
fn message(groups: &[(&str, Vec<&Pick>)]) -> String {
    let all: Vec<&Pick> = groups.iter().flat_map(|(_, p)| p.iter().copied()).collect();
    let names: Vec<&str> = all.iter().take(3).map(|p| p.name.as_str()).collect();
    let more = if all.len() > names.len() { format!(" 외 {}종목", all.len() - names.len()) } else { String::new() };
    let mut out = format!("[추천 종목] 새 추천 {}종목: {}{more}\n", all.len(), names.join(", "));
    for (title, picks) in groups.iter().filter(|(_, p)| !p.is_empty()) {
        out += &format!("\n■ {title}\n");
        for p in picks {
            out += &format!(
                "\n{} ({})  {}, 현재가 {}, 평균 목표가 {} ({:+.1}%)\n",
                p.name,
                p.code,
                p.basis,
                price(p, p.price),
                price(p, p.target),
                p.upside() * 100.0
            );
            for s in &p.sources {
                let target = s.target.map(|t| format!(", 목표가 {}", price(p, t))).unwrap_or_default();
                out += &format!("  - {} {} \"{}\"{target}\n    {}\n", s.date, s.publisher, s.title, s.url);
            }
        }
    }
    out
}

/// 새 추천이 있으면 `cmd`를 실행해 표준 입력으로 넘긴다. 실패하면 기록하지 않아 다음 실행에서 다시 알린다.
/// 미리 보기는 넘길 내용만 출력한다
pub fn run(cmd: &str, sections: &[(Market, Section)], dry_run: bool) -> Result<()> {
    let (today, cutoff) = (kst_ymd(0), kst_ymd(FORGET_DAYS));
    let mut groups = Vec::new();
    let mut files = Vec::new();
    for (m, s) in sections {
        let path = seen_path(*m)?;
        let (new, next) = diff(&load(&path)?, &s.picks, &today, &cutoff);
        groups.push((s.title.as_str(), new));
        files.push((path, next));
    }
    let count: usize = groups.iter().map(|(_, p)| p.len()).sum();
    if count == 0 {
        println!("\n새로 추천된 종목이 없어 알리지 않습니다");
    } else if dry_run {
        println!("\n── 미리 보기: 아래 내용을 {cmd}에 넘깁니다 ──\n{}", message(&groups));
    } else {
        send(cmd, &message(&groups))?;
        println!("\n새로 추천된 {count}종목을 알렸습니다");
    }
    if !dry_run {
        for (path, next) in files {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).with_context(|| format!("{} 만들기 실패", dir.display()))?;
            }
            atomic_write(&path, text(&next), Kind::Data)?;
        }
    }
    Ok(())
}

fn send(cmd: &str, msg: &str) -> Result<()> {
    let mut child =
        Command::new(cmd).stdin(Stdio::piped()).spawn().with_context(|| format!("알림 프로그램 실행 실패: {cmd}"))?;
    // 프로그램이 입력을 다 읽지 않고 끝나면 쓰기가 실패하지만, 성패는 종료 코드로 판단한다
    let wrote = child.stdin.take().map(|mut i| i.write_all(msg.as_bytes()));
    let status = child.wait()?;
    if !status.success() {
        bail!("알림 프로그램이 실패했습니다 ({status}): {cmd}. 다음 실행에서 다시 알립니다");
    }
    if let Some(Err(e)) = wrote {
        return Err(e).with_context(|| format!("알림 내용을 넘기지 못했습니다: {cmd}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tossinvest_core::picks::Source;

    fn pick(code: &str) -> Pick {
        Pick {
            code: code.into(),
            name: format!("이름{code}"),
            basis: "매수 2곳".into(),
            price: 100.0,
            target: 130.0,
            sources: vec![Source {
                publisher: "가증권".into(),
                title: "제목".into(),
                date: "2026-12-24".into(),
                url: "https://example.com/1".into(),
                target: Some(1300.0),
            }],
        }
    }

    #[test]
    fn only_unseen_or_long_gone_picks_are_new() {
        let seen = parse("# 기록\nA 20261224\nB 20261220\nOLD 20261201\n");
        let picks = [pick("A"), pick("OLD"), pick("NEW")];
        let (new, next) = diff(&seen, &picks, "20261228", "20261214");
        assert_eq!(new.iter().map(|p| p.code.as_str()).collect::<Vec<_>>(), ["OLD", "NEW"]);
        // B는 오늘 빠졌지만 기간 안이라 기억한다
        assert_eq!(parse(&text(&next)), parse("A 20261228\nB 20261220\nOLD 20261228\nNEW 20261228"));
        assert!(diff(&next, &picks, "20261229", "20261215").0.is_empty());
    }

    #[test]
    fn message_has_subject_and_sources() {
        let p: Vec<Pick> = ["005930", "2", "3", "4"].iter().map(|c| pick(c)).collect();
        let m = message(&[("국내", p.iter().collect()), ("미국", vec![])]);
        let l: Vec<&str> = m.lines().collect();
        assert_eq!(l[0], "[추천 종목] 새 추천 4종목: 이름005930, 이름2, 이름3 외 1종목");
        assert_eq!(l[1], "");
        assert!(m.contains("■ 국내") && !m.contains("■ 미국"));
        assert!(m.contains("2026-12-24 가증권 \"제목\", 목표가 1,300\n    https://example.com/1"), "{m}");
    }

    #[cfg(unix)]
    #[test]
    fn failing_program_is_an_error() {
        assert!(send("cat", "").is_ok());
        assert!(send("false", "x").is_err());
        assert!(send("/없는/프로그램", "x").is_err());
    }
}

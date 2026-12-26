//! `toss-ticker per <종목...>` / `eps <종목...>`: 종목별 PER·EPS를 한 줄씩 출력
//!
//! 토스 Open API에는 재무 지표가 없어서 EPS는 네이버 증권에서 받는다 (`tossinvest-brokers`의 `public::naver`, watch 표와 같은 출처).
//! PER = 현재가 ÷ EPS. 현재가는 토스(GET /api/v1/prices)에서 받고, 토스 자격증명이 없거나
//! 조회에 실패하면 네이버 현재가를 쓴다. EPS가 0 이하(적자)면 PER은 "-".
//! 추정PER·추정EPS는 네이버 컨센서스 기준이라 국내 종목만 나온다.

use std::{collections::HashMap, io::IsTerminal};

use anyhow::{bail, Result};
use futures_util::{stream, StreamExt};
use toss_ticker::public::naver;
use toss_ticker::text::{pad, rpad, short};
use toss_ticker::value::num;
use toss_ticker::{api_get, is_kr, load_credentials, normalize_code, TokenCache};
use tossinvest_core::finance::Snapshot;

use crate::chart::fmt_price;
use crate::watch;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Per,
    Eps,
}

impl Kind {
    /// "per" / "eps" (앞에 -- 붙여도 됨) → Kind
    /// 소문자만 명령. 대문자는 종목 티커로 본다 (EPS는 미국 ETF)
    pub fn of(cmd: &str) -> Option<Kind> {
        match cmd.strip_prefix("--").unwrap_or(cmd) {
            "per" => Some(Kind::Per),
            "eps" => Some(Kind::Eps),
            _ => None,
        }
    }
}

pub const USAGE: &str = "\
사용법: toss-ticker per <종목...>
        toss-ticker eps <종목...>

  per: 현재가·EPS·PER·추정PER을 종목마다 한 줄로 출력합니다.
  eps: 현재가·EPS·추정EPS를 종목마다 한 줄로 출력합니다.
  EPS는 네이버 증권 기준(최근 4분기), PER = 현재가 ÷ EPS (적자면 -).
  현재가는 토스 기준이고, 토스 자격증명이 없으면 네이버 현재가를 씁니다.
  추정PER·추정EPS(컨센서스)는 국내 종목만 나옵니다.

  종목: 국내 6자리 코드(005930) 또는 해외 티커(AAPL). 쉼표나 공백으로 여러 개.

  예: toss-ticker per 005930 NVDA
      toss-ticker eps AAPL,TSLA";

const CONCURRENCY: usize = 8;

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub kind: Kind,
    pub symbols: Vec<String>,
}

/// args[0]은 "per"/"eps". 도움말이면 Ok(None)
pub fn parse_args(args: &[String]) -> Result<Option<Opts>> {
    let Some(kind) = args.first().and_then(|a| Kind::of(a)) else {
        bail!("{USAGE}");
    };
    let mut symbols = Vec::new();
    for a in &args[1..] {
        if a == "-h" || a == "--help" {
            return Ok(None);
        }
        for c in watch::split_codes(a) {
            if c.starts_with('-') || !watch::valid_code(&c) {
                bail!("알 수 없는 종목코드·옵션: {c}\n\n{USAGE}");
            }
            if !symbols.contains(&c) {
                symbols.push(c);
            }
        }
    }
    if symbols.is_empty() {
        return Ok(None);
    }
    Ok(Some(Opts { kind, symbols }))
}

pub struct Line {
    pub code: String,
    pub name: String,
    pub price: Option<f64>,
    pub snap: Snapshot,
    pub err: Option<String>,
}

fn dash() -> String {
    "-".into()
}

pub fn render(lines: &[Line], kind: Kind, color: bool) -> String {
    let (blue, rst) = if color { ("\x1b[34m", "\x1b[0m") } else { ("", "") };
    let cols: &[&str] = match kind {
        Kind::Per => &["현재가", "EPS", "PER", "추정PER"],
        Kind::Eps => &["현재가", "EPS", "추정EPS"],
    };
    let mut out = format!("{} {}", pad("종목", 8), pad("종목명", 20));
    for c in cols {
        out += &format!(" {}", rpad(c, 12));
    }
    out += "\n";
    out += &"-".repeat(29 + 13 * cols.len());
    out += "\n";
    for l in lines {
        let krw = is_kr(&l.code);
        let money = |p: f64| {
            let sign = if p < 0.0 { "-" } else { "" };
            if krw {
                format!("{sign}{}", fmt_price(p.abs(), true))
            } else {
                format!("{sign}${}", fmt_price(p.abs(), false))
            }
        };
        let opt_money = |v: Option<f64>| v.map(money).unwrap_or_else(dash);
        let ratio = |v: Option<f64>| v.map(|r| format!("{r:.2}배")).unwrap_or_else(dash);
        // 적자 EPS는 파란색
        let eps_cell = |v: Option<f64>| {
            let s = rpad(&opt_money(v), 12);
            match v {
                Some(e) if e < 0.0 => format!("{blue}{s}{rst}"),
                _ => s,
            }
        };
        let s = &l.snap;
        let cells = match kind {
            Kind::Per => vec![
                rpad(&opt_money(l.price), 12),
                eps_cell(s.eps),
                rpad(&ratio(per(l.price, s.eps)), 12),
                rpad(&ratio(per(l.price, s.cns_eps)), 12),
            ],
            Kind::Eps => vec![rpad(&opt_money(l.price), 12), eps_cell(s.eps), eps_cell(s.cns_eps)],
        };
        out += &format!("{} {}", pad(&l.code, 8), pad(&short(&l.name, 20), 20));
        for c in cells {
            out += &format!(" {c}");
        }
        if let Some(e) = &l.err {
            out += &format!("  ({e})");
        }
        out += "\n";
    }
    out
}

/// 토스 종목명·현재가. 자격증명이 없거나 실패하면 빈 표
async fn toss_names_prices(
    http: &reqwest::Client,
    symbols: &[String],
) -> (HashMap<String, String>, HashMap<String, f64>) {
    let (mut names, mut prices) = (HashMap::new(), HashMap::new());
    let Ok((id, secret)) = load_credentials() else {
        return (names, prices);
    };
    let mut auth = TokenCache::new(id, secret);
    let joined = symbols.join(",");
    if let Ok(list) = api_get(http, &mut auth, "/api/v1/stocks", &[("symbols", &joined)]).await {
        for s in list.as_array().into_iter().flatten() {
            if let (Some(sym), Some(name)) = (s["symbol"].as_str(), s["name"].as_str()) {
                names.insert(normalize_code(sym), name.to_string());
            }
        }
    }
    if let Ok(list) = api_get(http, &mut auth, "/api/v1/prices", &[("symbols", &joined)]).await {
        for p in list.as_array().into_iter().flatten() {
            if let (Some(sym), Some(v)) = (p["symbol"].as_str(), num(&p["lastPrice"])) {
                prices.insert(normalize_code(sym), v);
            }
        }
    }
    (names, prices)
}

pub async fn run(o: Opts) -> Result<()> {
    let http = toss_ticker::http::client(toss_ticker::http::READ_TIMEOUT)?;
    let http_ref = &http;
    let naver = stream::iter(o.symbols.iter().cloned())
        .map(|c| async move {
            let r = naver::fetch_snapshot(http_ref, &c).await;
            (c, r)
        })
        .buffer_unordered(CONCURRENCY)
        .collect::<HashMap<String, Result<Snapshot>>>();
    let (mut snaps, (names, prices)) = tokio::join!(naver, toss_names_prices(&http, &o.symbols));

    let mut lines = Vec::new();
    for sym in &o.symbols {
        let (snap, err) = match snaps.remove(sym) {
            Some(Ok(s)) => (s, None),
            Some(Err(e)) => (Snapshot::default(), Some(format!("네이버 조회 실패: {e:#}"))),
            None => (Snapshot::default(), Some("네이버 조회 실패".into())),
        };
        let err = err.or_else(|| snap.eps.is_none().then(|| "EPS 없음: ETF 등".into()));
        lines.push(Line {
            code: sym.clone(),
            name: names.get(sym).cloned().unwrap_or_else(|| snap.name.clone()),
            price: prices.get(sym).copied().or(snap.price),
            snap,
            err,
        });
    }
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", render(&lines, o.kind, color));
    Ok(())
}

/// PER = 현재가 ÷ EPS. EPS가 0 이하(적자)면 의미가 없어 None
pub fn per(price: Option<f64>, eps: Option<f64>) -> Option<f64> {
    let (p, e) = (price?, eps?);
    (e > 0.0).then_some(p / e)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn kind_from_command() {
        assert_eq!(Kind::of("per"), Some(Kind::Per));
        assert_eq!(Kind::of("--eps"), Some(Kind::Eps));
        assert_eq!(Kind::of("PER"), None);
        assert_eq!(Kind::of("pers"), None);
    }

    #[test]
    fn args_parse_symbols() {
        let o = parse_args(&a(&["per", "005930,nvda", "NVDA"])).unwrap().unwrap();
        assert_eq!(o, Opts { kind: Kind::Per, symbols: a(&["005930", "NVDA"]) });
        assert!(parse_args(&a(&["eps"])).unwrap().is_none());
        assert!(parse_args(&a(&["eps", "--help"])).unwrap().is_none());
        assert!(parse_args(&a(&["per", "-x"])).is_err());
    }

    fn snap(eps: Option<f64>, cns: Option<f64>) -> Snapshot {
        Snapshot { name: String::new(), price: None, eps, cns_eps: cns }
    }

    #[test]
    fn render_per_and_eps() {
        let kr = Line {
            code: "005930".into(),
            name: "삼성전자".into(),
            price: Some(177800.0),
            snap: snap(Some(31809.0), Some(45308.0)),
            err: None,
        };
        let us = Line {
            code: "NVDA".into(),
            name: "엔비디아".into(),
            price: Some(137.91),
            snap: snap(Some(9.38), None),
            err: None,
        };
        let loss = Line {
            code: "RIVN".into(),
            name: String::new(),
            price: Some(12.0),
            snap: snap(Some(-3.1), None),
            err: None,
        };
        let t = render(&[kr, us, loss], Kind::Per, true);
        let line = |c: &str| t.lines().find(|l| l.starts_with(c)).unwrap().to_string();
        assert!(t.lines().next().unwrap().contains("추정PER"), "{t}");
        assert!(line("005930").contains("5.59배") && line("005930").contains("3.92배"), "{t}");
        assert!(line("NVDA").contains("$137.91") && line("NVDA").contains("14.70배"), "{t}");
        assert!(
            line("RIVN").contains("\x1b[34m") && line("RIVN").contains("-$3.10") && !line("RIVN").contains('배'),
            "{t}"
        );

        let l = Line {
            code: "005930".into(),
            name: String::new(),
            price: Some(177800.0),
            snap: snap(Some(31809.0), Some(45308.0)),
            err: None,
        };
        let t = render(&[l], Kind::Eps, false);
        assert!(t.contains("추정EPS") && t.contains("31,809") && t.contains("45,308") && !t.contains("PER"), "{t}");
        assert!(!t.contains('\x1b'));
    }

    #[test]
    fn per_from_price_and_eps() {
        assert!((per(Some(174800.0), Some(31809.0)).unwrap() - 5.495).abs() < 0.01);
        assert_eq!(per(Some(100.0), Some(-3.0)), None);
        assert_eq!(per(None, Some(3.0)), None);
    }
}

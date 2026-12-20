//! `toss-ticker alpha [kr|us] [종목...]`: 종목별 젠센 알파를 표로 출력
//!
//! `toss-ticker sml`과 같은 계산(같은 기간·rf·시장 ETF·β)으로 알파 = 실현수익률 − SML 기대수익률을 구해
//! 그래프 없이 알파가 큰 순서로 한 번 출력한다.

use std::{collections::HashMap, io::IsTerminal, time::Duration};

use anyhow::Result;
use toss_ticker::{is_kr, TokenCache};

use super::render::{padl, padr, pctf};
use super::{build, load_all, parse_args, pick_symbols, Group, Opts, Sml, Spec, MAX_DAYS, MIN_DAYS};
use crate::{chart::fmt_price, ma::sma, watch};

/// 표에 함께 보이는 이동평균 기간
const MA_N: usize = 5;

pub const USAGE: &str = "\
사용법: toss-ticker alpha [kr|us] [기간] [종목...] [옵션]

  종목별 젠센 알파를 알파가 큰 순서로 출력합니다 (toss-ticker sml 표의 알파와 같은 값).
    알파 = 실현수익률 − SML 기대수익률,  SML 기대수익률 = rf + β × (Rm − rf)
    + 면 위험(β) 대비 시장보다 잘했고(빨강), − 면 못했습니다(파랑).
  MA(5): 5일 종가 이동평균. 현재가(마지막 일봉 종가)가 선 위면 빨강, 아래면 파랑 (ma 5와 같은 계산)
  종목을 생략하면 관심종목(toss-ticker watch)을 씁니다. 국내·해외는 시장별로 따로 계산합니다.
    kr / us   국내·해외 목록만 (sml kr / sml us와 같은 목록)
    기간      분석 기간(거래일, 30~1000, 기본 250). alpha 100 NVDA = 최근 100거래일. -n 100과 같음

  옵션 (sml과 같음):
    -n, --days N       분석 기간(거래일, 기본 250 ≈ 1년, 30~1000)
    --rf PCT           무위험수익률(연 %, 국내·해외 공통)
    --rf-kr PCT        국내 무위험수익률 (기본 3.6 — 국고채 3년)
    --rf-us PCT        해외 무위험수익률 (기본 4.3 — 미 국채 3개월)
    --rm PCT           시장수익률(연 %)을 직접 지정 (기본: 같은 기간 시장 ETF 실현수익률)
    --market-kr CODE   국내 시장 대용 종목 (기본 069500 KODEX 200)
    --market-us CODE   해외 시장 대용 종목 (기본 SPY)

  수익률은 연율화(60거래일 미만 상장 종목은 그 기간 그대로, 표에 '기간'으로 표시), 수정주가·배당 미포함.

  예: toss-ticker alpha
      toss-ticker alpha us
      toss-ticker alpha 100 NVDA
      toss-ticker alpha 005930 000660 NVDA -n 120";

/// 첫 인자가 alpha 명령인지
pub fn is_cmd(cmd: &str) -> bool {
    matches!(cmd, "alpha" | "--alpha")
}

/// args[0]은 "alpha". 도움말이면 Ok(None)
pub fn parse(args: &[String]) -> Result<Option<Opts>> {
    let rest = &args[1.min(args.len())..];
    if rest.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(None);
    }
    for a in rest {
        if matches!(a.as_str(), "-t" | "--trail" | "--trail-step" | "--no-trail" | "-H" | "--height" | "-e" | "--every")
        {
            anyhow::bail!("alpha에서는 쓰지 않는 옵션입니다: {a}\n\n{USAGE}");
        }
    }
    let mut o = parse_args(&days_positional(rest)?)?;
    o.trail = 0;
    o.once = true;
    Ok(Some(o))
}

/// 값을 받는 옵션 (그 다음 숫자는 기간이 아님)
const VALUE_OPTS: &[&str] = &["-n", "--days", "--rf", "--rf-kr", "--rf-us", "--rm", "--market-kr", "--market-us"];

/// `alpha 100 NVDA`처럼 옵션 없이 쓴 숫자(5자리 이하, 6자리는 국내 종목코드)를 기간(`-n 100`)으로 바꾼다
fn days_positional(args: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(args.len() + 1);
    let mut days: Option<usize> = None;
    let mut after_opt = false;
    for a in args {
        let is_days = !after_opt && !a.is_empty() && a.len() < 6 && a.bytes().all(|b| b.is_ascii_digit());
        after_opt = VALUE_OPTS.contains(&a.as_str());
        if !is_days {
            out.push(a.clone());
            continue;
        }
        let n: usize = a.parse()?;
        if days.replace(n).is_some() {
            anyhow::bail!("기간(거래일)은 하나만 적어 주세요: {a}\n\n{USAGE}");
        }
        if !(MIN_DAYS..=MAX_DAYS).contains(&n) {
            anyhow::bail!("기간은 {MIN_DAYS}~{MAX_DAYS}거래일입니다: {n}");
        }
        out.push("-n".into());
        out.push(a.clone());
    }
    Ok(out)
}

pub async fn run(o: Opts, mut auth: TokenCache) -> Result<()> {
    let symbols = pick_symbols(&o, |m| watch::load_market(m).unwrap_or_default())?;
    let http = reqwest::Client::builder().timeout(Duration::from_secs(15)).build()?;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let specs: Vec<Spec> = [
        ("국내", o.market_kr.clone(), o.rf_kr, symbols.iter().filter(|c| is_kr(c)).cloned().collect::<Vec<_>>()),
        ("해외", o.market_us.clone(), o.rf_us, symbols.iter().filter(|c| !is_kr(c)).cloned().collect()),
    ]
    .into_iter()
    .filter(|g| !g.3.is_empty())
    .collect();
    let mut all = symbols.clone();
    all.extend(specs.iter().map(|g| g.1.clone()));
    let names = toss_ticker::fetch_names(&http, &mut auth, &all).await;
    let groups: Vec<Group> = load_all(&http, &mut auth, &specs, o.window(), tty).await?;
    let out: Vec<String> = groups.iter().map(|g| render(&build(g, &names, o.rm), &ma_of(g), color)).collect();
    print!("{}", out.join("\n"));
    Ok(())
}

/// 종목별 MA(5) (마지막 봉 종가 기준)
fn ma_of(g: &Group) -> HashMap<String, f64> {
    g.stocks
        .iter()
        .filter_map(|(code, cs)| {
            let closes: Vec<f64> = cs.iter().map(|c| c.c).collect();
            let last = *closes.last()?;
            Some((code.clone(), sma(&closes, last, MA_N)?))
        })
        .collect()
}

fn money(v: f64, code: &str) -> String {
    let krw = is_kr(code);
    let p = fmt_price(v, krw);
    if krw {
        p
    } else {
        format!("${p}")
    }
}

/// 시장 하나의 알파 표 (알파 큰 순). `ma`는 종목별 MA(5)
pub fn render(s: &Sml, ma: &HashMap<String, f64>, color: bool) -> String {
    let col = |c: &'static str| if color { c } else { "" };
    let (b, d, r) = (col("\x1b[1m"), col("\x1b[2m"), col("\x1b[0m"));
    let mut out = format!(
        "{b}젠센 알파 · {}{r}  {d}시장 {} · {} ~ {} ({}거래일) · rf {} · Rm {}{}{r}\n",
        s.title.trim_start_matches("증권시장선 · "),
        s.market,
        s.period.0,
        s.period.1,
        s.days,
        pctf(s.rf),
        pctf(s.rm),
        if s.rm_given { " (지정)" } else { "" },
    );
    out += &format!(
        "{b}{}{}{}{}{}{}{}{}{}{}{r}\n",
        padl("#", 3),
        padr("  종목", 18),
        padr("종목코드", 10),
        padl("β", 7),
        padl("R²", 6),
        padl("실현", 10),
        padl("SML기대", 10),
        padl("알파", 10),
        padl("현재가", 12),
        padl("MA(5)", 12),
    );
    let mut pts: Vec<_> = s.points.iter().map(|p| (p, s.alpha(p), s.expected_for(p))).collect();
    pts.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (i, (p, alpha, exp)) in pts.iter().enumerate() {
        let c = if *alpha >= 0.0 { col("\x1b[31m") } else { col("\x1b[34m") };
        let name: String = p.name.chars().take(7).collect();
        let (ma5, mc) = match ma.get(&p.code) {
            Some(&m) => (
                money(m, &p.code),
                if p.price > m {
                    col("\x1b[31m")
                } else if p.price < m {
                    col("\x1b[34m")
                } else {
                    ""
                },
            ),
            None => ("-".into(), ""),
        };
        out += &format!(
            "{}  {}{}{:>7.2}{:>6.2}{:>10}{:>10}{c}{}{r}{}{mc}{}{r}{}\n",
            padl(&(i + 1).to_string(), 3),
            padr(&name, 16),
            padr(&p.code, 10),
            p.beta,
            p.r2,
            pctf(p.ret),
            pctf(*exp),
            padl(&pctf(*alpha), 10),
            padl(&if p.price > 0.0 { money(p.price, &p.code) } else { "-".into() }, 12),
            padl(&ma5, 12),
            if p.periodic { format!(" {d}기간 {}일{r}", p.days) } else { String::new() },
        );
    }
    for (code, why) in &s.skipped {
        out += &format!("{d}     {code:<10}제외: {why}{r}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sml::Point;

    fn pt(code: &str, beta: f64, ret: f64) -> Point {
        Point {
            code: code.into(),
            name: String::new(),
            beta,
            r2: 0.5,
            ret,
            mret: 0.10,
            days: 250,
            short: false,
            periodic: false,
            trail: vec![],
            price: 1.0,
            chg: None,
        }
    }

    #[test]
    fn sorted_by_alpha_and_matches_sml() {
        let s = Sml {
            title: "증권시장선 · 해외".into(),
            market: "SPY".into(),
            rf: 0.04,
            rm: 0.10,
            rm_given: false,
            period: ("2025-12-19".into(), "2026-12-18".into()),
            days: 250,
            points: vec![pt("AAA", 1.0, 0.05), pt("BBB", 2.0, 0.40)],
            skipped: vec![("CCC".into(), "x".into())],
        };
        let ma = HashMap::from([("BBB".to_string(), 0.8)]);
        let t = render(&s, &ma, false);
        // BBB: 0.40 − (0.04 + 2×0.06) = +24.0%, AAA: 0.05 − 0.10 = −5.0%
        let bbb = t.find("BBB").unwrap();
        let aaa = t.find("AAA").unwrap();
        assert!(bbb < aaa, "{t}");
        assert!(t.contains("+24.0%") && t.contains("-5.0%"), "{t}");
        assert!(t.contains("제외: x") && !t.contains('\x1b'), "{t}");
        assert!(t.contains("MA(5)") && t.contains("$0.8000"), "{t}");
        // 현재가 1.0 > MA 0.8 → 빨강
        let c = render(&s, &ma, true);
        let line = c.lines().find(|l| l.contains("BBB")).unwrap();
        assert!(line.contains("\x1b[31m     $0.8000"), "{line:?}");
    }

    #[test]
    fn parses() {
        let a = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(is_cmd("alpha") && !is_cmd("alphas"));
        assert!(parse(&a(&["alpha", "-h"])).unwrap().is_none());
        let o = parse(&a(&["alpha", "us", "-n", "120"])).unwrap().unwrap();
        assert_eq!(o.days, 120);
        assert_eq!(o.trail, 0);
        assert!(parse(&a(&["alpha", "--trail", "3"])).is_err());
        // 숫자만 쓰면 기간, 6자리는 종목코드, 옵션 값은 그대로
        let o = parse(&a(&["alpha", "100", "nvda"])).unwrap().unwrap();
        assert_eq!((o.days, o.symbols.clone()), (100, a(&["NVDA"])));
        let o = parse(&a(&["alpha", "005930", "60"])).unwrap().unwrap();
        assert_eq!((o.days, o.symbols.clone()), (60, a(&["005930"])));
        let o = parse(&a(&["alpha", "us", "--rf", "4", "120"])).unwrap().unwrap();
        assert_eq!((o.days, o.rf_us), (120, 4.0));
        assert!(parse(&a(&["alpha", "100", "120", "NVDA"])).is_err());
        assert!(parse(&a(&["alpha", "10", "NVDA"])).is_err());
    }
}

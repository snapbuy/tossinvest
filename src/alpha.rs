//! `toss-ticker alpha [kr|us] [종목...]`: 종목별 젠센 알파를 표로 출력
//!
//! `toss-ticker sml`과 같은 계산(같은 기간·rf·시장 ETF·β)으로 알파 = 실현수익률 − SML 기대수익률을 구해
//! 그래프 없이 알파가 큰 순서로 한 번 출력한다.

use std::io::IsTerminal;

use anyhow::Result;
use tossinvest_brokers::auth::TokenCache;
use tossinvest_tui::alpha::{ma_of, render};
use tossinvest_tui::sml::{build, pick_symbols, specs, Group, Opts, MAX_DAYS, MIN_DAYS};

use crate::sml_toss::{load_all, parse_args};
use crate::watch;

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
    let http = tossinvest_core::http::client(tossinvest_core::http::LONG_TIMEOUT)?;
    let tty = std::io::stdout().is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let specs = specs(&o, &symbols);
    let mut all = symbols.clone();
    all.extend(specs.iter().map(|g| g.mcode.clone()));
    let names = tossinvest_brokers::toss::fetch_names(&http, &mut auth, &all).await;
    let groups: Vec<Group> = load_all(&http, &mut auth, &specs, o.window(), tty).await?;
    let out: Vec<String> = groups.iter().map(|g| render(&build(g, &names, o.rm), &ma_of(g), color)).collect();
    print!("{}", out.join("\n"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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

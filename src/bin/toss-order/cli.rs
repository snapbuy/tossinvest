//! CLI 입력: 인자 파싱, 숫자·ID·날짜 검증, 터미널 확인(`y`). 네트워크를 쓰지 않는다.

use std::{
    io::{IsTerminal, Write},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, Result};

pub const USAGE: &str = "\
사용법:
  toss-order buy  <종목> <수량> [-p 가격] [--tif DAY|CLS|OPG]
  toss-order buy  <종목> --amount <달러>          (미국 시장가 금액 주문, 정규장 중에만)
  toss-order sell <종목> <수량> [-p 가격] [--tif DAY|CLS|OPG]
  toss-order sell <종목> --amount <달러>
  toss-order buy  <종목> --amount all             (미국, 매수가능 달러 전부)
  toss-order sell <종목> --amount all             (국내·미국, 보유수량 전부 시장가 매도)
  toss-order list [--closed] [종목] [-n 개수]
  toss-order cancel <주문ID>
  toss-order status [종목] [--once] [--interval 30]
                                                주문 상태 실시간 모니터 + 계좌 잔고·보유종목.
                                                화면에서 미체결 번호 입력 후 Enter → y로 취소 (a는 전부)

조건주문 (토스 서버가 감시, 만료일까지 유효):
  toss-order buy <종목> <수량> -p 가격 --take-profit 3%   지정가 매수 체결 후 +3%에 지정가 매도 (OTO)
  toss-order take-profit <종목> 3% [수량|all]             보유분을 평균단가 +3%에 매도 (기본 지정가, 전량)
  toss-order list --cond [--closed] [종목]
  toss-order cancel --cond <조건주문ID>

변동성(σ) 익절 — 최근 250거래일 일간 수익률 표준편차만큼 비용(수수료·세금) 빼고 수익 나면 자동 매도:
  toss-order sd <종목> <수량> [-p 가격]          지정가(기본 현재가) 매수 + 체결 후 σ 익절 매도 (OTO)
  toss-order sdma <종목> [수량|all]               시장가 매수(기본 매수가능 금액 전부) → 체결되면 보유 전량을
                                                평균단가 기준 σ 익절 매도 조건주문으로 자동 등록
  toss-order sdma <미국종목> [2.5|--amount 500]  미국은 소수점 매수 가능 (수량 생략 시 매수가능 달러 전부를 소수점으로)
  toss-order buy <종목> <수량> -p 가격 --take-profit sigma     위와 같음 (1.5sigma, 2sd처럼 배수 가능)
  toss-order take-profit <종목> sigma [수량|all]               보유분을 평균단가 기준 σ 익절
    감시가 = 매수가 × (1+왕복비용) × (1+σ). 왕복비용 기본 국내 0.23%, 미국 0.2% (--fee로 변경)
    σ 산출기간(기본 250거래일)은 명령 뒤 숫자나 --days로: toss-order sdma 30 005930, toss-order sd 60 AAPL 3
    σ 값만 보기 (주문 없음): toss-ticker sd [기간] <종목...>

매매 전략 (기본값은 src/strategy.rs에서 편집):
  toss-order signal   [ma-cross] <종목>                    20일선·60일선과 매수/매도/관망 신호 (조회만)
  toss-order strategy [ma-cross] <종목> <수량> [-p 가격]    신호대로 주문: 매수 신호 + 미보유면 매수,
  toss-order strategy [ma-cross] <종목> --amount <달러>       매도 신호 + 보유면 전량 시장가 매도, 아니면 아무것도 안 함
  toss-order backtest [ma-cross] <종목> [--days 500]        과거 일봉 성과 vs 그냥 보유 (조회만)
  toss-order signal   bol [30] <종목>                      30일 볼린저 밴드와 하단 매수가 (조회만)
  toss-order strategy bol [30] <종목> <수량>                미보유면 밴드 하단 가격에 지정가 매수(당일 유효), 보유 중이면 홀딩.
                                                          매도하지 않음. 체결될 때까지 거래일마다 다시 실행
  toss-order backtest bol [30] <종목> [--days 500]          하단에서 한 번 사서 계속 보유한 성과 vs 처음부터 보유 (조회만)

  -p, --price P     지정가 (생략하면 시장가)
  --tif T           DAY(기본) / CLS(미국 지정가 장마감) / OPG(국내 시가단일가)
  --amount A        금액 주문 (달러, 미국 시장가 전용). all이면 매수는 매수가능 금액 전부,
                    매도는 보유수량 전부
  --high-value      1억원 이상 주문 확인 플래그 (API가 요구할 때만)
  --account N       accountSeq (생략 시 첫 계좌)
  --dry-run         실제로 보내지 않고 요청 내용만 출력
  --take-profit R   익절 수익률 % (예: 3, 3%, 2.5%) 또는 sigma(250일 표준편차, 1.5sigma 등). 감시가는 호가 단위로 올림
  --expire E        조건주문 만료일: YYYY-MM-DD 또는 30d (기본 30일, 최대 1년)
  --market          take-profit 조건 충족 시 시장가로 매도 (기본은 감시가 지정가)
  --base P          take-profit 기준가 (생략 시 보유 평균단가)
  --cond            list/cancel을 조건주문 대상으로
  --fast N / --slow N   이동평균 기간 (기본 20 / 60거래일)
  -k, --mult K      bol 전략의 표준편차 배수 (기본 2)
  --days N          backtest 일봉 수 (기본 500, 최대 1000) / σ 익절 산출기간 거래일 (기본 250, 10~1000)
  --fee P           backtest 매매마다 빼는 비용 % (기본 0.1) / σ 익절의 왕복 비용 % (기본 국내 0.23, 미국 0.2)
  --once            status: 한 번만 출력하고 끝냄 (터미널이 아니면 자동)
  --interval N      status: REST 재동기화 주기 초 (기본 30, 5~3600)
  --include-today   오늘(장중일 수 있는) 봉도 신호 계산에 포함 (기본은 끝난 봉만)

  주문·취소는 실행 전 터미널에서 y를 직접 입력해야 전송됩니다.";

#[derive(Clone, Default)]
pub struct Args {
    pub positional: Vec<String>,
    pub price: Option<String>,
    pub tif: Option<String>,
    pub amount: Option<String>,
    pub high_value: bool,
    pub account: Option<i64>,
    pub dry_run: bool,
    pub closed: bool,
    pub limit: Option<u32>,
    pub take_profit: Option<String>,
    pub expire: Option<String>,
    pub market: bool,
    pub base: Option<String>,
    pub cond: bool,
    pub fast: Option<usize>,
    pub slow: Option<usize>,
    pub mult: Option<f64>,
    pub days: Option<usize>,
    pub fee: Option<String>,
    pub include_today: bool,
    pub once: bool,
    pub interval: Option<u64>,
}

pub fn parse(args: &[String]) -> Result<Args> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(s) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| anyhow!("{s} 값이 필요합니다"));
        match s.as_str() {
            "-p" | "--price" => a.price = Some(val()?),
            "--tif" => a.tif = Some(val()?.to_uppercase()),
            "--amount" => a.amount = Some(val()?),
            "--high-value" => a.high_value = true,
            "--account" => a.account = Some(val()?.parse().map_err(|_| anyhow!("--account는 숫자"))?),
            "--dry-run" => a.dry_run = true,
            "--closed" => a.closed = true,
            "--take-profit" | "--tp" => a.take_profit = Some(val()?),
            "--expire" => a.expire = Some(val()?),
            "--market" => a.market = true,
            "--base" => a.base = Some(val()?),
            "--cond" => a.cond = true,
            "--fast" => a.fast = Some(val()?.parse().map_err(|_| anyhow!("--fast는 숫자"))?),
            "--slow" => a.slow = Some(val()?.parse().map_err(|_| anyhow!("--slow는 숫자"))?),
            "-k" | "--mult" => a.mult = Some(val()?.parse().map_err(|_| anyhow!("--mult는 숫자 (예: 2.5)"))?),
            "--days" => a.days = Some(val()?.parse().map_err(|_| anyhow!("--days는 숫자"))?),
            "--fee" => a.fee = Some(val()?),
            "--include-today" => a.include_today = true,
            "--once" => a.once = true,
            "--interval" => a.interval = Some(val()?.parse().map_err(|_| anyhow!("--interval은 숫자(초)"))?),
            "-n" => a.limit = Some(val()?.parse().map_err(|_| anyhow!("-n은 숫자"))?),
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            f if f.starts_with('-') && f.parse::<f64>().is_err() => bail!("알 수 없는 옵션: {f}"),
            p => a.positional.push(p.to_string()),
        }
    }
    Ok(a)
}

/// 양의 decimal 문자열인지 (API 패턴 ^\d+(\.\d+)?$ 와 동일, 0은 거부)
pub fn decimal(s: &str, what: &str) -> Result<String> {
    let ok = !s.is_empty()
        && s.split('.').count() <= 2
        && s.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    let v: f64 = s.parse().unwrap_or(0.0);
    if !ok || v <= 0.0 {
        bail!("{what}은(는) 0보다 큰 숫자여야 합니다: {s}");
    }
    Ok(s.to_string())
}

/// "3", "3%", "2.5%" → 3.0
pub fn percent(s: &str) -> Result<f64> {
    let t = s.trim().trim_end_matches('%');
    let r: f64 =
        decimal(t, "익절 수익률").map_err(|_| anyhow!("익절 수익률은 0보다 큰 숫자(%)여야 합니다: {s}"))?.parse()?;
    if r > 1000.0 {
        bail!("익절 수익률이 너무 큽니다: {s}");
    }
    Ok(r)
}

/// 주문ID·조건주문ID 형식 검사 (URL 경로에 그대로 들어가므로 영문·숫자·`-`·`_`만 허용)
pub fn check_id(id: &str) -> Result<&str> {
    if id.is_empty() || id.len() > 100 || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        bail!("주문ID 형식이 아닙니다: {id}");
    }
    Ok(id)
}

/// --amount all 인지
pub fn is_all(s: &str) -> bool {
    s.eq_ignore_ascii_case("all")
}

/// 테스트에서 터미널 대신 줄 확인 답과 물어본 횟수
#[cfg(test)]
pub mod test_confirm {
    use std::cell::Cell;
    thread_local! {
        pub static ANSWER: Cell<Option<bool>> = const { Cell::new(None) };
        pub static ASKED: Cell<usize> = const { Cell::new(0) };
    }
}

pub fn confirm(prompt: &str) -> Result<bool> {
    #[cfg(test)]
    if let Some(yes) = test_confirm::ANSWER.get() {
        test_confirm::ASKED.set(test_confirm::ASKED.get() + 1);
        return Ok(yes);
    }
    if !std::io::stdin().is_terminal() {
        bail!("표준입력이 터미널이 아니라 확인을 받을 수 없어 중단합니다. 터미널에서 직접 실행하세요.");
    }
    print!("{prompt} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"))
}

/// 일수(1970-01-01 기준) → (년, 월, 일)
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn today_kst() -> i64 {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    (secs + 9 * 3600).div_euclid(86_400)
}

/// --expire 값 → YYYY-MM-DD. 없으면 30일 뒤, "Nd"는 N일 뒤, 오늘~1년 사이만 허용
pub fn expire_date(arg: Option<&str>, today: i64) -> Result<String> {
    let day = match arg {
        None => today + 30,
        Some(s) if s.ends_with(['d', 'D']) => {
            let n: i64 = s[..s.len() - 1].parse().map_err(|_| anyhow!("--expire 형식: YYYY-MM-DD 또는 30d"))?;
            today + n
        }
        Some(s) => {
            let p: Vec<&str> = s.split('-').collect();
            let parsed = (p.len() == 3)
                .then(|| Some((p[0].parse::<i64>().ok()?, p[1].parse::<u32>().ok()?, p[2].parse::<u32>().ok()?)))
                .flatten()
                .filter(|&(_, m, d)| (1..=12).contains(&m) && (1..=31).contains(&d));
            let (y, m, d) = parsed.ok_or_else(|| anyhow!("--expire 형식: YYYY-MM-DD 또는 30d ({s})"))?;
            let day = days_from_civil(y, m, d);
            if civil_from_days(day) != (y, m, d) {
                bail!("없는 날짜입니다: {s}");
            }
            day
        }
    };
    if day < today || day > today + 365 {
        bail!("만료일은 오늘부터 1년 이내여야 합니다");
    }
    let (y, m, d) = civil_from_days(day);
    Ok(format!("{y:04}-{m:02}-{d:02}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 공백으로 나눈 인자를 파싱 (다른 모듈 테스트도 쓴다)
    pub(crate) fn args(s: &str) -> Args {
        let v: Vec<String> = s.split_whitespace().map(String::from).collect();
        parse(&v).unwrap()
    }

    #[test]
    fn parse_reads_dry_run_and_options() {
        let a = args("aapl 3 -p 190.5 --tif cls --account 2 --dry-run --high-value");
        assert!(a.dry_run && a.high_value);
        assert_eq!(a.positional, ["aapl", "3"]);
        assert_eq!(a.price.as_deref(), Some("190.5"));
        assert_eq!(a.tif.as_deref(), Some("CLS"));
        assert_eq!(a.account, Some(2));
        assert!(!args("aapl 3").dry_run);
    }

    #[test]
    fn parse_rejects_unknown_flag_and_missing_value() {
        let v = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert!(parse(&v("aapl 1 --dryrun")).is_err());
        assert!(parse(&v("aapl 1 -p")).is_err());
        assert!(parse(&v("--account x")).is_err());
    }

    #[test]
    fn decimal_validation() {
        for ok in ["1", "0.5", "190.25", "10"] {
            assert_eq!(decimal(ok, "x").unwrap(), ok);
        }
        for bad in ["0", "0.0", "", "1.", ".5", "1.2.3", "-1", "1e3", "abc"] {
            assert!(decimal(bad, "x").is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn percent_parsing() {
        assert_eq!(percent("3").unwrap(), 3.0);
        assert_eq!(percent("3%").unwrap(), 3.0);
        assert_eq!(percent("2.5%").unwrap(), 2.5);
        for bad in ["0", "0%", "-3", "abc", "%", "1001"] {
            assert!(percent(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn dates() {
        let d = days_from_civil(2026, 12, 10);
        assert_eq!(civil_from_days(d), (2026, 12, 10));
        assert_eq!(expire_date(None, d).unwrap(), "2027-01-09");
        assert_eq!(expire_date(Some("7d"), d).unwrap(), "2026-12-17");
        assert_eq!(expire_date(Some("2027-02-28"), d).unwrap(), "2027-02-28");
        assert_eq!(expire_date(Some("2026-12-10"), d).unwrap(), "2026-12-10");
        assert!(expire_date(Some("2027-02-29"), d).is_err()); // 없는 날짜
        assert!(expire_date(Some("2026-12-09"), d).is_err()); // 과거
        assert!(expire_date(Some("400d"), d).is_err()); // 1년 초과
        assert!(expire_date(Some("12/31"), d).is_err());
        assert_eq!(civil_from_days(days_from_civil(2028, 2, 29)), (2028, 2, 29));
    }

    #[test]
    fn order_ids_are_validated() {
        assert!(check_id("ord-123_ABC").is_ok());
        for bad in ["", "../accounts", "a/b", "a?x=1", "a b", "주문"] {
            assert!(check_id(bad).is_err(), "{bad}");
        }
    }
}

//! 토스증권 주문 CLI (터미널 전용)
//!
//!   toss-order buy  <종목> <수량> [-p 가격] [--tif DAY|CLS|OPG]   수량 주문 (가격 있으면 지정가, 없으면 시장가)
//!   toss-order buy  <종목> --amount <달러>                        미국 시장가 금액 주문
//!   toss-order sell <종목> <수량> [-p 가격] [--tif ...]           매도 (미국 시장가 매도만 소수점 수량 가능)
//!   toss-order sell <종목> --amount <달러>
//!   toss-order buy  <종목> --amount all                          미국: 매수가능 달러 전부로 시장가 매수
//!   toss-order sell <종목> --amount all                          보유수량 전부 시장가 매도 (국내·미국)
//!   toss-order list [--closed] [종목] [-n N]                      미체결(기본) / 종료된 주문
//!   toss-order cancel <주문ID>                                    주문 취소
//!   toss-order log [-n N] / resolve <기록번호>                     주문 기록 보기 / 증권사 내역과 견줘 보고 불명 주문 풀기
//!   toss-order status [종목] [--once] [--interval 30]             주문 상태 실시간 모니터(웹소켓 personal:order) + 계좌 잔고·보유종목,
//!                                                                 화면에서 미체결 번호 입력 → y로 취소
//!
//!   조건주문 (토스 서버가 감시 → 이 프로그램을 켜 둘 필요 없음):
//!   toss-order buy <종목> <수량> -p 가격 --take-profit 3%          OTO: 지정가 매수 체결 후 +3% 지정가 매도 감시
//!   toss-order take-profit <종목> 3% [수량|all] [--market] [--base 기준가]
//!                                                                 보유분 익절: 평균단가(또는 기준가) +3%에 매도
//!   toss-order sd <종목> <수량> [-p 가격]                          250일 일간 수익률 표준편차(σ)만큼 비용 빼고 수익 나면 자동 매도:
//!                                                                 지정가(기본 현재가) 매수 + 익절 OTO (σ 값만 보기는 toss-ticker sd)
//!   sd·sdma 앞에 숫자를 붙이면 σ 산출기간(거래일): toss-order sdma 30 <종목> (기본 250, --days N과 같음)
//!   toss-order sdma <종목> [수량|all]                              시장가 매수(기본 매수가능 금액 전부) → 체결되면 보유수량 전부를
//!                                                                 평균단가 기준 σ 익절 지정가 매도 조건주문으로 자동 등록 (확인 y 한 번)
//!   --take-profit sigma / take-profit <종목> sigma                   σ 익절을 buy·보유분·strategy에도 (1.5sigma처럼 배수 가능)
//!   toss-order list --cond [--closed] [종목]                      조건주문 목록
//!   toss-order cancel --cond <조건주문ID>                         조건주문 취소 (이미 나간 주문은 그대로)
//!
//!   매매 전략 (신호 계산은 crates/analytics/src/strategy.rs, 일봉 기준 하루 한 번 직접 실행):
//!   toss-order signal   [ma-cross] <종목> [--fast 20 --slow 60]       신호만 조회 (주문 없음)
//!   toss-order strategy [ma-cross] <종목> <수량|--amount A> [-p 가격] [--take-profit R]
//!                                                                 매수 신호면 미보유일 때만 매수, 매도 신호면 보유분 전량 시장가 매도
//!   toss-order backtest [ma-cross] <종목> [--days 500] [--fee 0.1]  과거 일봉으로 성과 확인 (주문 없음)
//!   toss-order signal|strategy|backtest bol [30] <종목> ...          볼린저 하단 매수·홀딩: 미보유면 밴드 하단에 지정가 매수, 매도 없음
//!
//!   공통: --account <accountSeq> (생략 시 첫 계좌), --dry-run (보낼 요청만 출력)
//!
//! 안전장치:
//!   - 주문·취소는 내용을 보여준 뒤 터미널에서 직접 `y`를 입력해야 전송된다.
//!     표준입력이 터미널이 아니면(파이프, 스크립트, AI 에이전트 등) 거부한다. 확인 생략 옵션은 일부러 두지 않음.
//!   - clientOrderId(멱등성 키)를 붙인다. 401 재시도는 같은 키로 보낸다.
//!   - 모든 주문·취소는 보내기 전에 기록한다(`log`). 결과가 불명확한 주문(타임아웃, 5xx 등)은 다시 보내지 않고,
//!     `resolve`로 풀 때까지 같은 종목·방향의 새 주문도 막는다. kiwoom-order와 같은 규칙 (docs/order-safety.md)
//!   - 지정가가 현재가와 10% 넘게 다르거나 예상금액이 매수가능 금액을 넘으면 확인 화면에 경고를 띄운다.
//!   - 이 기능은 MCP 서버(toss-mcp)에는 노출하지 않는다.
//!
//! 코드 구성:
//!   cli.rs       인자 파싱·입력 검증(숫자, 주문ID, 만료일)·터미널 확인. 네트워크 없음
//!   api.rs       주문 API 호출(인증·계좌 헤더, 401 재시도, 에러 메시지, 응답 없는 주문 안내)
//!   order.rs     일반 주문 본문·확인 화면·전송, 주문 조회·취소
//!   cond.rs      조건주문(OTO, 보유분 익절) 본문·확인 화면·전송, 조회·취소
//!   sigma.rs     250일 표준편차(σ) 익절: σ 계산, `sd` 명령
//!   strategy.rs  signal / strategy / backtest 명령
//!   status.rs    status 명령: 실시간 주문 이벤트·미체결·잔고 화면, 화면에서 취소
//!   인증·토큰은 crates/brokers/src/auth.rs, REST 공통은 crates/brokers/src/toss.rs와 crates/core/src/http.rs에 있다.

mod api;
mod cli;
mod cond;
mod lookup;
mod order;
mod sigma;
mod status;
mod strategy;

#[cfg(test)]
mod http_tests;
#[cfg(test)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;
#[cfg(test)]
#[path = "../../../tests/support/order_rules.rs"]
mod order_rules;

use anyhow::{bail, Result};
use tossinvest_brokers::auth::load_credentials;
use tossinvest_core::order_safety::require_terminal;
use tossinvest_core::price;

use crate::{
    api::{client_order_id, Api},
    cli::{confirm, expire_date, is_all, parse, today_kst, USAGE},
    cond::{build_oto, cancel_cond, list_cond, place_oto, print_cond_dry_run, resolve_oto, take_profit},
    order::{build_order, cancel, list, place, print_dry_run},
    strategy::{backtest, fee_rate, signal, strategy, strategy_args},
};

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = argv.first().map(|s| s.to_lowercase()) else {
        println!("{USAGE}");
        return Ok(());
    };
    // 주문 기록 보기는 인증도 네트워크도 필요 없고, resolve는 조회에 실패해도 풀 수 있다
    match cmd.as_str() {
        "log" => return api::journal()?.print_log(&argv[1..]),
        "resolve" => {
            require_terminal()?;
            return api::journal()?.resolve(&argv[1..], lookup::lookup, confirm).await;
        }
        _ => {}
    }
    let mut args = parse(&argv[1..])?;
    if !matches!(
        cmd.as_str(),
        "buy"
            | "sell"
            | "list"
            | "ls"
            | "cancel"
            | "status"
            | "st"
            | "take-profit"
            | "tp"
            | "sd"
            | "sdma"
            | "signal"
            | "strategy"
            | "backtest"
    ) {
        bail!("알 수 없는 명령: {cmd}\n\n{USAGE}");
    }

    if matches!(cmd.as_str(), "sd" | "sdma") {
        sigma::take_days_prefix(&mut args)?;
    }
    if cmd == "sd" && args.positional.is_empty() {
        bail!("종목이 필요합니다: toss-order sd <종목> <수량> [-p 가격]\n\n{USAGE}");
    }
    if cmd == "sd" && args.positional.len() == 1 {
        bail!(
            "수량이 필요합니다: toss-order sd <종목> <수량> [-p 가격]\n  σ 값만 보기는 toss-ticker로 옮겼습니다: {} {}",
            sigma::SD_VIEW_HINT,
            args.positional[0]
        );
    }
    if cmd == "sdma" && args.positional.is_empty() {
        bail!("종목이 필요합니다: toss-order sdma <종목> [수량|all]\n\n{USAGE}");
    }

    // 주문 본문은 인증 전에 만들고 검증한다 → 입력 오류는 키 없이도 바로 드러남
    let oto = match cmd.as_str() {
        "buy" if args.take_profit.is_some() => {
            Some(build_oto(&args, &client_order_id(), &expire_date(args.expire.as_deref(), today_kst())?, None)?)
        }
        "sell" if args.take_profit.is_some() => {
            bail!("--take-profit은 buy에서만 씁니다. 보유분 익절은 `toss-order take-profit <종목> 3%`")
        }
        _ => None,
    };
    let order = match cmd.as_str() {
        _ if oto.is_some() => None,
        "buy" => Some(build_order("BUY", &args, &client_order_id())?),
        "sell" => Some(build_order("SELL", &args, &client_order_id())?),
        _ => None,
    };

    // 전략 명령: 전략 이름·기간을 떼고, 매수 신호에서 낼 주문과 기간·비용 입력을 미리 검증한다
    let strat = match cmd.as_str() {
        "signal" | "strategy" | "backtest" => {
            let s = strategy_args(&args)?;
            fee_rate(&s.args)?;
            if cmd == "strategy" {
                s.check_buy()?;
            } else if s.args.take_profit.is_some() || s.args.amount.is_some() || s.args.price.is_some() {
                bail!("{cmd}는 조회 전용이라 주문 옵션(-p, --amount, --take-profit)을 받지 않습니다");
            }
            Some(s)
        }
        _ => None,
    };

    // 확인을 받을 수 없으면 조회도 하기 전에 멈춘다
    if !args.dry_run && matches!(cmd.as_str(), "buy" | "sell" | "cancel" | "take-profit" | "tp" | "sd" | "sdma") {
        require_terminal()?;
    }

    let (id, secret) = match load_credentials() {
        Ok(c) => c,
        // 인증 정보가 없어도 dry-run 주문은 검증된 요청 본문까지는 보여준다
        Err(e) if args.dry_run && oto.is_some() && oto.as_ref().unwrap().0["second"]["triggerPrice"] == "?" => {
            return Err(e.context("σ 익절은 일봉으로 σ를 계산해야 해서 dry-run에도 인증 정보가 필요합니다"));
        }
        Err(e) if args.dry_run && oto.is_some() => {
            eprintln!("인증 정보를 불러오지 못해 계좌·시세 조회 없이 요청 본문만 출력합니다: {e:#}");
            return print_cond_dry_run(&oto.unwrap().0);
        }
        Err(e) if args.dry_run && order.is_some() => {
            eprintln!("인증 정보를 불러오지 못해 계좌·시세 조회 없이 요청 본문만 출력합니다: {e:#}");
            if args.amount.as_deref().is_some_and(is_all) {
                eprintln!("--amount all: 금액(매수)·수량(매도)은 계좌 조회 후 채워지므로 아래 본문에는 빠져 있습니다");
            }
            return print_dry_run(&order.unwrap().0);
        }
        Err(e) => return Err(e),
    };
    let mut api = Api::new(id, secret)?;
    match cmd.as_str() {
        "buy" if oto.is_some() => {
            let (body, summary) = oto.expect("위에서 확인");
            // σ 익절이면 일봉으로 감시가를 채운다 (clientOrderId는 그대로)
            let (body, summary) = if body["second"]["triggerPrice"] == "?" {
                resolve_oto(&mut api, &args, body["clientOrderId"].as_str().unwrap_or_default()).await?
            } else {
                (body, summary)
            };
            place_oto(&mut api, &args, body, summary).await
        }
        "take-profit" | "tp" => take_profit(&mut api, &args).await,
        "sd" => sigma::sd(&mut api, &args).await,
        "sdma" => sigma::sdma(&mut api, &args).await,
        "signal" => signal(&mut api, strat.as_ref().expect("위에서 만듦")).await,
        "strategy" => strategy(&mut api, strat.as_ref().expect("위에서 만듦")).await,
        "backtest" => backtest(&mut api, strat.as_ref().expect("위에서 만듦")).await,
        "status" | "st" => status::status(&mut api, &args).await,
        "list" | "ls" if args.cond => list_cond(&mut api, &args).await,
        "cancel" if args.cond => cancel_cond(&mut api, &args).await,
        "buy" | "sell" => {
            let (body, summary) = order.expect("buy/sell은 위에서 본문을 만든다");
            let side = if cmd == "buy" { "BUY" } else { "SELL" };
            place(&mut api, side, &args, body, summary).await
        }
        "list" | "ls" => list(&mut api, &args).await,
        "cancel" => cancel(&mut api, &args).await,
        _ => unreachable!(),
    }
}

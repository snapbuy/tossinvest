//! 키움증권 실계좌 조회·주문 CLI (터미널 전용)
//!
//!   kiwoom-order status                                 예수금, 보유종목·평가손익, 당일 실현손익, 미체결 (국내 + 미국)
//!   kiwoom-order balance                                예수금, 보유종목·평가손익만 짧게
//!   kiwoom-order buy  <종목> <수량> [-p 가격]            매수 (가격 있으면 지정가, 없으면 시장가)
//!   kiwoom-order sell <종목> <수량|all> [-p 가격]        매도 (all은 매도가능수량 전부)
//!   kiwoom-order sdma [기간] <종목> [수량|all]           시장가 매수 → 체결되면 보유 전량을 σ 익절 지정가로 매도
//!   kiwoom-order cancel <주문번호> [종목]                미체결 잔량 전부 취소
//!   kiwoom-order log [-n N] / resolve <기록번호>         주문 기록 보기 / 증권사 내역과 견줘 보고 불명 주문 풀기
//!
//! 항상 실전 서버(`api.kiwoom.com`)만 쓴다. `KIWOOM_MOCK`은 보지 않고, 모의투자 키면 오류로 끝낸다.
//! 키는 `KIWOOM_REAL_APP_KEY`·`KIWOOM_REAL_SECRET_KEY`, 없으면 `KIWOOM_APP_KEY`·`KIWOOM_SECRET_KEY`.
//!
//! 안전장치:
//!   - 주문·취소는 내용을 보여준 뒤 터미널에서 직접 `y`를 입력해야 전송된다. 표준입력이 터미널이 아니면
//!     (파이프, 스크립트, AI 에이전트 등) 거부한다. 확인 생략 옵션은 일부러 두지 않음.
//!   - 키움 주문에는 멱등성 키가 없다. 그래서 모든 주문·취소를 보내기 전에 기록하고(`log`), 결과가 불명확한 주문은
//!     다시 보내지 않으며 `resolve`로 풀 때까지 같은 종목·방향의 새 주문도 막는다. toss-order와 같은 규칙
//!     (docs/order-safety.md)
//!
//! 코드 구성: api.rs 조회 TR·값 해석, status.rs 계좌 화면, order.rs 주문·취소,
//! sdma.rs 시장가 매수 후 σ 익절 매도.

mod api;
mod lookup;
mod order;
mod sdma;
mod status;

#[cfg(test)]
mod http_tests;
#[cfg(test)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;
#[cfg(test)]
#[path = "../../../tests/support/order_rules.rs"]
mod order_rules;

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use tossinvest_brokers::kiwoom::{is_wrong_server, ticker_running, try_index_lock, Config, TokenManager};
use tossinvest_core::order_safety::{confirm, require_terminal, Journal, Record};

const HELP: &str = "\
키움증권 실계좌 조회·주문

사용법:
  kiwoom-order status                              예수금, 보유종목·평가손익, 당일 실현손익, 미체결 주문 (국내 + 미국)
  kiwoom-order balance                             예수금, 보유종목·평가손익만 짧게
  kiwoom-order buy  <종목> <수량> [-p 가격]         매수 (-p 없으면 시장가)
  kiwoom-order sell <종목> <수량|all> [-p 가격]     매도 (all은 매도가능수량 전부)
  kiwoom-order sdma [기간] <종목> [수량|all]        시장가 매수(기본: 현금으로 살 수 있는 만큼) → 체결되면
                                                   보유 전량을 평균단가 × (1+비용) × (1+σ) 지정가로 매도
  kiwoom-order cancel <주문번호> [종목]             미체결 잔량 전부 취소 (번호는 status로 확인)
  kiwoom-order log [-n 개수]                       이 컴퓨터에서 보낸 주문 기록과 결과
  kiwoom-order resolve <기록번호>                  접수 여부를 모르는 주문을 키움 주문 내역과 견줘 보고 풀기

  종목              국내 6자리 코드(005930) 또는 미국 티커(NVDA, 거래소 지정은 NY:IBM)
  -p, --price P     지정가 (국내 원, 미국 달러)
  --exchange X      국내 거래소: KRX(기본), NXT, SOR(자동 선택)
  --days N          sdma의 σ 산출기간 (거래일, 기본 250. sdma 30 005930과 --days 30은 같음)
  --take-profit K   sdma의 익절 σ 배수 (기본 1sigma, 예: 1.5sigma)
  --fee PCT         sdma의 왕복 비용 % (기본 국내 0.23, 미국 0.2)
  --dry-run         조회까지만 하고 보낼 요청을 출력 (전송 안 함)

sdma의 매도 지정가는 당일만 유효합니다 (키움 API에 조건주문이 없음). 안 팔리면 다음 거래일에 다시 내야 합니다.
σ 값만 보기 (주문 없음): kiwoom-ticker sd [기간] <종목...>

주문·취소는 터미널에서 y를 직접 입력해야 전송됩니다.
결과를 확인하지 못한 주문이 있으면 resolve로 풀 때까지 같은 종목·방향의 주문을 보내지 않습니다.

환경변수: KIWOOM_REAL_APP_KEY, KIWOOM_REAL_SECRET_KEY (실전투자 키)
         둘 다 없으면 KIWOOM_APP_KEY, KIWOOM_SECRET_KEY를 씀
항상 실전 서버만 쓰며 KIWOOM_MOCK은 무시합니다.";

enum Cmd {
    Help,
    Status,
    Balance,
    Order(order::Req),
    Sdma(sdma::SdmaReq),
    Cancel(order::CancelReq),
}

fn parse(args: &[String]) -> Result<Cmd> {
    if args.is_empty() || args.iter().any(|a| matches!(a.as_str(), "-h" | "--help" | "help")) {
        return Ok(Cmd::Help);
    }
    let rest = &args[1..];
    match args[0].as_str() {
        "status" if rest.is_empty() => Ok(Cmd::Status),
        "status" => bail!("status는 인자가 없습니다: {}", rest.join(" ")),
        "balance" if rest.is_empty() => Ok(Cmd::Balance),
        "balance" => bail!("balance는 인자가 없습니다: {}", rest.join(" ")),
        "buy" => Ok(Cmd::Order(order::parse(order::Side::Buy, rest)?)),
        "sell" => Ok(Cmd::Order(order::parse(order::Side::Sell, rest)?)),
        "sdma" => Ok(Cmd::Sdma(sdma::parse(rest)?)),
        "cancel" => Ok(Cmd::Cancel(order::parse_cancel(rest)?)),
        c => bail!("모르는 명령: {c} (kiwoom-order --help 참고)"),
    }
}

/// 실전 서버 토큰을 받아 키를 확인한다
async fn login() -> Result<TokenManager> {
    let tokens = TokenManager::new(Config::real_from_env()?);
    if let Err(e) = tokens.get().await {
        if is_wrong_server(&format!("{e:#}")) {
            bail!(
                "모의투자 키라서 실계좌를 쓸 수 없습니다. 키움 REST API 사이트(openapi.kiwoom.com)에서 \
                 실전투자용 앱키를 발급받아 KIWOOM_REAL_APP_KEY, KIWOOM_REAL_SECRET_KEY로 설정하세요"
            );
        }
        return Err(e);
    }
    Ok(tokens)
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let journal = || Journal::from_env("kiwoom-order", "`kiwoom-order status`와 키움 앱의 주문내역(체결 포함)");
    // 주문 기록 보기는 인증도 네트워크도 필요 없고, resolve는 조회에 실패해도 풀 수 있다
    match args.first().map(String::as_str) {
        Some("log") => return journal()?.print_log(&args[1..]),
        Some("resolve") => return resolve(&journal()?, &args[1..]).await,
        _ => {}
    }
    let cmd = parse(&args)?;
    match &cmd {
        Cmd::Help => {
            println!("{HELP}");
            return Ok(());
        }
        // 확인을 받을 수 없으면 조회도 하기 전에 멈춘다
        Cmd::Order(order::Req { dry_run: false, .. })
        | Cmd::Sdma(sdma::SdmaReq { dry_run: false, .. })
        | Cmd::Cancel(order::CancelReq { dry_run: false, .. }) => require_terminal()?,
        _ => {}
    }
    let journal = journal()?;
    let tokens = login().await?;
    let result = match &cmd {
        Cmd::Help => Ok(()),
        Cmd::Status => status::status(&tokens).await,
        Cmd::Balance => status::balance(&tokens).await,
        Cmd::Order(r) => order::order(&tokens, &journal, r).await,
        Cmd::Sdma(r) => sdma::sdma(&tokens, &journal, r).await,
        Cmd::Cancel(r) => order::cancel(&tokens, &journal, r).await,
    };
    logout(&tokens).await;
    result
}

/// 다 쓴 토큰을 폐기한다. 같은 키를 쓰는 kiwoom-ticker·sml 지수 창이 떠 있으면 토큰을 같이 쓰고 있을 수 있어 그대로 둔다
async fn logout(tokens: &TokenManager) {
    if !ticker_running() && try_index_lock().is_some() {
        let _ = tokens.revoke().await;
    }
}

async fn resolve(journal: &Journal, args: &[String]) -> Result<()> {
    require_terminal()?;
    let lookup = async |r: Record| {
        let tokens = login().await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
        let found = lookup::lookup(&tokens, &r, now).await;
        logout(&tokens).await;
        found
    };
    journal.resolve(args, lookup, confirm).await
}

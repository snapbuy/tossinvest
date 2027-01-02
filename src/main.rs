//! 토스증권 Open API 웹소켓 실시간 호가 터미널 뷰어 (kiwoom-ticker와 같은 호가 상자 양식, crates/tui/src/book_box.rs)
//!
//! 사용법:
//!   export TOSS_CLIENT_ID=...
//!   export TOSS_CLIENT_SECRET=...
//!   (또는 ~/.config/toss/credentials 파일에 같은 KEY=VALUE 형식으로 저장)
//!   cargo run --release -- 005930 000660 AAPL TSLA NVDA   (국내+해외 혼합 가능)
//!
//! 종목코드를 생략하면 관심종목(toss-ticker watch), 그것도 없으면 삼성전자(005930)를 구독합니다.
//!
//! 랭킹 모드: toss-ticker rank [KR|US] [--volume|--amount|--gainers|--losers|...] [-n N] [-e 초]
//!   (자세한 옵션은 toss-ticker rank --help)
//!
//! 차트: toss-ticker chart <종목> [-d 일봉|-m 분봉] [-n N] [--line] [--once]
//!   (자세한 옵션은 toss-ticker chart --help)
//!
//! 수익률 분포: toss-ticker histo [기간] <종목...> [-w 구간폭%p]
//!   (기본 최근 250거래일, histo 150 NVDA면 150거래일. 전일 대비 종가 수익률 히스토그램과 요약 통계. 자세한 옵션은 toss-ticker histo --help)
//!
//! 수익 확률: toss-ticker prob <종목...> [-t 목표%,...] [-d 거래일] [-f 비용%]
//!   (지금 사서 1거래일 안에 비용 빼고 +0.5~5% 수익 낼 과거 확률 표와 막대. 자세한 옵션은 toss-ticker prob --help)
//!
//! 몬테카를로 시뮬레이션: toss-ticker mon <종목...> [-d 거래일] [-t 목표%] [-s 손절%] | <종목> -tick [-m 분]
//!   (과거 하루 등락으로 앞으로의 가격 경로 10,000개를 만들어 가격 범위와 손익 확률을 표시. -tick이면 앞으로 60분을 실시간 체결마다 다시 계산. 자세한 옵션은 toss-ticker mon --help)
//! 계좌 전체 몬테카를로: toss-ticker mon account [-d 거래일] [-s 손실%]
//!   (토스·키움 계좌의 보유 종목과 환율을 함께 움직여 계좌 금액의 범위와 크게 줄어들 확률을 표시. 자세한 옵션은 toss-ticker mon account --help)
//!
//! 이동평균: toss-ticker ma <N...> [종목...]
//!   (N일 종가 이동평균과 현재가 괴리. 예: ma 30 005930, ma 60. 종목 생략 시 관심종목. 자세한 옵션은 toss-ticker ma --help)
//!
//! 볼린저 밴드: toss-ticker bol [N] [종목...] [-k 배수] [-d 거래일]
//!   (N일(기본 20) 볼린저 밴드 상단·중심·하단, -d 30이면 최근 30거래일 날짜별. 종목 생략 시 관심종목. 자세한 옵션은 toss-ticker bol --help)
//!
//! 변동성(σ): toss-ticker sd [기간] <종목...> [-k 배수] [-f 비용%]
//!   (최근 250거래일 일간 수익률 표준편차와 비용 뺀 σ 익절 수익률·목표가. 주문 없음, 주문은 toss-order sd. 자세한 옵션은 toss-ticker sd --help)
//!
//! 업종별 베타: toss-ticker beta [map] [kr|us] [-d 일|-m 월|-y 년]
//!   (업종 ETF의 시장 대비 베타와 R² 표, 기본 최근 252거래일. map은 업종 × 기간 히트맵. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker beta --help)
//!
//! 유난했던 구간과 이벤트 스터디: toss-ticker evt <종목> [-d 일|-m 월|-y 년] [-e 날짜]...
//!   (우연으로 보기 어려운 수익률 구간, 그중 시장 몫, 공시·이슈일의 초과수익. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker evt --help)
//! 크게 움직인 날의 이슈: toss-ticker evt detail [종목] [날짜]... (공시·증권사 리포트·수급·뉴스. 종목을 생략하면 마지막으로 본 evt의 종목)
//! 평균 수익률 비교: toss-ticker anova|ancova [kr|us | 종목1 종목2...] [-d 일|-m 월|-y 년]
//!   (업종 ETF나 종목의 하루 평균 수익률이 서로 다른지 검정. ancova는 시장의 영향을 뺀 알파와 베타를 비교. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker anova --help)
//!
//! 시장 변동성: toss-ticker vol [-d 일|-m 월|-y 년] [--once]
//!   (VIX의 최근 1년 위치와 코스피·나스닥 변동성(기본 20일) 추이를 평온·주의·불안 색으로 10초마다 갱신. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker vol --help)
//!
//! 목표 비중: toss-ticker wt [종목...] [-l 손실한도%]
//!   (오래 보유하면서 변동성에 따라 조절할 목표 비중과 그대로 둘 범위. 주문 없음. 자세한 옵션은 toss-ticker wt --help)
//!
//! 쏠림 점검: toss-ticker risk [-s 종목한도%] [-g 묶음한도%] [-d 거래일]
//!   (내 계좌가 한 종목·업종·함께 움직이는 종목·통화에 얼마나 몰려 있는지. 주문 없음. 자세한 옵션은 toss-ticker risk --help)
//!
//! 매매 전략: toss-ticker stg [bt] [전략...] [종목...] [-d 거래일] [-p 이름=값]
//!   (한투 Open API 예제를 참고한 전략 11개의 목록·지금 신호·백테스트. 주문 없음. 자세한 옵션은 toss-ticker stg --help)
//!
//! 시장 지도: toss-ticker map [kr|us] [--top N] [--once]
//!   (시가총액 상위 종목을 크기와 등락 색으로 칠한 실시간 지도. 토스 자격증명이 없으면 네이버 시세로. 자세한 옵션은 toss-ticker map --help)
//!
//! ROE·PBR 산점도: toss-ticker sc [kr|us] [-개수 | -watch] [--once]
//!   (시가총액 상위 종목이나 관심종목의 ROE와 PBR을 실시간으로. 기호 키로 종목의 지난 결산 궤적과 호가. 토스 자격증명이 없으면 네이버 시세로. 자세한 옵션은 toss-ticker sc --help)
//!
//! 증권시장선: toss-ticker sml [kr|us] [종목...] [-n 거래일] [--rf PCT] [--rm PCT] [--once]
//!   (베타 vs 실현수익률, CAPM. 실시간 체결로 수익률·알파 갱신. kr은 코스피·코스피200·코스피200 선물·코스닥, us는 나스닥100 선물·나스닥·S&P 500 시세 상자.
//!    자세한 옵션은 toss-ticker sml --help)
//!
//! 알파: toss-ticker alpha [kr|us] [종목...] [-n 거래일] [--rf PCT] [--rm PCT]
//!   (sml과 같은 계산의 젠센 알파를 알파 큰 순으로 표 한 번 출력. 자세한 옵션은 toss-ticker alpha --help)
//!
//! 공분산·상관계수: toss-ticker cov|corl [기간] <종목1> <종목2> [종목...] | [--kr|--us] --top N
//! 상관관계 히트맵: toss-ticker corl map (종목·기간·--top은 corl과 같음)
//!   (최근 250거래일 일간 수익률의 종목 간 공분산·상관계수 표. 자세한 옵션은 toss-ticker cov --help)
//! 효율적 투자선: toss-ticker frontier [기간] <종목1> <종목2> [종목...] | [--kr|--us] --top N
//!   (변동성·수익률 그래프와 최대샤프·최소위험 비중 표. 자세한 옵션은 toss-ticker frontier --help)
//! 한국 시가 갭 예상: toss-ticker gap [종목...] [--top N], 확률 분포 그림: toss-ticker gap chart [종목...]
//!   (간밤 미국장으로 다음 시가가 전날 종가보다 얼마나 벌어져 시작할지. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker gap --help)
//! 주가 예측: toss-ticker prd <종목...> [거래일] [--once]
//!   (BSTS와 GARCH 모형으로 본 앞으로의 가격 범위와 분포. 현재가에 맞춰 실시간 갱신. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker prd --help)
//! 라쏘 회귀: toss-ticker lasso [기간] <종목> [후보...] [--kr|--us] [--top N]
//!   (그 종목의 하루 등락을 설명하는 종목만 골라 표로. 자세한 옵션은 toss-ticker lasso --help)
//! 발행·유통주식수: toss-ticker ns|cs <종목...>
//!   (ns는 발행주식수, cs는 유통주식수와 유통비율. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker ns --help)
//! 현금흐름: toss-ticker cash <종목...> [-q]
//!   (기업의 영업·투자·재무 현금흐름과 FCF 표·막대·요약. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker cash --help)
//! 설비투자: toss-ticker cpx <종목...>
//!   (기업의 설비투자 추이와 매출·영업현금·감가상각 대비 비율. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker cpx --help)
//! 순이익: toss-ticker np <종목...>
//!   (기업의 순이익 추이와 매출·영업이익·이익률. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker np --help)
//! 매출 성장: toss-ticker rev <종목...>
//!   (기업의 매출 추이와 성장률·연평균 성장률. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker rev --help)
//! 손익계산서: toss-ticker inc <종목...>
//!   (매출에서 순이익까지 항목별 추이와 이익률. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker inc --help)
//! 대차대조표: toss-ticker bal <종목...>
//!   (자산·부채·자본 요약과 부채비율·유동비율·순현금. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker bal --help)
//! EPS·PER 변화: toss-ticker eps|per chart <종목...>
//!   (분기·연간 막대그래프와 상승·하락률. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker eps --help)
//! 재무 그래프: toss-ticker rev|inc|np|cash|cpx|bal|fds chart <종목...>
//!   (그 명령의 핵심 항목을 막대그래프와 증감률로. 토스 자격증명 없이 됨)
//! 배당: toss-ticker div [chart|ex] <종목...>
//!   (배당 내역과 배당수익률, chart면 막대그래프. 모두 전기 대비 증감률 표시. ex면 예상 배당금 기준 배당락 오차율. 국내는 결산·분기 구분과 사전·사후 공시도. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker div --help)
//! 재무 요약: toss-ticker fds <종목...>
//!   (위 재무 명령들의 핵심을 한 화면에. 토스 자격증명 없이 됨. 자세한 옵션은 toss-ticker fds --help)
//!
//! 연결 진단: toss-ticker doctor [toss|kiwoom|kis]
//!   (증권사 키·토큰·시세·계좌 조회·실시간 포트를 차례로 확인. 조회만 함. 자세한 옵션은 toss-ticker doctor --help)
//!
//! 명령은 소문자, 종목은 대문자로 구분한다: fds·cash·np·eps 등은 명령, FDS·CASH·NP·EPS는 종목
//!
//! 관심종목: toss-ticker watch [kr|us] [add|rm|list|clear|pick] [종목...] [-s rate] [--once]
//!   (자세한 옵션은 toss-ticker watch --help)
//!   종목코드 없이 실행하면 저장된 관심종목을 실시간으로 구독합니다 (비어 있으면 삼성전자).

mod alpha;
mod anova;
mod beta;
mod bol_toss;
mod chart;
mod covcorl_toss;
mod doctor;
mod evt;
mod evt_detail;
mod finance;
mod flow;
mod gap;
mod histo_toss;
mod lasso_toss;
mod ma_toss;
mod map;
mod mon_account;
mod mon_tick;
mod mon_toss;
mod my_account;
mod prd;
mod prob_toss;
mod quote;
mod rank;
mod risk;
mod rsi_toss;
mod sc;
mod sd_toss;
mod shares;
mod short;
mod sml_book;
mod sml_toss;
mod stg_toss;
mod valuation_toss;
mod vol;
mod watch;
mod wt_toss;

use std::{
    collections::BTreeMap,
    env,
    fmt::Display,
    future::Future,
    io::IsTerminal,
    time::{Duration, Instant},
};

use anyhow::{bail, Result};
use futures_util::future::LocalBoxFuture;
use tokio::time::interval;
use tossinvest_brokers::auth::{load_credentials, TokenCache};
use tossinvest_brokers::live::{Event, Live};
use tossinvest_brokers::ws::{declaration, MAX_SUBS_PER_CONN};
use tossinvest_tui::book_box::{self, BOLD, DIM, RST};
use tossinvest_tui::cli::{until_ctrl_c, until_ctrl_c_live};
use tossinvest_tui::finance::{balance, capex, cashflow, chart as finance_chart, income, netprofit, overview, revenue};
use tossinvest_tui::{
    anova as anova_view, beta as beta_view, bollinger, covcorl, dividend, evt as evt_view,
    evt_detail as evt_detail_view, flow as flow_view, gap as gap_view, histo, lasso, ma, market_map, montecarlo,
    prd as prd_view, risk as risk_view, rsi, scatter, sd, shares as shares_view, short as short_view, strategy,
    valuation, volatility, weight,
};

use quote::{apply_message, box_view, depth_of, seed_quotes, Quote};

const FRAME_MS: u64 = 250; // 체결이 몰려도 화면은 초당 4번까지만

// ───────────────────────── 화면 ─────────────────────────

/// 실시간 화면을 다시 그린다. 커서만 맨 위로 옮겨 덮어쓰고(`ESC[H` … `ESC[J`), 터미널 크기에 맞춰 자르고,
/// 동기화 출력(?2026)으로 감싸 깜박이지 않게 한다. 터미널 크기가 바뀌면 한 번 지우고 다시 그림
fn render(quotes: &BTreeMap<String, Quote>, status: &str) {
    use std::sync::Mutex;
    // 터미널 크기는 stty를 띄워 읽으므로 1초마다만 확인
    static SIZE: Mutex<Option<((usize, usize), Instant)>> = Mutex::new(None);
    let (size, resized) = {
        let mut g = SIZE.lock().unwrap_or_else(|e| e.into_inner());
        match *g {
            Some((s, t)) if t.elapsed() < Duration::from_secs(1) => (s, false),
            prev => {
                let s = book_box::term_size();
                *g = Some((s, Instant::now()));
                (s, prev.is_none_or(|(p, _)| p != s))
            }
        }
    };
    if resized {
        print!("\x1b[2J");
    }
    // 커서 숨김: 덮어쓰는 동안 커서가 화면을 훑고 지나가는 것도 깜박임처럼 보임 (종료 시 main에서 복구)
    print!("\x1b[?25l");
    book_box::draw(&screen(quotes, status, size.0), size);
}

/// 실시간 호가 화면 한 프레임: 상태 줄 + 종목별 호가 상자 (kiwoom-ticker와 같은 양식)
fn screen(quotes: &BTreeMap<String, Quote>, status: &str, cols: usize) -> String {
    let head = format!("{BOLD}토스 실시간 호가{RST} {DIM}· {status} · {} · Ctrl-C 종료{RST}", book_box::now_hms());
    let depth = depth_of(quotes);
    let boxes: Vec<Vec<String>> =
        quotes.iter().map(|(code, q)| book_box::book_box(&box_view(code, q), depth)).collect();
    book_box::screen(&boxes, &head, cols)
}

// ───────────────────────── main ─────────────────────────

/// 종목 없이 명령만 쳤을 때 덧붙이는 안내. 명령 이름이 티커이기도 하면(FDS, CASH) 시세를 보려던 것일 수 있다
fn ticker_hint(args: &[String]) -> Option<String> {
    let [cmd] = args else { return None };
    let name = cmd.strip_prefix("--").unwrap_or(cmd);
    let up = name.to_ascii_uppercase();
    Some(format!("소문자 {name}은(는) 명령, 대문자 {up}은(는) 종목입니다. {up} 종목의 시세는 toss-ticker {up}"))
}

fn print_usage(args: &[String], usage: &str) {
    println!("{usage}");
    if let Some(h) = ticker_hint(args) {
        println!("\n{h}");
    }
}

/// 재무 명령 하나. 모두 종목 목록만 받고 토스 자격증명 없이 돈다
struct Finance {
    is_cmd: fn(&str) -> bool,
    usage: &'static str,
    run: fn(Vec<String>) -> LocalBoxFuture<'static, Result<()>>,
}

const FINANCE: [Finance; 6] = [
    Finance { is_cmd: capex::is_cmd, usage: capex::USAGE, run: |s| Box::pin(finance::capex(s)) },
    Finance { is_cmd: netprofit::is_cmd, usage: netprofit::USAGE, run: |s| Box::pin(finance::netprofit(s)) },
    Finance { is_cmd: revenue::is_cmd, usage: revenue::USAGE, run: |s| Box::pin(finance::revenue(s)) },
    Finance { is_cmd: income::is_cmd, usage: income::USAGE, run: |s| Box::pin(finance::income(s)) },
    Finance { is_cmd: balance::is_cmd, usage: balance::USAGE, run: |s| Box::pin(finance::balance(s)) },
    Finance { is_cmd: overview::is_cmd, usage: overview::USAGE, run: |s| Box::pin(finance::overview(s)) },
];

fn load_auth() -> Result<TokenCache> {
    let (client_id, client_secret) = load_credentials()?;
    Ok(TokenCache::new(client_id, client_secret))
}

/// 토스 자격증명으로 표를 한 번 찍는 명령. 옵션이 없으면(`--help` 등) 사용법만 출력
async fn toss_table<O, F>(opts: Option<O>, usage: impl Display, run: impl FnOnce(O, TokenCache) -> F) -> Result<()>
where
    F: Future<Output = Result<()>>,
{
    let Some(opts) = opts else {
        println!("{usage}");
        return Ok(());
    };
    until_ctrl_c(run(opts, load_auth()?)).await
}

/// 토스 자격증명 없이 도는 명령. 옵션이 없으면 사용법(과 같은 이름의 종목 안내)만 출력
async fn public_table<O, F>(args: &[String], opts: Option<O>, usage: &str, run: impl FnOnce(O) -> F) -> Result<()>
where
    F: Future<Output = Result<()>>,
{
    let Some(opts) = opts else {
        print_usage(args, usage);
        return Ok(());
    };
    until_ctrl_c(run(opts)).await
}

/// 첫 인자가 명령이면 실행하고 true, 아니면(종목코드 등) false.
/// 옵션 오류와 사용법은 자격증명을 읽기 전에 나온다
async fn run_command(args: &[String]) -> Result<bool> {
    let Some((cmd, rest)) = args.split_first() else { return Ok(false) };
    if let Some(kind) = finance_chart::command(args) {
        public_table(args, finance_chart::parse_args(kind, args)?, kind.usage(), finance::chart).await?;
        return Ok(true);
    }
    match cmd.as_str() {
        "doctor" | "--doctor" => {
            let Some(brokers) = doctor::parse_args(rest)? else {
                println!("{}", doctor::USAGE);
                return Ok(true);
            };
            until_ctrl_c(doctor::run(brokers)).await?;
        }
        "rank" | "--rank" => {
            let Some(opts) = rank::parse_args(rest)? else {
                println!("{}", rank::USAGE);
                return Ok(true);
            };
            until_ctrl_c_live(rank::run(opts, load_auth()?)).await?;
        }
        "chart" | "--chart" => {
            let opts = chart::parse_args(rest)?;
            until_ctrl_c_live(chart::run(opts, load_auth()?)).await?;
        }
        "histo" | "--histo" => {
            let opts = histo::parse_args(rest)?;
            until_ctrl_c(histo_toss::run(opts, load_auth()?)).await?;
        }
        "prob" | "--prob" => {
            let opts = prob_toss::parse_args(rest)?;
            until_ctrl_c(prob_toss::run(opts, load_auth()?)).await?;
        }
        "sml" | "--sml" => {
            let opts = sml_toss::parse_args(rest)?;
            until_ctrl_c_live(sml_toss::run(opts, load_auth()?)).await?;
        }
        "watch" | "--watch" | "watchlist" => {
            let all = rest;
            let (market, rest) = watch::split_market(all);
            let cmd = watch::parse_args(rest)?;
            if let watch::Cmd::Pick { top, dry_run, once, on_new } = cmd {
                // kr/us를 쓰지 않았으면 두 목록 모두
                let both = [watch::Market::Kr, watch::Market::Us];
                let markets = if rest.len() == all.len() { &both[..] } else { &[market] };
                let auth = if once || !std::io::stdout().is_terminal() {
                    None
                } else {
                    // 표를 보는 데는 키가 필요 없으므로, 없으면 실시간 갱신만 뺀다
                    load_auth().map_err(|e| eprintln!("실시간 갱신 없이 한 번만 표시합니다: {e:#}\n")).ok()
                };
                if auth.is_some() {
                    until_ctrl_c_live(watch::picks::run(markets, top, dry_run, None, auth)).await?;
                } else {
                    until_ctrl_c(watch::picks::run(markets, top, dry_run, on_new.as_deref(), None)).await?;
                }
            } else if !watch::run_local(&cmd, market)? {
                until_ctrl_c_live(watch::run(cmd, market, load_auth()?)).await?;
            }
        }
        c if rsi::is_cmd(c) => toss_table(rsi::parse_args(args)?, rsi::USAGE, rsi_toss::run).await?,
        c if ma::is_cmd(c) => toss_table(ma_toss::parse_args(args)?, ma_toss::usage(), ma_toss::run).await?,
        c if bollinger::is_cmd(c) => toss_table(bol_toss::parse_args(args)?, bollinger::usage(), bol_toss::run).await?,
        c if sd::is_cmd(c) => toss_table(sd_toss::parse_args(args)?, sd_toss::usage(), sd_toss::run).await?,
        c if weight::is_cmd(c) => toss_table(weight::parse_args(args)?, weight::USAGE, wt_toss::run).await?,
        c if risk_view::is_cmd(c) => toss_table(risk_view::parse_args(args)?, risk_view::USAGE, risk::run).await?,
        c if strategy::is_cmd(c) => {
            let opts = strategy::parse_args(args)?;
            match opts {
                Some(o) if o.mode == strategy::Mode::List => stg_toss::list(&o),
                opts => toss_table(opts, strategy::USAGE, stg_toss::run).await?,
            }
        }
        c if alpha::is_cmd(c) => toss_table(alpha::parse(args)?, alpha::USAGE, alpha::run).await?,
        c if lasso::is_cmd(c) => toss_table(lasso::parse_args(args)?, lasso::USAGE, lasso_toss::run).await?,
        c if montecarlo::is_cmd(c) && montecarlo::account::wanted(args) => {
            toss_table(montecarlo::account::parse_args(args)?, montecarlo::account::USAGE, mon_account::run).await?
        }
        c if montecarlo::is_cmd(c) => {
            let opts = montecarlo::parse_args(args)?;
            match opts {
                Some(o) if o.tick.is_some() => until_ctrl_c_live(mon_tick::run(o, load_auth()?)).await?,
                opts => toss_table(opts, montecarlo::USAGE, mon_toss::run).await?,
            }
        }
        c if valuation::Kind::of(c).is_some() => {
            public_table(args, valuation::parse_args(args)?, valuation::USAGE, valuation_toss::run).await?
        }
        "div" | "--div" => public_table(args, dividend::parse_args(rest)?, dividend::USAGE, finance::dividend).await?,
        "evt" | "--evt" if rest.first().is_some_and(|a| a == "detail") => {
            let opts = evt_detail_view::parse_args(&rest[1..])?;
            public_table(args, opts, evt_detail_view::USAGE, evt_detail::run).await?
        }
        "evt" | "--evt" => public_table(args, evt_view::parse_args(rest)?, evt_view::USAGE, evt::run).await?,
        "gap" | "--gap" => public_table(args, gap_view::parse_args(rest)?, gap_view::USAGE, gap::run).await?,
        "prd" | "--prd" => match prd_view::parse_args(rest)? {
            // 키가 없어도 네이버 시세로 돈다
            Some(o) if prd::is_live(&o) => until_ctrl_c_live(prd::live(o, load_auth().ok())).await?,
            opts => public_table(args, opts, prd_view::USAGE, prd::once).await?,
        },
        "bond" | "--bond" => bail!("채권 호가는 hantu-ticker bond로 옮겼습니다 (단축 명령 h2 bond)"),
        "flow" | "--flow" => {
            let opts = flow_view::parse_args(rest)?;
            // 키가 없어도 네이버 자료로 돈다. 시장 전체에는 키를 쓰지 않는다
            let auth = opts.as_ref().filter(|o| !o.symbols.is_empty()).and_then(|_| load_auth().ok());
            public_table(args, opts, flow_view::USAGE, |o| flow::run(o, auth)).await?
        }
        "short" | "--short" => {
            let opts = short_view::parse_args(rest)?;
            // 미국 종목만 보면 키가 필요 없다
            let auth = opts.as_ref().filter(|o| !o.kr.is_empty()).map(|_| load_auth()).transpose()?;
            public_table(args, opts, short_view::USAGE, |o| short::run(o, auth)).await?
        }
        c if shares_view::Kind::of(c).is_some() => {
            public_table(args, shares_view::parse_args(args)?, shares_view::USAGE, shares::run).await?
        }
        c if beta_view::is_cmd(c) => {
            public_table(args, beta_view::parse_args(args)?, beta_view::USAGE, beta::run).await?
        }
        c if volatility::is_cmd(c) => {
            let opts = volatility::parse_args(args)?;
            match opts {
                Some(o) if vol::is_live(&o) => until_ctrl_c_live(vol::live(o)).await?,
                opts => public_table(args, opts, volatility::USAGE, vol::once).await?,
            }
        }
        c if market_map::is_cmd(c) => {
            let Some(opts) = market_map::parse_args(args)? else {
                print_usage(args, market_map::USAGE);
                return Ok(true);
            };
            // 키가 없어도 네이버 시세로 돈다
            until_ctrl_c_live(map::run(opts, load_auth().ok())).await?;
        }
        "sc" | "--sc" => {
            let Some(opts) = scatter::parse_args(args)? else {
                print_usage(args, scatter::USAGE);
                return Ok(true);
            };
            // 키가 없어도 네이버 시세로 돈다 (호가만 없음)
            until_ctrl_c_live(sc::run(opts, load_auth().ok())).await?;
        }
        c if cashflow::is_cmd(c) => {
            public_table(args, cashflow::parse_args(args)?, cashflow::USAGE, finance::cashflow).await?
        }
        c => {
            if let Some(kind) = covcorl::Kind::of(c) {
                toss_table(covcorl::parse_args(args)?, kind.usage(), covcorl_toss::run).await?;
            } else if let Some(kind) = anova_view::Kind::of(c) {
                public_table(args, anova_view::parse_args(kind, args)?, &kind.usage(), anova::run).await?;
            } else if let Some(f) = FINANCE.iter().find(|f| (f.is_cmd)(c)) {
                public_table(args, cashflow::parse_symbols(rest, f.usage)?, f.usage, f.run).await?;
            } else {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let args: Vec<String> = env::args().skip(1).collect();
    if run_command(&args).await? {
        return Ok(());
    }

    let mut auth = load_auth()?;

    let mut codes: Vec<String> = Vec::new();
    for c in args.iter().flat_map(|a| watch::split_codes(a)) {
        if !watch::valid_code(&c) || c.starts_with('-') {
            bail!("알 수 없는 종목코드·옵션: {c}\n\n사용법: toss-ticker [종목...]  (chart, histo, prob, mon, prd, rsi, ma, bol, sd, per, eps, ns, cs, flow, short, div, cash, cpx, np, rev, inc, bal, fds, sml, alpha, beta, anova, ancova, evt, gap, cov, corl, frontier, lasso, vol, wt, risk, stg, map, sc, watch, rank, doctor 는 각 --help 참고)");
        }
        if !codes.contains(&c) {
            codes.push(c);
        }
    }
    if codes.is_empty() {
        codes = watch::load().unwrap_or_default();
        let max = MAX_SUBS_PER_CONN / 2;
        if codes.len() > max {
            eprintln!("관심종목 {}개 중 앞의 {max}개만 실시간 구독합니다 (연결당 구독 한도)", codes.len());
            codes.truncate(max);
        }
    }
    if codes.is_empty() {
        codes.push("005930".into());
    }
    if codes.len() * 2 > MAX_SUBS_PER_CONN {
        bail!("연결당 구독 한도 {MAX_SUBS_PER_CONN}건 초과 (종목당 체결+호가 2건)");
    }

    let mut quotes: BTreeMap<String, Quote> = BTreeMap::new();
    let http = tossinvest_core::http::client(tossinvest_core::http::READ_TIMEOUT)?;
    seed_quotes(&http, &mut auth, &codes, &mut quotes).await;

    // 로컬 허브를 거쳐 다른 toss 프로그램과 연결 하나를 같이 씀 (계정당 웹소켓 2개 제한)
    let mut live = Live::new(declaration(&codes)).waiting_text("연결됨");
    let work = async {
        let mut frame = interval(Duration::from_millis(FRAME_MS));
        frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut dirty = true; // 마지막으로 그린 뒤 바뀐 게 있는지
        loop {
            match live.ensure(&mut auth).await {
                Some(Err(e)) if tossinvest_core::http::kind(&e) == tossinvest_core::http::ErrorKind::Forbidden => {
                    return Err(e); // 허용 IP 미등록·권한 없음: 재시도해도 소용없음
                }
                Some(_) => dirty = true,
                None => {}
            }
            tokio::select! {
                _ = frame.tick(), if dirty => {
                    let status = match live.status() {
                        "실시간" => "실시간 수신 중",
                        s => s,
                    };
                    render(&quotes, status);
                    dirty = false;
                }
                ev = live.next() => match ev {
                    Event::Message { topic, data } => {
                        apply_message(&mut quotes, &topic, &data);
                        dirty = true;
                    }
                    Event::Rejected(rej) => {
                        // 거부된 항목은 다음 선언에서도 또 거부되므로 목록에서 빼고 다시 선언
                        for r in &rej {
                            if let Some(code) = r["target"].as_str().and_then(|t| t.rsplit(':').next()) {
                                codes.retain(|c| c != code);
                                quotes.remove(code);
                            }
                        }
                        live.set_declaration(declaration(&codes));
                        dirty = true;
                    }
                    Event::Idle => {}
                    _ => dirty = true,
                },
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };

    until_ctrl_c_live(work).await
}

#[cfg(test)]
#[path = "../tests/support/responses.rs"]
mod responses;
#[cfg(test)]
mod tests {
    use super::*;
    use quote::Ohlc;
    use tossinvest_tui::book_box::Level;

    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut esc = false;
        for ch in s.chars() {
            if esc {
                esc = !ch.is_ascii_alphabetic();
            } else if ch == '\x1b' {
                esc = true;
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn screen_matches_kiwoom_layout() {
        let mut quotes = BTreeMap::new();
        quotes.insert(
            "005930".to_string(),
            Quote {
                name: "삼성전자".into(),
                price: "180800".into(),
                base: Some(174000.0),
                ohlc: Ohlc::from_candle(&serde_json::json!({
                    "openPrice": "180700", "highPrice": "181000", "lowPrice": "176200", "closePrice": "180800"
                })),
                day_volume: Some(17556721.0),
                asks: vec![Level { price: 180900.0, qty: 17621.0, delta: 0.0 }],
                bids: vec![Level { price: 180800.0, qty: 3506.0, delta: 0.0 }],
                ..Default::default()
            },
        );
        let s = plain(&screen(&quotes, "연결됨", 200));
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines[0].starts_with("토스 실시간 호가 · 연결됨 · "), "{s}");
        assert!(lines[2].starts_with("삼성전자(005930)") && lines[2].ends_with("180,800  ▲6,800 +3.91%"), "{s}");
        assert!(lines[3].starts_with("거래량 17,556,721"), "{s}");
        assert!(
            lines[4].starts_with("시 180,700  고 181,000  저 176,200") && lines[4].ends_with("기준 174,000"),
            "{s}"
        );
        assert!(s.contains("17,621 │   180,900  +3.97 │"), "{s}");
        assert!(s.contains("│   180,800  +3.91 │      3,506"), "{s}");
        // 받은 호가가 1단계뿐이면 위아래 1줄씩
        assert_eq!(lines.len(), 2 + 4 + 2 + 2);
    }
}

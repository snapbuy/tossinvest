//! 토스증권 Open API 공용 코드 (터미널 뷰어 `toss-ticker`, 주문 CLI `toss-order`, MCP 서버 `toss-mcp`가 공유)
//!
//! - [`auth`]: 자격증명·토큰 발급·프로세스 간 토큰 공유
//! - [`bollinger`]: 볼린저 밴드 상단·중심·하단 계산과 표 (toss-ticker bol)
//! - [`cli`]: 명령 실행 틀 (Ctrl-C 종료, 커서 되살리기)
//! - [`ws`]: 웹소켓 구독 선언·에러 프레임 분류
//! - [`live`]: 실시간 연결 관리 (재연결·PING·무응답 감지, 모든 실시간 화면 공용)
//! - [`kiwoom`]: 키움증권 REST 토큰 관리·실시간 웹소켓 클라이언트
//! - [`kiwoom_rest`]: 키움 REST 일봉·현재가 조회 (kiwoom-ticker·kiwoom-order 공용)
//! - [`ma`]: 이동평균 표의 옵션·계산·출력 (toss-ticker ma·kiwoom-ticker ma 공용)
//! - [`prob`]: 지금 사면 N거래일 안에 +목표% 수익 낼 확률 (toss-ticker·kiwoom-ticker 공용)
//! - [`quotes`]: sml 옆 지수·선물 시세 상자 (네이버·야후·키움 업종지수)
//! - [`sd`]: σ·익절 목표 표의 옵션과 출력 (toss-ticker sd·kiwoom-ticker sd 공용)
//! - [`sigma`]: 일간 수익률 표준편차(σ)와 σ 익절 (sd 표, toss-order·kiwoom-order σ 익절 공용)
//! - [`sml`]: 증권시장선 옵션·계산·그래프 (toss-ticker sml·kiwoom-ticker sml 공용)
//! - [`text`]: 표시 폭 계산·채움·자르기 (모든 화면 공용)
//! - [`toss`]: 토스 REST 조회 (토큰 재발급, 여러 종목 동시 조회)
//!
//! 공통 자료형과 규칙(`date`, `http`, `order_safety` 등)은 `tossinvest-core` 크레이트에 있고 여기서 다시 내보낸다.
//! 자주 쓰는 항목은 루트에서 다시 내보내므로 `toss_ticker::api_get`처럼 바로 쓸 수 있다.

pub mod auth;
pub mod bollinger;
pub mod book_box;
pub mod candles;
pub mod cli;
pub mod hub;
pub mod kiwoom;
pub mod kiwoom_rest;
pub mod live;
pub mod ma;
pub mod prob;
pub mod quotes;
pub mod sd;
pub mod sigma;
pub mod sml;
pub mod strategy;
pub mod text;
pub mod toss;
pub mod ws;

#[cfg(test)]
#[path = "../tests/support/mock_http.rs"]
mod mock_http;

pub use tossinvest_core::{date, file, http, order_lookup, order_safety, price, symbol, value, watchlist};

pub use auth::{credentials_path, load_credentials, StoredToken, TokenCache, TokenStore, TOKEN_URL};
pub use http::{decode_body, is_not_found, is_unauthorized, read_body, redact, ApiError};
pub use symbol::{is_kr, normalize_code, with_commas};
pub use toss::{api_get, api_get_token, api_get_token_with, fetch_all, fetch_names, with_token, GetOpts, API_BASE};
pub use ws::{declaration, trade_declaration, ws_error_is_auth, ws_error_is_benign, MAX_SUBS_PER_CONN, WS_URL};

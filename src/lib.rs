//! 토스증권 Open API 공용 코드 (터미널 뷰어 `toss-ticker`, 주문 CLI `toss-order`, MCP 서버 `toss-mcp`가 공유)
//!
//! 공통 자료형과 규칙(`date`, `http`, `order_safety` 등)은 `tossinvest-core` 크레이트에 있고, 증권사·공개 자료 조회(`auth`, `toss`,
//! `kiwoom`, `public` 등)는 `tossinvest-brokers` 크레이트에, 계산은 `tossinvest-analytics` 크레이트에
//! 있다. 모두 여기서 다시 내보낸다.
//! 자주 쓰는 항목은 루트에서 다시 내보내므로 `toss_ticker::api_get`처럼 바로 쓸 수 있다.

/// 시세 상자의 상태, 조회, 그리기를 한곳에 모은 것
pub mod quotes {
    pub use tossinvest_brokers::public::quotes::*;
    pub use tossinvest_tui::quotes::*;
}

pub use tossinvest_analytics::{sigma, strategy};
pub use tossinvest_brokers::{auth, candles, hub, kiwoom, kiwoom_rest, live, public, toss, ws};
pub use tossinvest_core::{date, file, http, order_lookup, order_safety, price, symbol, value, watchlist};
pub use tossinvest_tui::{bollinger, book_box, cli, ma, prob, sd, sml, text};

pub use auth::{credentials_path, load_credentials, StoredToken, TokenCache, TokenStore, TOKEN_URL};
pub use http::{decode_body, is_not_found, is_unauthorized, read_body, redact, ApiError};
pub use symbol::{is_kr, normalize_code, with_commas};
pub use toss::{api_get, api_get_token, api_get_token_with, fetch_all, fetch_names, with_token, GetOpts, API_BASE};
pub use ws::{declaration, trade_declaration, ws_error_is_auth, ws_error_is_benign, MAX_SUBS_PER_CONN, WS_URL};

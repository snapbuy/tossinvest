//! 바깥에서 데이터를 가져오고 주문을 보내는 일: 토스증권, 키움증권, 공개 시세·재무. 계산과 화면은 넣지 않는다
//!
//! - [`auth`]: 자격증명·토큰 발급·프로세스 간 토큰 공유
//! - [`candles`]: 토스 일봉·분봉 조회와 디스크 캐시
//! - [`hub`]: 여러 프로세스가 토스 웹소켓 연결 하나를 나눠 쓰기
//! - [`kiwoom`]: 키움증권 REST 토큰 관리·실시간 웹소켓 클라이언트
//! - [`kiwoom_rest`]: 키움 REST 일봉·현재가 조회 (kiwoom-ticker·kiwoom-order 공용)
//! - [`live`]: 실시간 연결 관리 (재연결·PING·무응답 감지, 모든 실시간 화면 공용)
//! - [`public`]: 네이버·야후의 공개 시세와 재무 자료
//! - [`toss`]: 토스 REST 조회 (토큰 재발급, 여러 종목 동시 조회)
//! - [`ws`]: 웹소켓 구독 선언·에러 프레임 분류

pub mod auth;
pub mod candles;
pub mod hub;
pub mod kiwoom;
pub mod kiwoom_rest;
pub mod live;
pub mod public;
pub mod toss;
pub mod ws;

#[cfg(test)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

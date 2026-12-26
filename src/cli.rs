//! 실행 파일들이 같이 쓰는 명령 실행 틀: Ctrl-C로 끝내기, 커서 되살리기

use std::future::Future;

use anyhow::Result;

const SHOW_CURSOR: &str = "\x1b[?25h";

/// `work`가 끝나거나 Ctrl-C를 누를 때까지 돌린다. Ctrl-C는 정상 종료로 본다. 표를 한 번 찍고 끝나는 명령용
pub async fn until_ctrl_c(work: impl Future<Output = Result<()>>) -> Result<()> {
    tokio::select! {
        r = work => r,
        _ = tokio::signal::ctrl_c() => { println!("\n종료합니다."); Ok(()) }
    }
}

/// [`until_ctrl_c`]와 같지만 어떻게 끝나든 커서를 되살린다. 커서를 숨기고 다시 그리는 실시간 화면용
pub async fn until_ctrl_c_live(work: impl Future<Output = Result<()>>) -> Result<()> {
    tokio::select! {
        r = work => { print!("{SHOW_CURSOR}"); r }
        _ = tokio::signal::ctrl_c() => { println!("{SHOW_CURSOR}\n종료합니다."); Ok(()) }
    }
}

//! SML 실시간 화면의 키 입력: 터미널 설정, 바이트 → 키, 선택 상태

use super::render::marker_index;

/// 그래프에서 누른 키
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Pick(usize), // 종목 기호(1~9, A~Z. 소문자로 눌러도 같음) → 종목 번호
    Clear,       // Esc
    Enter,       // 끊긴 실시간 다시 접속 (kiwoom-ticker)
}

/// 한 번에 읽은 바이트 → 키. Esc 하나만 오면 해제, 화살표 같은 이스케이프 열은 무시
pub fn parse_keys(buf: &[u8]) -> Option<Key> {
    match buf {
        [] => None,
        [0x1b] => Some(Key::Clear),
        [0x1b, ..] => None,
        [b'\r' | b'\n'] => Some(Key::Enter),
        // 대소문자 구분 없이 대문자 기호(A~Z)로: Shift 없이 소문자로 눌러도 됨 (m은 시장 표시라 없음)
        _ => buf.iter().rev().find_map(|&b| marker_index((b as char).to_ascii_uppercase())).map(Key::Pick),
    }
}

/// 선택 상태 갱신: 같은 기호를 다시 누르면 해제
pub fn apply_key(sel: Option<usize>, k: Key) -> Option<usize> {
    match k {
        Key::Pick(i) if sel == Some(i) => None,
        Key::Pick(i) => Some(i),
        Key::Clear => None,
        Key::Enter => sel,
    }
}

/// 터미널을 한 글자씩·에코 없이 읽게 바꾸고, 끝날 때(Ctrl+C 포함) 원래 설정으로 돌린다
pub struct TtyKeys {
    saved: String,
}

impl TtyKeys {
    fn stty(args: &[&str]) -> Option<String> {
        let tty = std::fs::File::open("/dev/tty").ok()?;
        let out = std::process::Command::new("stty").args(args).stdin(tty).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// 키 수신 채널. 터미널이 없거나 stty가 실패하면 None (키 없이 동작)
    pub fn start() -> Option<(TtyKeys, tokio::sync::mpsc::UnboundedReceiver<Key>)> {
        use std::io::Read;
        let saved = Self::stty(&["-g"])?;
        Self::stty(&["-icanon", "-echo", "min", "1"])?;
        let guard = TtyKeys { saved };
        let mut tty = std::fs::File::open("/dev/tty").ok()?;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 32];
            while let Ok(n) = tty.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if let Some(k) = parse_keys(&buf[..n]) {
                    if tx.send(k).is_err() {
                        break;
                    }
                }
            }
        });
        Some((guard, rx))
    }
}

impl Drop for TtyKeys {
    fn drop(&mut self) {
        let _ = Self::stty(&[&self.saved]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_keys_pick_and_clear() {
        assert_eq!(parse_keys(b"1"), Some(Key::Pick(0)));
        assert_eq!(parse_keys(b"A"), Some(Key::Pick(9)));
        assert_eq!(parse_keys(b"a"), Some(Key::Pick(9))); // 소문자도 같은 글자 대문자 기호
        assert_eq!(parse_keys(b"z"), parse_keys(b"Z"));
        assert_eq!(parse_keys(b"M"), None); // 시장 표시라 종목 기호가 아님
        assert_eq!(parse_keys(b"m"), None);
        assert_eq!(parse_keys(b"\x1b"), Some(Key::Clear));
        assert_eq!(parse_keys(b"\x1b[A"), None); // 화살표 키는 무시 (A를 고르지 않음)
        assert_eq!(apply_key(None, Key::Pick(2)), Some(2));
        assert_eq!(apply_key(Some(2), Key::Pick(2)), None); // 같은 키 다시 → 해제
        assert_eq!(apply_key(Some(2), Key::Pick(0)), Some(0));
        assert_eq!(apply_key(Some(2), Key::Clear), None);
    }
}

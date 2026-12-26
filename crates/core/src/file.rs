//! 파일 저장: 임시 파일에 다 쓴 뒤 바꿔 넣는다 (토큰·관심종목·캐시 공용)

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result};

/// 무엇을 저장하는지. 권한과 디스크 동기화 여부가 달라진다
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// 토큰·비밀값: 본인만 읽을 수 있게(0600), 디스크까지 기록
    Secret,
    /// 사용자가 만든 데이터: 디스크까지 기록
    Data,
    /// 잃어도 다시 받으면 되는 캐시: 여러 개를 빨리 쓰도록 동기화하지 않음
    Cache,
}

/// 같은 폴더의 임시 파일에 쓰고 rename한다. 다른 프로그램은 이전 내용 아니면 새 내용만 보고,
/// 도중에 중단돼도 기존 파일이 반쯤 잘리지 않는다. 실패하면 임시 파일을 지운다. 폴더는 미리 있어야 한다.
pub fn atomic_write(path: &Path, content: impl AsRef<[u8]>, kind: Kind) -> Result<()> {
    // 같은 파일을 여러 프로세스·스레드가 동시에 써도 임시 파일이 겹치지 않게 한다
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().with_context(|| format!("파일 경로가 아닙니다: {}", path.display()))?;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{}.{}.{seq}.tmp", name.to_string_lossy(), std::process::id()));
    let done = write_new(&tmp, content.as_ref(), kind).and_then(|()| fs::rename(&tmp, path));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done.with_context(|| format!("{} 저장 실패", path.display()))
}

fn write_new(tmp: &Path, content: &[u8], kind: Kind) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if kind == Kind::Secret {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(tmp)?;
    f.write_all(content)?;
    if kind != Kind::Cache {
        f.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(std::path::PathBuf);
    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("toss-file-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Self(d)
        }
        fn files(&self) -> Vec<String> {
            fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn replaces_content_without_leftovers() {
        let d = Dir::new("replace");
        let p = d.0.join("watchlist.txt");
        for (text, kind) in [("긴 이전 내용\n", Kind::Data), ("새 내용", Kind::Cache)] {
            atomic_write(&p, text, kind).unwrap();
            assert_eq!(fs::read_to_string(&p).unwrap(), text);
        }
        assert_eq!(d.files(), ["watchlist.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn secrets_are_owner_only_even_over_a_readable_file() {
        use std::os::unix::fs::PermissionsExt;
        let d = Dir::new("secret");
        let p = d.0.join("access_token");
        fs::write(&p, "old").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        atomic_write(&p, "new", Kind::Secret).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn failure_keeps_target_and_removes_temp() {
        let d = Dir::new("fail");
        // 비어 있지 않은 폴더 자리에는 rename할 수 없다
        let p = d.0.join("taken");
        fs::create_dir_all(p.join("inner")).unwrap();
        let e = atomic_write(&p, "x", Kind::Data).unwrap_err();
        assert!(e.to_string().contains("taken 저장 실패"), "{e}");
        assert_eq!(d.files(), ["taken"]);
        assert!(atomic_write(&d.0.join("no-dir/f"), "x", Kind::Cache).is_err());
    }

    #[test]
    fn concurrent_writers_never_mix() {
        let d = Dir::new("race");
        let p = d.0.join("AAPL.json");
        std::thread::scope(|s| {
            for i in 0..8u8 {
                let p = &p;
                s.spawn(move || (0..20).for_each(|_| atomic_write(p, vec![b'0' + i; 5000], Kind::Cache).unwrap()));
            }
        });
        let got = fs::read(&p).unwrap();
        assert!(got.len() == 5000 && got.iter().all(|b| *b == got[0]));
        assert_eq!(d.files(), ["AAPL.json"]);
    }
}

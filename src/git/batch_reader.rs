use std::io;
use std::process::Stdio;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader,
};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub struct GitBatchReader {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl GitBatchReader {
    pub fn new() -> io::Result<Self> {
        Self::spawn(Command::new("git"))
    }

    fn spawn(mut command: Command) -> io::Result<Self> {
        // -Z frames both requests and responses with NUL, including missing
        // responses that echo paths containing whitespace or newlines.
        let mut child = command
            .args(["cat-file", "--batch", "-Z"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child.stdin.take().expect("Git stdin is piped");
        let stdout =
            BufReader::new(child.stdout.take().expect("Git stdout is piped"));

        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    pub async fn read_file(
        &mut self,
        commit: &str,
        path: &str,
    ) -> io::Result<Option<String>> {
        if commit.contains('\0') || path.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Git object requests cannot contain NUL bytes",
            ));
        }

        self.stdin
            .write_all(format!("{}:{}\0", commit, path).as_bytes())
            .await?;
        self.stdin.flush().await?;
        read_response(&mut self.stdout).await
    }

    pub async fn close(mut self) -> io::Result<()> {
        drop(self.stdin);
        let status = self.child.wait().await?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "Git batch reader exited with {}",
                status
            )));
        }
        Ok(())
    }
}

async fn read_response(
    stdout: &mut (impl AsyncBufRead + Unpin),
) -> io::Result<Option<String>> {
    let mut header = Vec::new();
    stdout.read_until(0, &mut header).await?;

    if header.pop() != Some(0) {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Git batch reader closed before sending a complete header",
        ));
    }

    let header = std::str::from_utf8(&header)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if header.ends_with(" missing") {
        return Ok(None);
    }

    let fields: Vec<_> = header.split_whitespace().collect();
    if fields.len() != 3 || fields[1] != "blob" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Unexpected Git batch header: {}", header),
        ));
    }
    let size: usize = fields[2]
        .parse()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let mut content = Vec::new();
    content.try_reserve_exact(size).map_err(io::Error::other)?;
    content.resize(size, 0);
    stdout.read_exact(&mut content).await?;

    if stdout.read_u8().await? != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid Git batch content terminator",
        ));
    }

    String::from_utf8(content)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Repository(PathBuf);

    impl Repository {
        fn new() -> Self {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "todoctor-batch-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            let repo = Self(path);
            repo.git(&["init", "--quiet"]);
            std::fs::create_dir(repo.0.join("hooks")).unwrap();
            repo.git(&[
                "config",
                "core.hooksPath",
                repo.0.join("hooks").to_str().unwrap(),
            ]);
            repo
        }

        fn git(&self, args: &[&str]) -> Vec<u8> {
            let output = std::process::Command::new("git")
                .current_dir(&self.0)
                .env("GIT_AUTHOR_NAME", "Todoctor Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Todoctor Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        }

        fn commit(&self) -> String {
            self.git(&["add", "--all"]);
            self.git(&["commit", "--quiet", "-m", "test snapshot"]);
            String::from_utf8(self.git(&["rev-parse", "HEAD"]))
                .unwrap()
                .trim()
                .to_string()
        }

        fn reader(&self) -> GitBatchReader {
            let mut command = Command::new("git");
            command.current_dir(&self.0);
            GitBatchReader::spawn(command).unwrap()
        }
    }

    impl Drop for Repository {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn reads_versions_and_deletions_without_losing_framing() {
        let repo = Repository::new();
        // cspell:disable-next-line
        let original = "// TODO: first\n\0const text = 'Привет';\r\n";
        std::fs::write(repo.0.join("file.ts"), original).unwrap();
        std::fs::write(repo.0.join("empty.ts"), "").unwrap();
        std::fs::write(repo.0.join("invalid.ts"), [0xff]).unwrap();
        let first = repo.commit();
        std::fs::write(repo.0.join("file.ts"), "// FIXME: changed").unwrap();
        let second = repo.commit();
        std::fs::remove_file(repo.0.join("file.ts")).unwrap();
        let deleted = repo.commit();
        let mut reader = repo.reader();
        let pid = reader.child.id();

        for (commit, path) in [
            (&first, "file.ts"),
            (&second, "file.ts"),
            (&first, "empty.ts"),
        ] {
            let expected = repo.git(&["show", &format!("{}:{}", commit, path)]);
            assert_eq!(
                reader
                    .read_file(commit, path)
                    .await
                    .unwrap()
                    .unwrap()
                    .as_bytes(),
                expected
            );
        }
        assert_eq!(reader.read_file(&deleted, "file.ts").await.unwrap(), None);
        assert_eq!(reader.read_file(&first, "missing.ts").await.unwrap(), None);
        assert_eq!(
            reader
                .read_file(&first, "invalid.ts")
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            reader.read_file(&first, "file.ts").await.unwrap(),
            Some(original.to_string())
        );
        assert_eq!(reader.child.id(), pid);
        reader.close().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn frames_unusual_and_missing_filenames() {
        let repo = Repository::new();
        let path = " space:雪\nline\r.ts";
        std::fs::write(repo.0.join(path), "// TODO: test\n").unwrap();
        let commit = repo.commit();
        let mut reader = repo.reader();

        assert_eq!(
            reader.read_file(&commit, "missing\nfile.ts").await.unwrap(),
            None
        );
        assert_eq!(
            reader.read_file(&commit, path).await.unwrap(),
            Some("// TODO: test\n".to_string())
        );
        assert_eq!(
            reader
                .read_file(&commit, "bad\0path.ts")
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(reader.read_file(&commit, path).await.unwrap().is_some());
        reader.close().await.unwrap();
    }

    #[tokio::test]
    async fn reports_a_terminated_git_process() {
        let repo = Repository::new();
        let mut reader = repo.reader();
        reader.child.kill().await.unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            reader.read_file("HEAD", "file.ts"),
        )
        .await
        .expect("reading from terminated Git must not hang");
        assert!(result.is_err());
        assert!(reader.close().await.is_err());
    }

    #[tokio::test]
    async fn rejects_truncated_or_malformed_responses() {
        for response in [
            &b""[..],
            &b"unterminated header"[..],
            &b"hash blob nope\0"[..],
            &b"hash tree 0\0\0"[..],
            &b"hash blob 5\0abc"[..],
            &b"hash blob 3\0abc\n"[..],
        ] {
            assert!(read_response(&mut &response[..]).await.is_err());
        }
    }
}

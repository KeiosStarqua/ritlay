use relay_core::RefKind;
use relay_core::ports::redact_url;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

const DEFAULT_MAX_OUTPUT: usize = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum GitError {
    #[error("git command timed out after {0:?}")]
    Timeout(Duration),
    #[error("git output exceeded {0} byte limit")]
    OutputTooLarge(usize),
    #[error("git io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("git command failed: {0}")]
    Failed(String),
    #[error("git network error: {0}")]
    Network(String),
}

impl GitError {
    pub fn is_network(&self) -> bool {
        matches!(self, Self::Network(_) | Self::Timeout(_))
    }
}

#[derive(Debug, Clone)]
pub struct GitTransport {
    timeout: Duration,
    max_output: usize,
}

struct RawOutput {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl GitTransport {
    pub fn new(operation_timeout: Duration) -> Self {
        Self {
            timeout: operation_timeout,
            max_output: DEFAULT_MAX_OUTPUT,
        }
    }

    pub async fn init_bare(&self, cache_dir: &Path) -> Result<(), GitError> {
        let args = vec![
            OsString::from("init"),
            OsString::from("--bare"),
            cache_dir.as_os_str().to_os_string(),
        ];
        self.run(&args, "git init --bare").await.map(|_| ())
    }

    pub async fn fetch(
        &self,
        cache_dir: &Path,
        url: &str,
        namespace: &str,
    ) -> Result<(), GitError> {
        let args = vec![
            OsString::from("-C"),
            cache_dir.as_os_str().to_os_string(),
            OsString::from("fetch"),
            OsString::from("--prune"),
            OsString::from("--no-tags"),
            OsString::from("--"),
            OsString::from(url),
            OsString::from(format!("+refs/heads/*:refs/ritlay/{namespace}/heads/*")),
            OsString::from(format!("+refs/tags/*:refs/ritlay/{namespace}/tags/*")),
        ];
        let context = format!("git fetch {}", redact_url(url));
        self.run(&args, &context).await.map(|_| ())
    }

    pub async fn list_refs(
        &self,
        cache_dir: &Path,
        namespace: &str,
        kind: RefKind,
    ) -> Result<BTreeMap<String, String>, GitError> {
        let section = match kind {
            RefKind::Branch => "heads",
            RefKind::Tag => "tags",
        };
        let prefix = format!("refs/ritlay/{namespace}/{section}/");
        let args = vec![
            OsString::from("-C"),
            cache_dir.as_os_str().to_os_string(),
            OsString::from("for-each-ref"),
            OsString::from("--format=%(refname) %(objectname)"),
            OsString::from(&prefix),
        ];
        let output = self.run(&args, "git for-each-ref").await?;
        let mut refs = BTreeMap::new();
        for line in output.lines().filter(|l| !l.is_empty()) {
            let Some((full_ref, oid)) = line.split_once(' ') else {
                continue;
            };
            if let Some(name) = full_ref.strip_prefix(&prefix) {
                refs.insert(name.to_string(), oid.to_string());
            }
        }
        Ok(refs)
    }

    pub async fn is_ancestor(
        &self,
        cache_dir: &Path,
        older: &str,
        newer: &str,
    ) -> Result<bool, GitError> {
        let args = vec![
            OsString::from("-C"),
            cache_dir.as_os_str().to_os_string(),
            OsString::from("merge-base"),
            OsString::from("--is-ancestor"),
            OsString::from(older),
            OsString::from(newer),
        ];
        let raw = self.run_raw(&args, "git merge-base --is-ancestor").await?;
        match raw.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(classify_failure(
                "git merge-base --is-ancestor",
                &raw.stderr,
            )),
        }
    }

    pub async fn push_ref(
        &self,
        cache_dir: &Path,
        url: &str,
        oid: &str,
        remote_ref: &str,
        lease: Option<&str>,
    ) -> Result<(), GitError> {
        let mut args = vec![
            OsString::from("-C"),
            cache_dir.as_os_str().to_os_string(),
            OsString::from("push"),
        ];
        if let Some(old_oid) = lease {
            args.push(OsString::from(format!(
                "--force-with-lease={remote_ref}:{old_oid}"
            )));
        }
        args.push(OsString::from("--"));
        args.push(OsString::from(url));
        args.push(OsString::from(format!("{oid}:{remote_ref}")));
        let context = format!("git push {}", redact_url(url));
        self.run(&args, &context).await.map(|_| ())
    }

    pub async fn ls_remote(&self, url: &str, remote_ref: &str) -> Result<Option<String>, GitError> {
        let args = vec![
            OsString::from("ls-remote"),
            OsString::from("--"),
            OsString::from(url),
            OsString::from(remote_ref),
        ];
        let context = format!("git ls-remote {}", redact_url(url));
        let output = self.run(&args, &context).await?;
        for line in output.lines() {
            let Some((oid, name)) = line.split_once('\t') else {
                continue;
            };
            if name == remote_ref {
                return Ok(Some(oid.to_string()));
            }
        }
        Ok(None)
    }

    async fn run(&self, args: &[OsString], context: &str) -> Result<String, GitError> {
        let raw = self.run_raw(args, context).await?;
        if raw.success {
            Ok(raw.stdout)
        } else {
            Err(classify_failure(context, &raw.stderr))
        }
    }

    async fn run_raw(&self, args: &[OsString], _context: &str) -> Result<RawOutput, GitError> {
        let mut command = Command::new("git");
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GIT_TERMINAL_PROMPT", "0")
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let max_output = self.max_output;
        let future = async {
            let out = read_limited(stdout, max_output);
            let err = read_limited(stderr, max_output);
            let wait = child.wait();
            let (status, out, err) = tokio::join!(wait, out, err);
            let status = status?;
            Ok::<RawOutput, GitError>(RawOutput {
                success: status.success(),
                code: status.code(),
                stdout: String::from_utf8_lossy(&out?).into_owned(),
                stderr: String::from_utf8_lossy(&err?).into_owned(),
            })
        };
        match tokio::time::timeout(self.timeout, future).await {
            Ok(result) => result,
            Err(_) => Err(GitError::Timeout(self.timeout)),
        }
    }
}

async fn read_limited(
    mut reader: impl AsyncRead + Unpin,
    limit: usize,
) -> Result<Vec<u8>, GitError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        if buf.len() + n > limit {
            return Err(GitError::OutputTooLarge(limit));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

fn classify_failure(context: &str, stderr: &str) -> GitError {
    let stderr = redact_url(stderr.trim());
    let message = if stderr.is_empty() {
        context.to_string()
    } else {
        format!("{context}: {stderr}")
    };
    if is_network_stderr(&stderr) {
        GitError::Network(message)
    } else {
        GitError::Failed(message)
    }
}

fn is_network_stderr(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "could not resolve host",
        "could not read from remote repository",
        "unable to access",
        "failed to connect",
        "connection refused",
        "connection timed out",
        "operation timed out",
        "network is unreachable",
        "no route to host",
        "temporary failure in name resolution",
        "does not appear to be a git repository",
        "repository not found",
        "authentication failed",
        "could not read username",
        "could not read password",
        "ssh: connect to host",
        "the remote end hung up unexpectedly",
        "early eof",
    ];
    PATTERNS.iter().any(|pattern| lower.contains(pattern))
}

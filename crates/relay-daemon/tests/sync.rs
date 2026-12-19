use relay_core::{
    Account, Config, JobKind, JobStatus, Paths, ProviderKind, RefKind, RemoteRepository,
    Repository, SyncPolicy, Visibility,
};
use relay_daemon::Service;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

struct Fixture {
    _tmp: tempfile::TempDir,
    service: Arc<Service>,
    paths: Paths,
    repo_id: String,
    left_bare: PathBuf,
    right_bare: PathBuf,
    left_work: PathBuf,
    right_work: PathBuf,
}

fn git(cwd: Option<&Path>, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command.args(args);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .env("GIT_TERMINAL_PROMPT", "0");
    let output = command.output().expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn remote_oid(bare: &Path, refspec: &str) -> Option<String> {
    let output = Command::new("git")
        .args([
            "-C",
            bare.to_str().unwrap(),
            "rev-parse",
            "--verify",
            refspec,
        ])
        .output()
        .expect("run git rev-parse");
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        None
    }
}

impl Fixture {
    fn new(visibility: Visibility) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let remotes_dir = root.join("remotes");
        std::fs::create_dir_all(&remotes_dir).unwrap();
        let left_bare = remotes_dir.join("left.git");
        let right_bare = remotes_dir.join("right.git");
        let left_work = root.join("work-left");
        let right_work = root.join("work-right");
        for bare in [&left_bare, &right_bare] {
            git(None, &["init", "--bare", "-q", bare.to_str().unwrap()]);
            git(Some(bare), &["symbolic-ref", "HEAD", "refs/heads/main"]);
        }
        git(
            None,
            &["init", "-q", "-b", "main", left_work.to_str().unwrap()],
        );
        std::fs::write(left_work.join("base.txt"), "base\n").unwrap();
        git(Some(&left_work), &["add", "."]);
        git(Some(&left_work), &["commit", "-q", "-m", "base"]);
        git(
            Some(&left_work),
            &["remote", "add", "origin", left_bare.to_str().unwrap()],
        );
        git(Some(&left_work), &["push", "-q", "origin", "main"]);
        git(
            Some(&left_work),
            &[
                "push",
                "-q",
                right_bare.to_str().unwrap(),
                "main:refs/heads/main",
            ],
        );
        git(
            None,
            &[
                "clone",
                "-q",
                right_bare.to_str().unwrap(),
                right_work.to_str().unwrap(),
            ],
        );

        let paths = Paths::at(&root.join("state"));
        let service = Service::new(Config::default(), paths.clone()).unwrap();
        service
            .store
            .upsert_account(&Account {
                id: "left-account".to_string(),
                provider: ProviderKind::GitHub,
                namespace: Some("tester".to_string()),
                handle: Some("tester".to_string()),
                credential_ref: None,
            })
            .unwrap();
        service
            .store
            .upsert_account(&Account {
                id: "right-account".to_string(),
                provider: ProviderKind::Tangled,
                namespace: Some("tester.example.com".to_string()),
                handle: Some("tester.example.com".to_string()),
                credential_ref: None,
            })
            .unwrap();
        let repo = service
            .store
            .create_repository(
                "demo",
                Some("demo repo"),
                visibility,
                &SyncPolicy::default(),
            )
            .unwrap();
        service
            .store
            .upsert_remote(
                &repo.id,
                &RemoteRepository {
                    account_id: "left-account".to_string(),
                    provider: ProviderKind::GitHub,
                    external_id: "left-1".to_string(),
                    namespace: "tester".to_string(),
                    name: "demo".to_string(),
                    clone_url: left_bare.to_string_lossy().to_string(),
                    push_url: left_bare.to_string_lossy().to_string(),
                    description: Some("demo repo".to_string()),
                    private: visibility == Visibility::Private,
                    default_branch: Some("main".to_string()),
                },
            )
            .unwrap();
        service
            .store
            .upsert_remote(
                &repo.id,
                &RemoteRepository {
                    account_id: "right-account".to_string(),
                    provider: ProviderKind::Tangled,
                    external_id: "right-1".to_string(),
                    namespace: "tester.example.com".to_string(),
                    name: "demo".to_string(),
                    clone_url: right_bare.to_string_lossy().to_string(),
                    push_url: right_bare.to_string_lossy().to_string(),
                    description: Some("demo repo".to_string()),
                    private: visibility == Visibility::Private,
                    default_branch: Some("main".to_string()),
                },
            )
            .unwrap();
        Self {
            _tmp: tmp,
            service,
            paths,
            repo_id: repo.id,
            left_bare,
            right_bare,
            left_work,
            right_work,
        }
    }

    fn repo(&self) -> Repository {
        self.service
            .store
            .get_repository(&self.repo_id)
            .unwrap()
            .unwrap()
    }

    fn commit_on(&self, side: &str, file: &str, content: &str) -> String {
        let work = if side == "left" {
            &self.left_work
        } else {
            &self.right_work
        };
        std::fs::write(work.join(file), content).unwrap();
        git(Some(work), &["add", "."]);
        git(Some(work), &["commit", "-q", "-m", file]);
        git(Some(work), &["push", "-q", "origin", "main"]);
        git(Some(work), &["rev-parse", "HEAD"])
    }
}

#[tokio::test]
async fn equal_refs_skip() {
    let fx = Fixture::new(Visibility::Public);
    let report = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(report.status, "synced");
    assert!(report.pushed.is_empty());
    assert!(report.conflicts.is_empty());
    assert!(report.planned.is_empty());
    let repo = fx.repo();
    assert_eq!(repo.status, "synced");
    assert!(repo.last_sync_at.is_some());
    let snapshot = fx
        .service
        .store
        .get_snapshot(
            &fx.repo_id,
            "left-account",
            "right-account",
            RefKind::Branch,
            "main",
        )
        .unwrap()
        .expect("snapshot");
    assert_eq!(
        snapshot.last_synced_oid,
        remote_oid(&fx.left_bare, "refs/heads/main")
    );
}

#[tokio::test]
async fn left_ahead_pushes_right() {
    let fx = Fixture::new(Visibility::Public);
    let oid = fx.commit_on("left", "left.txt", "left\n");
    let report = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(report.status, "synced");
    assert_eq!(report.pushed.len(), 1);
    assert!(report.conflicts.is_empty());
    assert_eq!(
        remote_oid(&fx.right_bare, "refs/heads/main").as_deref(),
        Some(oid.as_str())
    );
    assert_eq!(
        remote_oid(&fx.left_bare, "refs/heads/main").as_deref(),
        Some(oid.as_str())
    );
}

#[tokio::test]
async fn right_ahead_pushes_left() {
    let fx = Fixture::new(Visibility::Public);
    let oid = fx.commit_on("right", "right.txt", "right\n");
    let report = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(report.status, "synced");
    assert_eq!(report.pushed.len(), 1);
    assert_eq!(
        remote_oid(&fx.left_bare, "refs/heads/main").as_deref(),
        Some(oid.as_str())
    );
}

#[tokio::test]
async fn diverged_records_conflict_without_push() {
    let fx = Fixture::new(Visibility::Public);
    let left_oid = fx.commit_on("left", "left.txt", "left\n");
    let right_oid = fx.commit_on("right", "right.txt", "right\n");
    // right_work was cloned before the left commit; make sure its push did not include left
    assert_ne!(left_oid, right_oid);
    let report = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(report.status, "conflict");
    assert!(report.pushed.is_empty());
    assert_eq!(report.conflicts.len(), 1);
    assert!(report.conflicts[0].contains("main"));
    assert_eq!(
        remote_oid(&fx.left_bare, "refs/heads/main").as_deref(),
        Some(left_oid.as_str())
    );
    assert_eq!(
        remote_oid(&fx.right_bare, "refs/heads/main").as_deref(),
        Some(right_oid.as_str())
    );
    let open = fx
        .service
        .store
        .list_conflicts(Some(&fx.repo_id), true)
        .unwrap();
    assert_eq!(open.len(), 1);
    assert!(open[0].reason.contains(&left_oid));
    assert!(open[0].reason.contains(&right_oid));
    // second sync updates the same open conflict instead of duplicating it
    let again = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(again.status, "conflict");
    let open_again = fx
        .service
        .store
        .list_conflicts(Some(&fx.repo_id), true)
        .unwrap();
    assert_eq!(open_again.len(), 1);
}

#[tokio::test]
async fn dry_run_does_not_push_or_write() {
    let fx = Fixture::new(Visibility::Public);
    let oid = fx.commit_on("left", "left.txt", "left\n");
    let before = remote_oid(&fx.right_bare, "refs/heads/main");
    let report = fx.service.sync_repository(&fx.repo_id, true).await.unwrap();
    assert!(report.dry_run);
    assert_eq!(report.status, "pending");
    assert!(report.pushed.is_empty());
    assert!(!report.planned.is_empty());
    assert_eq!(remote_oid(&fx.right_bare, "refs/heads/main"), before);
    assert_ne!(before.as_deref(), Some(oid.as_str()));
    let repo = fx.repo();
    assert_eq!(repo.status, "pending");
    assert!(repo.last_sync_at.is_none());
    assert!(
        fx.service
            .store
            .list_conflicts(Some(&fx.repo_id), false)
            .unwrap()
            .is_empty()
    );
    assert!(
        fx.service
            .store
            .list_snapshots(&fx.repo_id, "left-account", "right-account")
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn new_branch_replicates() {
    let fx = Fixture::new(Visibility::Public);
    git(Some(&fx.left_work), &["checkout", "-q", "-b", "feature"]);
    std::fs::write(fx.left_work.join("feature.txt"), "feature\n").unwrap();
    git(Some(&fx.left_work), &["add", "."]);
    git(Some(&fx.left_work), &["commit", "-q", "-m", "feature"]);
    let oid = git(Some(&fx.left_work), &["rev-parse", "HEAD"]);
    git(Some(&fx.left_work), &["push", "-q", "origin", "feature"]);
    assert!(remote_oid(&fx.right_bare, "refs/heads/feature").is_none());
    let report = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(report.status, "synced");
    assert_eq!(
        remote_oid(&fx.right_bare, "refs/heads/feature").as_deref(),
        Some(oid.as_str())
    );
}

#[tokio::test]
async fn tag_create_syncs() {
    let fx = Fixture::new(Visibility::Public);
    git(Some(&fx.left_work), &["tag", "v1"]);
    git(Some(&fx.left_work), &["push", "-q", "origin", "v1"]);
    let oid = remote_oid(&fx.left_bare, "refs/tags/v1").expect("left tag");
    assert!(remote_oid(&fx.right_bare, "refs/tags/v1").is_none());
    let report = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(report.status, "synced");
    assert!(report.pushed.iter().any(|entry| entry.contains("v1")));
    assert_eq!(
        remote_oid(&fx.right_bare, "refs/tags/v1").as_deref(),
        Some(oid.as_str())
    );
}

#[tokio::test]
async fn modified_tag_conflicts() {
    let fx = Fixture::new(Visibility::Public);
    git(Some(&fx.left_work), &["tag", "-a", "-m", "release", "v1"]);
    git(Some(&fx.left_work), &["push", "-q", "origin", "v1"]);
    git(Some(&fx.right_work), &["tag", "v1"]);
    git(Some(&fx.right_work), &["push", "-q", "origin", "v1"]);
    let left_tag = remote_oid(&fx.left_bare, "refs/tags/v1");
    let right_tag = remote_oid(&fx.right_bare, "refs/tags/v1");
    assert_ne!(left_tag, right_tag);
    let report = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(report.status, "conflict");
    assert!(report.pushed.is_empty());
    assert!(
        report
            .conflicts
            .iter()
            .any(|entry| entry.contains("v1") && entry.contains("tag modified"))
    );
    assert_eq!(remote_oid(&fx.left_bare, "refs/tags/v1"), left_tag);
    assert_eq!(remote_oid(&fx.right_bare, "refs/tags/v1"), right_tag);
}

#[tokio::test]
async fn deleted_branch_is_not_auto_deleted() {
    let fx = Fixture::new(Visibility::Public);
    let initial = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(initial.status, "synced");
    let main_oid = remote_oid(&fx.left_bare, "refs/heads/main").unwrap();
    git(
        Some(&fx.left_bare),
        &["update-ref", "-d", "refs/heads/main"],
    );
    let report = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(report.status, "conflict");
    assert!(report.pushed.is_empty());
    assert!(!report.conflicts.is_empty());
    assert_eq!(
        remote_oid(&fx.right_bare, "refs/heads/main").as_deref(),
        Some(main_oid.as_str())
    );
    assert!(remote_oid(&fx.left_bare, "refs/heads/main").is_none());
}

#[tokio::test]
async fn resolve_conflicts_force_with_lease_left_and_right() {
    let fx = Fixture::new(Visibility::Public);
    let left_oid = fx.commit_on("left", "left.txt", "left\n");
    let _right_oid = fx.commit_on("right", "right.txt", "right\n");
    let conflict = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(conflict.status, "conflict");
    let resolved = fx
        .service
        .resolve_conflicts(&fx.repo_id, "left")
        .await
        .unwrap();
    assert_eq!(resolved.status, "synced");
    assert_eq!(resolved.pushed.len(), 1);
    assert_eq!(
        remote_oid(&fx.right_bare, "refs/heads/main").as_deref(),
        Some(left_oid.as_str())
    );
    assert!(
        fx.service
            .store
            .list_conflicts(Some(&fx.repo_id), true)
            .unwrap()
            .is_empty()
    );

    let fx2 = Fixture::new(Visibility::Public);
    let left2 = fx2.commit_on("left", "left.txt", "left\n");
    let right2 = fx2.commit_on("right", "right.txt", "right\n");
    let conflict2 = fx2
        .service
        .sync_repository(&fx2.repo_id, false)
        .await
        .unwrap();
    assert_eq!(conflict2.status, "conflict");
    let resolved2 = fx2
        .service
        .resolve_conflicts(&fx2.repo_id, "tangled")
        .await
        .unwrap();
    assert_eq!(resolved2.status, "synced");
    assert_eq!(
        remote_oid(&fx2.left_bare, "refs/heads/main").as_deref(),
        Some(right2.as_str())
    );
    assert_ne!(left2, right2);
}

#[tokio::test]
async fn private_repo_never_pushes_to_public_remote() {
    let fx = Fixture::new(Visibility::Private);
    // Force the right remote to be non-private even though the repo is private.
    let repo = fx.repo();
    let mut right_remote = repo
        .remotes
        .iter()
        .find(|r| r.account_id == "right-account")
        .unwrap()
        .clone();
    right_remote.private = false;
    fx.service
        .store
        .upsert_remote(&fx.repo_id, &right_remote)
        .unwrap();
    let oid = fx.commit_on("left", "left.txt", "left\n");
    let before = remote_oid(&fx.right_bare, "refs/heads/main");
    let report = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(report.status, "conflict");
    assert!(report.pushed.is_empty());
    assert!(
        report
            .conflicts
            .iter()
            .any(|entry| entry.contains("visibility"))
    );
    assert_eq!(remote_oid(&fx.right_bare, "refs/heads/main"), before);
    assert_ne!(before.as_deref(), Some(oid.as_str()));
}

#[tokio::test]
async fn missing_remote_is_reported_without_error() {
    let fx = Fixture::new(Visibility::Public);
    fx.service
        .store
        .delete_remote(&fx.repo_id, "right-account")
        .unwrap();
    fx.service.store.delete_account("right-account").unwrap();
    let mut policy = fx.repo().policy;
    policy.auto_create = false;
    fx.service
        .store
        .update_repository_policy(&fx.repo_id, &policy)
        .unwrap();
    let report = fx
        .service
        .sync_repository(&fx.repo_id, false)
        .await
        .unwrap();
    assert_eq!(report.status, "missing_remote");
    assert_eq!(fx.repo().status, "missing_remote");
}

#[tokio::test]
async fn queue_and_sync_blocking_execute_jobs() {
    let fx = Fixture::new(Visibility::Public);
    let oid = fx.commit_on("left", "queued.txt", "queued\n");
    let dry = fx.service.sync_blocking("demo", true).await.unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.status, "pending");
    assert!(dry.pushed.is_empty());
    let report = fx.service.sync_blocking("demo", false).await.unwrap();
    assert_eq!(report.status, "synced");
    assert_eq!(
        remote_oid(&fx.right_bare, "refs/heads/main").as_deref(),
        Some(oid.as_str())
    );

    let oid2 = fx.commit_on("left", "queued2.txt", "queued2\n");
    let job = fx
        .service
        .store
        .enqueue_job(
            JobKind::Sync,
            Some(&fx.repo_id),
            None,
            &serde_json::json!({"repository_id": fx.repo_id}).to_string(),
            0,
        )
        .unwrap();
    let processed = fx.service.process_queue_once(2).await.unwrap();
    assert_eq!(processed, 1);
    let stored = fx.service.store.get_job(&job.id).unwrap().unwrap();
    assert_eq!(stored.status, JobStatus::Succeeded);
    assert_eq!(
        remote_oid(&fx.right_bare, "refs/heads/main").as_deref(),
        Some(oid2.as_str())
    );

    fx.service.set_paused(true);
    assert!(fx.service.paused());
    let job2 = fx
        .service
        .store
        .enqueue_job(
            JobKind::Sync,
            Some(&fx.repo_id),
            None,
            &serde_json::json!({"repository_id": fx.repo_id}).to_string(),
            0,
        )
        .unwrap();
    assert_eq!(fx.service.process_queue_once(2).await.unwrap(), 0);
    assert_eq!(
        fx.service.store.get_job(&job2.id).unwrap().unwrap().status,
        JobStatus::Queued
    );
    fx.service.set_paused(false);
}

#[tokio::test]
async fn ipc_roundtrip_pause_resume_shutdown() {
    let fx = Fixture::new(Visibility::Public);
    let shutdown = Arc::new(tokio::sync::Notify::new());
    let service = fx.service.clone();
    let paths = fx.paths.clone();
    let serve_shutdown = shutdown.clone();
    let handle = tokio::spawn(async move {
        relay_daemon::ipc::serve(service, paths, serve_shutdown)
            .await
            .unwrap();
    });
    let socket = fx.paths.socket_path();
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = relay_daemon::ipc::call(&socket, "daemon.status", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(status["paused"], false);
    assert_eq!(status["running"], true);
    assert!(status["pid"].as_u64().is_some());
    let paused = relay_daemon::ipc::call(&socket, "daemon.pause", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(paused["ok"], true);
    assert!(fx.service.paused());
    let resumed = relay_daemon::ipc::call(&socket, "daemon.resume", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(resumed["ok"], true);
    assert!(!fx.service.paused());
    let shutdown_reply = relay_daemon::ipc::call(&socket, "daemon.shutdown", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(shutdown_reply["ok"], true);
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("ipc shutdown")
        .unwrap();
    assert!(!socket.exists());
    let _ = &fx.left_work;
}

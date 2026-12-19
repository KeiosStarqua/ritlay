use relay_core::RefKind;
use relay_git::GitTransport;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

fn git(cwd: Option<&Path>, args: &[&str]) -> String {
    let mut command = Command::new("git");
    if let Some(dir) = cwd {
        command.arg("-C").arg(dir);
    }
    command.args(args);
    let output = command.output().expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn write_file(dir: &Path, name: &str, content: &str) {
    std::fs::write(dir.join(name), content).unwrap();
}

fn commit(repo: &Path, name: &str, content: &str, message: &str) {
    write_file(repo, name, content);
    git(Some(repo), &["add", name]);
    git(Some(repo), &["commit", "-m", message]);
}

struct Fixture {
    _tmp: tempfile::TempDir,
    remote: std::path::PathBuf,
    remote_url: String,
    seed: std::path::PathBuf,
    cache: std::path::PathBuf,
}

fn setup() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let remote = tmp.path().join("remote.git");
    git(None, &["init", "--bare", remote.to_str().unwrap()]);
    let remote_url = remote.to_string_lossy().to_string();

    let seed = tmp.path().join("seed");
    git(None, &["init", "-b", "main", seed.to_str().unwrap()]);
    git(Some(&seed), &["config", "user.email", "test@example.com"]);
    git(Some(&seed), &["config", "user.name", "Test"]);
    commit(&seed, "file.txt", "one\n", "first");
    git(Some(&seed), &["branch", "feature"]);
    git(Some(&seed), &["tag", "v1"]);
    git(Some(&seed), &["push", &remote_url, "main", "feature"]);
    git(Some(&seed), &["push", &remote_url, "--tags"]);

    let cache = tmp.path().join("cache.git");
    Fixture {
        _tmp: tmp,
        remote,
        remote_url,
        seed,
        cache,
    }
}

#[tokio::test]
async fn fetch_and_list_refs_and_ls_remote() {
    let fx = setup();
    let transport = GitTransport::new(Duration::from_secs(30));
    transport.init_bare(&fx.cache).await.unwrap();
    transport
        .fetch(&fx.cache, &fx.remote_url, "github")
        .await
        .unwrap();

    let main_oid = git(Some(&fx.seed), &["rev-parse", "main"]);
    let branches = transport
        .list_refs(&fx.cache, "github", RefKind::Branch)
        .await
        .unwrap();
    assert_eq!(branches.get("main"), Some(&main_oid));
    assert_eq!(branches.get("feature"), Some(&main_oid));
    assert_eq!(branches.len(), 2);

    let tags = transport
        .list_refs(&fx.cache, "github", RefKind::Tag)
        .await
        .unwrap();
    assert!(tags.contains_key("v1"));

    let remote_main = transport
        .ls_remote(&fx.remote_url, "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(remote_main, Some(main_oid));
    let missing = transport
        .ls_remote(&fx.remote_url, "refs/heads/missing")
        .await
        .unwrap();
    assert_eq!(missing, None);
}

#[tokio::test]
async fn push_ls_remote_and_stale_lease_rejected() {
    let fx = setup();
    let transport = GitTransport::new(Duration::from_secs(30));
    transport.init_bare(&fx.cache).await.unwrap();
    transport
        .fetch(&fx.cache, &fx.remote_url, "github")
        .await
        .unwrap();

    let oid_a = git(Some(&fx.seed), &["rev-parse", "main"]);
    transport
        .push_ref(
            &fx.cache,
            &fx.remote_url,
            &oid_a,
            "refs/heads/created",
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        transport
            .ls_remote(&fx.remote_url, "refs/heads/created")
            .await
            .unwrap(),
        Some(oid_a.clone())
    );

    // Advance the remote ref to B behind the transport's back.
    commit(&fx.seed, "file.txt", "two\n", "second");
    let oid_b = git(Some(&fx.seed), &["rev-parse", "main"]);
    git(
        Some(&fx.seed),
        &["push", &fx.remote_url, "main:refs/heads/created"],
    );

    // Stale lease must be rejected.
    let err = transport
        .push_ref(
            &fx.cache,
            &fx.remote_url,
            &oid_a,
            "refs/heads/created",
            Some(&oid_a),
        )
        .await
        .unwrap_err();
    assert!(
        !err.is_network(),
        "lease rejection must not be network: {err}"
    );
    assert_eq!(
        transport
            .ls_remote(&fx.remote_url, "refs/heads/created")
            .await
            .unwrap(),
        Some(oid_b.clone())
    );

    // Matching lease allows the non-fast-forward update.
    transport
        .push_ref(
            &fx.cache,
            &fx.remote_url,
            &oid_a,
            "refs/heads/created",
            Some(&oid_b),
        )
        .await
        .unwrap();
    assert_eq!(
        transport
            .ls_remote(&fx.remote_url, "refs/heads/created")
            .await
            .unwrap(),
        Some(oid_a.clone())
    );

    // Move remote back to B, fetch so cache has both commits, then verify a
    // non-fast-forward push without a lease is rejected.
    git(
        Some(&fx.seed),
        &["push", "--force", &fx.remote_url, "main:refs/heads/created"],
    );
    transport
        .fetch(&fx.cache, &fx.remote_url, "github")
        .await
        .unwrap();
    let err = transport
        .push_ref(
            &fx.cache,
            &fx.remote_url,
            &oid_a,
            "refs/heads/created",
            None,
        )
        .await
        .unwrap_err();
    assert!(
        !err.is_network(),
        "non-fast-forward must not be network: {err}"
    );
    assert_eq!(
        transport
            .ls_remote(&fx.remote_url, "refs/heads/created")
            .await
            .unwrap(),
        Some(oid_b)
    );
}

#[tokio::test]
async fn is_ancestor_detects_relationships() {
    let fx = setup();
    let transport = GitTransport::new(Duration::from_secs(30));
    transport.init_bare(&fx.cache).await.unwrap();
    transport
        .fetch(&fx.cache, &fx.remote_url, "github")
        .await
        .unwrap();

    let oid_a = git(Some(&fx.seed), &["rev-parse", "main"]);
    commit(&fx.seed, "file.txt", "two\n", "second");
    let oid_b = git(Some(&fx.seed), &["rev-parse", "main"]);
    git(Some(&fx.seed), &["push", &fx.remote_url, "main"]);
    transport
        .fetch(&fx.cache, &fx.remote_url, "github")
        .await
        .unwrap();

    assert!(
        transport
            .is_ancestor(&fx.cache, &oid_a, &oid_b)
            .await
            .unwrap()
    );
    assert!(
        !transport
            .is_ancestor(&fx.cache, &oid_b, &oid_a)
            .await
            .unwrap()
    );

    let err = transport
        .is_ancestor(
            &fx.cache,
            "0000000000000000000000000000000000000000",
            &oid_b,
        )
        .await
        .unwrap_err();
    assert!(!err.is_network());
}

#[tokio::test]
async fn nonexistent_remote_is_network_error_and_urls_are_redacted() {
    let fx = setup();
    let transport = GitTransport::new(Duration::from_secs(10));
    transport.init_bare(&fx.cache).await.unwrap();

    let missing = fx.remote.with_file_name("missing.git");
    let missing_url = missing.to_string_lossy().to_string();
    let err = transport
        .fetch(&fx.cache, &missing_url, "github")
        .await
        .unwrap_err();
    assert!(err.is_network(), "expected network error, got: {err}");
    let err = transport
        .ls_remote(&missing_url, "refs/heads/main")
        .await
        .unwrap_err();
    assert!(err.is_network(), "expected network error, got: {err}");

    let secret_url = "https://user:supersecret@127.0.0.1:1/repo.git";
    let err = transport
        .ls_remote(secret_url, "refs/heads/main")
        .await
        .unwrap_err();
    assert!(err.is_network(), "expected network error, got: {err}");
    assert!(
        !err.to_string().contains("supersecret"),
        "credentials leaked in error: {err}"
    );
}

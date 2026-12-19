use std::path::Path;
use std::process::Command;

fn run(bin: &str, root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(bin)
        .args(args)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .output()
        .expect("run ritlay")
}

fn json(output: &std::process::Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid json: {e}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[test]
fn init_accounts_and_daemon_lifecycle() {
    let bin = env!("CARGO_BIN_EXE_ritlay");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let out = run(bin, root, &["init", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let info = json(&out);
    assert!(Path::new(info["config"].as_str().unwrap()).exists());
    assert!(Path::new(info["db"].as_str().unwrap()).exists());

    let out = run(bin, root, &["account", "add", "generic", "--id", "gen"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run(bin, root, &["account", "ls", "--json"]);
    assert!(out.status.success());
    let accounts = json(&out);
    assert_eq!(accounts[0]["id"], "gen");

    let out = run(bin, root, &["repo", "ls", "--json"]);
    assert!(out.status.success());
    assert_eq!(json(&out).as_array().unwrap().len(), 0);

    let out = run(bin, root, &["daemon", "start"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run(bin, root, &["daemon", "status", "--json"]);
    assert!(out.status.success());
    assert_eq!(json(&out)["running"], true);

    let out = run(bin, root, &["daemon", "pause"]);
    assert!(out.status.success());
    let out = run(bin, root, &["daemon", "status", "--json"]);
    assert_eq!(json(&out)["paused"], true);
    let out = run(bin, root, &["daemon", "resume"]);
    assert!(out.status.success());

    let out = run(bin, root, &["daemon", "stop"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run(bin, root, &["daemon", "status", "--json"]);
    assert_eq!(json(&out)["running"], false);
}

#[test]
fn registers_local_repo_from_fetch_and_pushurl_without_tokens() {
    let bin = env!("CARGO_BIN_EXE_ritlay");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let repo = root.join("kirector");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&[
        "remote",
        "add",
        "origin",
        "git@github.com:KeiosStarqua/kirector.git",
    ]);
    git(&[
        "remote",
        "set-url",
        "--push",
        "origin",
        "https://knot1.tangled.sh/taquangkhoi.tngl.sh/kirector",
    ]);
    git(&[
        "remote",
        "add",
        "tangled",
        "https://knot1.tangled.sh/taquangkhoi.tngl.sh/kirector",
    ]);

    let out = run(bin, root, &["init", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let report = run(
        bin,
        root,
        &["repo", "register", repo.to_str().unwrap(), "--json"],
    );
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    let value = json(&report);
    assert_eq!(value["name"], "kirector");
    assert_eq!(value["created"], true);
    let remotes = value["remotes"].as_array().unwrap();
    assert_eq!(remotes.len(), 2);
    let github = remotes.iter().find(|r| r["provider"] == "github").unwrap();
    assert_eq!(github["account_id"], "local-github");
    assert_eq!(github["namespace"], "KeiosStarqua");
    assert_eq!(github["name"], "kirector");
    assert_eq!(
        github["clone_url"],
        "git@github.com:KeiosStarqua/kirector.git"
    );
    assert_eq!(
        github["push_url"],
        "git@github.com:KeiosStarqua/kirector.git"
    );
    let tangled = remotes.iter().find(|r| r["provider"] == "tangled").unwrap();
    assert_eq!(tangled["account_id"], "local-tangled");
    assert_eq!(tangled["namespace"], "taquangkhoi.tngl.sh");
    assert_eq!(tangled["name"], "kirector");
    assert_eq!(
        tangled["clone_url"],
        "https://knot1.tangled.sh/taquangkhoi.tngl.sh/kirector"
    );

    let repo_get = run(bin, root, &["repo", "get", "kirector", "--json"]);
    assert!(repo_get.status.success());
    let repo_json = json(&repo_get);
    assert_eq!(repo_json["policy"]["auto_create"], false);
    assert_eq!(repo_json["policy"]["mode"], "bidirectional");

    let again = run(
        bin,
        root,
        &["repo", "register", repo.to_str().unwrap(), "--json"],
    );
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    let value = json(&again);
    assert_eq!(value["created"], false);
    assert_eq!(value["remotes"].as_array().unwrap().len(), 2);

    let accounts = run(bin, root, &["account", "ls", "--json"]);
    assert!(accounts.status.success());
    let accounts = json(&accounts);
    assert!(
        accounts
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "local-github" && a["credential_ref"] == "local-only")
    );
    let tested = run(bin, root, &["account", "test", "--json"]);
    assert!(
        tested.status.success(),
        "{}",
        String::from_utf8_lossy(&tested.stderr)
    );
    assert!(
        json(&tested)
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["ok"] == true)
    );
}

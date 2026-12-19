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
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let info = json(&out);
    assert!(Path::new(info["config"].as_str().unwrap()).exists());
    assert!(Path::new(info["db"].as_str().unwrap()).exists());

    let out = run(bin, root, &["account", "add", "generic", "--id", "gen"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = run(bin, root, &["account", "ls", "--json"]);
    assert!(out.status.success());
    let accounts = json(&out);
    assert_eq!(accounts[0]["id"], "gen");

    let out = run(bin, root, &["repo", "ls", "--json"]);
    assert!(out.status.success());
    assert_eq!(json(&out).as_array().unwrap().len(), 0);

    let out = run(bin, root, &["daemon", "start"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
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
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = run(bin, root, &["daemon", "status", "--json"]);
    assert_eq!(json(&out)["running"], false);
}

# ritlay

Local-first Git synchronization between multiple Git providers from one machine.
`ritlay` mirrors repositories between accounts/providers (GitHub, Tangled, ...) with
3-way ref snapshots, explicit conflict handling, and a small background daemon.

> Status: v0.1 MVP. Linux-focused. No TUI (CLI only).

## Build and install (this machine)

```sh
just build   # release build on the remote compile machine via justrust
just test    # workspace tests
just install # build + activate the Home Manager-managed `ritlay` wrapper
```

`just install` only refreshes Home Manager (`~/.config/home-manager`), which
owns the `ritlay` command on `PATH` and execs
`~/repos/mein/ritlay/target/release/ritlay` (override with `RITLAY_BIN`).

Elsewhere, with Cargo:

```sh
cargo build --release
```

The binary is `target/release/ritlay`.

## Quick start

```sh
ritlay init
export GITHUB_TOKEN=ghp_...            # or credential_ref = "env:GITHUB_TOKEN"

ritlay account add github --namespace your-user
ritlay account add tangled --handle your-handle --credential-ref env:TANGLED_TOKEN
ritlay account test --json
ritlay discover --json

ritlay repo ls
ritlay sync --all --dry-run
ritlay sync --all
ritlay conflict ls
ritlay conflict resolve <repo> --strategy left

ritlay daemon start
ritlay daemon status --json
ritlay daemon pause
ritlay daemon resume
ritlay daemon stop
```

Every `--json` command writes one JSON document to stdout (logs/errors go to stderr).
`sync --json` always returns an array, even for a single repository.

### Register a local repo (no provider tokens)

If you already have a checkout with git remotes (SSH agent / git credential helper does
the auth), register it directly instead of running account discovery:

```sh
ritlay init
ritlay repo register ~/repos/mein/kirector
ritlay repo register . --json
ritlay sync kirector --dry-run
ritlay sync kirector
ritlay daemon start
```

`repo register` reads `git config --local` `remote.*.url` and `remote.*.pushurl`:

- It creates or updates the logical repository and one remote per provider found
  (GitHub, Tangled, or Generic for other hosts). A fetch URL on GitHub plus a `pushurl`
  on Tangled counts as two provider remotes, so both directions work immediately.
- URLs are passed to `git fetch`/`git push` as-is; existing SSH keys or credential helpers
  are used, and no `GITHUB_TOKEN`/Tangled app password is required. Embedded credentials
  in URLs are rejected. Sync runs in bare cache checkouts, so credential helpers must be
  configured user-globally (or via SSH), not only inside the original checkout.
- If several local remotes map to the same provider repository (for example an
  `origin` with a Tangled `pushurl` plus a separate `tangled` remote), duplicates
  are ignored and one remote per provider is stored. Remotes whose URL is a local
  path or `file://` are skipped; if no provider remote remains, registration fails.
- Remotes that map to different repositories on the same provider (for example an
  upstream `origin` and a fork) are still rejected as ambiguous.
- If no configured account matches a provider/namespace, a synthetic `local-<provider>`
  account (`credential_ref = "local-only"`) is created in SQLite. Provider discovery and
  `account test` skip these accounts; `account add` can still be used for API discovery.
- Newly registered repos default to `auto_create = false`; set remotes yourself with
  `git remote add` (or `origin` + `pushurl`). One remote per provider per repo is
  supported. The local checkout path is only read at registration time and is not stored
  or synced; the working tree is never touched. Local unpushed commits are invisible
  until pushed to a remote.

## Configuration

Default path: `$XDG_CONFIG_HOME/ritlay/config.toml` (or `~/.config/ritlay/config.toml`).
Use `--config <path>` globally to override the file. Data, cache, logs and the runtime
socket follow `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR` (falling back under
`~/.local/...`).

Sample:

```toml
[app]
log_level = "info"
offline_mode = true

[daemon]
max_concurrent_jobs = 2
shutdown_timeout_secs = 30
job_lease_secs = 120

[network]
connect_timeout_secs = 15
operation_timeout_secs = 600
retry_limit = 5
retry_base_secs = 30

[cache]
max_size_gb = 20
eviction = "lru"
retain_days = 30
gc_interval = "7d"

[[accounts]]
id = "github"
provider = "github"
namespace = "your-user"
credential_ref = "env:GITHUB_TOKEN"
```

A repository policy (`ritlay policy set`) controls `mode` (`bidirectional`,
`push_only`, `pull_only`, `disabled`), `primary_account`, `conflict_policy`
(`manual`, `prefer_primary`), `sync_branches`, `sync_tags`, `auto_create`,
`auto_delete`, and `allow_force_push`.

## Security notes

- Secrets are never written to `config.toml` or SQLite. Credentials are referenced as
  `env:VAR_NAME` (or `keyring:name`, which v0.1 resolves from `RITLAY_KEYRING_<NAME>`
  until the OS keyring backend is wired).
- Provider URLs in errors/output are redacted (`relay_core::ports::redact_url`).
- Git runs without a shell and with `GIT_TERMINAL_PROMPT=0` and timeouts.
- Private repositories are never pushed to a remote marked public or unknown-non-private.
- No automatic force pushes; explicit leases only via the sync engine's rules.
- Config dir is created mode `0700`; the daemon socket uses mode `0600` in the runtime dir.

## Systemd user service

`ritlay` is installed by Home Manager (`just install` from the ritlay repo). To run the
daemon automatically at login, copy `packaging/systemd/ritlay.service` to
`~/.config/systemd/user/`, then:

```sh
systemctl --user daemon-reload
systemctl --user enable --now ritlay.service
```

## MVP scope and known limits

- Providers: GitHub (REST, pagination, repo creation) and Tangled via `tangled-sdk`;
  GitLab, Forgejo and Generic return `Unsupported`.
- Tangled support is limited by what `tangled-sdk` exposes; private Tangled visibility
  is unknown and resolves to review/conflict instead of automatic push.
- OS keyring storage is deferred; use environment-based credentials for now.
- No TUI in v0.1 (CLI + daemon only).
- Fast-forward sync only; no ref deletion; conflicts are reported/resolved per ref.
- Background daemon lifecycle: `ritlay daemon start` spawns `ritlay daemon run` detached
  and logs to `<state>/logs/daemon.log`.

See `docs/ARCHITECTURE.md`, `docs/PROVIDER-SDK.md`, `docs/SYNC-PROTOCOL.md`, and
`docs/CONFLICT-POLICY.md` for details.

# Architecture

`ritlay` is a Rust workspace split into layers; dependencies point inward toward
`relay-core`:

- `relay-core` — domain types (`Repository`, `Account`, `SyncPolicy`, `Conflict`,
  `Job`, snapshots), config/`Paths` (`XDG_*`-based), ref planner, and provider ports
  (`GitProvider`, `ProviderError`, credential resolution, URL redaction).
- `relay-git` — `GitTransport` wrapper over the Git CLI: bare cache init, fetch with
  `--prune --no-tags` into `refs/ritlay/<namespace>/...`, list refs, ancestor checks,
  push with optional `--force-with-lease`, and `ls-remote`. No shell is invoked;
  `GIT_TERMINAL_PROMPT=0` and timeouts apply to every command.
- `relay-store` — SQLite (`rusqlite`, bundled) with WAL, `synchronous=FULL`,
  foreign keys, busy timeout. Stores accounts, repositories, remotes, snapshots,
  conflicts, jobs, runs/events, and cursors.
- `relay-providers` — provider implementations behind `GitProvider`:
  `GitHubProvider` (REST), `TangledProvider` (`tangled-sdk`), construction via
  `provider_for_account(account, timeout)`.
- `relay-daemon` — sync engine, discovery, scheduler, IPC (`ipc::serve`/`ipc::call`),
  job queue processing, and `Service` used by both daemon and CLI.
- `relay-cli` — the `ritlay` binary (clap derive). Subcommands call `Store` directly
  for local reads/mutations and `Service` for network work; `--json` emits pure JSON
  on stdout.

## Data layout

`Paths::from_env()` derives:

- config: `$XDG_CONFIG_HOME/ritlay/config.toml`
- data: `$XDG_DATA_HOME/ritlay/` (`relay.db`, `cache/<repo-id>.git`)
- state: `$XDG_STATE_HOME/ritlay/` (`logs/daemon.log`)
- runtime: `$XDG_RUNTIME_DIR/ritlay/` (`daemon.sock`, mode `0600`)

`--config` overrides only the config file path; XDG paths still control data/runtime.

## Daemon

`ritlay daemon run` starts the foreground daemon (`relay_daemon::daemon::run`): it
seeds discovery/sync jobs on schedule, ticks every 5s, processes up to
`daemon.max_concurrent_jobs` jobs, and shuts down gracefully on SIGINT/SIGTERM or the
`daemon.shutdown` IPC method. `ritlay daemon start` spawns `daemon run` in a new
process group with stdio appended to the state log, then polls IPC status for ~3s.
Unix socket IPC uses length-prefixed 4-byte big-endian JSON frames.

IPC methods: `daemon.status` -> `{pid,running,paused,cache_dir,db_path}`,
`daemon.pause`, `daemon.resume`, `daemon.shutdown` -> `{ok:true}`.

## Discovery and linking

Discovery lists each account's remote repositories. A newly seen remote links to an
existing same-name logical repository only when histories share a commit/ancestor (or
both have no branches); otherwise it creates a separate logical repository named
`<account-id>:<name>`. `repo link` reassigns such a remote onto the target repository
and removes the auto-created holder if it is left empty. `repo unlink` removes the
remote for a provider from a repository.

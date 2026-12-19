# Sync Protocol

## Local cache and ref namespace

Each logical repository has a bare cache at `<data>/cache/<repo-id>.git`. Provider
remotes are fetched into provider namespaces:

- `refs/ritlay/<namespace>/heads/*` for branches
- `refs/ritlay/<namespace>/tags/*` for tags

`<namespace>` is the provider kind (`github`, `tangled`). Fetches use `--prune
--no-tags`; tags are listed/fetched explicitly by kind. Pushes are fast-forward only
(via explicit lease when required by resolution; never forced automatically).

## Snapshot and planning

For each pair of accounts, `relay-store` keeps a `RefSnapshot` per repository/ref:
`left_oid`, `right_oid`, and `last_synced_oid`. The planner in `relay-core` compares
left/right/last-synced state to choose an action per ref:

- equal or unchanged -> `skip`
- one side advanced from the last synced point -> push to the other side
- diverged / both changed -> `create_conflict`
- visibility or policy restrictions -> `requires_review` / skip

Policy gates: `mode` (`bidirectional`, `push_only`, `pull_only`, `disabled`),
`sync_branches`, `sync_tags`, `auto_create`, `auto_delete`, `allow_force_push`,
`primary_account`, and `conflict_policy`.

## Safety rules

- Never delete refs automatically (`auto_delete` is stored but ref deletion is not
  performed in v0.1).
- Never force push unless explicitly leased from a known old OID
  (`--force-with-lease=<remote_ref>:<old_oid>`), and never automatically.
- Private repositories are never pushed to a remote that is public or
  unknown-non-private; private Tangled targets resolve to conflict/review.
- Push verification uses `ls_remote` to confirm the new OID arrived.
- `--dry-run` fetches into cache and computes the plan, but performs no pushes and
  writes no conflicts or snapshots.
- Credentials in URLs are redacted in errors/logs.

## Reports and statuses

`Service::sync_blocking(repository, dry_run)` returns `SyncReport`:

```json
{
  "repository": "org/repo",
  "dry_run": false,
  "status": "synced",
  "pushed": ["refs/heads/main"],
  "conflicts": [],
  "planned": [],
  "detail": ""
}
```

Status values: `synced`, `conflict`, `pending`, `offline`, `disabled`,
`missing_remote`. CLI exit code stays 0 for reported statuses including conflicts;
only operational errors fail the command. `sync --json` always emits an array.

## Jobs and daemon

Sync/discovery work is queued as jobs (`queued`, `running`, `succeeded`, `failed`,
`cancelled`). Leases expire, failed jobs use exponential backoff (`base * 2^(attempts-1)`,
capped at 1h) until `retry_limit`, then become `failed`. `ritlay job retry --failed`
requeues failed jobs. The daemon seeds due discovery/sync jobs and processes up to
`max_concurrent_jobs`.

# Conflict Policy

Conflicts are recorded per repository, ref kind/name, and account pair. When two sides
diverge (or visibility/policy requires review), the engine stores an open `Conflict`
with `left_oid`, `right_oid`, `last_synced_oid`, a `reason`, and status (`open`).
Re-syncing the same ref/accounts updates the open conflict instead of duplicating it.

## Policy

`SyncPolicy.conflict_policy`:

- `manual` (default) — leave the conflict open for the user.
- `prefer_primary` — resolve in favor of the repository's `primary_account`.

Set via `ritlay policy set <repo> --conflict-policy manual|prefer_primary` and
`--primary <account>`.

## Inspecting and resolving

```sh
ritlay conflict ls --json
ritlay conflict inspect <repo> --json     # open conflicts for that repo
ritlay conflict resolve <repo> --strategy left|right
```

`conflict resolve` calls `Service::resolve_conflicts`, which resolves open conflicts
for the repository using `left` or `right` (provider-name strategies `github` /
`tangled` are also accepted by the service API) and runs a blocking sync to align the
sides, returning a `SyncReport`.

Resolution records the chosen side and marks the conflict resolved in SQLite; a
subsequent sync refreshes snapshots so the resolved state becomes the new baseline.
Fast-forward-only pushes still apply: if a side must be overwritten, the push happens
only under the engine's explicit lease rules, never as an unguarded force push.

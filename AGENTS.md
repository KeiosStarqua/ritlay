# AGENTS.md — ritlay

Local-first Git repository synchronizer (v0.1.0) syncing remotes through bare caches;
the local working tree of a synced repo is never touched.

## Build, test, install

- `just build` runs `justrust remote build --release -p relay-cli` and expects
  `target/release/ritlay`. **Do not use bare `justrust build` on this machine**: it runs
  locally and fails because the local `cc` wrapper is missing `cc1`. Use
  `justrust remote build` for release artifacts and `justrust test --workspace` /
  `just check` for verification.
- Last verified: `justrust test --workspace` → 64 tests passed (unit + local bare-repo
  sync tests + CLI init/account/daemon lifecycle and local-repo register integration
  tests).
- `just install` builds the release binary and runs
  `home-manager switch --flake ~/.config/home-manager#keios -b backup`. Home Manager owns
  the `ritlay` command via a wrapper in
  `~/.config/home-manager/modules/{_packages,packages}.nix`; it execs
  `~/repos/mein/ritlay/target/release/ritlay` (override with `RITLAY_BIN`).
- The Home Manager commit adding that wrapper is local (`07fd8ff`); pushing it to GitHub
  was blocked because the credential helper points at missing `/usr/bin/gh`.

## Using it on a repo

- Easiest path (no provider tokens/accounts required): `ritlay repo register <path>`
  reads the local repo's `remote.*.url` and `remote.*.pushurl` with `git config`, maps
  each URL to GitHub/Tangled/Generic, creates synthetic `local-<provider>` accounts
  (`credential_ref = "local-only"`) when needed, and stores the original URLs so
  `git fetch`/`git push` reuse existing SSH/credential-helper auth. A fetch URL on GitHub
  plus a `pushurl` on Tangled (e.g. kirector's `origin`) becomes two provider remotes.
  New registered repos set `auto_create = false`; one remote per provider; local path is
  not stored; unpushed local commits stay invisible.
- Duplicate local remotes for the same provider repository (e.g. `origin` with a
  Tangled `pushurl` plus a separate `tangled` remote) are deduplicated; local
  path/`file://` remotes are skipped. Different repositories on the same provider
  (upstream + fork) are still rejected as ambiguous.
- Ritlay sync runs `git fetch`/`git push` in bare cache checkouts, not in the user's
  working checkout, so per-repo `credential.*.helper` entries (including
  `tangled auth setup-git`) are NOT used. Configure credential helpers user-global:
  `credential.https://knot1.tangled.sh.helper = !tangled git credential` (and
  `https://tangled.org`), GitHub HTTPS via `gh auth git-credential` (`pkgs.gh`).
- Synthetic `local-only` accounts are skipped by discovery seeding, `discover_account`
  and `account test`; configured accounts can still drive API discovery.
- Provider discovery uses GitHub REST / Tangled SDK, not local `.git/config`; local
  repos are only synced after committing and pushing to one provider (or linking remotes).
- A repo whose local `git push` has a separate `pushurl` (e.g. fetch GitHub, push
  Tangled) works: ritlay mirrors between the provider remotes independently of the local
  checkout's `git push` setup. Local unpushed commits are invisible to ritlay.
- Discovery auto-links same-name repos only when histories share a commit/ancestor;
  otherwise it creates `<account>:<name>` and the user runs `ritlay repo link`.
- Sync supports branches/tags with 3-way snapshots, fast-forward only, conflict records
  with manual resolution, and push verification. Never auto-deletes refs or force-pushes.

## Known limits / remaining work

- Credentials come from env refs (`env:VAR` / `RITLAY_KEYRING_<NAME>`); real OS keyring
  backend is deferred. GitHub tokens and Tangled app passwords must be env vars.
- Live provider calls were not exercised against real GitHub/Tangled accounts; tests use
  local bare Git repos. Tangled private visibility is unknown, treated as conflict/review.
- No TUI, GitLab/Forgejo/Generic provider, releases/LFS, or cache GC yet.
- Milestone-style progress notes: update this file or README whenever behavior,
  commands, or caveats change.

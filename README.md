<div align="center">

<br />

# ritlay

### One machine. Multiple Git providers. Your code, in sync.

A lightweight, local-first Git synchronization engine built in Rust.  
Mirror repositories across independent hosting platforms, directly from your machine.

<br />

![Rust](https://img.shields.io/badge/Rust-2024-CE422B?style=flat-square&logo=rust&logoColor=white)
![License](https://img.shields.io/badge/License-Apache_2.0-2563EB?style=flat-square)
![Status](https://img.shields.io/badge/Status-In_Development-D97706?style=flat-square)
![Platform](https://img.shields.io/badge/Platform-Linux-24292F?style=flat-square&logo=linux&logoColor=white)

<br />

**Local-first** · **Bidirectional** · **Provider-independent** · **Serverless operation**

<br />

[Overview](#overview) ·
[Architecture](#architecture) ·
[Quick Start](#quick-start) ·
[Configuration](#configuration) ·
[Roadmap](#roadmap)

<br />

</div>

---

> **Development status:** ritlay is currently in early development. The features and interfaces described below represent the intended architecture and may change before the first stable release.

## Overview

Git hosting platforms are isolated ecosystems. Moving between providers, maintaining mirrors, and managing hundreds of repositories often requires custom scripts, duplicated workflows, or continuously running infrastructure.

ritlay provides a unified synchronization layer between these platforms.

It operates entirely on your machine, automatically discovers repositories, reconciles changes, and synchronizes Git history across connected providers whenever your machine is online.

When your machine goes offline, synchronization pauses. When it comes back online, ritlay resumes from its persisted state.

No dedicated server. No vendor lock-in. No unnecessary infrastructure.

## Features

- **Local-first** — Runs entirely on your personal computer.
- **Bidirectional synchronization** — Synchronize repositories in either direction between connected providers.
- **Automatic discovery** — Discover repositories across connected accounts and organizations.
- **Repository provisioning** — Automatically create missing destination repositories according to configured policies.
- **Incremental synchronization** — Transfer only missing Git objects and changed references.
- **Conflict detection** — Detect divergent histories without silently overwriting commits.
- **Persistent state** — Resume interrupted synchronization jobs after shutdowns, network failures, or system restarts.
- **Provider-independent architecture** — Extend support to additional Git hosting platforms through provider adapters.
- **Lightweight runtime** — Built with Rust, SQLite, and native Git tooling.
- **Background synchronization** — Run as a local daemon without requiring an active terminal.
- **Agent-friendly CLI** — Structured JSON output and machine-readable commands for automation.
- **Safe by default** — No automatic destructive operations, force pushes, or repository deletions.

## Supported Providers

| Provider | Status |
|---|---|
| GitHub | Planned — initial release |
| Tangled | Planned — initial release |
| Generic Git / SSH | Planned |
| GitLab | Planned |
| Forgejo | Planned |
| Codeberg | Planned |
| Radicle | Under consideration |

Provider-specific capabilities may vary depending on available APIs, authentication mechanisms, and hosting restrictions.

## Architecture

```text
    GitHub          Tangled         Other Providers
       |               |                   |
       +---------------+-------------------+
                       |
                Provider Layer
                       |
              +------------------+
              |      ritlay      |
              |                  |
              |    Discovery     |
              |  Reconciliation  |
              |   Sync Planner   |
              |   Git Transport  |
              | Conflict Engine  |
              |    Scheduler     |
              +------------------+
                       |
          +------------+------------+
          |                         |
     SQLite State              Git Object Cache
          |                         |
          +------------+------------+
                       |
                Local Daemon
                       |
             +---------+---------+
             |         |         |
            CLI       TUI    Automation
```

ritlay separates provider-specific repository management from Git synchronization.

The provider layer handles authentication, repository discovery, metadata, and provisioning. The synchronization engine handles Git references, object transfers, history reconciliation, conflict detection, and verification.

All persistent state is stored locally.

### Synchronization Model

Each logical repository can be associated with multiple remote repositories across different providers.

ritlay maintains an internal repository identity independent of provider-specific names, URLs, and identifiers.

Synchronization is performed through isolated bare Git repositories, allowing multiple remotes to share a local Git object database without requiring a working directory.

The reconciliation engine compares remote references against their last successfully synchronized state before generating an execution plan.

| Remote State | Action |
|---|---|
| Identical references | Skip |
| Source is ahead | Fast-forward destination |
| Destination is ahead | Synchronize in reverse when permitted |
| New branch | Replicate according to policy |
| Divergent history | Record conflict |
| Modified existing tag | Require review |
| Deleted reference | Preserve by default |
| Missing repository | Provision according to policy |

ritlay never automatically merges divergent histories or rewrites remote history under its default configuration.

## Synchronization Modes

| Mode | Description |
|---|---|
| Bidirectional | Synchronize changes between both providers |
| Push-only | Synchronize from the designated source to the destination |
| Pull-only | Synchronize from the destination to the designated source |
| Disabled | Exclude the repository from automatic synchronization |

Policies can be configured globally, per synchronization group, or per repository.

## Installation

Installation instructions will be available with the first release.

### Build from source

Prerequisites:

- Rust toolchain
- Cargo
- Git
- Git LFS (optional)

```bash
git clone <ritlay-repository-url>
cd ritlay

cargo build --release
```

The intended executable name is `ritlay`.

## Quick Start

The following commands describe the planned CLI interface.

### Initialize ritlay

```bash
ritlay init
```

### Connect your accounts

```bash
ritlay account add github
ritlay account add tangled
```

### Discover repositories

```bash
ritlay discover
```

### Preview a synchronization plan

```bash
ritlay sync --all --dry-run
```

### Synchronize repositories

```bash
ritlay sync --all
```

### Enable background synchronization

```bash
ritlay daemon start
```

### Check synchronization status

```bash
ritlay status
```

## Configuration

ritlay uses TOML for human-readable configuration.

```toml
[daemon]
max_concurrent_jobs = 2

[scheduler]
discovery_interval = "30m"
active_interval = "5m"
normal_interval = "30m"
inactive_interval = "6h"

[cache]
max_size_gb = 20
eviction = "lru"

[[accounts]]
id = "github"
provider = "github"
namespace = "your-username"
credential_ref = "keyring:github"

[[accounts]]
id = "tangled"
provider = "tangled"
handle = "your-handle.example.com"
credential_ref = "keyring:tangled"

[[sync_groups]]
name = "default"
accounts = ["github", "tangled"]
primary = "tangled"
mode = "bidirectional"

auto_discover = true
auto_create = true
auto_delete = false
force_push = false
preserve_visibility = true

[sync_groups.refs]
branches = true
tags = true
lfs = false
```

Credentials are managed separately through the operating system's credential store or SSH agent.

## Command-Line Interface

```bash
# Account management
ritlay account add github
ritlay account add tangled
ritlay account ls
ritlay account test --all

# Repository discovery
ritlay discover
ritlay discover --provider github

# Repository management
ritlay repo ls
ritlay repo get my-project
ritlay repo ls --unmapped

# Synchronization
ritlay sync my-project
ritlay sync --all
ritlay sync --all --dry-run

# Migration
ritlay migrate plan --from github --to tangled
ritlay migrate apply --plan migration.json

# Conflict management
ritlay conflict ls
ritlay conflict inspect my-project

# Job management
ritlay job ls
ritlay job retry --failed

# Background daemon
ritlay daemon start
ritlay daemon stop
ritlay daemon status
ritlay daemon pause
ritlay daemon resume

# Diagnostics
ritlay doctor
ritlay status
ritlay logs --follow

# Terminal interface
ritlay tui
```

Commands that return structured data are intended to support JSON output:

```bash
ritlay repo ls --json
ritlay status --json
ritlay conflict ls --json
ritlay sync --all --dry-run --json
```

This enables integration with scripts, development tools, and autonomous software agents without requiring a separate HTTP service.

## Background Service

ritlay is designed to run as a lightweight background process.

Its lifecycle follows the host machine:

| Machine State | ritlay Behavior |
|---|---|
| Online | Discover and synchronize repositories |
| Offline | Pause network operations |
| Suspended | Preserve synchronization state |
| Resumed | Reconcile remote changes |
| Shutdown | Persist pending jobs |
| Restarted | Recover and resume synchronization |

On Linux, ritlay is intended to support systemd user services.

```bash
systemctl --user enable --now ritlay.service
```

No inbound network ports or publicly accessible endpoints are required.

## Project Structure

```text
ritlay/
├── Cargo.toml
├── Cargo.lock
├── flake.nix
├── crates/
│   ├── ritlay-core/
│   ├── ritlay-providers/
│   ├── ritlay-git/
│   ├── ritlay-store/
│   ├── ritlay-daemon/
│   ├── ritlay-cli/
│   └── ritlay-tui/
├── tests/
├── docs/
└── packaging/
    ├── systemd/
    └── nix/
```

| Crate | Responsibility |
|---|---|
| `ritlay-core` | Domain models, synchronization policies, planning and reconciliation |
| `ritlay-providers` | Git hosting provider adapters |
| `ritlay-git` | Git transport, reference inspection, object caching |
| `ritlay-store` | SQLite persistence, migrations and job state |
| `ritlay-daemon` | Scheduling, lifecycle management and local IPC |
| `ritlay-cli` | Command-line interface |
| `ritlay-tui` | Interactive terminal interface |

The core engine remains independent of individual hosting providers and presentation layers.

## Technology Stack

| Component | Technology |
|---|---|
| Language | Rust |
| Async runtime | Tokio |
| Git transport | Native Git CLI |
| Database | SQLite |
| CLI | Clap |
| TUI | Ratatui |
| Configuration | Serde / TOML |
| Logging | Tracing |
| HTTP client | Reqwest |
| Credentials | OS Keyring / SSH Agent |
| Local IPC | Unix Domain Socket |
| Service management | systemd |

## Security and Data Integrity

ritlay follows conservative synchronization policies to minimize the risk of data loss.

- Fast-forward-only synchronization by default.
- Explicit approval for destructive operations.
- Repository visibility validation before provisioning.
- Secure credential storage.
- Per-repository synchronization locks.
- Persistent job recovery.
- Remote reference verification after synchronization.
- Configurable concurrency and resource limits.
- No automatic resolution of divergent histories.
- No exposed network services by default.

ritlay is a synchronization tool, not a complete backup system. Independent backups remain recommended for critical repositories.

## Design Principles

### Local-first

Your machine is the synchronization node. No external orchestration service is required.

### Provider independence

Repository synchronization should not depend on the availability or business decisions of a single hosting platform.

### Explicit over implicit

Synchronization plans, conflicts, and destructive operations should be visible and understandable.

### Resource efficiency

The engine should consume minimal resources while idle and perform work only when necessary.

### Composability

The core synchronization engine should be reusable by command-line tools, terminal interfaces, desktop applications, and automation systems.

### Reliability over immediacy

A delayed synchronization is preferable to an unsafe synchronization.

## Performance Goals

| Metric | Target |
|---|---|
| Idle memory | 10–30 MiB |
| Idle CPU usage | Near zero |
| Managed repositories | 1,000+ |
| Default concurrent jobs | 2 |
| Dedicated servers | None |
| External databases | None |
| Inbound TCP ports | None |
| Additional hosting infrastructure | None |

These are engineering targets, not measured benchmarks.

## Roadmap

### v0.1 — Core Synchronization

- [ ] Git synchronization engine
- [ ] GitHub provider
- [ ] Tangled provider
- [ ] Repository discovery and mapping
- [ ] Bidirectional synchronization
- [ ] Branch and tag synchronization
- [ ] Conflict detection
- [ ] SQLite persistence
- [ ] Command-line interface
- [ ] Dry-run execution plans

### v0.2 — Background Runtime

- [ ] Persistent job scheduler
- [ ] Adaptive polling
- [ ] Local daemon
- [ ] Unix socket IPC
- [ ] Automatic retry and recovery
- [ ] systemd integration
- [ ] Terminal user interface
- [ ] Resource management

### v0.3 — Extended Synchronization

- [ ] Git LFS synchronization
- [ ] Repository metadata synchronization
- [ ] Release and asset synchronization
- [ ] Generic Git provider
- [ ] GitLab provider
- [ ] Forgejo provider

### Future

- [ ] Object storage backups
- [ ] Multi-machine coordination
- [ ] Desktop interface
- [ ] Provider SDK
- [ ] MCP integration
- [ ] Cross-platform background services

## Non-Goals

ritlay is not intended to be:

- A Git hosting platform.
- A replacement for Git.
- A centralized synchronization service.
- A CI/CD platform.
- A distributed consensus system.
- A complete replacement for independent backups.

Its purpose is to provide a reliable synchronization layer between existing Git hosting ecosystems.

## Contributing

Contributions, provider implementations, bug reports, and architectural discussions are welcome.

Before submitting substantial changes, consider opening an issue to discuss the proposed implementation.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Changes to synchronization logic should include integration tests covering data integrity, conflict handling, and failure recovery.

## License

Licensed under the Apache License, Version 2.0.

See [LICENSE](LICENSE) for details.

---

**ritlay**

Independent repositories. Connected ecosystems.

Built with Rust.

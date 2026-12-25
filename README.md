<p align="center">
  <img src="assets/adaptive-svg/icon-transparent-adaptive.svg" alt="Selachi logo" width="96" height="96">
</p>

<h1 align="center">Selachi</h1>

<p align="center">
  A native Windows desktop terminal and AI-agent workspace, built in Rust with GPUI.
</p>

<p align="center">
  <a href="https://github.com/YewdielMartinez/Selachi/actions/workflows/ci.yml"><img src="https://github.com/YewdielMartinez/Selachi/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/YewdielMartinez/Selachi/releases/latest"><img src="https://img.shields.io/github/v/release/YewdielMartinez/Selachi?include_prereleases" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D6" alt="Platform: Windows">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#features">Features</a> ·
  <a href="#build--run">Build</a> ·
  <a href="#performance">Performance</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

Selachi is a lightweight GPU terminal for Windows that puts AI coding agents, file viewing and editing, git, search and project tooling in one fast, local-first app. It drives real agent CLIs (Claude Code, Codex, OpenCode, Gemini, ACP), can launch teams of specialised agents, and exposes its agent harness over MCP — all without an account or a cloud dependency.

## Screenshots

| Shell | Agent chat |
|---|---|
| ![Selachi shell](assets/screenshots/tabs-sidebar-groups-dark.png) | ![Agent chat thread](assets/screenshots/chat-12e-thread.png) |

| Agent teams & map | File viewer |
|---|---|
| ![Agent teams and subagent map](assets/screenshots/w12-agentmap-team.png) | ![File viewer](assets/screenshots/viewer-code-dark.png) |

## Install

Download `Selachi-Setup-<version>.exe` from the [latest release](https://github.com/YewdielMartinez/Selachi/releases/latest) and run it. It installs per user, needs no admin rights and updates itself from GitHub releases (SHA256 and Authenticode checked).

The installer is not code-signed yet, so Windows SmartScreen warns the first time: choose **More info → Run anyway**.

## Features

- **GPU terminal** — a native terminal on `alacritty_terminal` + ConPTY, with command blocks and tab/split management.
- **Agent chat & threads** — persisted threads with a virtualized conversation, composer, approvals and plan bar, driving Claude Code, Codex, OpenCode, Gemini and ACP agents.
- **Teams & subagents** — user-defined roles and teams, plus a delegation tree/graph/timeline (`agent_harness`, `ui_agentmap`).
- **Agent harness CLI + MCP server** — `selachi-agent` delegates work with isolation, limits, approvals and cost, and serves typed tools over stdio MCP.
- **File viewer & light editor** — lazy file tree and tabs for code, diff, Markdown, trees, images and hex, with in-place editing of small text files (`viewer_svc`, `ui_viewer`).
- **Git** — branch, changes with inline diff, commit box, history, worktrees and checkpoints (`git_svc`, `ui_git`).
- **Project search** — text/regex across the project with globs, gitignore and streaming results (`ui_search`).
- **Diff review & attention queue** — per-line notes on multi-file diffs that go back to the agent, plus the list of agents waiting on you (`ui_review`).
- **Command palette** — `Ctrl+K` fuzzy search over actions, tabs, projects, history, tasks and presets (`ui_palette`).
- **Notes** — per-project and global Markdown notes with instant search, `[[links]]` and "send to agent" (`eco_notes` from the `eco` repo, `ui_notes`).
- **API Runner** — `.http`/`.rest` requests with environments, formatted responses, curl export and masked history (`http_core`, `ui_http`).
- **Env & secret scanner** — compare `.env` / `.env.example` / `.env.local` and scan for secrets with redaction (`secrets_core`, `ui_env`).
- **Command history** — searchable shell history with an "explain error" prompt (`history_core`).
- **Usage & processes** — offline token/cost accounting per agent (`agents_svc`, `ui_usage`) and a process monitor for agent-launched processes (`proc_svc`, `ui_procs`).
- **Launcher, tasks & doctor** — one-click saved commands (`ui_launcher`), detected project tasks (`tasks_svc`) and a self-diagnostics panel (`ui_doctor`).
- **Layout, settings & updates** — layout presets, first-run onboarding, settings and an auto-updater with SHA256 and Authenticode checks (`ui_layout`, `ui_onboarding`, `ui_settings`, `updater`).

## Requirements

- Windows 10 or 11 (x64).
- Rust **stable**, edition 2024 (Rust 1.85 or newer).
- No other dependencies for the app; the benchmark scripts additionally need PowerShell 7 (`pwsh`).

## Build & run

```powershell
cargo build --release
```

The executable is written to `target/release/selachi.exe`. Run it directly.

The agent harness CLI/MCP server builds as a sibling binary, `target/release/selachi-agent.exe`.

There are no git submodules to initialise. The patched `gpui` and the `motion-kit-gpui` UI kit are fetched as git dependencies declared in `Cargo.toml`; for local development against a checkout beside the repo, copy `.cargo/config.toml.example` to `.cargo/config.toml`.

## Project layout

| Crate | Purpose |
|---|---|
| `crates/app` | The `selachi` desktop app: shell, panels, hosts and window management. |
| `crates/term_core` | Terminal core (ConPTY, `alacritty_terminal`) — UI-agnostic. |
| `crates/chat_core` | Chat threads, `AgentEvent` normalization, worktrees, checkpoints and cost. |
| `crates/agents_driver` | Process drivers and protocol adapters for coding agents (Claude Code, Codex, ACP). |
| `crates/agent_harness` | Delegation engine, teams, plans and the `selachi-agent` CLI/MCP server. |
| `crates/agents_svc` | Offline token-usage accounting for AI coding agents. |
| `crates/git_svc` | Git service over the real git CLI: status, log, diff and a watcher. |
| `crates/history_core` | Searchable command history with redacted capture. |
| `crates/http_core` | `.http`/`.rest` parser, variables, HTTP client and history. |
| `eco/crates/eco_notes` | Per-project and global Markdown notes; shared with Quetzal and Dronte (Selachi imports it as `notes_core`). |
| `crates/proc_svc` | Process monitor: Job Objects, ports, attribution and safe termination. |
| `crates/secrets_core` | `.env` parsing/comparison and the secret scanner. |
| `crates/store` | Typed hot-reloading config and the SQLite state database. |
| `crates/tasks_svc` | Project task detection (npm/pnpm/yarn/bun, .NET, Cargo, Make, Just, Python, Docker Compose, VS Code). |
| `crates/viewer_svc` | Read-only file-viewing engine: type detection, line index, syntax highlighting, diff and Markdown. |
| `crates/updater` | GitHub-release auto-update with SHA256/Authenticode verification. |
| `crates/ui_*` | Panel crates (chat, git, viewer, search, notes, env, http, usage, procs, review, palette, launcher, layout, settings, onboarding, doctor, agent map). |
| `crates/theme`, `crates/ui_kit`, `crates/panel_api` | Theme tokens, UI kit and panel contract (re-export `motion-kit-gpui`). |

## Performance

Selachi targets very low idle cost. Use the benchmark harness to measure startup, memory and idle CPU, and to gate regressions against `bench/baseline.json`:

```powershell
pwsh -File bench/check-baseline.ps1
```

The seeded run skips onboarding, measures the release binary and fails if startup or private memory is more than 15 % worse than the baseline. See [`bench/README.md`](bench/README.md) for the full set of scripts (`measure`, `compare`, `flood`, `threads`, `bursts`, `vmregions`, `chat-ram`).

## Related projects

- [motion-kit-gpui](https://github.com/YewdielMartinez/motion-kit-gpui) — the GPUI component, theme and icon kit Selachi is built on.
- [Dronte](https://github.com/YewdielMartinez/Dronte) — a fast native database manager for Windows with the same design line, which plugs into Selachi's agents.

## License

MIT — see [`LICENSE`](LICENSE).

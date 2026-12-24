# antigem-agent-kit

Portable build kit for AntiGem v2.0.9 (`ai.antidev`) upgrades and the `jarvis-core` 0.23.1 Rust autonomy daemon, packaged for reuse by other agents.

> **Full minute-level documentation:** See [`docs/FULL_ANTIGEM_REFERENCE.md`](docs/FULL_ANTIGEM_REFERENCE.md) for architecture, ports, codebase scale, every commit & file change, all 13 Teams CLI/MCP tools, `jarvis-core 0.23.1` modules, live verified state, known gaps, and the install/verify runbook.

## Contents

- `jarvis-core/` — Full Rust source (`0.23.1`, Cargo.toml, Cargo.lock, `src/`):
  - `src/teams_client.rs` — Fast native Rust MCP client for AntiGem Teams (`/jarvis`), supporting `status`, `list`, `routines`, `held`, `company`, `send`, and idempotent `apply`.
  - `src/triggers.rs` — SQLite-backed trigger engine (`interval`, `daily`, `resource_alert`, `file_mtime`, `webhook`) with cooldowns, daily caps, kill-switch check, and 5-failure circuit breaker.
  - `src/config.rs` — Fixed `opencode_mcp` drift detection (`/mcp/servers` or `/mcp` instead of top-level keys).
- `bin/antigem-teams` — Standalone Python 3 stdlib CLI wrapper for `/jarvis` Teams CRUD & blueprint apply.
- `blueprints/omega-squad.json` — Declarative OMEGA SQUAD blueprint (6 members: Aria, Dex, Nova, Vance, Echo, Sage + Omega Squad team + company autonomy settings).
- `patches/antigem-v209-upgrades.patch` — Full `git diff 19f6d7f..6f8a95d` from `vishxtr/antigem-v209-dev` (commits listed in `patches/commits.txt`):
  1. `0610910` — Teams CRUD CLI/MCP tools (`JarvisTeams.kt`, `JarvisMcp.kt`).
  2. `3706c71` — Full Teams autonomy (`autoResumeHeld`, routines, held work, company settings).
  3. `d046824` — Stable `key =` on `LazyColumn`/`LazyRow` lists + bounded `ThreadPoolExecutor`s.
  4. `1e29fef` — `MarkdownBlockCache`, `BrowserSessionManager.hibernateBackgroundTabs` wired into `onTrimMemory`, non-blocking `delay(40)` in `GitHubManager.kt`.
  5. `6f8a95d` — `CommandPaletteSheet.kt` + supervised `CoroutineScope` replacing `GlobalScope` in `WebSocketGrpcClient.kt`.

## Quick Start

### 1. Build & run `jarvis-core` 0.23.1
```bash
cd jarvis-core
cargo build --release
cp target/release/jarvis-core ~/.local/bin/jarvis-core
jarvis-core version
jarvis-core selftest
```

### 2. Apply OMEGA SQUAD to a running AntiGem app (with Jarvis enabled)
```bash
# Uses ~/.config/antigem/device-access (PORT + TOKEN) automatically
jarvis-core teams status
jarvis-core teams apply blueprints/omega-squad.json

# Or with the Python CLI wrapper
./bin/antigem-teams status
./bin/antigem-teams apply blueprints/omega-squad.json
```

### 3. Arm autonomous triggers
```bash
jarvis-core triggers add ram_guard resource_alert "ram_pct>=90" Aria "High RAM usage detected: check top processes."
jarvis-core triggers add temp_guard resource_alert "temp_c>=43" Aria "Device temperature high: check active renders."
jarvis-core triggers add daily_brief daily "09:00" "Omega Squad" "Morning check: verify workspace and git status."
jarvis-core triggers list
```

### 4. Apply the AntiGem v2.0.9 patch
```bash
git apply patches/antigem-v209-upgrades.patch
```

## Security Notes
No tokens, credentials, `device-access` files, SQLite databases, keystores, or APKs are included in this repository.

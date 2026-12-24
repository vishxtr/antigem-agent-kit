# AntiGem (`ai.antidev` v2.0.9) — Complete Build & Agent Reference

> Full, minute-level technical reference for everything built, deployed, and verified on `ai.antidev` (clone) and `jarvis-core` `0.23.1` (Rust daemon). Keep `ai.antigem` (host app) untouched during `ai.antidev` upgrades.

## 1. Repositories, Branches & Signing

| Item | Value |
|---|---|
| App source repo | `vishxtr/antigem-v209-dev` (private) |
| CI-triggered branches | `dev`, `standalone`, `main` (`.github/workflows/android-debug.yml`) |
| Latest verified app commit | `6f8a95d` (pushed to `dev` and `main`) |
| Previous verified commits | `1e29fef`, `d046824`, `3706c71`, `0610910` (base: `19f6d7f`) |
| Debug signing | Stable committed keystore `ci/debug.keystore` (PKCS12, cert digest `d411f38b`) — preserves clone data across `pm install -r` |
| App package (clone / host) | `ai.antidev` (clone) / `ai.antigem` (host, never touched) |
| Version | `versionName=2.0.9`, `versionCode=169`, `minSdk=24`, `compileSdk=37.1`, `targetSdk=28` (intentional for Termux exec compatibility) |
| Portable kit repo | `vishxtr/antigem-agent-kit` (private) |

## 2. Live Runtime Architecture & Ports

| Service / Endpoint | Port / Address | Notes |
|---|---|---|
| Host `ai.antigem` local bridge | `http://127.0.0.1:8767/jarvis` | Auth via `X-Device-Id` from `~/.config/antigem/device-access` (`PORT=`, `TOKEN=`) |
| Clone `ai.antidev` local bridge | `http://127.0.0.1:8768/jarvis` | Auth via `X-Device-Id` from `/data/user/0/ai.antidev/files/home/.config/antigem/device-access` |
| `jarvis-core` Rust daemon (`0.23.1`) | `http://127.0.0.1:8795` | `/health` public; `/v1/*` requires `Authorization: Bearer <token>` |
| `jarvis-tts` | `http://127.0.0.1:8791/v1` | `piper+edge-tts` (`en_GB-alan-medium` warm offline + `hi-IN-MadhurNeural`), speed `0.5–2.0x` |
| Embedded NAT64 proxies | `:8788`, `:8789`, `:8790` | Managed inside `jarvis-core` |
| Embedded extras / Hermes bridge | `:8792`, `:8794`, `:9121` | Managed inside `jarvis-core` |
| `cyberneurova-proxy` | `:58628` | Python BaseHTTP health proxy |
| Supervisor script | `~/.local/bin/jarvis-supervise.sh` | Starts `jarvis-core`, `jarvis-tts`, Hermes; JobScheduler job `8790` |
| Autonomy watchdog loop | `~/projects/jarvis-autonomy/watchdog.py` | JobScheduler job `8792` |

## 3. Codebase Scale (`antigem-v209`)
- **301,422 lines of Kotlin** across **39 UI packages** and **49 data packages**.
- Largest files (refactor candidates noted for future work):
  - `ui/settings/SettingsDialog.kt` (11,085 lines)
  - `ui/chat/ChatScreen.kt` (5,191 lines)
  - `ui/components/MarkdownContent.kt` (3,986 lines)
  - `data/agent/agy/AgyChatBackend.kt` (3,447 lines)
  - `ui/drawer/ChatHistoryDrawer.kt` (3,242 lines)
  - `data/local/LocalEnvironmentManager.kt` (2,897 lines)
  - `ui/browser/BrowserScreen.kt` (2,828 lines)
  - `data/jarvis/JarvisController.kt` (2,783 lines)
  - `data/jarvis/JarvisMcp.kt` (2,638 lines)
  - `ui/chat/ChatViewModel.kt` (2,584 lines)
  - `ui/browser/BrowserSessionManager.kt` (2,342 lines)
  - `ui/ide/IdeScreen.kt` (2,255 lines)
  - `ui/ide/GitSourceControlView.kt` (1,771 lines)

## 4. Every Commit & Exact Change in This Build (`19f6d7f..6f8a95d`)

### `0610910` — Teams CRUD CLI/MCP Tools (release-safe)
- **`data/teams/JarvisTeams.kt`**:
  - `listJson()`: returns `{ attached, members[], teams[], chats[] }`.
  - `createMember(name, agent, role, about, model, effort, workModel, workEffort, soul, access, folder)`.
  - `updateMember(memberKey, ...)`: partial updates; preserves `accessCeiling` when lowering access; writes `SOUL.md` when `soul != null`.
  - `deleteMember(memberKey)` (`suspend`).
  - `createTeam(name, purpose, lead, members)`, `deleteTeam(teamKey)`, `createGroup(title, members, host)`.
  - Agent aliases supported: `agy` / `antigravity`, `claude` / `claude-code`, `opencode`, `codex`, `dsh` (`local` rejected).
  - Access levels: `talk`, `read`, `edit`, `auto`, `full`.
- **`data/jarvis/JarvisMcp.kt`**:
  - Registered 7 tools (not gated by `ACTING`/`manager_id`, works in release builds):
    `jarvis_teams_list`, `jarvis_teams_create_member`, `jarvis_teams_update_member`, `jarvis_teams_delete_member`, `jarvis_teams_create_team`, `jarvis_teams_delete_team`, `jarvis_teams_create_group`.
  - Added `optNullableString(args, key)` (prevents Android `org.json.JSONObject` turning JSON `null` into literal `"null"`).
  - Added `optStringList(args, key)` (accepts both comma-separated string and JSON array).

### `3706c71` — Full Teams Autonomy (Routines, Held Work, Company Settings)
- **`data/teams/TeamModels.kt`**: added `val autoResumeHeld: Boolean = false` to `CompanySettings`.
- **`data/teams/mail/Scheduler.kt`**: in `tick()`, if `!released && c.company.value.autoResumeHeld && all.any { isHeld(it) }`, automatically calls `continueHeld()`.
- **`data/teams/JarvisTeams.kt` + `data/jarvis/JarvisMcp.kt`**:
  - Added 6 more tools (total **13 Teams CLI/MCP tools**, **104 total tools** on `/jarvis`):
    `jarvis_teams_routines`, `jarvis_teams_routine_create`, `jarvis_teams_routine_do`, `jarvis_teams_held`, `jarvis_teams_held_do`, `jarvis_teams_company`.

### `d046824` — List Keying & Bounded Thread Pools
- Added stable `key =` to `LazyColumn`/`LazyRow` lists:
  - `ui/ide/GitSourceControlView.kt`: `staged` (`"s:" + it.path`), `unstaged` (`"u:" + it.path`), `untracked` (`"n:" + it.path`), `commitLogs` (`"c:" + it.hash`).
  - `ui/ide/IdeScreen.kt`: `openTabs` (`it.path`).
  - `ui/files/ExplorerDialogs.kt`: archive `entries` (`it.name`).
- Replaced unbounded `Executors.newCachedThreadPool()` with bounded `ThreadPoolExecutor`s (`allowCoreThreadTimeOut(true)`, daemon threads, `CallerRunsPolicy`):
  - `data/remote/AndroidLocalBridgeServer.kt`: core `4`, max `64`, keepAlive `60s`, queue `128`.
  - `data/agent/agy/CloudPreviewServer.kt`: core `2`, max `32`, keepAlive `60s`, queue `64`.

### `1e29fef` — Markdown Block Cache, Browser Tab Hibernation & Non-Blocking SSH Delay
- **`ui/components/MarkdownContent.kt`**:
  - Added `object MarkdownBlockCache` (2 MB `LruCache<String, List<MarkdownBlock>>`, exact string key when `toolCalls.isEmpty()`, skips inputs >200k chars, `fun trim(fraction: Float)`).
- **`ui/browser/BrowserSessionManager.kt`**:
  - Added `fun hibernateBackgroundTabs(keepCount: Int = 2): Int`: skips active, `isOnScreen`, `aiLocked`, `aiBusy`, `agentLocked`, `agentInputLock`, `isLoading`, `isDevToolsEnabled`, and `pendingDialog != null` tabs; saves `scrollY`, pauses and destroys WebView, sets `tab.webView = null` (auto-reloads on switch via `ensureWebViewAttached` → `createWebView`).
- **`AntiGemApplication.kt`**:
  - Wired `MarkdownBlockCache.trim(keep)` and `BrowserSessionManager.instance.hibernateBackgroundTabs(keepCount = if (keep <= 0.25f) 0 else 2)` into `onTrimMemory`.
- **`data/github/GitHubManager.kt`**:
  - Replaced `Thread.sleep(40)` inside `private suspend fun serverShell` with `kotlinx.coroutines.delay(40)` and added `catch (e: CancellationException) { throw e }` before `catch (e: Exception)`.

### `6f8a95d` — Global Command Palette & `GlobalScope` Removal
- **`ui/components/CommandPaletteSheet.kt`** (new):
  - Thumb-first `ModalBottomSheet` using `rememberSheetStateFullUnderTalkBack()`.
  - Autofocused search field, `imePadding()`, ranked matching (prefix `100` → label substring `70` → category prefix `55` → category/hint substring `40` → fuzzy subsequence `20`), `>=52dp` row height, haptic feedback, TalkBack-compatible.
- **`data/remote/core/hubws/WebSocketGrpcClient.kt`**:
  - Removed `import kotlinx.coroutines.GlobalScope` and all `@OptIn(DelicateCoroutinesApi::class)` usages.
  - Replaced with supervised `CoroutineScope(SupervisorJob() + Dispatchers.IO)` inside `GlobalScopeHolder`.

## 5. `jarvis-core` `0.23.1` (Rust)

- Built with `cargo build --release` on ARM64 Android (`rustc 1.100.0`, zero warnings/errors, ~2m 25s).
- **New module `src/teams_client.rs`**:
  - Reads `PORT=`/`TOKEN=` from `~/.config/antigem/device-access` (never prints/logs token).
  - Supports `ANTIGEM_BRIDGE_URL`, `ANTIGEM_BRIDGE_PORT`, `ANTIGEM_DEVICE_ID`, `--url`.
  - Retry-with-backoff (3 attempts) over JSON-RPC + SSE parsing.
  - CLI: `jarvis-core teams <status|list|routines|held|company|send|apply> [--url URL]`.
- **New module `src/triggers.rs`**:
  - Shared SQLite WAL table `triggers`.
  - Kinds: `interval` (seconds), `daily` (`HH:MM`), `resource_alert` (`ram_pct>=X`, `swap_pct>=X`, `temp_c>=X`, `disk_free_gb<=X`), `file_mtime` (absolute path, seeds baseline without spurious fire), `webhook`.
  - Guardrails: respects `jarvis-core kill`, per-trigger `cooldown_sec`, `max_per_day`, and 5-consecutive-failure circuit breaker (auto-disables trigger).
  - CLI: `jarvis-core triggers <list|add|fire|enable|disable|remove>`.
  - REST routes (behind Bearer auth): `GET/POST /v1/triggers`, `POST /v1/triggers/:id/fire`, `DELETE /v1/triggers/:id`, `GET /v1/teams/status`, `POST /v1/teams/send`.
  - 30-second background tick loop inside `server::serve`.
- **Fixed `src/config.rs`**:
  - OpenCode MCP drift detector now checks `/mcp/servers` OR `/mcp` before falling back, eliminating bogus `-mcp.$schema`, `-mcp.providers`, `-mcp.plugins`, `-mcp.watcher` diffs.

## 6. Verified Live State (2026-12-24)
- `ai.antidev`: `2.0.9` (`169`), commit `6f8a95d` (CI run `51574664824`, 17m 35s), `pid 26564`, `ZERO_CRASHES`.
- `jarvis-core`: `0.23.1` live on `:8795`, `selftest: PASS` (`tier: YELLOW`, `redact: True`, `fts5: True`).
- Teams on `ai.antidev` (`:8768/jarvis`):
  - `ok: true`, `missing: []`, `total_tools: 104`.
  - Members (7): `Aria` (Lead, agy), `Dev` (Developer, opencode), `Dex` (Developer, agy), `Nova` (Researcher, agy), `Vance` (Reviewer, opencode), `Echo` (Tester, agy), `Sage` (Writer, agy).
  - Teams (2): `Alpha Squad` (lead: Aria; Aria, Dev), `Omega Squad` (lead: Aria; Aria, Dex, Nova, Vance, Echo, Sage).
  - Company autonomy: `auto_resume_held: true`, `catch_up_missed: true`, `routines_on: true`, `morning_on: true` (`08:00`), `working_at_once: 2`, `day_turn_cap: 300`, `paused: false`.
- Host triggers armed (3): `ram_guard` (`ram_pct>=90`), `temp_guard` (`temp_c>=43`), `daily_brief` (`09:00`).

## 7. Known Gaps & Future Backlog
- `CommandPaletteSheet.kt` is built and ready, not yet wired to a top-level trigger button in `MainActivity.kt` / `ChatScreen.kt`.
- `SettingsDialog.kt` (11,085 lines) modularization is pending.
- Jetpack Baseline Profile for faster cold-start & first-scroll Compose frames is pending.
- Remaining non-suspend `Thread.sleep` loops (`RemoteServerManager.kt`, `PcConnect.kt`) intentionally left untouched because their public/internal callers are synchronous JSch helpers.
- `opencode_mcp` config drift between `~/.config/opencode/opencode.json` and `~/.antigem_bridge/opencode/opencode.json` is expected (bridge adds app-managed MCPs); do **not** blind-sync.
- `agy_mcp` drift: `craft-anything` present in `~/.gemini/config/mcp_config.json`, absent in `~/.gemini/antigravity/mcp_config.json`.
- **Cross-app token rule:** Host `jarvis-core` reads `ai.antigem`'s token (`:8767`); `ai.antidev` has its own token (`:8768`). Always run `jarvis-core` inside `ai.antidev`'s home (`HOME=/data/user/0/ai.antidev/files/home`) when targeting `:8768`.

## 8. Install & Verify Runbook (for any agent)
```bash
# 1. Watch/download CI APK from vishxtr/antigem-v209-dev
gh run list -R vishxtr/antigem-v209-dev --limit 3
gh run download <RUN_ID> -R vishxtr/antigem-v209-dev -n antiGem-debug-apk -D ./ci-apk

# 2. Stage to /data/local/tmp (SELinux blocks pm from /sdcard) & install in-place
APK=$(ls ./ci-apk/*.apk | head -n1)
cat "$APK" | rish -c "cat > /data/local/tmp/antidev.apk"
rish -c "pm install -r -t --user 0 /data/local/tmp/antidev.apk && rm -f /data/local/tmp/antidev.apk"

# 3. Launch & verify zero crashes
rish -c "logcat -c && monkey -p ai.antidev -c android.intent.category.LAUNCHER 1"
sleep 8
rish -c "pidof ai.antidev && (logcat -d -t 150 AndroidRuntime:E *:F | grep -i -C 2 antidev || echo ZERO_CRASHES)"

# 4. Verify Rust Teams CLI inside ai.antidev
rish -c 'run-as ai.antidev sh -c "HOME=/data/user/0/ai.antidev/files/home /data/user/0/ai.antidev/files/home/.local/bin/jarvis-core teams status"'
```

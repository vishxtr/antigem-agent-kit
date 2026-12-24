# Session Handoff — AGY → OpenCode (2026-12-23 17:17 IST)

## Goal
Build and install **exact AntiGem `v2.0.9` UI/UX** (`versionCode=169`, matching `ai.antigem`) as **`ai.antidev`** (NEVER touch `ai.antigem`), with all Jarvis upgrades.

## Active CI Build (16 GB RAM GitHub Actions)
- Private repo: `https://github.com/vishxtr/antigem-v209-dev` (branch `main`, commit `c43fa21`)
- Workflow run: `https://github.com/vishxtr/antigem-v209-dev/actions/runs/51323026289` (status at handoff: `{"status":"in_progress","conclusion":""}`)
- Duplicate push run also exists on repo (`gh run list -R vishxtr/antigem-v209-dev --limit 3`)

## Exact Next Commands for OpenCode
1. Check/wait for CI:
   `gh run watch 51323026289 -R vishxtr/antigem-v209-dev --exit-status`
2. Download APK artifact:
   `gh run download 51323026289 -R vishxtr/antigem-v209-dev -n antiGem-debug-apk -D ~/projects/antigem-v209/ci-apk`
3. Install into **`ai.antidev`** (NEVER touch `ai.antigem`! If signature mismatch with old InstaBox v24, run `rish -c "pm uninstall ai.antidev"` first):
   `APK=$(ls ~/projects/antigem-v209/ci-apk/*.apk | head -n1); SIZE=$(wc -c < "$APK"); cat "$APK" | rish -c "pm install -r -t --user 0 -S $SIZE"`
4. Verify version + launch + crash check:
   `rish -c "dumpsys package ai.antidev | grep -E 'versionCode|versionName' | head -3"`
   `rish -c "logcat -c && monkey -p ai.antidev -c android.intent.category.LAUNCHER 1" && sleep 4 && rish -c "pidof ai.antidev"`
   `rish -c "logcat -d -t 120 AndroidRuntime:E *:F | grep -i -C 2 antidev || echo ZERO_CRASHES"`

## What Is Already Live & Verified on This Phone
- **`jarvis-core 0.22.0`** (`127.0.0.1:8795`): `device.rs` (risk-tiered autonomy + Shizuku `rish` allowlist + voice macros), `sessions.rs` (universal cross-agent delta handoff), auth-before-JSON, `/status`, **0 dynamic production `.unwrap()` calls**.
- **`jarvis-tts`** (`127.0.0.1:8791/v1`): `piper+edge-tts` (warm offline English `en_GB-alan-medium` via `fastproot --engine proot`, neural Hindi `hi-IN-MadhurNeural`, live `0.5–2.0x` speed slider via `ffmpeg atempo`, startup prewarm cache).
- **`fastproot`** on `PATH` (`~/.local/bin/fastproot`): `filee 2.7.0` & `RustXNG 0.70.1` MCP migrated to `chroot-ng`.
- **10/10 ports UP**: `8788, 8789, 8790, 8791, 8792, 8793, 8794, 8795, 9121, 58628`. `STATUS.md`: `7/7 OK`.
- **v2.0.9 Kotlin changes committed in `c43fa21`**:
  - `JarvisController.kt`: continuous-talk mic reopen while BG tasks run + retry
  - `AndroidSpeechTranscriber.kt`: `sessionGen` runnable guard, `removeCallbacksAndMessages(null)`, callback cleanup, retry cap `5`
  - `JarvisVoice.kt`: speed clamp `0.5..2.0`
  - `JarvisCoreClient.kt`: all 10/10 `jarvis-core 0.22.0` routes verified
  - `JarvisCockpitSheet.kt`: 24 `Box` sparklines → 1 `Canvas` + `remember`
  - `JarvisPanel.kt`: `remember` gradients + conditional auto-scroll (`derivedStateOf`)

## RESULT (2026-12-23, resumed by OpenCode)
**DONE.** `ai.antidev` runs v2.0.9 (versionCode 169) with the Jarvis upgrades; `ai.antigem` untouched.
- CI run `51323026289` (dispatch) FAILED: cancelled at `:app:processDebugResources` after "AAPT2 daemon unexpectedly exit" - runner-side, not a code error. The sibling push run `51322981815` on the same commit `c43fa21` SUCCEEDED; its `antiGem-debug-apk` artifact (78.6 MB, md5 `ab0c9390aa19bcf228e59e7330752baa`) is in `ci-apk/antiGem-debug.apk`.
- Old `ai.antidev` was `3.0.0-beta.1` (code 172) with a different signing cert → `pm uninstall --user 0 ai.antidev`, then fresh install. APK must be staged in `/data/local/tmp` (SELinux blocks `pm` from reading `/sdcard`): `cat APK | rish -c "cat > /data/local/tmp/x.apk"` then `rish -c "pm install -r -t --user 0 /data/local/tmp/x.apk"`.
- Verified: launch OK (HOT 161 ms), onboarding completed (Linux env 381.5 MB installed), Jarvis voice listened/transcribed and held a round-trip ("hey Jarvis how are you" → "hi"), Jarvis panel + quick settings + settings pages render, `jarvis-core 0.22.0` `/health` OK (`/status` correctly requires auth), **zero crashes / ANRs** in logcat.
- Cockpit initially showed "jarvis-core token missing": the daemon+token were fine (host `~/.local/share/jarvis-core/token`, `curl /v1/status` with Bearer = ok), but `JarvisCoreClient.token()` reads the token from the *app's own* `filesDir/home/...` (empty in ai.antidev) or its own prefs. Fixed by pairing: typed the host token into the Cockpit paste field + Save (token never printed). Cockpit then verified: Resources tab (Tier: YELLOW, Swap/zRAM, Temp), Tasks/Nod/Cfg/Learn tabs all render with authenticated data (FTS5 lessons + audit trail), HUD strip live (YELLOW 4.5G S30% 32°C P34/32), still zero crashes. Screenshot: `antidev-cockpit-paired.png`.
  Known gap for future builds: cross-app pairing is paste-only - `token()` has no shared-location fallback, so every fresh ai.antidev install needs the one-time paste.
- Cleanup: staged APKs removed from `/sdcard/Download` and `/data/local/tmp`; CI artifact kept in `ci-apk/`.

## Stage 2 (2026-12-23 evening): test → gaps → fix → ship
**TESTED** (on previous build, in ai.antidev): 20/20 jarvis-core GET routes 200 with Bearer (401 unauthenticated, correct); Cockpit all 5 tabs load live data (Res tier/RAM, Tasks actions, Nod status, Cfg sync, Learn FTS5); HUD strip updates live; voice orb open/Cancel cycles 2/2 clean; Jarvis chat send transitions Working→Ready; jarvis-tts `/health` + `POST /v1/audio/speech` synth OK (speed clamp 0.5–2.0 verified in `JarvisVoice.kt`); zero crashes/ANRs throughout. "My app tools aren't connected" was model reply text, not an app bug.
**GAPS → FIXED** (commit `3b3f52e` on `ci-snapshot`→`mydev/main`, CI run `51343754260` SUCCESS, artifact md5 `8688d53c45ee392185c51b18a0aab7e1`, installed as ai.antidev by uninstall+fresh install, `ai.antigem` untouched, READ_EXTERNAL_STORAGE re-granted):
- G1 pairing: `JarvisCoreClient.token()` fell back only to own prefs/home (empty in a fresh clone). Now also tries shared `/sdcard/Download/jarvis-core/token` (+ `/storage/emulated/0/...` + sibling-app homes); shared copy provisioned from host token (67 B). Error text now accurate (mentions shared path; paste field still shown).
- G2 panel follow-scroll: was one-shot `derivedStateOf(canScrollForward)` with no initial scroll (new replies landed below fold). Now `snapshotFlow` at-bottom tracking + open scrolled to end + jump-to-bottom when newest line is the user's own.
**G1 VERIFIED in the real app (2026-12-23 19:37, user screenshot):** fresh install, wiped prefs, READ_EXTERNAL_STORAGE granted, shared token at `/sdcard/Download/jarvis-core/token` → Cockpit Res tab loads live data (Tier YELLOW, RAM 5.5G, Swap 34%, Procs 34, Sleep Bot Screen/Kill Switch), HUD strip live, NO paste field, NO token error. The real app process CAN read the shared file; `run-as` denial was a run-as/FUSE artifact. Zero crashes in logcat.
**Still not directly observed:** G2 auto-scroll new behavior (panel follow) — low risk, same build; paste-pairing fallback remains if shared read ever fails.
- Onboarding on the fresh build completed to home (agents: Antigravity Ready, OpenCode Ready, 10/10 models). A device-code OpenCode sign-in sheet appeared during onboarding; it was cancelled (no code entered anywhere).

## Stage 3 (2026-12-23 night): local TTS + Hermes/MCP-audit wiring, watchdog setup
**Shipped** commit `12cf703` (CI run `51352763449` SUCCESS, artifact md5 `065f3e6703efedf243da427585e7eabc`), installed as ai.antidev (by uninstall; ai.antigem untouched), READ_EXTERNAL_STORAGE re-granted:
- **Local TTS engine (#1):** new `local` engine in `JarvisVoice` (POST `{base}/audio/speech`, base default `http://127.0.0.1:8791/v1`, voice default `en-GB-ThomasNeural`, mp3, speed clamp 0.5–2.0, no key, device-TTS fallback preserved), settings chip "Jarvis TTS (local)" (key field hidden for local, base label switches), `JarvisMcp` `jarvis_voice_engine` choice extended. **VERIFIED:** engine selected (base label/key-field state), panel "Reply with exactly: hello" → reply bubble `hello`, jarvis-tts `cache_entries` 11→12 (daemon synthesized it; no error fallback in logcat).
- **Hermes in Nod (#5a):** Nod tab loads `/v1/hermes/status`, shows `Hermes: OK · jarvis-core · dashboard :9119 off · watchdog off` (core-side hermes supervisor state; distinct from the Python watchdog loop below). **VERIFIED visually.**
- **MCP audit in Cfg (#5b):** Cfg tab loads `/v1/mcps`, shows `MCP audit: 10 procs · 540 MB RSS · 2 MB dup · <top recommendation>`. **VERIFIED visually.**
- **Panel auto-scroll (G2):** reply bubble was composed in tree on first poll with no manual swipe. **VERIFIED (observed).**
- Voice orb overlay cycles: opens/dismisses cleanly 2/2 (Cancel tap raced stale ids; auto-send-on-pause closed it). Zero crashes (logcat `AndroidRuntime:E`), PID stable.
**Watchdog setup (user request):** `~/projects/jarvis-autonomy/watchdog.py --loop 120` had died ~13:58 with nothing reviving it. Restarted via `watchdog_loop.sh` (pid 27510, checks tts/hermes/build/narrator/render/resources/thermal every 2 min, self-heals — restarted narrator on first check). Registered termux-job-scheduler job **8792 persisted, 15 min** → `watchdog.sh` (idempotent loop starter); existing supervisor job 8790 untouched. Ports 8791/8792/8795/9121 UP (58628 still down; no references found in repo docs — likely ephemeral).
**Bug found+fixed:** jarvis-tts daemon was running pre-fix code whose prewarm crashed (`NameError: DEFAULT_RATE`, server.py old line 529). File on disk was already fixed (`rate = format_rate(None)`); restarted daemon via kill + `start.sh` (same path watchdog uses). Post-restart: `/health` ok, `piper_warm=True`, synth 200, log unchanged (466 lines — old traceback is residue, not recurring).

## Stage 4 (2026-12-23 night): stable signing + thorough non-Jarvis checks
**Stable CI signing:** committed PKCS12 debug keystore `ci/debug.keystore` (alias `androiddebugkey`, standard password; generated with Python cryptography, verified round-trip) + `.gitignore` exception `!ci/debug.keystore`; `app/build.gradle.kts` debug signing config uses it when present (`storeType=PKCS12`). Commit `19f6d7f` (stacks Sess casing fix `762e6bd`, whose run was cancelled to avoid a wasted wipe). CI `51439838778` SUCCESS; installed (last cert change), cert digest now **`d411f38b`** — future CI builds install in-place with `pm install -r`, preserving clone data. On-device md5 of APK matched download.
**Sess casing re-verified:** both sessions show "Active on opencode", no Switch buttons (switch tap itself was verified live in Stage 3 — core `updated_at` mutated).
**Thorough checks on the fresh clone (all this session, evidence-based):**
- **Main chat (OpenCode):** sent "Reply with exactly: ok" → reply `ok` (opencode/big-pickle, 7.5s, token pill) — screenshot-verified. Chat bubbles are not exposed as a11y TextViews (automation limitation, not an app bug).
- **Terminal:** page-overview → Terminal; `echo OK-TERMINAL` executed and printed; extra-keys row present.
- **Browser:** built-in browser loads example.com over HTTPS, renders fully.
- **Teams:** Settings search "Teams" (14 results) → Teams page renders (notifications, quiet hours, morning summary, daily budget "0 member turns"). Group creation itself not exercised (bounded check).
- **Permissions audit (dumpsys, user 0):** POST_NOTIFICATIONS ✓, RECORD_AUDIO ✓, READ_EXTERNAL_STORAGE ✓ (manual `pm grant` — onboarding Continue without Files→Allow leaves it off; onboarding Allow flow exists but was skipped in drives), CAMERA ✗ and MANAGE_EXTERNAL_STORAGE ✗ (special/in-context by design).
- **Env:** Linux env installed during onboarding (terminal + OpenCode CLI work in clone).
- Zero crashes across all checks (logcat `AndroidRuntime:E`), PID stable; `ai.antigem` untouched (169/2.0.9); watchdog loop alive and logging.
**Known remaining (documented, not fixed this round):** FastPRoot/filee clone provisioning (2.7 GB rootfs + glibc binary needs full rootfs — heavy/risky, deferred); Antigravity agent in clone not signed in (needs user's Google sign-in; status shows Ready but hub needs env+account); port 58628 down/unidentified in docs; `dev` branch lacks recent fixes (only `main`/`ci-snapshot` current).

## Stage 5 (2026-12-24): remaining items closed
- **`dev` synced:** remote `dev` created at `19f6d7f` via fallback push `mydev/main:refs/heads/dev` (direct dev push rejected: repo is shallow, object `0327e950…` beyond boundary missing; cherry-picked local dev tree was already identical to main — verified `diffFiles=0`). Local `dev` reset to `mydev/dev`. Repo remains shallow (`fetch --unshallow` rc=0 but still shallow — shared-worktree `.git`); non-blocking, normal main/dev pushes work.
- **Port 58628 identified:** `cyberneurova-proxy` (Python BaseHTTP), `HTTP 200 {"ok":true}` — healthy, no action needed.
- **TTS post-restart crash fixed:** `TypeError: Router.__init__() got an unexpected keyword argument 'on_startup'` (fastapi 0.103.2 vs starlette 1.11.2). Fixed by `pip install --upgrade fastapi` → 0.168.4; daemon restarted, health ok + synth 200 verified. Watchdog loop also restarted after server restart (pid 26085, fresh logs); persisted job 8792 revives it.
- **Antigravity in clone: WORKING in-app (corrected).** UI test: selected Antigravity chip, sent message → reply `ok` via Gemini Helium (High), 3.3s (screenshot-verified). The `agy --no-server --print` "authentication required" result applies only to direct CLI runs; the in-app hub session is authenticated. No user sign-in action needed.
- **FastPRoot/filee clone provisioning DONE (proot-distro path):** `pkg install proot-distro` (5.12.0; required proxy exports `http://127.0.0.1:8790` in clone env) + `proot-distro install ubuntu` in clone prefix. Staged host `filee-lib` (298 MB, 468 entries) + `rustxng` (38 MB) via tar pipes (chunked ≤32 MB with `--mode=a+rX` after a permission-poisoned partial dir; shell pipes work, Python subprocess plumbing did not). Copied `libicu74` + fonts/fontconfig from host rootfs; `chmod 755` on rhwp engine binary. Verified in clone: `filee 2.7.0` runs via `~/.local/bin/filee` wrapper (proot login; container-relative paths only — absolute Android paths don't resolve inside proot), md→html and txt→pdf conversions succeed (test.pdf 8.1 KB in rootfs /tmp); `rustxng 0.70.1` runs. Stage payloads cleaned (clone stage-tmp + `/sdcard/Download/fastproot-stage` removed; setup scripts kept on sdcard).
- Final state: antidev running (pid 2327 at last check), zero crashes, `ai.antigem` untouched, watchdog alive, TTS healthy.

## Stage 5 (2026-12-24): remaining items resolved
- **`dev` synced:** remote `dev` created at main `19f6d7f` via fallback push (`mydev/main:refs/heads/dev`) after the dev-lineage push failed on missing object `0327e950…` (repo is **shallow** — `fetch --unshallow` rc=0 but still shallow, worktree-shared `.git`; non-blocking, main/dev pushes work from existing objects). Local `dev` reset to `mydev/dev`; trees identical (`diffFiles=0`).
- **Port 58628 identified:** `cyberneurova-proxy` (Python BaseHTTP), HTTP 200 `{"ok":true,"service":"cyberneurova-proxy"}` — healthy, no action.
- **TTS crash fixed:** host env FastAPI upgraded 0.103.2 → 0.168.4 (Starlette 1.11.2 had removed the `on_startup` kwarg FastAPI 0.103 passes to Router). jarvis-tts restarted: `/health` ok, `piper_warm=true`, synth 200 audio/mpeg verified. (Side finding: on-demand synth was always fine; only the new-code daemon startup crashed.)
- **Watchdog revived after server restart:** loop pid 26085 alive, fresh log lines; revival jobs 8790/8792 persisted (15 min) intact.
- **Antigravity in clone: WORKING in-app (corrected).** UI test: selected Antigravity chip, sent "Reply with exactly: ok" → reply `ok` via Gemini Helium (High), 3.3s, 11.7k tokens (screenshot-verified). The earlier CLI verdict (`agy --no-server --print` → "authentication required", even with `GODEBUG=netdns=go` + hosts entry) applies only to direct CLI runs in run-as env — the in-app hub session is authenticated and functional. No user sign-in action needed.
- **Clone tooling DONE via proot-distro path** (not a fastproot-binary clone): `pkg install proot-distro` 5.12.0 in clone env (requires `http_proxy/https_proxy=http://127.0.0.1:8790` exported — mirrors unreachable without it; first attempt without proxy failed RC=1), `proot-distro install ubuntu` (DISTRO_RC=0, rootfs at `usr/var/lib/proot-distro/containers/ubuntu/rootfs`), `filee-lib` (298 MB/468 entries) + `rustxng` staged from host rootfs via tar pipes through rish stdin (shell pipelines only — Python subprocess plumbing and direct `/sdcard` reads by app uid both fail; chunked ≤32 MB with `--mode='a+rX'` after clearing a permission-poisoned partial dir; extract via `sh -c` wrapper also fails — direct `run-as tar` works), `libicu74` copied from host rootfs (`.NET` globalization; wrapper `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1` alone was insufficient because `proot-distro login` sanitizes env), DejaVu fonts + `/etc/fonts` copied from host rootfs, `engines/rhwp/rhwp` chmod 755 (mode-stripped by `a+rX`). Wrappers `~/.local/bin/filee|rustxng` exec `proot-distro login ubuntu`. **Verified in clone:** `filee 2.7.0`, md→html conversion (`test.html`), txt→pdf conversion (after fonts+exec fix, 8,125 B), `RustXNG 0.70.1`. Note absolute Android paths don’t resolve inside proot (use container paths like `/tmp/...` or cd-relative inside proot). Stage payloads cleaned (`stage-tmp` in rootfs and `/sdcard/Download/fastproot-stage` removed); setup scripts remain at `/sdcard/Download/antidev-*.sh`.
- **Final state:** antidev pid stable, ZERO_CRASHES (logcat `AndroidRuntime:E`), watchdog ALIVE, TTS ok, `ai.antigem` untouched (169/2.0.9).

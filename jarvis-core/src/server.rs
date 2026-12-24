use crate::nod::{NodDraftStep, NodSchedule, NodStore};
use crate::playbook::{AutoStore, DagNode, Playbook, PlaybookRun};
use crate::proto::{data_dir, ApiReply};
use crate::store::{Lesson, Store};
use crate::{agui, colab, config, device, extras, handoff, hermes, hermes_bridge, macros, mcpmux, nat64, opencode, resmgr, router, sessions, teams_client, triggers, watch};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use tokio::net::TcpListener;

pub const DEFAULT_PORT: u16 = 8795;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub auto: Arc<AutoStore>,
    pub nod: Arc<NodStore>,
    pub sessions: Arc<sessions::SessionStore>,
    pub triggers: Arc<triggers::TriggerStore>,
    pub pools: Arc<router::Pools>,
    pub token: Arc<RwLock<String>>,
    pub killed: Arc<AtomicBool>,
    pub started_at: Instant,
    pub req_count: Arc<AtomicU64>,
    pub reap_count: Arc<AtomicU64>,
}

pub fn generate_token() -> String {
    format!("jc_{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

pub fn write_token_file(tok: &str) -> Result<(), String> {
    let dir = data_dir();
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let p = format!("{}/token", dir);
    let tmp = format!("{}.tmp", p);
    fs::write(&tmp, tok).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    fs::rename(&tmp, &p).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
    Ok(())
}

pub fn load_or_create_token() -> Result<String, String> {
    let dir = data_dir();
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let p = format!("{}/token", dir);
    if let Ok(t) = fs::read_to_string(&p) {
        let t = t.trim().to_string();
        if t.len() >= 24 { return Ok(t); }
    }
    let tok = generate_token();
    write_token_file(&tok)?;
    Ok(tok)
}

/// Constant-time byte comparison to prevent timing leaks on Bearer token auth.
fn ct_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() { return false; }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn check_auth(headers: &HeaderMap, expected: &Arc<RwLock<String>>) -> Result<(), (StatusCode, Json<ApiReply<Value>>)> {
    let got = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .unwrap_or("");
    let exp = expected.read().map(|g| g.clone()).unwrap_or_default();
    if !got.is_empty() && !exp.is_empty() && ct_eq(got, &exp) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, Json(ApiReply::err("unauthorized"))))
    }
}

async fn health(State(st): State<AppState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "jarvis-core",
        "version": env!("CARGO_PKG_VERSION"),
        "killed": st.killed.load(Ordering::Relaxed),
        "ts": Utc::now().to_rfc3339()
    }))
}

async fn status_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let (checks, snap) = watch::run_checks().await;
    watch::write_status_md(&checks);
    Ok(Json(ApiReply::ok(json!({ "checks": checks, "resources": snap, "killed": st.killed.load(Ordering::Relaxed) }))))
}

async fn resources_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<resmgr::ResourceSnapshot>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let snap = tokio::task::spawn_blocking(resmgr::snapshot).await.map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err("snapshot task failed"))))?;
    Ok(Json(ApiReply::ok(snap)))
}

async fn janitor_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Vec<resmgr::JanitorItem>>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(ApiReply::ok(resmgr::janitor_report())))
}

async fn device_status_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(ApiReply::ok(device::device_status(st.killed.load(Ordering::Relaxed)).await)))
}

async fn device_action_ep(
    State(st): State<AppState>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let req: device::DeviceActionReq = serde_json::from_slice(&body)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ApiReply::err(format!("invalid JSON: {}", e)))))?;
    device::execute_device_action(req, &st.store, &st.nod, &st.killed).await
}

async fn device_priv_ep(
    State(st): State<AppState>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let req: device::PrivCmdReq = serde_json::from_slice(&body)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ApiReply::err(format!("invalid JSON: {}", e)))))?;
    device::execute_priv_cmd(req, &st.store, &st.nod, &st.killed).await
}

async fn voice_dispatch_ep(
    State(st): State<AppState>,
    h: HeaderMap,
    Json(req): Json<device::VoiceDispatchReq>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    device::voice_dispatch(req, &st.store, &st.killed).await
}

async fn sessions_list_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match st.sessions.list(50) {
        Ok(list) => Ok(Json(ApiReply::ok(json!({ "sessions": list })))),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err(e)))),
    }
}

async fn session_create_ep(
    State(st): State<AppState>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let req: sessions::CreateSessionReq = serde_json::from_slice(&body)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ApiReply::err(format!("invalid JSON: {}", e)))))?;
    match st.sessions.create(&req) {
        Ok(s) => Ok(Json(ApiReply::ok(serde_json::to_value(s).unwrap_or_else(|_| json!({}))))),
        Err(e) => Err((StatusCode::BAD_REQUEST, Json(ApiReply::err(e)))),
    }
}

async fn session_get_ep(
    State(st): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match st.sessions.get(&id) {
        Ok(v) => Ok(Json(ApiReply::ok(v))),
        Err(e) => Err((StatusCode::NOT_FOUND, Json(ApiReply::err(e)))),
    }
}

async fn session_turn_ep(
    State(st): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let req: sessions::AppendTurnReq = serde_json::from_slice(&body)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ApiReply::err(format!("invalid JSON: {}", e)))))?;
    match st.sessions.append_turn(&id, &req) {
        Ok(t) => Ok(Json(ApiReply::ok(serde_json::to_value(t).unwrap_or_else(|_| json!({}))))),
        Err(e) => Err((StatusCode::BAD_REQUEST, Json(ApiReply::err(e)))),
    }
}

async fn session_switch_ep(
    State(st): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    if st.killed.load(Ordering::Relaxed) {
        return Err((StatusCode::LOCKED, Json(ApiReply::err("kill switch active — resume before switching agents"))));
    }
    let req: sessions::SwitchAgentReq = serde_json::from_slice(&body)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ApiReply::err(format!("invalid JSON: {}", e)))))?;
    match st.sessions.switch_agent(&id, &st.store, &req) {
        Ok(v) => Ok(Json(ApiReply::ok(v))),
        Err(e) => Err((StatusCode::BAD_REQUEST, Json(ApiReply::err(e)))),
    }
}

async fn config_list_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(ApiReply::ok(json!({ "targets": config::targets(), "drift": config::check_drift() }))))
}

async fn config_get_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(match config::get_masked(&id) {
        Ok(v) => ApiReply::ok(v),
        Err(e) => ApiReply::err(e),
    }))
}

#[derive(Deserialize)]
struct PatchReq {
    patch: Value,
    #[serde(default)]
    dry_run: bool,
    #[serde(default = "default_caller")]
    caller: String,
}
fn default_caller() -> String { "api".into() }

async fn config_set_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>, Json(body): Json<PatchReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match config::apply_json_patch(&id, &body.patch, body.dry_run) {
        Ok((bid, changed)) => {
            if !body.dry_run && !changed.is_empty() {
                let _ = st.store.audit(&body.caller, "config_set", &id, &changed.join(", "), &bid, true);
            }
            Ok(Json(ApiReply::ok(json!({ "backup_id": bid, "changed": changed, "dry_run": body.dry_run }))))
        }
        Err(e) => {
            let _ = st.store.audit(&body.caller, "config_set", &id, &e, "", false);
            Ok(Json(ApiReply::err(e)))
        }
    }
}

#[derive(Deserialize)]
struct RollbackReq { backup_id: String }
async fn config_rollback_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>, Json(body): Json<RollbackReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match config::rollback(&id, &body.backup_id) {
        Ok(p) => {
            let _ = st.store.audit("api", "config_rollback", &id, &body.backup_id, &body.backup_id, true);
            Ok(Json(ApiReply::ok(json!({ "restored": p }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn handoff_ep(State(st): State<AppState>, h: HeaderMap, Json(req): Json<handoff::HandoffRequest>) -> Result<Json<ApiReply<handoff::HandoffOutput>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let store = st.store.clone();
    let req_c = req.clone();
    let res = tokio::task::spawn_blocking(move || handoff::build_capsule(&store, &req_c))
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err("handoff task failed"))))?;
    match res {
        Ok(out) => {
            let _ = st.store.audit("api", "session_handoff", &req.target_backend, &format!("from {} ({} masked)", req.parent_backend, out.secrets_masked), &out.handoff_id, true);
            Ok(Json(ApiReply::ok(out)))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn handoffs_list_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Vec<crate::store::HandoffRecord>>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(match st.store.recent_handoffs(20) { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

async fn hermes_status_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(match hermes::status().await { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

#[derive(Deserialize)]
struct RpcReq { method: String, #[serde(default)] params: Value, #[serde(default = "def_ms")] timeout_ms: u64 }
fn def_ms() -> u64 { 25_000 }
async fn hermes_rpc_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<RpcReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let _permit = st.pools.hermes.acquire().await.map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, Json(ApiReply::err("hermes pool closed"))))?;
    Ok(Json(match hermes::rpc(&b.method, b.params, b.timeout_ms).await { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

#[derive(Deserialize)]
struct HermesExecReq { argv: Vec<String>, #[serde(default = "def_exec_s")] timeout_s: u64 }
fn def_exec_s() -> u64 { 60 }
async fn hermes_exec_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<HermesExecReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    if st.killed.load(Ordering::Relaxed) { return Ok(Json(ApiReply::err("kill switch active"))); }
    let _permit = st.pools.hermes.acquire().await.map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, Json(ApiReply::err("hermes pool closed"))))?;
    Ok(Json(match hermes::exec(b.argv, b.timeout_s).await { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

#[derive(Deserialize)]
struct HermesCtrlReq { action: String }
async fn hermes_ctrl_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<HermesCtrlReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(match hermes::control(&b.action).await { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

async fn colab_sessions_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<colab::ColabResult>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(match colab::sessions().await { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

#[derive(Deserialize)]
struct ColabCmdReq { args: Vec<String>, #[serde(default = "def_col_s")] timeout_s: u64 }
fn def_col_s() -> u64 { 120 }
async fn colab_run_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<ColabCmdReq>) -> Result<Json<ApiReply<colab::ColabResult>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    if st.killed.load(Ordering::Relaxed) { return Ok(Json(ApiReply::err("kill switch active"))); }
    let _permit = st.pools.colab.acquire().await.map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, Json(ApiReply::err("colab pool closed"))))?;
    Ok(Json(match colab::run_cmd(&b.args, b.timeout_s).await { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

async fn opencode_get_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(match opencode::get_session(&id).await { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

async fn opencode_msgs_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let lim = q.get("limit").and_then(|s| s.parse().ok()).unwrap_or(20);
    Ok(Json(match opencode::read_messages(&id, lim).await { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

async fn telemetry_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Vec<crate::store::ModelStat>>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(match st.store.telemetry_summary() { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

async fn lessons_get_ep(State(st): State<AppState>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Result<Json<ApiReply<Vec<Lesson>>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let query = q.get("q").map(|s| s.as_str()).unwrap_or("");
    Ok(Json(match st.store.search_lessons(query, 20) { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

async fn lessons_post_ep(State(st): State<AppState>, h: HeaderMap, Json(l): Json<Lesson>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(match st.store.upsert_lesson(&l) { Ok(()) => ApiReply::ok(json!({ "id": l.id })), Err(e) => ApiReply::err(e) }))
}

async fn audit_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Vec<crate::store::AuditEntry>>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(match st.store.recent_audit(50) { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

async fn route_ep(State(st): State<AppState>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    let kind = q.get("kind").map(|s| s.as_str()).unwrap_or("general");
    let snap = resmgr::snapshot();
    let classified = router::classify_kind(kind);
    let dec = router::route_task(kind, &snap);
    let (model, ranked) = router::pick_model_ranked(&st.store, &router::live_fallback_chain());
    let retry_after_ms = ranked.first().map(|p| p.retry_after_ms).unwrap_or(0);
    Ok(Json(ApiReply::ok(json!({
        "decision": dec,
        "classified_kind": classified,
        "recommended_model": model,
        "retry_after_ms": retry_after_ms,
        "scores": ranked,
        "target_health": router::target_health_async().await,
        "pressure": snap.tier,
        "governor": watch::governor_mode()
    }))))
}

async fn macro_ep(State(st): State<AppState>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let txt = q.get("text").map(|s| s.as_str()).unwrap_or("");
    Ok(Json(ApiReply::ok(json!({ "match": macros::match_macro(txt) }))))
}

#[derive(Deserialize)]
struct OcSendReq { session_id: String, text: String, id: Option<String> }
async fn opencode_send_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<OcSendReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    if st.killed.load(Ordering::Relaxed) { return Ok(Json(ApiReply::err("kill switch active — resume first"))); }
    Ok(Json(match opencode::send_prompt(&b.session_id, &b.text, b.id.as_deref()).await { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

async fn kill_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.killed.store(true, Ordering::Relaxed);
    let _ = st.store.audit("api", "kill_switch", "all", "universal stop engaged", "", true);
    Ok(Json(ApiReply::ok(json!({ "killed": true }))))
}

async fn resume_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.killed.store(false, Ordering::Relaxed);
    let _ = st.store.audit("api", "resume", "all", "kill switch cleared", "", true);
    Ok(Json(ApiReply::ok(json!({ "killed": false }))))
}

async fn playbooks_list_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let pbs = st.auto.list_playbooks().unwrap_or_default();
    let runs = st.auto.list_runs(20).unwrap_or_default();
    Ok(Json(ApiReply::ok(json!({ "playbooks": pbs, "runs": runs }))))
}

async fn playbooks_save_ep(State(st): State<AppState>, h: HeaderMap, Json(pb): Json<Playbook>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match st.auto.save_playbook(&pb) {
        Ok(()) => {
            let _ = st.store.audit("api", "playbook_save", &pb.id, &pb.name, "", true);
            Ok(Json(ApiReply::ok(json!({ "id": pb.id }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn playbook_checkpoint_ep(State(st): State<AppState>, h: HeaderMap, Json(run): Json<PlaybookRun>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match st.auto.checkpoint_run(&run) {
        Ok(()) => Ok(Json(ApiReply::ok(json!({ "run_id": run.run_id, "step": run.current_step, "state": run.state })))),
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

#[derive(Deserialize)]
struct DagCreateReq { mission_id: String, nodes: Vec<DagNode> }
async fn dag_create_ep(State(st): State<AppState>, h: HeaderMap, Json(req): Json<DagCreateReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match st.auto.set_dag(&req.mission_id, &req.nodes) {
        Ok(()) => {
            let _ = st.store.audit("api", "dag_create", &req.mission_id, &format!("{} nodes", req.nodes.len()), "", true);
            Ok(Json(ApiReply::ok(json!({ "mission_id": req.mission_id, "count": req.nodes.len() }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn dag_get_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>) -> Result<Json<ApiReply<Vec<DagNode>>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(match st.auto.get_dag(&id) { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

#[derive(Deserialize)]
struct DagStepReq { step_id: String, status: String, #[serde(default)] note: String }
async fn dag_step_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>, Json(req): Json<DagStepReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match st.auto.update_dag_step(&id, &req.step_id, &req.status, &req.note) {
        Ok((ready, all_terminal)) => Ok(Json(ApiReply::ok(json!({ "ready_steps": ready, "all_terminal": all_terminal })))),
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn config_sync_ep(State(st): State<AppState>, h: HeaderMap, Path(group): Path<String>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match config::sync_group(&group) {
        Ok((bid, added)) => {
            let _ = st.store.audit("api", "config_sync", &group, &added.join(", "), &bid, true);
            Ok(Json(ApiReply::ok(json!({ "backup_id": bid, "added": added }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn mcps_audit_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<mcpmux::McpAudit>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    let rep = tokio::task::spawn_blocking(mcpmux::audit_mcps).await.map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err("mcp audit failed"))))?;
    Ok(Json(ApiReply::ok(rep)))
}

#[derive(Deserialize, Default)]
struct ReapReq { #[serde(default = "default_true")] dry_run: bool }
fn default_true() -> bool { true }

async fn mcps_reap_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<ReapReq>) -> Result<Json<ApiReply<mcpmux::ReapReport>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    let dry = b.dry_run;
    let rep = tokio::task::spawn_blocking(move || mcpmux::reap_duplicates(dry)).await.map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err("mcp reap failed"))))?;
    if !b.dry_run && !rep.killed_pids.is_empty() {
        st.reap_count.fetch_add(rep.killed_pids.len() as u64, Ordering::Relaxed);
        let _ = st.store.audit("api", "mcps_reap", "mcp", &format!("killed {:?}", rep.killed_pids), "", true);
    }
    Ok(Json(ApiReply::ok(rep)))
}

fn self_rss_mb() -> f64 {
    let Ok(txt) = fs::read_to_string("/proc/self/status") else { return 0.0 };
    for ln in txt.lines() {
        if ln.starts_with("VmRSS:") {
            let kb = ln.split_whitespace().nth(1).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
            return ((kb / 1024.0) * 100.0).round() / 100.0;
        }
    }
    0.0
}

async fn metrics_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    let (batt_hits, batt_misses) = resmgr::batt_cache_stats();
    let (auto_syncs, auto_sleeps) = watch::auto_stats();
    Ok(Json(ApiReply::ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_s": st.started_at.elapsed().as_secs(),
        "rss_mb": self_rss_mb(),
        "requests": st.req_count.load(Ordering::Relaxed),
        "batt_cache_hits": batt_hits,
        "batt_cache_misses": batt_misses,
        "auto_syncs": auto_syncs,
        "auto_sleeps": auto_sleeps,
        "governor": watch::governor_mode(),
        "reaped_mcps": st.reap_count.load(Ordering::Relaxed),
        "killed": st.killed.load(Ordering::Relaxed)
    }))))
}

async fn dags_list_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Vec<Value>>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match st.auto.list_dags() {
        Ok(list) => Ok(Json(ApiReply::ok(list))),
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn backup_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match st.auto.backup_db() {
        Ok(path) => {
            let sz = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let _ = st.store.audit("api", "backup_db", "sqlite", &path, "", true);
            Ok(Json(ApiReply::ok(json!({ "path": path, "bytes": sz }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

fn all_proxy_status() -> Value {
    let mut base = nat64::proxy_status();
    if let Some(bm) = base.as_object_mut() {
        if let Some(em) = extras::extra_proxy_status().as_object() {
            for (k, v) in em {
                bm.insert(k.clone(), v.clone());
            }
        }
        bm.insert("hermes_bridge".into(), hermes_bridge::bridge_status());
    }
    base
}

async fn proxies_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    Ok(Json(ApiReply::ok(all_proxy_status())))
}

static FREEPI_HTTP: once_cell::sync::Lazy<reqwest::Client> = once_cell::sync::Lazy::new(|| {
    reqwest::Client::builder().timeout(std::time::Duration::from_secs(3)).build().expect("freepi client")
});
static FREEPI_CACHE: once_cell::sync::Lazy<std::sync::Mutex<Option<(Instant, Value)>>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(None));
static FREEPI_REFRESHING: once_cell::sync::Lazy<AtomicBool> =
    once_cell::sync::Lazy::new(|| AtomicBool::new(false));
static WEBHOOK_HTTP: once_cell::sync::Lazy<reqwest::Client> = once_cell::sync::Lazy::new(|| {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(15)).build().expect("webhook client")
});

/// Non-blocking 60s cached FreePi credit reader — refreshes in background so /v1/cockpit stays < 20ms.
async fn freepi_credits_safe() -> Value {
    let (cached, stale) = if let Ok(g) = FREEPI_CACHE.lock() {
        match *g {
            Some((at, ref v)) if at.elapsed().as_secs() < 60 => (Some(v.clone()), false),
            Some((_, ref v)) => (Some(v.clone()), true),
            None => (None, true),
        }
    } else {
        (None, true)
    };
    if stale && !FREEPI_REFRESHING.swap(true, Ordering::AcqRel) {
        tokio::spawn(async move {
            let val = if router::tcp_open_async("127.0.0.1", 8794, 50).await {
                match FREEPI_HTTP.get("http://127.0.0.1:8794/me").send().await {
                    Ok(r) if r.status().is_success() => match r.json::<Value>().await {
                        Ok(v) => {
                            if let Some(rem) = v.get("remaining_credits_today").and_then(|x| x.as_i64()) {
                                router::set_freepi_credits(rem);
                            }
                            json!({
                                "remaining_credits_today": v.get("remaining_credits_today").cloned().unwrap_or(Value::Null),
                                "allowance_credits": v.get("allowance_credits").cloned().unwrap_or(Value::Null),
                                "remaining_usd_today": v.get("remaining_usd_today").cloned().unwrap_or(Value::Null),
                                "cap_usd_today": v.get("cap_usd_today").cloned().unwrap_or(Value::Null),
                                "tier": v.get("tier").cloned().unwrap_or(Value::Null),
                                "refill_at": v.get("refill_at").cloned().unwrap_or(Value::Null)
                            })
                        }
                        Err(_) => Value::Null,
                    },
                    _ => Value::Null,
                }
            } else {
                Value::Null
            };
            if let Ok(mut g) = FREEPI_CACHE.lock() {
                *g = Some((Instant::now(), val));
            }
            FREEPI_REFRESHING.store(false, Ordering::Release);
        });
    }
    cached.unwrap_or(Value::Null)
}

#[derive(Deserialize)]
struct DeleteIdReq { id: String }
async fn lessons_delete_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<DeleteIdReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match st.store.delete_lesson(&b.id) {
        Ok(deleted) => {
            let _ = st.store.audit("api", "lesson_delete", &b.id, "", "", deleted);
            Ok(Json(ApiReply::ok(json!({ "id": b.id, "deleted": deleted }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn dag_delete_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match st.auto.delete_dag(&id) {
        Ok(n) => {
            let _ = st.store.audit("api", "dag_delete", &id, &format!("{} steps", n), "", n > 0);
            Ok(Json(ApiReply::ok(json!({ "mission_id": id, "deleted_steps": n }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

#[derive(Deserialize)]
struct EncBackupReq { passphrase: String }
async fn backup_encrypted_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<EncBackupReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    if b.passphrase.len() < 6 {
        return Ok(Json(ApiReply::err("passphrase must be at least 6 characters")));
    }
    let auto = st.auto.clone();
    let pass = b.passphrase.clone();
    let enc_res = tokio::task::spawn_blocking(move || -> Result<(String, u64), String> {
        let plain = auto.backup_db()?;
        let enc_path = format!("{}.jce", plain);
        let sz = crate::nod::encrypt_file(&plain, &enc_path, &pass).inspect_err(|_| {
            let _ = fs::remove_file(&enc_path);
            let _ = fs::remove_file(&plain);
        })?;
        let _ = fs::remove_file(&plain);
        let _ = fs::set_permissions(&enc_path, fs::Permissions::from_mode(0o600));
        Ok((enc_path, sz))
    })
    .await
    .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err("backup task failed"))))?;
    match enc_res {
        Ok((enc_path, sz)) => {
            let _ = st.store.audit("api", "backup_encrypted", "sqlite", &enc_path, "", true);
            Ok(Json(ApiReply::ok(json!({ "path": enc_path, "bytes": sz, "cipher": "jce1-sha256-ctr-tag" }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn nod_summary_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    Ok(Json(ApiReply::ok(json!({
        "summary": st.nod.summary(),
        "approvals": st.nod.list_approvals(None, 25).unwrap_or_default(),
        "schedules": st.nod.list_schedules().unwrap_or_default(),
        "firewall": st.nod.list_firewall().unwrap_or_default()
    }))))
}

#[derive(Deserialize)]
struct NodApprovalReq { task_id: String, action: String, target: String, #[serde(default)] preview: String }
async fn events_recent_ep(State(st): State<AppState>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let lim = q.get("limit").and_then(|s| s.parse().ok()).unwrap_or(20);
    Ok(Json(ApiReply::ok(json!({ "protocol": "ag-ui-lite", "events": agui::recent(lim) }))))
}

#[derive(Deserialize)]
struct GuardrailReq { kind: String, input: String }
async fn guardrails_check_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<GuardrailReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    let res = agui::check_guardrail(&b.kind, &b.input);
    if res["blocked"].as_bool().unwrap_or(false) {
        agui::emit("GUARDRAIL_BLOCKED", &b.kind, json!({ "risk": res["risk"], "reasons": res["reasons"] }));
    }
    Ok(Json(ApiReply::ok(res)))
}

async fn nod_approval_create_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<NodApprovalReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match st.nod.request_approval(&b.task_id, &b.action, &b.target, &b.preview) {
        Ok(a) => {
            agui::emit("APPROVAL_REQUIRED", "nod", json!({ "id": a.id, "action": a.action, "risk": a.risk, "status": a.status }));
            let _ = st.store.audit("nod", "approval_request", &a.action, &a.risk, &a.id, true);
            Ok(Json(ApiReply::ok(serde_json::to_value(a).unwrap_or(Value::Null))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

#[derive(Deserialize)]
struct NodDecideReq { approve: bool }
async fn nod_approval_decide_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<NodDecideReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match st.nod.decide_approval(&id, b.approve) {
        Ok(ok) => {
            let _ = st.store.audit("nod", if b.approve { "approval_approve" } else { "approval_deny" }, &id, "", "", ok);
            Ok(Json(ApiReply::ok(json!({ "id": id, "updated": ok, "approved": b.approve }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn nod_approval_exec_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    if st.killed.load(Ordering::Relaxed) { return Ok(Json(ApiReply::err("kill switch active"))); }
    st.req_count.fetch_add(1, Ordering::Relaxed);
    let gate = match st.nod.claim_approved_for_exec(&id) {
        Ok(Some(a)) => a,
        Ok(None) => return Ok(Json(ApiReply::err("approval gate not approved or already executed"))),
        Err(e) => return Ok(Json(ApiReply::err(e))),
    };
    let (fw_ok, fw_reason) = if matches!(gate.action.as_str(), "webhook" | "http") {
        st.nod.check_firewall_dns(&gate.target).await
    } else {
        st.nod.check_firewall(&gate.target)
    };
    if !fw_ok {
        let _ = st.store.audit("nod", "exec_blocked_fw", &gate.target, &fw_reason, &id, false);
        return Ok(Json(ApiReply::err(format!("blocked by firewall: {}", fw_reason))));
    }
    let result: Value = match gate.action.as_str() {
        "read_status" | "status" => json!({ "resources": resmgr::snapshot(), "proxies": nat64::proxy_status() }),
        "backup" | "backup_db" => match st.auto.backup_db() {
            Ok(p) => json!({ "ok": true, "path": p }),
            Err(e) => json!({ "ok": false, "error": e }),
        },
        "reap_mcps" => json!(mcpmux::reap_duplicates(false)),
        "hermes" | "hermes_rpc" => match hermes::rpc(&gate.target, json!({}), 20_000).await {
            Ok(v) => json!({ "ok": true, "reply": v }),
            Err(e) => json!({ "ok": false, "error": e }),
        },
        "colab" | "colab_sessions" => match colab::sessions().await {
            Ok(v) => json!({ "ok": true, "result": v }),
            Err(e) => json!({ "ok": false, "error": e }),
        },
        "webhook" | "http" => {
            if !gate.target.starts_with("https://") {
                json!({ "ok": false, "error": "only https:// allowed for webhook execution" })
            } else {
                match WEBHOOK_HTTP.post(&gate.target).json(&json!({ "id": gate.id, "task_id": gate.task_id, "preview": gate.preview_redacted })).send().await {
                    Ok(r) => json!({ "ok": r.status().is_success(), "status": r.status().as_u16() }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            }
        }
        other => json!({ "ok": true, "note": format!("gate '{}' marked executed (manual/external action)", other) }),
    };
    let _ = st.store.audit("nod", "exec_approved", &gate.action, &gate.target, &id, true);
    Ok(Json(ApiReply::ok(json!({ "id": id, "action": gate.action, "target": gate.target, "result": result }))))
}

async fn nod_draft_ep(State(st): State<AppState>, h: HeaderMap, Json(steps): Json<Vec<NodDraftStep>>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    Ok(Json(ApiReply::ok(st.nod.validate_draft(&steps))))
}

async fn nod_schedule_save_ep(State(st): State<AppState>, h: HeaderMap, Json(s): Json<NodSchedule>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match st.nod.upsert_schedule(&s) {
        Ok(()) => Ok(Json(ApiReply::ok(json!({ "id": s.id })))),
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn nod_schedule_del_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match st.nod.delete_schedule(&id) {
        Ok(ok) => Ok(Json(ApiReply::ok(json!({ "id": id, "deleted": ok })))),
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

#[derive(Deserialize)]
struct NodFwReq { host: String, mode: String, #[serde(default)] note: String }
async fn nod_firewall_set_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<NodFwReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match st.nod.set_firewall_rule(&b.host, &b.mode, &b.note) {
        Ok(()) => Ok(Json(ApiReply::ok(json!({ "host": b.host, "mode": b.mode })))),
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

#[derive(Deserialize)]
struct SplitRunReq { prompt: String, #[serde(default)] session_id: String }
async fn split_run_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<SplitRunReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    if st.killed.load(Ordering::Relaxed) { return Ok(Json(ApiReply::err("kill switch active"))); }
    st.req_count.fetch_add(1, Ordering::Relaxed);
    let prompt_h = b.prompt.clone();
    let prompt_o = b.prompt.clone();
    let sid = b.session_id.clone();

    let h_fut = async move {
        if !router::tcp_open("127.0.0.1", 9121, 150) {
            return json!({ "ok": false, "error": "hermes offline (:9121 closed)" });
        }
        match hermes::rpc("chat.send", json!({ "text": prompt_h }), 30_000).await {
            Ok(v) => json!({ "ok": true, "reply": v }),
            Err(e) => json!({ "ok": false, "error": e }),
        }
    };
    let o_fut = async move {
        if opencode::live_port().is_none() {
            return json!({ "ok": false, "error": "opencode serve offline" });
        }
        if sid.is_empty() {
            return json!({ "ok": false, "error": "pass session_id to dispatch to opencode" });
        }
        match opencode::send_prompt(&sid, &prompt_o, None).await {
            Ok(v) => json!({ "ok": true, "reply": v }),
            Err(e) => json!({ "ok": false, "error": e }),
        }
    };
    let (hr, oc) = tokio::join!(h_fut, o_fut);
    let _ = st.store.audit("api", "split_run", "hermes+opencode", &format!("h={} o={}", hr["ok"], oc["ok"]), "", true);
    Ok(Json(ApiReply::ok(json!({ "hermes": hr, "opencode": oc }))))
}

async fn sessions_timeline_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    let handoffs = st.store.recent_handoffs(15).unwrap_or_default();
    let dags = st.auto.list_dags().unwrap_or_default();
    let audit = st.store.recent_audit(15).unwrap_or_default();
    Ok(Json(ApiReply::ok(json!({ "handoffs": handoffs, "dags": dags, "audit": audit }))))
}

#[derive(Deserialize)]
struct EnsureSvcReq { service: String }
async fn services_ensure_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<EnsureSvcReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match b.service.as_str() {
        "freepi" | "freepi_cli" => {
            if router::tcp_open("127.0.0.1", 8794, 150) {
                return Ok(Json(ApiReply::ok(json!({ "service": "freepi_cli", "running": true, "started": false }))));
            }
            let dir = format!("{}/.config/opencode", crate::proto::home_dir());
            let script = format!("{}/freepi-cli-forwarder.py", dir);
            if !std::path::Path::new(&script).is_file() {
                return Ok(Json(ApiReply::err("freepi-cli-forwarder.py missing")));
            }
            let res = std::process::Command::new("python3")
                .arg(&script)
                .current_dir(&dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            match res {
                Ok(mut child) => {
                    let pid = child.id();
                    std::thread::spawn(move || { let _ = child.wait(); });
                    Ok(Json(ApiReply::ok(json!({ "service": "freepi_cli", "started": true, "pid": pid }))))
                }
                Err(e) => Ok(Json(ApiReply::err(e.to_string()))),
            }
        }
        other => Ok(Json(ApiReply::err(format!("unsupported service: {}", other)))),
    }
}

async fn config_diff_ep(State(st): State<AppState>, h: HeaderMap, Path(group): Path<String>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    Ok(Json(match config::diff_group(&group) { Ok(v) => ApiReply::ok(v), Err(e) => ApiReply::err(e) }))
}

async fn cockpit_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    let (batt_hits, batt_misses) = resmgr::batt_cache_stats();
    let (auto_syncs, auto_sleeps) = watch::auto_stats();
    let (freepi_credits, snap_res, mcps_res, th_res) = tokio::join!(
        freepi_credits_safe(),
        tokio::task::spawn_blocking(resmgr::snapshot),
        tokio::task::spawn_blocking(mcpmux::audit_mcps),
        router::target_health_async(),
    );
    let snap = snap_res.map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err("snapshot task failed"))))?;
    let mcps = mcps_res.map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err("mcps task failed"))))?;
    Ok(Json(ApiReply::ok(json!({
        "resources": snap,
        "history": resmgr::history(),
        "janitor": resmgr::janitor_report(),
        "mcps": mcps,
        "proxies": all_proxy_status(),
        "freepi_credits": freepi_credits,
        "target_health": th_res,
        "metrics": {
            "version": env!("CARGO_PKG_VERSION"),
            "uptime_s": st.started_at.elapsed().as_secs(),
            "rss_mb": self_rss_mb(),
            "requests": st.req_count.load(Ordering::Relaxed),
            "batt_cache_hits": batt_hits,
            "batt_cache_misses": batt_misses,
            "auto_syncs": auto_syncs,
            "auto_sleeps": auto_sleeps,
            "governor": watch::governor_mode(),
            "reaped_mcps": st.reap_count.load(Ordering::Relaxed),
            "killed": st.killed.load(Ordering::Relaxed)
        }
    }))))
}

async fn backups_list_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Vec<Value>>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(ApiReply::ok(st.auto.list_backups())))
}

#[derive(Deserialize)]
struct ClaimReq { step_id: String, owner: String }
async fn dag_claim_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<ClaimReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    match st.auto.claim_dag_step(&id, &b.step_id, &b.owner) {
        Ok(claimed) => {
            if claimed {
                let _ = st.store.audit(&b.owner, "dag_claim", &format!("{}:{}", id, b.step_id), "claimed", "", true);
            }
            Ok(Json(ApiReply::ok(json!({ "mission_id": id, "step_id": b.step_id, "claimed": claimed }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

async fn dag_retry_ep(State(st): State<AppState>, h: HeaderMap, Path(id): Path<String>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match st.auto.retry_failed_dag(&id) {
        Ok(n) => {
            let _ = st.store.audit("api", "dag_retry", &id, &format!("reset {} nodes", n), "", true);
            Ok(Json(ApiReply::ok(json!({ "mission_id": id, "reset_count": n }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

fn read_flags() -> Value {
    let dir = data_dir();
    json!({
        "auto_sync": !std::path::Path::new(&format!("{}/no-auto-sync", dir)).exists(),
        "auto_sleep": !std::path::Path::new(&format!("{}/no-auto-sleep", dir)).exists(),
        "auto_reap": std::path::Path::new(&format!("{}/auto-reap", dir)).exists(),
    })
}

async fn flags_get_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    Ok(Json(ApiReply::ok(read_flags())))
}

#[derive(Deserialize)]
struct FlagReq { key: String, enabled: bool }
async fn flags_set_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<FlagReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let dir = data_dir();
    let _ = fs::create_dir_all(&dir);
    let (fname, invert) = match b.key.as_str() {
        "auto_sync" => ("no-auto-sync", true),
        "auto_sleep" => ("no-auto-sleep", true),
        "auto_reap" => ("auto-reap", false),
        _ => return Ok(Json(ApiReply::err("unknown flag (use auto_sync, auto_sleep, auto_reap)"))),
    };
    let p = format!("{}/{}", dir, fname);
    let create = if invert { !b.enabled } else { b.enabled };
    if create {
        let _ = fs::write(&p, b"");
    } else {
        let _ = fs::remove_file(&p);
    }
    let _ = st.store.audit("api", "flag_set", &b.key, &format!("enabled={}", b.enabled), "", true);
    Ok(Json(ApiReply::ok(read_flags())))
}

async fn token_rotate_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    let new_tok = generate_token();
    if let Err(e) = write_token_file(&new_tok) {
        return Ok(Json(ApiReply::err(e)));
    }
    if let Ok(mut w) = st.token.write() {
        *w = new_tok.clone();
    }
    let _ = st.store.audit("api", "token_rotate", "jarvis-core", "rotated Bearer token (0600)", "", true);
    Ok(Json(ApiReply::ok(json!({ "rotated": true, "token_path": format!("{}/token", data_dir()) }))))
}

async fn brief_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    st.req_count.fetch_add(1, Ordering::Relaxed);
    let snap = resmgr::snapshot();
    let dags = st.auto.list_dags().unwrap_or_default();
    let active = dags.iter().filter(|d| d["done"].as_i64().unwrap_or(0) < d["total"].as_i64().unwrap_or(0)).count();
    let line = format!(
        "Tier {} ({}), RAM {:.1} GB free, swap {:.0}%, {}°C, {}% battery{}, {} procs, {} active missions, governor {}.",
        snap.tier.as_str(),
        if st.killed.load(Ordering::Relaxed) { "KILLED" } else { "active" },
        snap.mem_available_mb as f64 / 1024.0,
        snap.swap_used_pct,
        snap.battery_temp_c.round() as i64,
        snap.battery_pct,
        if snap.charging { " charging" } else { "" },
        snap.visible_procs,
        active,
        watch::governor_mode()
    );
    Ok(Json(ApiReply::ok(json!({ "brief": line, "active_missions": active, "governor": watch::governor_mode() }))))
}

async fn hermes_display_sleep_ep(State(st): State<AppState>, h: HeaderMap) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match hermes::rpc("display.stop", json!({}), 20_000).await {
        Ok(v) => {
            let _ = st.store.audit("api", "bot_screen_sleep", "hermes", "display.stop", "", true);
            Ok(Json(ApiReply::ok(v)))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

#[derive(Deserialize)]
struct CooldownReq { provider: String, model: String, until_epoch_ms: i64, #[serde(default)] reason: String }
async fn cooldown_set_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<CooldownReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match st.store.set_cooldown(&b.provider, &b.model, b.until_epoch_ms, &b.reason) {
        Ok(()) => Ok(Json(ApiReply::ok(json!({ "provider": b.provider, "model": b.model, "until_epoch_ms": b.until_epoch_ms })))),
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

#[derive(Deserialize)]
struct TelemetryReq { backend: String, model: String, task_type: String, ok: bool, #[serde(default)] interrupt: bool, #[serde(default)] is_429: bool, #[serde(default)] latency_ms: i64 }
async fn telemetry_post_ep(State(st): State<AppState>, h: HeaderMap, Json(b): Json<TelemetryReq>) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&h, &st.token)?;
    match st.store.record_telemetry(&b.backend, &b.model, &b.task_type, b.ok, b.interrupt, b.is_429, b.latency_ms) {
        Ok(()) => {
            let mut cooldown_ms = 0i64;
            if b.is_429 {
                cooldown_ms = router::record_429_cooldown(&st.store, &b.backend, &b.model).unwrap_or(0);
            } else if b.ok {
                let _ = st.store.clear_cooldown(&b.backend, &b.model);
            }
            Ok(Json(ApiReply::ok(json!({ "recorded": true, "cooldown_ms": cooldown_ms }))))
        }
        Err(e) => Ok(Json(ApiReply::err(e))),
    }
}

pub async fn serve(port: u16) -> Result<(), String> {
    let shared_db = crate::store::open_default_shared_db()?;
    let store = Arc::new(Store::from_shared(shared_db.clone())?);
    let auto = Arc::new(AutoStore::from_shared(shared_db.clone())?);
    let nod = Arc::new(NodStore::from_shared(shared_db.clone())?);
    let sess = Arc::new(sessions::SessionStore::from_shared(shared_db.clone())?);
    let trig = Arc::new(triggers::TriggerStore::from_shared(shared_db)?);
    let token = load_or_create_token()?;
    let st = AppState {
        store,
        auto,
        nod,
        sessions: sess,
        triggers: trig,
        pools: Arc::new(router::Pools::default()),
        token: Arc::new(RwLock::new(token)),
        killed: Arc::new(AtomicBool::new(false)),
        started_at: Instant::now(),
        req_count: Arc::new(AtomicU64::new(0)),
        reap_count: Arc::new(AtomicU64::new(0)),
    };

    // Warm janitor cache in background immediately so /v1/cockpit is ~12 ms from the first call.
    resmgr::refresh_janitor_bg();

    // Start built-in Rust NAT64 proxies (:8788/:8789/:8790), extras (:8792/:8794), and Hermes Bridge (:9121).
    nat64::spawn_embedded_proxies();
    extras::spawn_embedded_extras();
    hermes_bridge::spawn_embedded_bridge();

    // Fast Rust trigger engine tick loop (interval/daily/resource_alert/file_mtime -> Teams bridge)
    let trig_killed = st.killed.clone();
    let trig_store = st.triggers.clone();
    tokio::spawn(async move {
        loop {
            if !trig_killed.load(Ordering::Relaxed) {
                let _ = trig_store.tick_due(&trig_killed).await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });

    // Background watchdog loop inside the same tiny Rust binary (replaces watchdog.py!)
    let watch_killed = st.killed.clone();
    let watch_store = st.store.clone();
    let watch_auto = st.auto.clone();
    let watch_nod = st.nod.clone();
    tokio::spawn(async move {
        let mut tick = 0u64;
        loop {
            if !watch_killed.load(Ordering::Relaxed) {
                resmgr::refresh_janitor_bg();
                let (checks, snap) = watch::run_checks().await;
                watch::maybe_auto_sleep_bot_screen(&snap).await;
                let _ = watch_nod.tick_due_schedules(watch::governor_mode() == "THROTTLED");
                watch::write_status_md(&checks);
                if tick % 30 == 0 {
                    let _ = watch_store.prune_old(500, 100);
                    let wa = watch_auto.clone();
                    let ws = watch_store.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Ok(Some(p)) = wa.backup_if_stale(86_400) {
                            let _ = ws.audit("watchdog", "daily_backup", "sqlite", &p, "", true);
                        }
                    }).await;
                }
                tick = tick.wrapping_add(1);
            }
            tokio::time::sleep(std::time::Duration::from_secs(120)).await;
        }
    });

    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/health", get(health))
        .route("/status", get(status_ep))
        .route("/v1/cockpit", get(cockpit_ep))
        .route("/v1/proxies", get(proxies_ep))
        .route("/v1/metrics", get(metrics_ep))
        .route("/v1/flags", get(flags_get_ep).post(flags_set_ep))
        .route("/v1/token/rotate", post(token_rotate_ep))
        .route("/v1/brief", get(brief_ep))
        .route("/v1/backup", post(backup_ep))
        .route("/v1/backup/encrypted", post(backup_encrypted_ep))
        .route("/v1/backups", get(backups_list_ep))
        .route("/v1/dags", get(dags_list_ep))
        .route("/v1/dag/:id/claim", post(dag_claim_ep))
        .route("/v1/dag/:id/retry", post(dag_retry_ep))
        .route("/v1/dag/:id/delete", post(dag_delete_ep))
        .route("/v1/split/run", post(split_run_ep))
        .route("/v1/sessions/timeline", get(sessions_timeline_ep))
        .route("/v1/services/ensure", post(services_ensure_ep))
        .route("/v1/nod", get(nod_summary_ep))
        .route("/v1/nod/approvals", post(nod_approval_create_ep))
        .route("/v1/nod/approvals/:id/decide", post(nod_approval_decide_ep))
        .route("/v1/nod/approvals/:id/execute", post(nod_approval_exec_ep))
        .route("/v1/nod/draft", post(nod_draft_ep))
        .route("/v1/nod/schedules", post(nod_schedule_save_ep))
        .route("/v1/nod/schedules/:id/delete", post(nod_schedule_del_ep))
        .route("/v1/nod/firewall", post(nod_firewall_set_ep))
        .route("/v1/events/recent", get(events_recent_ep))
        .route("/v1/guardrails/check", post(guardrails_check_ep))
        .route("/v1/lessons/delete", post(lessons_delete_ep))
        .route("/v1/status", get(status_ep))
        .route("/v1/device/status", get(device_status_ep))
        .route("/v1/device/action", post(device_action_ep))
        .route("/v1/device/priv", post(device_priv_ep))
        .route("/v1/voice/dispatch", post(voice_dispatch_ep))
        .route("/v1/sessions", get(sessions_list_ep))
        .route("/v1/session", post(session_create_ep))
        .route("/v1/session/:id", get(session_get_ep))
        .route("/v1/session/:id/turn", post(session_turn_ep))
        .route("/v1/session/:id/switch", post(session_switch_ep))
        .route("/v1/resources", get(resources_ep))
        .route("/v1/janitor", get(janitor_ep))
        .route("/v1/config", get(config_list_ep))
        .route("/v1/config/:id", get(config_get_ep).post(config_set_ep))
        .route("/v1/config/:id/rollback", post(config_rollback_ep))
        .route("/v1/config/diff/:group", get(config_diff_ep))
        .route("/v1/config/sync/:group", post(config_sync_ep))
        .route("/v1/mcps", get(mcps_audit_ep))
        .route("/v1/mcps/reap", post(mcps_reap_ep))
        .route("/v1/handoff", post(handoff_ep).get(handoffs_list_ep))
        .route("/v1/hermes/status", get(hermes_status_ep))
        .route("/v1/hermes/rpc", post(hermes_rpc_ep))
        .route("/v1/hermes/exec", post(hermes_exec_ep))
        .route("/v1/hermes/control", post(hermes_ctrl_ep))
        .route("/v1/hermes/display/sleep", post(hermes_display_sleep_ep))
        .route("/v1/colab/sessions", get(colab_sessions_ep))
        .route("/v1/colab/run", post(colab_run_ep))
        .route("/v1/lessons", get(lessons_get_ep).post(lessons_post_ep))
        .route("/v1/audit", get(audit_ep))
        .route("/v1/cooldowns", post(cooldown_set_ep))
        .route("/v1/telemetry", get(telemetry_ep).post(telemetry_post_ep))
        .route("/v1/route", get(route_ep))
        .route("/v1/macro", get(macro_ep))
        .route("/v1/opencode/session/:id", get(opencode_get_ep))
        .route("/v1/opencode/session/:id/messages", get(opencode_msgs_ep))
        .route("/v1/opencode/send", post(opencode_send_ep))
        .route("/v1/playbooks", get(playbooks_list_ep).post(playbooks_save_ep))
        .route("/v1/playbook/checkpoint", post(playbook_checkpoint_ep))
        .route("/v1/dag", post(dag_create_ep))
        .route("/v1/dag/:id", get(dag_get_ep))
        .route("/v1/dag/:id/step", post(dag_step_ep))
        .route("/v1/kill", post(kill_ep))
        .route("/v1/resume", post(resume_ep))
        .route("/v1/triggers", get(triggers_list_ep).post(triggers_upsert_ep))
        .route("/v1/triggers/:id/fire", post(triggers_fire_ep))
        .route("/v1/triggers/:id", delete(triggers_delete_ep))
        .route("/v1/teams/status", get(teams_status_ep))
        .route("/v1/teams/send", post(teams_send_ep))
        .with_state(st);

    let addr = format!("127.0.0.1:{}", port);
    let listener = TcpListener::bind(&addr).await.map_err(|e| format!("bind {}: {}", addr, e))?;
    eprintln!("jarvis-core listening on http://{}", addr);
    axum::serve(listener, app).await.map_err(|e| e.to_string())
}

async fn triggers_list_ep(
    headers: HeaderMap,
    State(st): State<AppState>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&headers, &st.token)?;
    match st.triggers.list() {
        Ok(list) => Ok(Json(ApiReply::ok(json!({ "triggers": list })))),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err(&e)))),
    }
}

async fn triggers_upsert_ep(
    headers: HeaderMap,
    State(st): State<AppState>,
    Json(body): Json<triggers::NewTrigger>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&headers, &st.token)?;
    match st.triggers.upsert(body) {
        Ok(t) => Ok(Json(ApiReply::ok(json!({ "trigger": t })))),
        Err(e) => Err((StatusCode::BAD_REQUEST, Json(ApiReply::err(&e)))),
    }
}

#[derive(Deserialize, Default)]
struct FireBody {
    note: Option<String>,
}

async fn triggers_fire_ep(
    headers: HeaderMap,
    State(st): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<FireBody>>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&headers, &st.token)?;
    if st.killed.load(Ordering::Relaxed) {
        return Err((StatusCode::CONFLICT, Json(ApiReply::err("jarvis-core is killed"))));
    }
    let note = body.and_then(|b| b.0.note);
    match st.triggers.fire_by_id(&id, note.as_deref()).await {
        Ok(v) => Ok(Json(ApiReply::ok(v))),
        Err(e) => Err((StatusCode::BAD_GATEWAY, Json(ApiReply::err(&e)))),
    }
}

async fn triggers_delete_ep(
    headers: HeaderMap,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&headers, &st.token)?;
    match st.triggers.delete(&id) {
        Ok(deleted) => Ok(Json(ApiReply::ok(json!({ "deleted": deleted })))),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err(&e)))),
    }
}

#[derive(Deserialize, Default)]
struct TeamsUrlQuery {
    url: Option<String>,
}

async fn teams_status_ep(
    headers: HeaderMap,
    State(st): State<AppState>,
    Query(q): Query<TeamsUrlQuery>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&headers, &st.token)?;
    let cfg = teams_client::load_config(q.url.as_deref());
    match teams_client::status(&cfg).await {
        Ok(v) => Ok(Json(ApiReply::ok(v))),
        Err(e) => Err((StatusCode::BAD_GATEWAY, Json(ApiReply::err(&e)))),
    }
}

#[derive(Deserialize)]
struct TeamsSendBody {
    to: String,
    text: String,
    #[serde(default)]
    as_kind: Option<String>,
    title: Option<String>,
    url: Option<String>,
}

async fn teams_send_ep(
    headers: HeaderMap,
    State(st): State<AppState>,
    Json(body): Json<TeamsSendBody>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    check_auth(&headers, &st.token)?;
    if st.killed.load(Ordering::Relaxed) {
        return Err((StatusCode::CONFLICT, Json(ApiReply::err("jarvis-core is killed"))));
    }
    let cfg = teams_client::load_config(body.url.as_deref());
    let as_kind = body.as_kind.as_deref().unwrap_or("task");
    match teams_client::send(&cfg, &body.to, &body.text, as_kind, body.title.as_deref()).await {
        Ok(reply) => Ok(Json(ApiReply::ok(json!({ "reply": reply })))),
        Err(e) => Err((StatusCode::BAD_GATEWAY, Json(ApiReply::err(&e)))),
    }
}

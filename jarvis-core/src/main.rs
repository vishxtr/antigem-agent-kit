mod agui;
mod colab;
mod config;
mod device;
mod extras;
mod handoff;
mod hermes;
mod hermes_bridge;
mod macros;
mod mcpmux;
mod nat64;
mod nod;
mod opencode;
mod playbook;
mod proto;
mod redact;
mod resmgr;
mod router;
mod server;
mod sessions;
mod store;
mod teams_client;
mod triggers;
mod uidiff;
mod watch;

use serde_json::json;
use std::io::Write;

fn print_out(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", s);
}

fn print_json<T: serde::Serialize>(v: &T) {
    let s = serde_json::to_string_pretty(v).unwrap_or_else(|e| format!(r#"{{"error":"json serialize failed: {}"}}"#, e));
    print_out(&s);
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("status");

    let res: Result<(), String> = match cmd {
        "daemon" => {
            let port = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(server::DEFAULT_PORT);
            server::serve(port).await
        }
        "status" => {
            let (checks, snap) = watch::run_checks().await;
            watch::write_status_md(&checks);
            print_json(&json!({ "checks": checks, "resources": snap }));
            Ok(())
        }
        "resources" => {
            print_json(&resmgr::snapshot());
            Ok(())
        }
        "janitor" => {
            print_json(&resmgr::janitor_report());
            Ok(())
        }
        "config" => {
            match args.get(1).map(|s| s.as_str()).unwrap_or("list") {
                "list" => { print_json(&json!({ "targets": config::targets(), "drift": config::check_drift() })); Ok(()) }
                "get" => match args.get(2) {
                    Some(id) => config::get_masked(id).map(|v| print_json(&v)),
                    None => Err("usage: jarvis-core config get <id>".into()),
                },
                _ => Err("usage: jarvis-core config [list|get <id>]".into()),
            }
        }
        "colab" => {
            match args.get(1).map(|s| s.as_str()).unwrap_or("sessions") {
                "sessions" => colab::sessions().await.map(|v| print_json(&v)),
                other => Err(format!("unknown colab subcommand: {}", other)),
            }
        }
        "hermes" => {
            match args.get(1).map(|s| s.as_str()).unwrap_or("status") {
                "status" => hermes::status().await.map(|v| print_json(&v)),
                other => Err(format!("unknown hermes subcommand: {}", other)),
            }
        }
        "macro" => {
            let text = args[1..].join(" ");
            print_json(&macros::match_macro(&text));
            Ok(())
        }
        "selftest" => {
            let (masked, hits) = redact::redact("Bearer ya29.testtoken12345678901234567890");
            let r_ok = hits > 0 && !masked.contains("ya29.");
            let store_ok = store::Store::open(":memory:").and_then(|s| s.recent_audit(1)).is_ok();
            let m_ok = macros::match_macro("sab roko").map(|m| m.id == "stop_all").unwrap_or(false);
            let route_ok = router::route_task("web_search", &resmgr::snapshot()).target == "rustxng";
            let colab_ok = colab::is_installed();
            let (checks, snap) = watch::run_checks().await;
            let report = json!({
                "ok": r_ok && m_ok && route_ok && store_ok,
                "redact_shield": r_ok,
                "store_fts5": store_ok,
                "macros": m_ok,
                "paid_402_firewall": route_ok,
                "colab_installed": colab_ok,
                "pressure_tier": snap.tier,
                "checks": checks
            });
            print_json(&report);
            Ok(())
        }
        "proxy" => {
            let which = args.get(1).map(|s| s.as_str()).unwrap_or("all");
            nat64::run_cli_proxy(which).await
        }
        "ui-diff" => {
            uidiff::run_cli(&args[1..]).map(|s| print_out(&s))
        }
        "teams" => {
            teams_client::run_cli(&args[1..]).await.map(|v| print_json(&v))
        }
        "triggers" => {
            triggers::run_cli(&args[1..]).await.map(|v| print_json(&v))
        }
        "version" | "--version" | "-V" => {
            println!("jarvis-core {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => Err("usage: jarvis-core [daemon [port]|status|resources|janitor|config|colab|hermes|teams|triggers|macro <text>|selftest|version]".into()),
    };

    if let Err(e) = res {
        eprintln!("error: {}", e);
        std::process::exit(1);
    }
}

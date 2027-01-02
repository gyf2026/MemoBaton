use clap::{Parser, Subcommand};
use memobaton_core::env_var_compat;
use memobaton_core::llm::{is_loopback_host, LlmConfig};
use memobaton_core::ops::{evaluate_health, get_listening_status, list_health_alerts};
use memobaton_core::organizer::DEFAULT_ORGANIZE_SETTLE_SECS;
use memobaton_core::recovery::{create_backup_with_audio, restore_snapshot, verify_backup};
use memobaton_core::store::{mint_token, Store};
use memobaton_server::{api::build_router_with_mobile, connect, stdio, AppState, ServerConfig};
use serde_json::json;
use std::net::SocketAddr;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "memobaton-server", about = "MemoBaton Memo Core HTTP server")]
struct Cli {
    #[arg(long)]
    data_dir: Option<PathBuf>,

    #[arg(long)]
    host: Option<String>,

    #[arg(long)]
    port: Option<u16>,

    #[arg(long, default_value_t = false)]
    require_token: bool,

    #[arg(long, default_value_t = false)]
    read_only_db: bool,

    #[arg(long)]
    web_dir: Option<PathBuf>,

    /// Built mobile Web assets, served at /mobile/ independently of desktop Web.
    #[arg(long)]
    mobile_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Forward MCP JSON lines to one backend. Credentials come from MEMOBATON_TOKEN (fallback MEMOPHIN_TOKEN).
    Stdio {
        #[arg(long)]
        url: String,
    },
    /// Generate a configuration template without reading or embedding a token.
    Connect {
        #[arg(long)]
        url: String,
        #[arg(long, default_value = "codex")]
        client: String,
        #[arg(long)]
        transport: Option<String>,
    },
    /// Create a verified SQLite snapshot backup (excludes credentials and secrets).
    Backup {
        /// Include all active WAV recordings. Fail if any are unavailable.
        #[arg(long)]
        include_audio: bool,
        #[arg(long)]
        out: PathBuf,
    },
    /// Restore a SQLite snapshot backup into a new, non-existent directory.
    Restore {
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        to: PathBuf,
    },
    /// Run health, integrity, schema, and configuration diagnostics.
    Doctor {
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// Pair local desktop console & recorder tokens (reads optional MEMOBATON_EXISTING_* / MEMOPHIN_EXISTING_* env vars).
    PairLocal {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Manage bearer tokens stored in SQLite.
    Token {
        #[command(subcommand)]
        action: TokenCommands,
    },
    /// Verify an Ed25519-signed `update-manifest.json` file and print the verified manifest JSON.
    VerifyUpdateManifest {
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        public_key: Option<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum TokenCommands {
    /// Create a new bearer token.
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        scopes: String,
        #[arg(long, default_value = "")]
        client: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// List tokens (hashes/secrets are never exposed).
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Revoke an active token by name.
    Revoke {
        #[arg(long)]
        name: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

fn parse_env_bool(primary: &str, legacy: &str) -> bool {
    env_var_compat(primary, legacy)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if memobaton_core::voiceprint_ffi::initialize_speech_helper()? {
        return Ok(());
    }
    let cli = Cli::parse();
    let data_dir = cli
        .data_dir
        .or_else(|| env_var_compat("MEMOBATON_DATA_DIR", "MEMOPHIN_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("./data"));
    let host = cli
        .host
        .or_else(|| env_var_compat("MEMOBATON_SERVER_HOST", "MEMOPHIN_SERVER_HOST"))
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let port = cli
        .port
        .or_else(|| {
            env_var_compat("MEMOBATON_SERVER_PORT", "MEMOPHIN_SERVER_PORT")
                .and_then(|v| v.trim().parse::<u16>().ok())
        })
        .unwrap_or(8766);
    let require_token = cli.require_token
        || parse_env_bool("MEMOBATON_REQUIRE_TOKEN", "MEMOPHIN_REQUIRE_TOKEN");
    let explicit_web_dir = cli
        .web_dir
        .or_else(|| env_var_compat("MEMOBATON_WEB_DIR", "MEMOPHIN_WEB_DIR").map(PathBuf::from));

    if let Some(cmd) = cli.command {
        return run_cli_command(&data_dir, cmd);
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Fail-closed non-loopback guard before opening network sockets.
    let store = Store::open(&data_dir, cli.read_only_db)?;
    let effective_require_token = store.get_effective_require_token(require_token);
    if !is_loopback_host(&host) {
        if !effective_require_token {
            eprintln!("Refusing to bind non-loopback host without --require-token");
            std::process::exit(1);
        }
        if !store.has_active_owner_token()? {
            eprintln!(
                "Refusing to bind non-loopback host without an active owner token; run pair-local or token create first"
            );
            std::process::exit(1);
        }
    }
    drop(store);

    let advertised_urls: Vec<String> =
        env_var_compat("MEMOBATON_ADVERTISED_URLS", "MEMOPHIN_ADVERTISED_URLS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
    let external_access = parse_env_bool("MEMOBATON_EXTERNAL_ACCESS", "MEMOPHIN_EXTERNAL_ACCESS");
    let organize_settle_secs =
        env_var_compat("MEMOBATON_ORGANIZE_SETTLE_SECS", "MEMOPHIN_ORGANIZE_SETTLE_SECS")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_ORGANIZE_SETTLE_SECS);
    let llm_env_override = LlmConfig::from_env();

    let web_dir = resolve_ui_dir(explicit_web_dir, "web");
    let mobile_dir = resolve_ui_dir(
        cli.mobile_dir.or_else(|| std::env::var_os("MEMOBATON_MOBILE_DIR").map(PathBuf::from)),
        "mobile",
    );
    let cfg = ServerConfig {
        data_dir,
        host,
        port,
        require_token,
        read_only_db: cli.read_only_db,
        web_dir: web_dir.clone(),
        mobile_dir: mobile_dir.clone(),
        advertised_urls,
        external_access,
        organize_settle_secs,
        llm_env_override,
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let state = AppState::new(&cfg)?;
        memobaton_server::api::centers::spawn_center_worker(state.clone());
        let router = build_router_with_mobile(state.clone(), mobile_dir);

        let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port).parse()?;
        let listener = tokio::net::TcpListener::bind(addr).await?;
        tracing::info!(
            "memobaton-server (memo-core {}) listening on http://{} (data_dir={}, web_dir={}, require_token={}, read_only_db={})",
            state.version,
            addr,
            cfg.data_dir.display(),
            web_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "none".to_string()),
            state.effective_require_token(),
            cfg.read_only_db
        );

        axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
            .with_graceful_shutdown(shutdown_signal())
            .await?;

        state.plugins.stop_all_workers();
        Ok::<(), Box<dyn std::error::Error>>(())
    })
}

fn run_cli_command(data_dir: &PathBuf, cmd: Commands) -> Result<(), Box<dyn std::error::Error>> {
    match cmd {
        Commands::Stdio { url } => return stdio::run(&url),
        Commands::Connect {
            url,
            client,
            transport,
        } => {
            let rendered = connect::render_client_config(&client, &url, transport.as_deref())?;
            println!("{}", serde_json::to_string_pretty(&rendered)?);
            Ok(())
        }
        Commands::Backup { out, include_audio } => {
            let store = Store::open(data_dir, true)?;
            let manifest = create_backup_with_audio(&store, &out, include_audio)?;
            println!("{}", serde_json::to_string_pretty(&manifest)?);
            Ok(())
        }
        Commands::Restore { from, to } => {
            let report = restore_snapshot(&from, &to)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        Commands::Doctor { json: as_json } => {
            let store = Store::open(data_dir, true)?;
            let schema_version = store.schema_version().unwrap_or(0);
            let counts = store.counts().ok();
            let instance_id = store.instance_id().unwrap_or_default();
            let failed_tx = store.transcription_failure_count().unwrap_or(0).max(0) as usize;
            let listening = get_listening_status(&store).ok();
            let verify_res = verify_backup(&store.db_path);
            let db_ok = verify_res
                .as_ref()
                .map(|v| v.quick_check_ok && v.foreign_key_ok)
                .unwrap_or(false);
            let alerts = list_health_alerts(&store, false).unwrap_or_default();
            let _ = evaluate_health(&store, false, failed_tx, None, db_ok);
            let report = json!({
                "ok": db_ok && failed_tx == 0,
                "data_dir": data_dir.display().to_string(),
                "instance_id": instance_id,
                "schema_version": schema_version,
                "db_integrity_ok": db_ok,
                "db_verification": verify_res.ok(),
                "counts": counts,
                "failed_transcriptions": failed_tx,
                "listening": listening,
                "active_alerts": alerts,
                "runtime": "rust",
            });
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("MemoBaton doctor: {}", if db_ok { "OK" } else { "FAILED" });
                println!("  data_dir: {}", data_dir.display());
                println!("  instance_id: {instance_id}");
                println!("  schema_version: {schema_version}");
                println!("  db_integrity_ok: {db_ok}");
                println!("  failed_transcriptions: {failed_tx}");
                println!("  active_alerts: {}", alerts.len());
            }
            if !db_ok {
                std::process::exit(1);
            }
            Ok(())
        }

        Commands::PairLocal { json: _ } => {
            let store = Store::open(data_dir, false)?;
            let existing_console =
                env_var_compat("MEMOBATON_EXISTING_CONSOLE_TOKEN", "MEMOPHIN_EXISTING_CONSOLE_TOKEN");
            let existing_recording =
                env_var_compat("MEMOBATON_EXISTING_RECORDING_TOKEN", "MEMOPHIN_EXISTING_RECORDING_TOKEN");
            let res =
                store.pair_local(existing_console.as_deref(), existing_recording.as_deref())?;
            println!("{}", serde_json::to_string(&res)?);
            Ok(())
        }
        Commands::VerifyUpdateManifest {
            file,
            public_key,
            json: as_json,
        } => {
            let raw = std::fs::read(&file)?;
            let pk = public_key
                .filter(|s| !s.trim().is_empty())
                .or_else(memobaton_core::updates::effective_public_key)
                .ok_or("Missing Ed25519 update public key (--public-key or MEMOBATON_UPDATE_PUBLIC_KEY)")?;
            match memobaton_core::updates::verify_envelope_bytes(&raw, &pk) {
                Ok(manifest) => {
                    if as_json {
                        println!("{}", serde_json::to_string(&manifest)?);
                    } else {
                        println!(
                            "Verified {} ({}) with {} targets",
                            manifest.release_version,
                            manifest.tag,
                            manifest.targets.len()
                        );
                    }
                    Ok(())
                }
                Err(err) => {
                    eprintln!("Verification failed: {err}");
                    std::process::exit(1);
                }
            }
        }
        Commands::Token { action } => match action {
            TokenCommands::Create {
                name,
                scopes,
                client,
                json: as_json,
            } => {
                let store = Store::open(data_dir, false)?;
                let scope_vec: Vec<String> = scopes
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if scope_vec.iter().any(|s| s == "admin") {
                    return Err("已移除普通 admin 令牌，请使用 owner 或具体类目授权".into());
                }
                if scope_vec.is_empty() {
                    eprintln!("Error: at least one scope is required");
                    std::process::exit(1);
                }
                let scope_refs: Vec<&str> = scope_vec.iter().map(String::as_str).collect();
                let raw = mint_token();
                store.insert_token_ex(&name, &raw, &scope_refs, &client, "cli", "")?;
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string(&json!({
                            "name": name,
                            "token": raw,
                            "scopes": scope_vec,
                        }))?
                    );
                } else {
                    println!("{raw}");
                }
                Ok(())
            }
            TokenCommands::List { json: as_json } => {
                let store = Store::open(data_dir, false)?;
                let tokens = store.list_tokens()?;
                if as_json {
                    println!("{}", serde_json::to_string(&json!({ "tokens": tokens }))?);
                } else {
                    for t in tokens {
                        println!(
                            "{}\t{}\t{}\t{}",
                            t.name,
                            t.scopes.join(","),
                            t.client,
                            t.revoked_at.as_deref().unwrap_or("active")
                        );
                    }
                }
                Ok(())
            }
            TokenCommands::Revoke {
                name,
                json: as_json,
            } => {
                let store = Store::open(data_dir, false)?;
                let revoked = store.revoke_token(&name)?;
                if !revoked {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string(&json!({
                                "ok": false,
                                "name": name,
                                "error": "token_not_found",
                            }))?
                        );
                    } else {
                        eprintln!("Token not found or already revoked: {name}");
                    }
                    std::process::exit(1);
                }
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string(&json!({
                            "ok": true,
                            "name": name,
                        }))?
                    );
                } else {
                    println!("revoked {name}");
                }
                Ok(())
            }
        },
    }
}

fn resolve_ui_dir(explicit: Option<PathBuf>, ui: &str) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        if dir.is_dir() && dir.join("index.html").is_file() {
            return Some(dir);
        }
        eprintln!(
            "Warning: --{ui}-dir {} does not contain index.html; static {ui} UI disabled",
            dir.display()
        );
        return None;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            let sibling = exe_dir.join(format!("{ui}-dist"));
            if sibling.is_dir() && sibling.join("index.html").is_file() {
                return Some(sibling);
            }
            if let Some(prefix) = exe_dir.parent() {
                for name in ["memobaton", "memophin"] {
                    let share = prefix.join("share").join(name).join(format!("{ui}-dist"));
                    if share.is_dir() && share.join("index.html").is_file() {
                        return Some(share);
                    }
                }
            }
        }
    }
    for fallback in [
        format!("/usr/local/share/memobaton/{ui}-dist"),
        format!("/usr/local/share/memophin/{ui}-dist"),
    ] {
        let p = PathBuf::from(fallback);
        if p.is_dir() && p.join("index.html").is_file() {
            return Some(p);
        }
    }
    None
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

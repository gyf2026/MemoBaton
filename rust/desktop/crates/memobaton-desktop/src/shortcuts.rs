use crate::{
    config_path, load_or_default,
    platform::{
        self,
        dialog::{ask, tell},
    },
    update_config_flag,
};
use memobaton_desktop_core::{
    claim_pairing_link_expected, credential_fingerprint, fetch_hub_name, preview_pairing_link,
    CpalCaptureSource, DesktopController, PairingError, QueueItem, RecordingQueue, RedactedSecret,
    SecretStore, TargetBinding, TargetMode,
};
use std::path::Path;

#[derive(Debug)]
pub enum PairOutcome {
    Recorder(TargetBinding),
    Console(RedactedSecret),
}

pub async fn pair(
    home: &Path,
    secrets: &dyn SecretStore,
    url: &str,
    name: Option<&str>,
) -> Result<PairOutcome, &'static str> {
    let parts = memobaton_desktop_core::parse_pairing_link(url)
        .map_err(|_| "请使用完整的一次性链接，公网和私有组网请使用 HTTPS")?;
    let local = parts.inferred_mode == TargetMode::Local;
    let preview = preview_pairing_link(url)
        .await
        .map_err(|_| if local {
            "回环地址仅供本机使用。请在后端 Web 网络管理中配置可达地址，然后重新生成链接"
        } else {
            "链接已失效或后端不可达"
        })?;
    let current = crate::read_config(home, 8766).map_err(|_| "无法读取连接配置")?;
    if current.active_target.as_ref().is_some_and(|t| {
        t.managed_local && t.instance_id == preview.instance_id
    }) {
        return Err("链接指向当前本机服务。请在其他设备使用可达地址配对");
    }
    // The browser previews and confirms the interactive grant itself. Never
    // consume it as a recording credential or change the active recording target.
    if preview.purpose == "mobile_client" {
        return Ok(PairOutcome::Console(RedactedSecret::new(format!(
            "{}/#pair={}", parts.server_url, parts.secret.expose()
        ))));
    }
    if !matches!(preview.purpose.as_str(), "desktop_recorder" | "device_record")
        || preview.scopes != ["transcript:write"]
    {
        return Err("请使用个人客户端或仅上传录音的授权链接");
    }
    let res = claim_pairing_link_expected(
        url,
        name,
        Some(&preview.purpose),
        Some(&preview.instance_id),
    )
    .await
    .map_err(|err| match err {
        PairingError::ExpiredOrUsed => "链接已过期或已被使用，请重新生成",
        PairingError::Network(_) => "无法连接到远程记忆中心，请检查网络",
        PairingError::Conflict(_) => "配对冲突或链接状态已变化，请重新生成",
        _ => "无法兑换链接，请检查授权",
    })?;
    if res.instance_id != preview.instance_id
        || res.scopes != preview.scopes
        || res.purpose != preview.purpose
    {
        return Err("授权信息与预览不一致");
    }
    let hub_name = fetch_hub_name(&res.server_url, res.recording_token.expose()).await;
    let fp = credential_fingerprint(res.recording_token.expose());
    let key = format!("remote:{fp}:recording");
    let (_lock, mut cfg) = crate::locked_config(home, 8766).map_err(|_| "无法读取连接配置")?;
    secrets
        .set(&key, res.recording_token.expose())
        .map_err(|_| "系统凭据保存失败")?;
    let target = TargetBinding {
        mode: TargetMode::Remote,
        server_url: res.server_url,
        instance_id: res.instance_id,
        credential_fingerprint: fp,
        device_name: res.device_name,
        recording_secret_ref: key,
        console_secret_ref: None,
        managed_local: false,
        hub_name,
    };
    cfg.local_server_enabled = false;
    cfg.setup_completed = true;
    cfg.active_target = Some(target.clone());
    cfg.upsert_saved_remote(target.clone());
    cfg.save(&config_path(home))
        .map_err(|_| "连接配置保存失败")?;
    Ok(PairOutcome::Recorder(target))
}

/// Pair a remote hub from the desktop control panel `+` input.
/// Accepts both `mobile_client` ("我的设备", owner token implies `transcript:write`)
/// and `desktop_recorder`/`device_record` ("录音设备", `transcript:write`), persists
/// the remote into `saved_remotes` and `active_target`, and preserves `local_server_enabled`.
pub async fn pair_panel_hub(
    home: &Path,
    secrets: &dyn SecretStore,
    url: &str,
    name: Option<&str>,
) -> Result<TargetBinding, &'static str> {
    let parts = memobaton_desktop_core::parse_pairing_link(url)
        .map_err(|_| "请使用完整的一次性链接，公网和私有组网请使用 HTTPS")?;
    let local = parts.inferred_mode == TargetMode::Local;
    let preview = preview_pairing_link(url)
        .await
        .map_err(|_| if local {
            "回环地址仅供本机使用。请在后端 Web 网络管理中配置可达地址，然后重新生成链接"
        } else {
            "链接已失效或后端不可达"
        })?;
    let current = crate::read_config(home, 8766).map_err(|_| "无法读取连接配置")?;
    if current.active_target.as_ref().is_some_and(|t| {
        t.managed_local && t.instance_id == preview.instance_id
    }) {
        return Err("链接指向当前本机服务。请在其他设备使用可达地址配对");
    }
    let allowed = matches!(
        preview.purpose.as_str(),
        "mobile_client" | "desktop_recorder" | "device_record"
    );
    if !allowed {
        return Err("请使用「我的设备」或「录音设备」的一次性授权链接");
    }
    let res = claim_pairing_link_expected(
        url,
        name,
        Some(&preview.purpose),
        Some(&preview.instance_id),
    )
    .await
    .map_err(|err| match err {
        PairingError::ExpiredOrUsed => "链接已过期或已被使用，请重新生成",
        PairingError::Network(_) => "无法连接到远程记忆中心，请检查网络",
        PairingError::Conflict(_) => "配对冲突或链接状态已变化，请重新生成",
        _ => "无法兑换链接，请检查授权",
    })?;
    if res.instance_id != preview.instance_id || res.purpose != preview.purpose {
        return Err("授权信息与预览不一致");
    }
    let hub_name = fetch_hub_name(&res.server_url, res.recording_token.expose()).await;
    let fp = credential_fingerprint(res.recording_token.expose());
    let key = format!("remote:{fp}:recording");
    let console_secret_ref = if preview.purpose == "mobile_client" {
        Some(key.clone())
    } else {
        None
    };
    let (_lock, mut cfg) = crate::locked_config(home, 8766).map_err(|_| "无法读取连接配置")?;
    secrets
        .set(&key, res.recording_token.expose())
        .map_err(|_| "系统凭据保存失败")?;
    let target = TargetBinding {
        mode: TargetMode::Remote,
        server_url: res.server_url,
        instance_id: res.instance_id,
        credential_fingerprint: fp,
        device_name: res.device_name,
        recording_secret_ref: key,
        console_secret_ref,
        managed_local: false,
        hub_name,
    };
    cfg.setup_completed = true;
    cfg.active_target = Some(target.clone());
    cfg.upsert_saved_remote(target.clone());
    cfg.save(&config_path(home))
        .map_err(|_| "连接配置保存失败")?;
    Ok(target)
}

pub async fn microphone(
    controller: &DesktopController,
    home: &Path,
    port: u16,
) -> Result<(), String> {
    if controller.is_recording_active() {
        return Err("请先暂停录音，再选择麦克风".into());
    }
    let names = CpalCaptureSource::list_input_devices().map_err(|e| e.to_string())?;
    let mut labels = vec!["跟随系统默认".to_owned()];
    labels.extend(
        names
            .iter()
            .enumerate()
            .map(|(i, n)| format!("{}. {}", i + 1, n)),
    );
    let refs: Vec<_> = labels.iter().map(String::as_str).collect();
    let choice = ask("选择日常录音和声纹使用的麦克风", &refs, "list").await;
    if let Some(i) = labels.iter().position(|s| s == &choice) {
        let name = i.checked_sub(1).map(|j| names[j].clone());
        controller
            .replace_microphone(platform::default_capture_source(name.clone()))
            .map_err(|e| e.to_string())?;
        update_config_flag(home, port, |cfg| cfg.recording.preferred_mic_device = name)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub const ORIGINAL_PAIRING: &str =
    "开启自动上传后，已保存的远程配对会自动补传。原配对失效时保留录音，新授权不能接管。";

fn binding_label(item: &QueueItem, target: Option<&TargetBinding>) -> &'static str {
    match target {
        Some(t) if item.target_url == t.server_url && item.instance_id == t.instance_id => {
            if item.credential_fingerprint == t.credential_fingerprint {
                "当前连接"
            } else {
                "其他授权"
            }
        }
        _ => "其他中心",
    }
}

fn clip_label(item: &QueueItem, target: Option<&TargetBinding>) -> String {
    let time = chrono::DateTime::from_timestamp_millis(item.recorded_at_ms)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default();
    let origin = url::Url::parse(&item.target_url)
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_default();
    format!(
        "{} · {time} · {:.1}秒 · {origin}",
        binding_label(item, target),
        item.byte_len as f64 / 32000.
    )
}

// Keep the rows in this process. Only bounded display labels reach the native dialog.
pub async fn manage_queue(controller: &DesktopController, queue: &RecordingQueue) {
    let result = choose_pending(queue, controller.active_target().as_ref(), ask).await;
    let message = match result {
        Ok(Some(item)) => queue
            .discard_pending(&item)
            .map(|_| "已删除这一段本机待传副本。".into())
            .unwrap_or_else(|e| e.to_string()),
        Ok(None) => String::new(),
        Err(message) => message.into(),
    };
    controller.sync_tray();
    if !message.is_empty() {
        tell(&message).await;
    }
}

async fn choose_pending(
    queue: &RecordingQueue,
    target: Option<&TargetBinding>,
    mut prompt_user: impl AsyncFnMut(&str, &[&str], &str) -> String,
) -> Result<Option<QueueItem>, &'static str> {
    const PAGE: usize = 16;
    let mut page = 0;
    loop {
        let items = queue.list_pending().map_err(|_| "无法读取本机待传录音。")?;
        if items.is_empty() {
            return Err("本机没有待传录音。");
        }
        page = page.min((items.len() - 1) / PAGE);
        let start = page * PAGE;
        let rows = &items[start..items.len().min(start + PAGE)];
        let labels: Vec<_> = rows
            .iter()
            .enumerate()
            .map(|(i, item)| format!("{}. {}", start + i + 1, clip_label(item, target)))
            .collect();
        let mut options = vec!["刷新"];
        options.extend(labels.iter().map(String::as_str));
        if page > 0 {
            options.push("上一页");
        }
        if start + PAGE < items.len() {
            options.push("下一页");
        }
        let prompt = format!(
            "本机待传 {} 段，选择一段查看详情。\n{ORIGINAL_PAIRING}",
            items.len()
        );
        let choice = prompt_user(&prompt, &options, "list").await;
        match choice.as_str() {
            "刷新" => continue,
            "上一页" if page > 0 => {
                page -= 1;
                continue;
            }
            "下一页" if start + PAGE < items.len() => {
                page += 1;
                continue;
            }
            _ => {}
        }
        let Some(index) = labels.iter().position(|label| *label == choice) else {
            return Ok(None);
        };
        let item = &rows[index];
        let prompt = format!(
            "仅删除这段本机待传副本？无法撤销，不影响中心数据。\n{choice}\n录音编号 {}",
            item.recording_id
        );
        let confirmed = prompt_user(&prompt, &["取消", "确认删除"], "confirm").await;
        return Ok((confirmed == "确认删除").then(|| item.clone()));
    }
}

pub async fn status(
    controller: &DesktopController,
    secrets: &dyn SecretStore,
    home: &Path,
    port: u16,
    err: Option<String>,
) {
    let Some(target) = controller.active_target() else {
        let total = controller
            .snapshot()
            .map(|s| s.queue.total_outstanding)
            .unwrap_or_default();
        if total > 0 {
            tell(&format!(
                "尚未连接。当前待传 0 段，全部待传 {total} 段。{ORIGINAL_PAIRING}"
            ))
            .await;
        } else {
            tell("尚未连接，请启动本机服务或粘贴授权链接。").await;
        }
        return;
    };
    let state = memobaton_desktop_core::voice::connection(&target, secrets).await;
    let hint = if state == "已连接" {
        pairing_hint(&target, secrets, port).await
    } else {
        String::new()
    };
    if let Ok(s) = controller.snapshot() {
        let mic = s
            .recording
            .device_name
            .or(load_or_default(home, port).recording.preferred_mic_device)
            .unwrap_or_else(|| "系统默认".into());
        let recording = if s.recording.active {
            format!("录音中 · 输入峰值 {}%", s.recording.level)
        } else if s.recording.paused {
            "已暂停".into()
        } else {
            "已停止".into()
        };
        let current = s.queue.current_outstanding;
        let remaining = s.queue.total_outstanding;
        let guidance = if remaining > current {
            ORIGINAL_PAIRING
        } else {
            ""
        };
        let failed = s.queue.failed;
        let retained = s.queue.retained_bytes;
        let limit = s.queue.max_retained_bytes;
        tell(&format!(
            "{} · {}\n{}{hint}\n{} · {}\n当前连接待上传 {current} 段，全部待上传 {remaining} 段，失败 {failed} 段。{guidance}\n录音留存 {retained} / {limit} 字节\n{}\n关闭窗口后服务和录音继续运行。完全退出会停止采集和本机服务。",
            target.device_name, state, target.server_url, mic, recording, err.unwrap_or_default()
        )).await;
    }
}

/// Only consult our managed loopback server. Never probe a published URL with
/// a local credential, or infer a listener from the presence of a NIC.
async fn pairing_hint(target: &TargetBinding, secrets: &dyn SecretStore, port: u16) -> String {
    if !target.managed_local || target.server_url != format!("http://127.0.0.1:{port}") {
        return String::new();
    }
    let fallback = "\n本机回环地址仅供本机使用。跨设备配对请先查看 Web「网络管理」。";
    let Some(token) = secrets.get("local:console").ok().flatten().filter(|s| !s.is_empty()) else {
        return fallback.into();
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(3))
        .build()
    else {
        return fallback.into();
    };
    let Ok(response) = client
        .get(format!("{}/api/admin/network/status", target.server_url))
        .bearer_auth(token)
        .header("X-MemoBaton-Admin", "1")
        .send().await
    else {
        return fallback.into();
    };
    if response.status() == reqwest::StatusCode::OK {
        if let Ok(report) = response.json::<serde_json::Value>().await {
            if let Some(address) = pairing_address(&report) {
                return format!("\n跨设备候选（需在目标设备验证） · {address}\n在 Web「设备」中选择此地址生成一次性二维码。");
            }
        }
    }
    fallback.into()
}

fn pairing_address(report: &serde_json::Value) -> Option<String> {
    use memobaton_desktop_core::{is_loopback_url, is_private_lan_host, validate_server_url};
    if report["require_token"] != true {
        return None;
    }
    let tail = &report["tailscale"];
    let mut candidates = Vec::new();
    for raw in report["advertised_urls"].as_array()?.iter().filter_map(|v| v.as_str()) {
        let Ok(url) = url::Url::parse(raw) else { continue };
        let Some(host) = url.host_str() else { continue };
        let host = host.trim_end_matches('.');
        if is_loopback_url(raw) || host == "localhost" || host.ends_with(".localhost")
            || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().is_loopback())
            || !matches!(url.path(), "/" | "/mcp" | "/mcp/") || url.scheme() != "https"
            || validate_server_url(raw, TargetMode::Remote).is_err()
        {
            continue;
        }
        let (order, label) = if is_private_lan_host(host) {
            (0, "局域网")
        } else if tail["logged_in"] == true && tail["funnel_enabled"] == false
            && tail["tailnet_dns_name"].as_str().is_some_and(|dns| dns.trim_end_matches('.') == host)
        {
            (1, "Tailscale 私网")
        } else {
            (2, "HTTPS，可能为公网")
        };
        candidates.push((order, format!("{label} {}", url.origin().ascii_serialization())));
    }
    candidates.into_iter().min_by_key(|(rank, _)| *rank).map(|(_, text)| text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn local_pending_selection_refresh_cancel_and_confirm() {
        use memobaton_desktop_core::{generate_recording_id, QueueConfig};
        let home = std::env::temp_dir().join(generate_recording_id());
        let q = RecordingQueue::open(QueueConfig::new(&home)).unwrap();
        let target = TargetBinding {
            mode: TargetMode::Remote,
            server_url: "https://old.example".into(),
            instance_id: "one".into(),
            credential_fingerprint: credential_fingerprint("a"),
            recording_secret_ref: "private-key".into(),
            device_name: "test".into(),
            console_secret_ref: None,
            managed_local: false,
            hub_name: None,
        };
        let current = TargetBinding {
            credential_fingerprint: credential_fingerprint("b"),
            ..target.clone()
        };
        let now = crate::now_ms();
        let old = q
            .enqueue(
                &target,
                "old",
                &generate_recording_id(),
                now,
                &[1; 320],
                now,
            )
            .unwrap();
        let st = q.status_for_target(Some(&current)).unwrap();
        assert_eq!((st.current_outstanding, st.total_outstanding), (0, 1));
        let other = TargetBinding {
            server_url: "https://new.example".into(),
            ..target.clone()
        };
        let st = q.status_for_target(Some(&other)).unwrap();
        assert_eq!((st.current_outstanding, st.total_outstanding), (0, 1));
        assert_eq!(binding_label(&old, Some(&other)), "其他中心");
        assert_eq!(binding_label(&old, Some(&current)), "其他授权");
        let mut step = 0;
        let cancelled = choose_pending(&q, Some(&current), async |_, options, _| {
            step += 1;
            match step {
                1 => {
                    q.enqueue(
                        &current,
                        "new",
                        &generate_recording_id(),
                        now + 1,
                        &[2; 320],
                        now,
                    )
                    .unwrap();
                    "刷新".into()
                }
                2 => {
                    assert!(options[1].contains("其他授权"));
                    assert!(options[2].contains("当前连接"));
                    options[1].to_owned()
                }
                _ => "取消".into(),
            }
        })
        .await
        .unwrap();
        assert!(cancelled.is_none());
        assert_eq!(q.list_pending().unwrap().len(), 2);
        let selected = choose_pending(&q, Some(&current), async |msg, options, mode| {
            if mode == "list" {
                return options[1].to_owned();
            }
            assert!(msg.contains(&old.recording_id));
            "确认删除".into()
        })
        .await
        .unwrap()
        .unwrap();
        q.discard_pending(&selected).unwrap();
        assert!(!home.join("clips").join(&old.file_rel_path).exists());
        let left = q.list_pending().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(
            std::fs::read(home.join("clips").join(&left[0].file_rel_path)).unwrap(),
            [2; 320]
        );
        assert!(q.discard_pending(&selected).is_err());
        drop(q);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn only_offer_published_secure_entries_and_prefer_private_networks() {
        let mut report = json!({
            "bind_host": "127.0.0.1", "lan_ipv4s": ["192.168.2.5"], "require_token": true,
            "advertised_urls": ["https://127.1", "https://[::1]", "https://[::ffff:127.0.0.1]",
                "https://localhost.", "https://0.0.0.0", "https://[::]", "https://*.local",
                "https://user@example.org", "https://portal.example.org/#pair=secret",
                "https://a.local:0", "http://public.example.org"],
        });
        assert!(pairing_address(&report).is_none());
        report["advertised_urls"] = json!(["https://public.example.org", "https://a.ts.net"]);
        report["tailscale"] = json!({"logged_in":true, "funnel_enabled":false, "tailnet_dns_name":"a.ts.net."});
        assert_eq!(pairing_address(&report).unwrap(), "Tailscale 私网 https://a.ts.net");
        report["tailscale"]["funnel_enabled"] = json!(true);
        assert!(pairing_address(&report).unwrap().contains("可能为公网"));
        report["advertised_urls"][1] = json!("https://192.168.2.5:8766/mcp");
        assert_eq!(pairing_address(&report).unwrap(), "局域网 https://192.168.2.5:8766");
        report["require_token"] = json!(false);
        assert!(pairing_address(&report).is_none());
    }

    #[test]
    fn refuse_non_destinations_before_any_preview() {
        for base in ["https://0.0.0.0", "https://[::]", "https://224.1.2.3",
            "https://*.local", "https://example.org:0", "http://public.example.org"] {
            let link = format!("{base}/#pair=abcdefghijklmnop");
            assert!(memobaton_desktop_core::parse_pairing_link(&link).is_err(), "{base}");
        }
    }

    #[tokio::test]
    async fn interactive_link_stays_unclaimed_and_does_not_retarget_recording() {
        use axum::{routing::get, Json, Router};
        use memobaton_desktop_core::{DesktopConfig, InMemorySecretStore};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let home = std::env::temp_dir().join(format!("mb-client-{}-{}", std::process::id(), addr.port()));
        let cfg = config_path(&home);
        DesktopConfig::new(home.clone(), addr.port()).save(&cfg).unwrap();
        let before = std::fs::read(&cfg).unwrap();
        let app = Router::new().route("/api/pair/preview", get(|| async {
            Json(json!({"instance_id":"phone","purpose":"mobile_client","name":"test",
                        "scopes":["admin","memory:write","commitments:write","transcript:write"]}))
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let secret = "abcdefghijklmnop";
        let link = format!("http://{addr}/mobile/#pair={secret}");
        let result = pair(&home, &InMemorySecretStore::default(), &link, None).await.unwrap();
        assert!(!format!("{result:?}").contains(secret));
        let PairOutcome::Console(url) = result else { panic!("unexpected recorder binding") };
        assert_eq!(url.expose(), format!("http://{addr}/#pair={secret}"));
        assert_eq!(std::fs::read(cfg).unwrap(), before);
        server.abort();
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn panel_pair_accepts_mobile_client_and_persists_saved_remote() {
        use axum::{routing::{get, post}, Json, Router};
        use memobaton_desktop_core::{DesktopConfig, InMemorySecretStore};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let home = std::env::temp_dir().join(format!("mb-panel-pair-{}-{}", std::process::id(), addr.port()));
        let cfg = config_path(&home);
        let mut initial = DesktopConfig::new(home.clone(), addr.port());
        initial.local_server_enabled = true;
        initial.save(&cfg).unwrap();
        let app = Router::new()
            .route("/api/pair/preview", get(|| async {
                Json(json!({"instance_id":"remote-hub-1","purpose":"mobile_client","name":"mac-client",
                            "scopes":["owner"]}))
            }))
            .route("/api/pair/claim", post(|Json(body): Json<serde_json::Value>| async move {
                assert_eq!(body["expected_purpose"], "mobile_client");
                assert_eq!(body["expected_instance_id"], "remote-hub-1");
                Json(json!({
                    "ok": true,
                    "instance_id": "remote-hub-1",
                    "purpose": "mobile_client",
                    "name": "mac-client",
                    "display_name": "Mac Client",
                    "scopes": ["owner"],
                    "token": "tok-remote-owner-123"
                }))
            }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let secrets = InMemorySecretStore::default();
        let link = format!("http://{addr}/#pair=abcdefghijklmnop");
        let target = pair_panel_hub(&home, &secrets, &link, None).await.unwrap();
        assert_eq!(target.mode, TargetMode::Remote);
        assert_eq!(target.instance_id, "remote-hub-1");
        assert!(!target.managed_local);
        assert_eq!(
            secrets.get(&target.recording_secret_ref).unwrap().as_deref(),
            Some("tok-remote-owner-123")
        );
        let saved = DesktopConfig::load(&cfg).unwrap();
        assert!(saved.local_server_enabled);
        assert_eq!(saved.active_target.as_ref(), Some(&target));
        assert_eq!(saved.all_saved_remotes(), vec![target]);
        server.abort();
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn own_link_never_replaces_the_managed_target() {
        use axum::{routing::get, Json, Router};
        use memobaton_desktop_core::{DesktopConfig, InMemorySecretStore};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let home = std::env::temp_dir().join(format!("mb-own-link-{}-{}", std::process::id(), addr.port()));
        let mut config = DesktopConfig::new(home.clone(), addr.port());
        let target = TargetBinding {
            mode: TargetMode::Local,
            server_url: format!("http://{addr}"),
            instance_id: "own-server".into(),
            credential_fingerprint: credential_fingerprint("test"),
            device_name: "desk-test".into(),
            recording_secret_ref: "local:recording".into(),
            console_secret_ref: Some("local:console".into()),
            managed_local: true,
            hub_name: None,
        };
        config.active_target = Some(target.clone());
        config.save(&config_path(&home)).unwrap();
        let app = Router::new()
            .route("/api/pair/preview", get(|| async {
                Json(json!({"instance_id":"own-server","purpose":"desktop_recorder","name":"test",
                            "scopes":["transcript:write"]}))
            }))
            .route("/api/admin/network/status", get(|h: axum::http::HeaderMap| async move {
                assert_eq!(h["authorization"], "Bearer local-only");
                Json(json!({"require_token":true,"advertised_urls":["https://desk.local"]}))
            }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let secrets = InMemorySecretStore::default();
        secrets.set("local:console", "local-only").unwrap();
        let link = format!("http://{addr}/#pair=abcdefghijklmnop");
        let reason = pair(&home, &secrets, &link, None).await.unwrap_err();
        assert!(reason.contains("本机服务"));
        assert!(DesktopConfig::load(&config_path(&home)).unwrap().local_server_enabled);
        let hint = pairing_hint(&target, &secrets, addr.port()).await;
        assert!(hint.contains("https://desk.local") && !hint.contains("local-only"));
        let remote = TargetBinding { managed_local: false, ..target };
        assert!(pairing_hint(&remote, &secrets, addr.port()).await.is_empty());
        server.abort();
        std::fs::remove_dir_all(home).unwrap();
    }
}

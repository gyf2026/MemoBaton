//! Desktop app update checker, Ed25519 manifest verifier, Windows `runtime-reuse`
//! delta download & assembly, and recording-safe handoff to the bundled installer script.

use ring::signature::{UnparsedPublicKey, ED25519};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const MANIFEST_SCHEMA: u32 = 1;
pub const MAX_MANIFEST_BYTES: usize = 256_000;
pub const MAX_DESKTOP_ARCHIVE_BYTES: usize = 512 * 1024 * 1024;
pub const OFFICIAL_MANIFEST_URL: &str =
    "https://github.com/gyf2026/MemoBaton/releases/latest/download/update-manifest.json";
pub const OFFICIAL_RELEASE_DOWNLOAD_PREFIX: &str =
    "https://github.com/gyf2026/MemoBaton/releases/download/";
pub const OFFICIAL_UPDATE_PUBLIC_KEY: &str = match option_env!("MEMOBATON_UPDATE_PUBLIC_KEY") {
    Some(v) => v,
    None => "",
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateEnvelope {
    pub payload: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateManifest {
    pub schema: u32,
    pub release_version: String,
    pub tag: String,
    pub published_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub targets: BTreeMap<String, UpdateTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateTarget {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_code: Option<u32>,
    pub file: String,
    pub sha256: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub requires_restart: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<DeltaArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeltaArtifact {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_sha256: Option<String>,
    pub file: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub kind: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runtime_hashes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopUpdateStatus {
    pub status: String,
    pub current_version: String,
    #[serde(default)]
    pub available_version: Option<String>,
    #[serde(default)]
    pub available_tag: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub download_bytes: Option<u64>,
    #[serde(default)]
    pub using_delta: bool,
    #[serde(default)]
    pub waiting_recording_stop: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub configured: bool,
}

impl DesktopUpdateStatus {
    pub fn idle(current_version: &str) -> Self {
        Self {
            status: "idle".into(),
            current_version: current_version.into(),
            available_version: None,
            available_tag: None,
            size_bytes: None,
            download_bytes: None,
            using_delta: false,
            waiting_recording_stop: false,
            error: None,
            configured: effective_manifest_url().is_some() && effective_public_key().is_some(),
        }
    }
}

pub fn current_desktop_target_key() -> &'static str {
    if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "macos-arm64"
        } else {
            "macos-x64"
        }
    } else if cfg!(target_os = "windows") {
        "windows-x64"
    } else {
        "linux-x86_64"
    }
}

pub fn current_release_version() -> &'static str {
    option_env!("MEMOBATON_RELEASE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Return the actual installed directory (`MemoBaton` folder on Windows, or the parent
/// directory containing `MemoBaton.app` on macOS) so updates replace the exact copy in use.
pub fn current_install_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    #[cfg(target_os = "macos")]
    {
        // .../MemoBaton.app/Contents/MacOS/memobaton-desktop
        let app = exe.parent()?.parent()?.parent()?;
        if app.extension().and_then(|s| s.to_str()) == Some("app") {
            return app.parent().map(Path::to_path_buf);
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        return exe.parent().map(Path::to_path_buf);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = exe;
        None
    }
}

fn allow_loopback() -> bool {
    std::env::var("MEMOBATON_UPDATE_ALLOW_LOOPBACK")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1")
}

pub fn effective_manifest_url() -> Option<reqwest::Url> {
    let raw = std::env::var("MEMOBATON_UPDATE_MANIFEST_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| OFFICIAL_MANIFEST_URL.to_string());
    let url = reqwest::Url::parse(&raw).ok()?;
    let ok = url.scheme() == "https"
        || (allow_loopback()
            && url.scheme() == "http"
            && is_loopback_host(url.host_str().unwrap_or("")));
    (ok && url.username().is_empty() && url.password().is_none() && url.fragment().is_none())
        .then_some(url)
}

pub fn effective_public_key() -> Option<String> {
    let raw = std::env::var("MEMOBATON_UPDATE_PUBLIC_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| OFFICIAL_UPDATE_PUBLIC_KEY.to_string());
    (raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit())).then(|| raw.to_ascii_lowercase())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败: {e}"))?;
    Ok(sha256_hex(&bytes))
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let core = clean.split('-').next()?.split('+').next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn compare_semver(a: &str, b: &str) -> Option<Ordering> {
    Some(parse_semver(a)?.cmp(&parse_semver(b)?))
}

pub fn is_safe_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains('\0')
        && !name.starts_with('.')
}

pub fn verify_envelope_bytes(raw: &[u8], public_key_hex: &str) -> Result<UpdateManifest, String> {
    if raw.len() > MAX_MANIFEST_BYTES {
        return Err("更新清单体积超出限制".into());
    }
    let env: UpdateEnvelope =
        serde_json::from_slice(raw).map_err(|_| "更新清单信封格式无效".to_string())?;
    let bytes = env.payload.as_bytes();
    if bytes.len() > MAX_MANIFEST_BYTES || !sha256_hex(bytes).eq_ignore_ascii_case(env.sha256.trim())
    {
        return Err("更新清单摘要校验失败".into());
    }
    let sig_hex = env
        .signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "更新清单缺少签名".to_string())?;
    let pk = hex::decode(public_key_hex).map_err(|_| "更新公钥无效".to_string())?;
    let sig = hex::decode(sig_hex).map_err(|_| "更新签名无效".to_string())?;
    UnparsedPublicKey::new(&ED25519, pk)
        .verify(bytes, &sig)
        .map_err(|_| "更新清单 Ed25519 验签失败".to_string())?;
    let manifest: UpdateManifest =
        serde_json::from_slice(bytes).map_err(|_| "更新清单 JSON 无效".to_string())?;
    if manifest.schema != MANIFEST_SCHEMA || parse_semver(&manifest.release_version).is_none() {
        return Err("更新清单版本或结构不受支持".into());
    }
    for t in manifest.targets.values() {
        if !is_safe_filename(&t.file) || t.sha256.len() != 64 {
            return Err("更新清单包含非法目标项".into());
        }
        if let Some(d) = &t.delta {
            if !d.file.starts_with("delta-") || !is_safe_filename(&d.file) || d.sha256.len() != 64 {
                return Err("更新清单包含非法增量项".into());
            }
        }
    }
    Ok(manifest)
}

/// Verify whether local installed runtime DLLs match the expected hashes for `runtime-reuse` delta.
pub fn local_runtimes_match(install_dir: &Path, expected_hashes: &BTreeMap<String, String>) -> bool {
    if expected_hashes.is_empty() {
        return false;
    }
    expected_hashes.iter().all(|(rel, expected_sha)| {
        is_safe_filename(rel)
            && sha256_file_hex(&install_dir.join(rel))
                .map(|actual| actual.eq_ignore_ascii_case(expected_sha))
                .unwrap_or(false)
    })
}

/// Check directly against local runtime DLL hashes — works across ANY prior version whose DLLs match.
pub fn can_use_runtime_reuse_delta(target: &UpdateTarget, install_dir: Option<&Path>) -> bool {
    let Some(delta) = target.delta.as_ref() else {
        return false;
    };
    let Some(dir) = install_dir else {
        return false;
    };
    delta.kind == "runtime-reuse"
        && delta.file.starts_with("delta-")
        && local_runtimes_match(dir, &delta.runtime_hashes)
}

fn is_allowed_redirect(url: &reqwest::Url) -> bool {
    if allow_loopback() && is_loopback_host(url.host_str().unwrap_or("")) {
        return url.scheme() == "http" || url.scheme() == "https";
    }
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && match url.host_str() {
            Some("github.com") => url.path().starts_with("/gyf2026/MemoBaton/releases/download/"),
            Some("release-assets.githubusercontent.com") => true,
            _ => false,
        }
}

pub fn asset_url(tag: &str, file: &str) -> Result<reqwest::Url, String> {
    if !is_safe_filename(file) || tag.is_empty() || tag.contains('/') || tag.contains("..") {
        return Err("无效的更新下载地址".into());
    }
    if let Ok(base) = std::env::var("MEMOBATON_UPDATE_ASSET_BASE_URL") {
        let base = base.trim().trim_end_matches('/');
        if !base.is_empty() {
            let url = reqwest::Url::parse(&format!("{base}/{file}"))
                .map_err(|_| "无效的测试下载基地址".to_string())?;
            return Ok(url);
        }
    }
    reqwest::Url::parse(&format!("{OFFICIAL_RELEASE_DOWNLOAD_PREFIX}{tag}/{file}"))
        .map_err(|_| "无法构造更新下载地址".to_string())
}

async fn download_checked(url: reqwest::Url, max_bytes: usize) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .referer(false)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() <= 3 && is_allowed_redirect(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))?;
    let mut resp = client
        .get(url)
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .map_err(|e| format!("下载失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载返回 HTTP {}", resp.status().as_u16()));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("读取数据失败: {e}"))? {
        if buf.len() + chunk.len() > max_bytes {
            return Err("安装包体积超出限制".into());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

#[derive(Debug, Clone)]
pub struct PreparedUpdate {
    pub version: String,
    pub tag: String,
    pub archive_path: PathBuf,
    pub sha256: String,
    pub using_delta: bool,
    pub reuse_runtime_dir: Option<PathBuf>,
}

#[derive(Default)]
pub struct DesktopUpdaterState {
    pub status: Option<DesktopUpdateStatus>,
    pub manifest: Option<UpdateManifest>,
    pub prepared: Option<PreparedUpdate>,
}

pub fn is_active_update_status(status: &str) -> bool {
    matches!(status, "downloading" | "restarting" | "waiting_recording_stop")
}

impl DesktopUpdaterState {
    pub fn snapshot(&self) -> DesktopUpdateStatus {
        self.status
            .clone()
            .unwrap_or_else(|| DesktopUpdateStatus::idle(current_release_version()))
    }
}

pub async fn check_for_updates(
    state: &mut DesktopUpdaterState,
    install_dir: Option<&Path>,
) -> Result<DesktopUpdateStatus, String> {
    let current = state.snapshot();
    if is_active_update_status(&current.status) {
        return Ok(current);
    }
    let cur = current_release_version().to_string();
    let Some(manifest_url) = effective_manifest_url() else {
        return Err("更新清单地址未配置或无效".into());
    };
    let Some(pk) = effective_public_key() else {
        return Err("未配置更新签名公钥（MEMOBATON_UPDATE_PUBLIC_KEY）".into());
    };

    let raw = download_checked(manifest_url, MAX_MANIFEST_BYTES).await?;
    let manifest = verify_envelope_bytes(&raw, &pk)?;
    let key = current_desktop_target_key();
    let mut st = DesktopUpdateStatus::idle(&cur);
    st.configured = true;

    if compare_semver(&manifest.release_version, &cur) == Some(Ordering::Greater) {
        if let Some(target) = manifest.targets.get(key) {
            let use_delta = can_use_runtime_reuse_delta(target, install_dir);
            st.status = "available".into();
            st.available_version = Some(manifest.release_version.clone());
            st.available_tag = Some(manifest.tag.clone());
            st.size_bytes = Some(target.size_bytes);
            st.download_bytes = Some(if use_delta {
                target.delta.as_ref().map(|d| d.size_bytes).unwrap_or(target.size_bytes)
            } else {
                target.size_bytes
            });
            st.using_delta = use_delta;
        } else {
            st.status = "up_to_date".into();
        }
    } else {
        st.status = "up_to_date".into();
    }

    state.manifest = Some(manifest);
    state.status = Some(st.clone());
    Ok(st)
}

/// Download and verify the minimal applicable archive (uses `runtime-reuse` delta when local DLLs match,
/// falling back cleanly to the full archive if ineligible or if the delta download/hash fails).
pub async fn download_prepared_update(
    home: &Path,
    install_dir: Option<&Path>,
    manifest: &UpdateManifest,
    target: &UpdateTarget,
) -> Result<(PreparedUpdate, u64), String> {
    let updates_dir = home.join("updates").join(&manifest.release_version);
    std::fs::create_dir_all(&updates_dir).map_err(|e| format!("创建更新目录失败: {e}"))?;

    if can_use_runtime_reuse_delta(target, install_dir) {
        if let (Some(delta), Some(dir)) = (target.delta.as_ref(), install_dir) {
            if let Ok(url) = asset_url(&manifest.tag, &delta.file) {
                if let Ok(bytes) = download_checked(url, MAX_DESKTOP_ARCHIVE_BYTES).await {
                    let actual_sha = sha256_hex(&bytes);
                    if actual_sha.eq_ignore_ascii_case(delta.sha256.trim()) {
                        let archive_path = updates_dir.join(&delta.file);
                        if std::fs::write(&archive_path, &bytes).is_ok() {
                            return Ok((
                                PreparedUpdate {
                                    version: manifest.release_version.clone(),
                                    tag: manifest.tag.clone(),
                                    archive_path,
                                    sha256: actual_sha,
                                    using_delta: true,
                                    reuse_runtime_dir: Some(dir.to_path_buf()),
                                },
                                bytes.len() as u64,
                            ));
                        }
                    }
                }
            }
        }
    }

    // Full archive path (default & automatic fallback).
    let url = asset_url(&manifest.tag, &target.file)?;
    let bytes = download_checked(url, MAX_DESKTOP_ARCHIVE_BYTES).await?;
    let actual_sha = sha256_hex(&bytes);
    if !actual_sha.eq_ignore_ascii_case(target.sha256.trim()) {
        return Err("安装包 SHA-256 校验失败，已中止更新".into());
    }
    let archive_path = updates_dir.join(&target.file);
    std::fs::write(&archive_path, &bytes).map_err(|e| format!("保存安装包失败: {e}"))?;

    Ok((
        PreparedUpdate {
            version: manifest.release_version.clone(),
            tag: manifest.tag.clone(),
            archive_path,
            sha256: actual_sha,
            using_delta: false,
            reuse_runtime_dir: None,
        },
        bytes.len() as u64,
    ))
}

/// Copy the bundled installer script outside the app bundle and spawn it detached with
/// the actual install directory, `--wait-pid`, and `--relaunch`.
pub fn spawn_installer_handoff(prepared: &PreparedUpdate) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("定位当前程序失败: {e}"))?;
    let pid = std::process::id();
    let tmp_dir = std::env::temp_dir().join(format!("memobaton-updater-{pid}"));
    std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("创建临时更新目录失败: {e}"))?;

    #[cfg(target_os = "macos")]
    {
        let script_src = exe
            .parent()
            .and_then(|p| p.parent())
            .map(|contents| contents.join("Resources/install-macos.sh"))
            .ok_or_else(|| "无法定位内置 macOS 安装脚本".to_string())?;
        if !script_src.is_file() {
            return Err("当前安装缺少内置更新脚本 install-macos.sh".into());
        }
        let script_tmp = tmp_dir.join("install-macos.sh");
        std::fs::copy(&script_src, &script_tmp).map_err(|e| format!("复制更新脚本失败: {e}"))?;
        let mut cmd = std::process::Command::new("/bin/bash");
        cmd.arg(&script_tmp)
            .arg("--archive")
            .arg(&prepared.archive_path)
            .arg("--sha256")
            .arg(&prepared.sha256);
        if let Some(apps_dir) = current_install_dir() {
            cmd.arg("--applications").arg(apps_dir);
        }
        cmd.arg("--wait-pid")
            .arg(pid.to_string())
            .arg("--relaunch")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("启动更新脚本失败: {e}"))?;
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    {
        let script_src = exe
            .parent()
            .map(|dir| dir.join("install-windows.ps1"))
            .ok_or_else(|| "无法定位内置 Windows 安装脚本".to_string())?;
        if !script_src.is_file() {
            return Err("当前安装缺少内置更新脚本 install-windows.ps1".into());
        }
        let script_tmp = tmp_dir.join("install-windows.ps1");
        std::fs::copy(&script_src, &script_tmp).map_err(|e| format!("复制更新脚本失败: {e}"))?;
        let mut cmd = std::process::Command::new("powershell.exe");
        cmd.arg("-NoProfile")
            .arg("-ExecutionPolicy")
            .arg("Bypass")
            .arg("-File")
            .arg(&script_tmp)
            .arg("-Archive")
            .arg(&prepared.archive_path)
            .arg("-Sha256")
            .arg(&prepared.sha256);
        if let Some(programs_dir) = current_install_dir().and_then(|d| d.parent().map(Path::to_path_buf)) {
            cmd.arg("-ProgramsDir").arg(programs_dir);
        }
        if prepared.using_delta {
            if let Some(reuse_dir) = &prepared.reuse_runtime_dir {
                cmd.arg("-ReuseRuntimeDir").arg(reuse_dir);
            }
        }
        cmd.arg("-WaitPid")
            .arg(pid.to_string())
            .arg("-Relaunch")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("启动更新脚本失败: {e}"))?;
        return Ok(());
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (exe, tmp_dir, prepared);
        Err("当前平台请通过安装脚本或 Docker 升级".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use tokio::net::TcpListener;

    #[test]
    fn verify_manifest_and_semver() {
        assert_eq!(compare_semver("1.0.1", "1.0.0"), Some(Ordering::Greater));
        assert_eq!(compare_semver("v1.0.0", "1.0.0"), Some(Ordering::Equal));
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pk = hex::encode(kp.public_key().as_ref());

        let m = UpdateManifest {
            schema: 1,
            release_version: "1.0.1".into(),
            tag: "v1.0.1".into(),
            published_at: "2027-01-01T00:00:00Z".into(),
            notes: None,
            targets: BTreeMap::new(),
        };
        let payload = serde_json::to_string(&m).unwrap();
        let env = UpdateEnvelope {
            sha256: sha256_hex(payload.as_bytes()),
            signature: Some(hex::encode(kp.sign(payload.as_bytes()).as_ref())),
            payload,
        };
        let raw = serde_json::to_vec(&env).unwrap();
        let verified = verify_envelope_bytes(&raw, &pk).unwrap();
        assert_eq!(verified.release_version, "1.0.1");
    }

    #[test]
    fn runtime_reuse_verifies_local_dll_hashes() {
        let dir = std::env::temp_dir().join(format!("memobaton-rt-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("onnxruntime.dll"), b"dll-bytes").unwrap();
        let mut expected = BTreeMap::new();
        expected.insert("onnxruntime.dll".into(), sha256_hex(b"dll-bytes"));
        assert!(local_runtimes_match(&dir, &expected));

        expected.insert("onnxruntime.dll".into(), "0".repeat(64));
        assert!(!local_runtimes_match(&dir, &expected));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn check_preserves_active_update_states() {
        for active in ["downloading", "waiting_recording_stop", "restarting"] {
            let mut st = DesktopUpdaterState::default();
            let mut snap = DesktopUpdateStatus::idle("1.0.0");
            snap.status = active.into();
            snap.waiting_recording_stop = active == "waiting_recording_stop";
            st.status = Some(snap);
            let res = check_for_updates(&mut st, None).await.unwrap();
            assert_eq!(res.status, active);
            assert_eq!(res.waiting_recording_stop, active == "waiting_recording_stop");
        }
    }

    #[tokio::test]
    async fn download_prefers_delta_when_runtime_matches_and_falls_back_to_full() {
        let full_bytes = b"FULL-ARCHIVE-BYTES-0123456789".to_vec();
        let delta_bytes = b"SMALL-DELTA".to_vec();

        let router = Router::new()
            .route("/MemoBaton-windows-1.0.1-x64.zip", get({
                let b = full_bytes.clone();
                move || {
                    let b = b.clone();
                    async move { b }
                }
            }))
            .route("/delta-MemoBaton-windows-1.0.1-x64.zip", get({
                let b = delta_bytes.clone();
                move || {
                    let b = b.clone();
                    async move { b }
                }
            }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });

        std::env::set_var("MEMOBATON_UPDATE_ALLOW_LOOPBACK", "1");
        std::env::set_var("MEMOBATON_UPDATE_ASSET_BASE_URL", format!("http://{addr}"));

        let root = std::env::temp_dir().join(format!("memobaton-delta-dl-{}", std::process::id()));
        let home = root.join("home");
        let install_ok = root.join("install-ok");
        let install_bad = root.join("install-bad");
        std::fs::create_dir_all(&install_ok).unwrap();
        std::fs::create_dir_all(&install_bad).unwrap();
        std::fs::write(install_ok.join("onnxruntime.dll"), b"same-dll").unwrap();
        std::fs::write(install_bad.join("onnxruntime.dll"), b"old-dll").unwrap();

        let target = UpdateTarget {
            version: "1.0.1".into(),
            host_release: None,
            build: None,
            version_code: None,
            file: "MemoBaton-windows-1.0.1-x64.zip".into(),
            sha256: sha256_hex(&full_bytes),
            size_bytes: full_bytes.len() as u64,
            requires_restart: true,
            delta: Some(DeltaArtifact {
                from_version: None,
                from_sha256: None,
                file: "delta-MemoBaton-windows-1.0.1-x64.zip".into(),
                sha256: sha256_hex(&delta_bytes),
                size_bytes: delta_bytes.len() as u64,
                kind: "runtime-reuse".into(),
                runtime_hashes: BTreeMap::from([("onnxruntime.dll".into(), sha256_hex(b"same-dll"))]),
            }),
        };
        let manifest = UpdateManifest {
            schema: 1,
            release_version: "1.0.1".into(),
            tag: "v1.0.1".into(),
            published_at: "2027-01-02T00:00:00Z".into(),
            notes: None,
            targets: BTreeMap::new(),
        };

        // Matching local DLL -> actually downloads the smaller delta archive.
        let (prep_delta, dl_len) =
            download_prepared_update(&home, Some(&install_ok), &manifest, &target)
                .await
                .unwrap();
        assert!(prep_delta.using_delta);
        assert_eq!(dl_len, delta_bytes.len() as u64);
        assert_eq!(prep_delta.reuse_runtime_dir.as_deref(), Some(install_ok.as_path()));

        // Mismatched local DLL -> automatically downloads the full archive.
        let (prep_full, full_len) =
            download_prepared_update(&home, Some(&install_bad), &manifest, &target)
                .await
                .unwrap();
        assert!(!prep_full.using_delta);
        assert_eq!(full_len, full_bytes.len() as u64);
        assert!(prep_full.reuse_runtime_dir.is_none());

        std::env::remove_var("MEMOBATON_UPDATE_ALLOW_LOOPBACK");
        std::env::remove_var("MEMOBATON_UPDATE_ASSET_BASE_URL");
        task.abort();
        let _ = std::fs::remove_dir_all(&root);
    }
}

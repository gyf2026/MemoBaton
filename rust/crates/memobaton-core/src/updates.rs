//! Signed release update manifest verification and independent web/mobile bundle lifecycle.
//!
//! Reuses `ring::signature::ED25519`, `sha2::Sha256`, and `crate::resources` archive guards.
//! Zero custom update server or third-party dependencies required.

use crate::resources::{extract_archive_safely, validate_archive_entry_path};
use chrono::Utc;
use ring::signature::{UnparsedPublicKey, ED25519};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const MANIFEST_SCHEMA: u32 = 1;
pub const MAX_MANIFEST_BYTES: usize = 256_000;
pub const MAX_WEB_BUNDLE_BYTES: usize = 32 * 1024 * 1024;
pub const OFFICIAL_MANIFEST_URL: &str =
    "https://github.com/gyf2026/MemoBaton/releases/latest/download/update-manifest.json";
pub const OFFICIAL_RELEASE_DOWNLOAD_PREFIX: &str =
    "https://github.com/gyf2026/MemoBaton/releases/download/";
/// Built-in official Ed25519 public key (64 hex chars). Populated when the official signing key
/// is provisioned; can always be overridden via `MEMOBATON_UPDATE_PUBLIC_KEY`.
pub const OFFICIAL_UPDATE_PUBLIC_KEY: &str = match option_env!("MEMOBATON_UPDATE_PUBLIC_KEY") {
    Some(v) => v,
    None => "",
};

pub const ENV_MANIFEST_URL: &str = "MEMOBATON_UPDATE_MANIFEST_URL";
pub const ENV_PUBLIC_KEY: &str = "MEMOBATON_UPDATE_PUBLIC_KEY";
pub const ENV_ASSET_BASE_URL: &str = "MEMOBATON_UPDATE_ASSET_BASE_URL";
pub const ENV_ALLOW_LOOPBACK: &str = "MEMOBATON_UPDATE_ALLOW_LOOPBACK";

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebMeta {
    pub component: String,
    pub release_version: String,
    pub build: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebUpdateState {
    pub host_release: String,
    #[serde(default)]
    pub active_build: Option<String>,
    #[serde(default)]
    pub previous_build: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct WebServeRoots {
    pub active: Option<PathBuf>,
    pub previous: Option<PathBuf>,
    pub builtin: Option<PathBuf>,
    pub active_build: Option<String>,
}

pub fn allow_loopback_updates() -> bool {
    std::env::var(ENV_ALLOW_LOOPBACK)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

pub fn effective_manifest_url() -> Option<reqwest::Url> {
    let raw = std::env::var(ENV_MANIFEST_URL)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| OFFICIAL_MANIFEST_URL.to_string());
    let url = reqwest::Url::parse(&raw).ok()?;
    let ok_scheme = url.scheme() == "https"
        || (allow_loopback_updates()
            && url.scheme() == "http"
            && is_loopback_host(url.host_str().unwrap_or("")));
    if !ok_scheme
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url)
}

pub fn effective_public_key() -> Option<String> {
    let raw = std::env::var(ENV_PUBLIC_KEY)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| OFFICIAL_UPDATE_PUBLIC_KEY.to_string());
    if is_hex_len(&raw, 64) {
        Some(raw.to_ascii_lowercase())
    } else {
        None
    }
}

pub fn updates_configured() -> bool {
    effective_manifest_url().is_some() && effective_public_key().is_some()
}

pub fn is_official_release_redirect(url: &reqwest::Url) -> bool {
    if allow_loopback_updates() && is_loopback_host(url.host_str().unwrap_or("")) {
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

pub fn asset_download_url(tag: &str, file: &str) -> Result<reqwest::Url, String> {
    validate_safe_filename(file)?;
    if tag.is_empty()
        || tag.contains('/')
        || tag.contains('\\')
        || tag.contains("..")
        || tag.contains('?')
        || tag.contains('#')
    {
        return Err("无效的发行版标签".into());
    }
    if let Ok(base) = std::env::var(ENV_ASSET_BASE_URL) {
        let base = base.trim().trim_end_matches('/');
        if !base.is_empty() {
            let url = reqwest::Url::parse(&format!("{base}/{file}"))
                .map_err(|_| "无效的测试下载基地址".to_string())?;
            let ok = url.scheme() == "https"
                || (allow_loopback_updates()
                    && url.scheme() == "http"
                    && is_loopback_host(url.host_str().unwrap_or("")));
            if !ok {
                return Err("下载基地址必须使用 HTTPS".into());
            }
            return Ok(url);
        }
    }
    reqwest::Url::parse(&format!("{OFFICIAL_RELEASE_DOWNLOAD_PREFIX}{tag}/{file}"))
        .map_err(|_| "无法构造下载地址".to_string())
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1")
}

pub fn is_hex_len(s: &str, expected: usize) -> bool {
    s.len() == expected && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn validate_safe_filename(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 200
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
        || name.starts_with('.')
        || name.contains('?')
        || name.contains('#')
    {
        return Err(format!("非法更新文件名: {name}"));
    }
    validate_archive_entry_path(name).map_err(|e| e.to_string())?;
    Ok(())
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

pub fn is_valid_build_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 96
        && raw != "dev"
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn validate_manifest(manifest: &UpdateManifest) -> Result<(), String> {
    if manifest.schema != MANIFEST_SCHEMA {
        return Err(format!("不支持的更新清单版本: {}", manifest.schema));
    }
    if parse_semver(&manifest.release_version).is_none() {
        return Err("更新清单发行版本号无效".into());
    }
    if manifest.tag.is_empty()
        || manifest.tag.contains('/')
        || manifest.tag.contains("..")
        || manifest.tag.contains('\\')
    {
        return Err("更新清单标签无效".into());
    }
    for (name, target) in &manifest.targets {
        if name.is_empty() || name.len() > 64 {
            return Err("更新目标名无效".into());
        }
        validate_safe_filename(&target.file)?;
        if !is_hex_len(&target.sha256, 64) {
            return Err(format!("更新目标 {name} 的 SHA-256 无效"));
        }
        if let Some(build) = &target.build {
            if !is_valid_build_id(build) {
                return Err(format!("更新目标 {name} 的构建号无效"));
            }
        }
        if let Some(delta) = &target.delta {
            if !delta.file.starts_with("delta-") {
                return Err(format!("增量包文件名必须以 delta- 开头: {}", delta.file));
            }
            validate_safe_filename(&delta.file)?;
            if !is_hex_len(&delta.sha256, 64) {
                return Err(format!("增量包 {name} 的 SHA-256 无效"));
            }
            if !matches!(delta.kind.as_str(), "runtime-reuse" | "bsdiff") {
                return Err(format!("不支持的增量类型: {}", delta.kind));
            }
            if delta.kind == "runtime-reuse" {
                if delta.runtime_hashes.is_empty() {
                    return Err(format!("运行库复用增量包 {name} 缺少 runtime_hashes"));
                }
                for (dll, hash) in &delta.runtime_hashes {
                    validate_safe_filename(dll)?;
                    if !is_hex_len(hash, 64) {
                        return Err(format!("运行库复用摘要无效: {dll}"));
                    }
                }
            } else if delta.from_version.as_deref().and_then(parse_semver).is_none() {
                return Err("bsdiff 增量包缺少有效的基线版本号".into());
            }
            if let Some(from_ver) = &delta.from_version {
                if parse_semver(from_ver).is_none() {
                    return Err(format!("增量基线版本无效: {from_ver}"));
                }
            }
            if let Some(from_sha) = &delta.from_sha256 {
                if !is_hex_len(from_sha, 64) {
                    return Err("增量基线 SHA-256 无效".into());
                }
            }
        }
    }
    Ok(())
}

/// Verify an Ed25519-signed `UpdateEnvelope` and return the validated `UpdateManifest`.
pub fn verify_envelope(envelope: &UpdateEnvelope, public_key_hex: &str) -> Result<UpdateManifest, String> {
    if !is_hex_len(public_key_hex, 64) {
        return Err("更新公钥格式无效".into());
    }
    let bytes = envelope.payload.as_bytes();
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err("更新清单体积超出限制".into());
    }
    let actual_sha = sha256_hex(bytes);
    if !actual_sha.eq_ignore_ascii_case(envelope.sha256.trim()) {
        return Err("更新清单摘要校验失败".into());
    }
    let sig_hex = envelope
        .signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "更新清单缺少签名".to_string())?;
    let pk = hex::decode(public_key_hex).map_err(|_| "更新公钥解码失败".to_string())?;
    let sig = hex::decode(sig_hex).map_err(|_| "更新签名解码失败".to_string())?;
    UnparsedPublicKey::new(&ED25519, pk)
        .verify(bytes, &sig)
        .map_err(|_| "更新清单 Ed25519 验签失败".to_string())?;

    let manifest: UpdateManifest =
        serde_json::from_slice(bytes).map_err(|_| "更新清单 JSON 格式无效".to_string())?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

pub fn verify_envelope_bytes(raw: &[u8], public_key_hex: &str) -> Result<UpdateManifest, String> {
    if raw.len() > MAX_MANIFEST_BYTES {
        return Err("更新清单文件过大".into());
    }
    let envelope: UpdateEnvelope =
        serde_json::from_slice(raw).map_err(|_| "更新清单信封格式无效".to_string())?;
    verify_envelope(&envelope, public_key_hex)
}

pub fn read_web_meta(dir: &Path) -> Option<WebMeta> {
    let raw = std::fs::read(dir.join("web-meta.json")).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn web_updates_dir(data_dir: &Path, component: &str) -> PathBuf {
    data_dir.join("web-updates").join(component)
}

fn read_web_state(data_dir: &Path, component: &str) -> Option<WebUpdateState> {
    let raw = std::fs::read(web_updates_dir(data_dir, component).join("state.json")).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_web_state(data_dir: &Path, component: &str, state: &WebUpdateState) -> Result<(), String> {
    let base = web_updates_dir(data_dir, component);
    std::fs::create_dir_all(&base).map_err(|e| format!("创建网页更新目录失败: {e}"))?;
    let tmp = base.join("state.json.tmp");
    let final_path = base.join("state.json");
    let bytes = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, bytes).map_err(|e| format!("写入网页更新状态失败: {e}"))?;
    std::fs::rename(&tmp, &final_path).map_err(|e| format!("切换网页更新状态失败: {e}"))?;
    Ok(())
}

/// Resolve the active, previous (for cached hashed assets), and builtin static web roots.
/// An override is only honored when its recorded `host_release` matches the running host release,
/// so upgrading the host binary never gets shadowed by an older web override.
pub fn resolve_web_roots(
    data_dir: &Path,
    component: &str,
    builtin_dir: Option<&Path>,
    current_release_version: &str,
) -> WebServeRoots {
    let builtin = builtin_dir.map(Path::to_path_buf);
    let builtin_build = builtin_dir.and_then(read_web_meta).map(|m| m.build);

    if let Some(state) = read_web_state(data_dir, component) {
        if state.host_release == current_release_version {
            let builds_dir = web_updates_dir(data_dir, component).join("builds");
            let active = state
                .active_build
                .as_deref()
                .filter(|b| is_valid_build_id(b))
                .map(|b| builds_dir.join(b))
                .filter(|p| p.join("index.html").is_file());
            if active.is_some() {
                let previous = state
                    .previous_build
                    .as_deref()
                    .filter(|b| is_valid_build_id(b))
                    .map(|b| builds_dir.join(b))
                    .filter(|p| p.is_dir());
                return WebServeRoots {
                    active,
                    previous,
                    builtin,
                    active_build: state.active_build,
                };
            }
        }
    }

    WebServeRoots {
        active: None,
        previous: None,
        builtin,
        active_build: builtin_build,
    }
}

/// Non-mutating writability check safe to call during status reads.
pub fn is_web_updates_writable(data_dir: &Path) -> bool {
    let dir = data_dir.join("web-updates");
    let target = if dir.exists() { dir.as_path() } else { data_dir };
    std::fs::metadata(target)
        .map(|m| m.is_dir() && !m.permissions().readonly())
        .unwrap_or(false)
}

/// Verify and install a `web` or `mobile` static bundle into `<data_dir>/web-updates/<component>/`.
/// Keeps the previous active build directory so open tabs can still load their hashed assets.
pub fn install_web_bundle(
    data_dir: &Path,
    component: &str,
    current_release_version: &str,
    target: &UpdateTarget,
    archive_bytes: &[u8],
) -> Result<WebMeta, String> {
    if !matches!(component, "web" | "mobile") {
        return Err("不支持的网页组件类型".into());
    }
    if target.host_release.as_deref() != Some(current_release_version) {
        return Err("网页包与当前宿主发行版不匹配".into());
    }
    let expected_build = target
        .build
        .as_deref()
        .filter(|b| is_valid_build_id(b))
        .ok_or_else(|| "网页包缺少有效构建号".to_string())?;
    if archive_bytes.len() > MAX_WEB_BUNDLE_BYTES {
        return Err("网页包体积超出限制".into());
    }
    let actual_sha = sha256_hex(archive_bytes);
    if !actual_sha.eq_ignore_ascii_case(target.sha256.trim()) {
        return Err("网页包 SHA-256 校验失败".into());
    }

    let base = web_updates_dir(data_dir, component);
    let mut rnd = [0u8; 6];
    let _ = getrandom::getrandom(&mut rnd);
    let stage = base.join("staging").join(hex::encode(rnd));
    let builds = base.join("builds");
    std::fs::create_dir_all(&stage).map_err(|e| format!("创建暂存目录失败: {e}"))?;
    std::fs::create_dir_all(&builds).map_err(|e| format!("创建网页版本目录失败: {e}"))?;

    let cleanup = |p: &Path| {
        let _ = std::fs::remove_dir_all(p);
    };

    let archive_path = stage.join("bundle.zip");
    if let Err(e) = std::fs::write(&archive_path, archive_bytes) {
        cleanup(&stage);
        return Err(format!("写入网页暂存包失败: {e}"));
    }

    let unpack_dir = stage.join("unpacked");
    if let Err(e) = extract_archive_safely(&archive_path, &target.file, &unpack_dir) {
        cleanup(&stage);
        return Err(format!("解压网页包失败: {e}"));
    }
    let _ = std::fs::remove_file(&archive_path);

    if !unpack_dir.join("index.html").is_file() {
        cleanup(&stage);
        return Err("网页包缺少 index.html".into());
    }
    let meta = match read_web_meta(&unpack_dir) {
        Some(m) => m,
        None => {
            cleanup(&stage);
            return Err("网页包缺少 web-meta.json".into());
        }
    };
    if meta.component != component
        || meta.release_version != current_release_version
        || meta.build != expected_build
    {
        cleanup(&stage);
        return Err("网页包元数据与清单不匹配".into());
    }

    let dest = builds.join(expected_build);
    if dest.exists() {
        let _ = std::fs::remove_dir_all(&dest);
    }
    if let Err(e) = std::fs::rename(&unpack_dir, &dest) {
        cleanup(&stage);
        return Err(format!("切换网页版本目录失败: {e}"));
    }
    cleanup(&stage);

    let prev = read_web_state(data_dir, component)
        .filter(|s| s.host_release == current_release_version)
        .and_then(|s| s.active_build)
        .filter(|b| b != expected_build && is_valid_build_id(b));

    let next_state = WebUpdateState {
        host_release: current_release_version.to_string(),
        active_build: Some(expected_build.to_string()),
        previous_build: prev.clone(),
        updated_at: Utc::now().to_rfc3339(),
    };
    write_web_state(data_dir, component, &next_state)?;

    // Prune older builds beyond active and previous.
    if let Ok(entries) = std::fs::read_dir(&builds) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name != expected_build && prev.as_deref() != Some(name.as_str()) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::process::Command;

    fn make_keypair() -> (Ed25519KeyPair, String) {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pk_hex = hex::encode(kp.public_key().as_ref());
        (kp, pk_hex)
    }

    fn sign_manifest(kp: &Ed25519KeyPair, manifest: &UpdateManifest) -> UpdateEnvelope {
        let payload = serde_json::to_string(manifest).unwrap();
        let sha256 = sha256_hex(payload.as_bytes());
        let signature = hex::encode(kp.sign(payload.as_bytes()).as_ref());
        UpdateEnvelope {
            payload,
            sha256,
            signature: Some(signature),
        }
    }

    fn sample_manifest() -> UpdateManifest {
        let mut targets = BTreeMap::new();
        targets.insert(
            "web".into(),
            UpdateTarget {
                version: "1.0.0".into(),
                host_release: Some("1.0.0".into()),
                build: Some("1.0.0-abc12345".into()),
                version_code: None,
                file: "memobaton-web-1.0.0-abc12345.zip".into(),
                sha256: "a".repeat(64),
                size_bytes: 1234,
                requires_restart: false,
                delta: None,
            },
        );
        UpdateManifest {
            schema: 1,
            release_version: "1.0.0".into(),
            tag: "v1.0.0".into(),
            published_at: "2027-01-01T00:00:00Z".into(),
            notes: Some("Initial 1.0.0".into()),
            targets,
        }
    }

    #[test]
    fn semver_comparison_works() {
        assert_eq!(compare_semver("1.0.0", "0.1.0"), Some(Ordering::Greater));
        assert_eq!(compare_semver("v1.0.0", "1.0.0"), Some(Ordering::Equal));
        assert_eq!(compare_semver("1.0.1", "1.1.0"), Some(Ordering::Less));
        assert_eq!(compare_semver("dev", "1.0.0"), None);
    }

    #[test]
    fn envelope_verify_accepts_valid_and_rejects_tampering() {
        let (kp, pk) = make_keypair();
        let env = sign_manifest(&kp, &sample_manifest());
        let parsed = verify_envelope(&env, &pk).unwrap();
        assert_eq!(parsed.release_version, "1.0.0");

        let mut tampered = env.clone();
        tampered.payload = tampered.payload.replace("1.0.0", "9.9.9");
        assert!(verify_envelope(&tampered, &pk).is_err());

        let (_, wrong_pk) = make_keypair();
        assert!(verify_envelope(&env, &wrong_pk).is_err());
    }

    #[test]
    fn manifest_rejects_bad_delta_filename() {
        let (kp, pk) = make_keypair();
        let mut m = sample_manifest();
        m.targets.insert(
            "windows-x64".into(),
            UpdateTarget {
                version: "1.0.1".into(),
                host_release: None,
                build: None,
                version_code: None,
                file: "MemoBaton-windows-1.0.1-x64.zip".into(),
                sha256: "b".repeat(64),
                size_bytes: 100,
                requires_restart: true,
                delta: Some(DeltaArtifact {
                    from_version: Some("1.0.0".into()),
                    from_sha256: None,
                    file: "MemoBaton-windows-1.0.1-small.zip".into(), // must start with delta-
                    sha256: "c".repeat(64),
                    size_bytes: 10,
                    kind: "runtime-reuse".into(),
                    runtime_hashes: BTreeMap::from([("onnxruntime.dll".into(), "d".repeat(64))]),
                }),
            },
        );
        let env = sign_manifest(&kp, &m);
        assert!(verify_envelope(&env, &pk).is_err());
    }

    fn build_test_zip(files: &[(&str, &str)]) -> Vec<u8> {
        let tmp = std::env::temp_dir().join(format!(
            "memobaton-web-zip-test-{}-{}",
            std::process::id(),
            rand_u64()
        ));
        let src = tmp.join("src");
        std::fs::create_dir_all(src.join("assets")).unwrap();
        for (name, body) in files {
            let p = src.join(name);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(p, body).unwrap();
        }
        let zip_path = tmp.join("bundle.zip");
        let status = Command::new("zip")
            .arg("-qr")
            .arg(&zip_path)
            .arg(".")
            .current_dir(&src)
            .status()
            .expect("zip command required for test");
        assert!(status.success());
        let bytes = std::fs::read(&zip_path).unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
        bytes
    }

    fn rand_u64() -> u64 {
        let mut b = [0u8; 8];
        getrandom::getrandom(&mut b).unwrap();
        u64::from_le_bytes(b)
    }

    #[test]
    fn web_bundle_install_keeps_previous_and_respects_host_release() {
        let tmp = std::env::temp_dir().join(format!(
            "memobaton-web-install-test-{}-{}",
            std::process::id(),
            rand_u64()
        ));
        let data_dir = tmp.join("data");
        let builtin = tmp.join("builtin");
        std::fs::create_dir_all(&builtin).unwrap();
        std::fs::write(builtin.join("index.html"), "<html>builtin</html>").unwrap();

        let z1 = build_test_zip(&[
            ("index.html", "<html>v1</html>"),
            ("assets/a.js", "console.log(1)"),
            (
                "web-meta.json",
                r#"{"component":"web","release_version":"1.0.0","build":"1.0.0-b1"}"#,
            ),
        ]);
        let t1 = UpdateTarget {
            version: "1.0.0".into(),
            host_release: Some("1.0.0".into()),
            build: Some("1.0.0-b1".into()),
            version_code: None,
            file: "memobaton-web-1.0.0-b1.zip".into(),
            sha256: sha256_hex(&z1),
            size_bytes: z1.len() as u64,
            requires_restart: false,
            delta: None,
        };
        install_web_bundle(&data_dir, "web", "1.0.0", &t1, &z1).unwrap();

        let z2 = build_test_zip(&[
            ("index.html", "<html>v2</html>"),
            ("assets/b.js", "console.log(2)"),
            (
                "web-meta.json",
                r#"{"component":"web","release_version":"1.0.0","build":"1.0.0-b2"}"#,
            ),
        ]);
        let t2 = UpdateTarget {
            version: "1.0.0".into(),
            host_release: Some("1.0.0".into()),
            build: Some("1.0.0-b2".into()),
            version_code: None,
            file: "memobaton-web-1.0.0-b2.zip".into(),
            sha256: sha256_hex(&z2),
            size_bytes: z2.len() as u64,
            requires_restart: false,
            delta: None,
        };
        install_web_bundle(&data_dir, "web", "1.0.0", &t2, &z2).unwrap();

        let roots = resolve_web_roots(&data_dir, "web", Some(&builtin), "1.0.0");
        assert_eq!(roots.active_build.as_deref(), Some("1.0.0-b2"));
        assert!(roots.active.unwrap().join("assets/b.js").is_file());
        assert!(roots.previous.unwrap().join("assets/a.js").is_file());

        // Host upgrade to 1.0.1 must NOT let 1.0.0 override shadow new builtin UI.
        let upgraded = resolve_web_roots(&data_dir, "web", Some(&builtin), "1.0.1");
        assert!(upgraded.active.is_none());
        assert_eq!(upgraded.builtin.as_deref(), Some(builtin.as_path()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn web_bundle_rejects_hash_mismatch() {
        let tmp = std::env::temp_dir().join(format!(
            "memobaton-web-badhash-{}-{}",
            std::process::id(),
            rand_u64()
        ));
        let z1 = build_test_zip(&[
            ("index.html", "<html>v1</html>"),
            (
                "web-meta.json",
                r#"{"component":"web","release_version":"1.0.0","build":"1.0.0-b1"}"#,
            ),
        ]);
        let bad = UpdateTarget {
            version: "1.0.0".into(),
            host_release: Some("1.0.0".into()),
            build: Some("1.0.0-b1".into()),
            version_code: None,
            file: "memobaton-web-1.0.0-b1.zip".into(),
            sha256: "0".repeat(64),
            size_bytes: z1.len() as u64,
            requires_restart: false,
            delta: None,
        };
        assert!(install_web_bundle(&tmp.join("data"), "web", "1.0.0", &bad, &z1).is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

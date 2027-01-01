//! Client connection config template generator (zero plaintext token handling).
//!
//! All target backend URLs are validated with [`crate::stdio::validate_url`]
//! (loopback or private LAN HTTP, or HTTPS, ending in `/mcp`, no query/fragment/userinfo).
//! Generated snippets never read `MEMOBATON_TOKEN` from the process environment
//! and never embed plaintext Bearer tokens.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const SERVER_NAME: &str = "memobaton";
pub const TOKEN_ENV: &str = "MEMOBATON_TOKEN";
pub const PROBE_TOOL: &str = "get_my_permissions";

/// Read-only tools suitable for auto-approval in clients that support it (e.g. Kiro).
pub const READ_TOOLS: &[&str] = &[
    "get_my_permissions",
    "get_status",
    "list_sources",
    "query_facts",
    "recall",
    "resolve_entity",
    "get_evidence",
    "get_handoff",
    "list_project_history",
    "list_agent_conversations",
    "list_changes",
    "list_todos",
    "search_transcript",
    "get_conversation",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientInfo {
    pub id: String,
    pub label: String,
    pub category: String,
    pub format: String,
    pub transports: Vec<String>,
    pub default_transport: String,
    pub config_path: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RenderedConfig {
    pub client: String,
    pub label: String,
    pub transport: String,
    pub format: String,
    pub mcp_url: String,
    pub api_base_url: String,
    pub config_path: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdio_config: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deeplink: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub python_snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curl_snippet: Option<String>,
    pub env_var: String,
    pub env_setup_posix: String,
    pub env_setup_powershell: String,
    pub auth_note: String,
    pub probe_tool: String,
    pub notes: Vec<String>,
}

const SUPPORTED_ORDER: &[&str] = &[
    "codex",
    "claude_desktop",
    "claude_code",
    "cursor",
    "kiro",
    "windsurf",
    "openclaw",
    "skill_http",
];

fn normalize_client_id(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "skill_agent" | "skill" | "http_skill" => "skill_http".to_string(),
        other => other.to_string(),
    }
}

fn client_info_for(id: &str) -> Option<ClientInfo> {
    let info = match id {
        "codex" => ClientInfo {
            id: "codex".into(),
            label: "Codex".into(),
            category: "cli".into(),
            format: "toml".into(),
            transports: vec!["http".into(), "stdio".into()],
            default_transport: "http".into(),
            config_path: "~/.codex/config.toml (Windows: %USERPROFILE%\\.codex\\config.toml; override: CODEX_HOME/config.toml)".into(),
            description: "Codex CLI / desktop TOML MCP configuration (HTTP or local stdio bridge).".into(),
        },
        "claude_desktop" => ClientInfo {
            id: "claude_desktop".into(),
            label: "Claude Desktop".into(),
            category: "desktop".into(),
            format: "json".into(),
            transports: vec!["stdio".into()],
            default_transport: "stdio".into(),
            config_path: "~/Library/Application Support/Claude/claude_desktop_config.json (Windows: %APPDATA%\\Claude\\claude_desktop_config.json; Linux: ~/.config/Claude/claude_desktop_config.json)".into(),
            description: "Claude Desktop JSON mcpServers config using the local memobaton-server stdio bridge.".into(),
        },
        "claude_code" => ClientInfo {
            id: "claude_code".into(),
            label: "Claude Code".into(),
            category: "cli".into(),
            format: "json".into(),
            transports: vec!["http".into(), "stdio".into()],
            default_transport: "http".into(),
            config_path: "~/.claude.json (Windows: %USERPROFILE%\\.claude.json; override: CLAUDE_CONFIG_DIR/.claude.json)".into(),
            description: "Claude Code JSON config, local stdio config, and CLI `claude mcp add` snippet.".into(),
        },
        "cursor" => ClientInfo {
            id: "cursor".into(),
            label: "Cursor".into(),
            category: "ide".into(),
            format: "json".into(),
            transports: vec!["http".into(), "stdio".into()],
            default_transport: "http".into(),
            config_path: "~/.cursor/mcp.json (Windows: %USERPROFILE%\\.cursor\\mcp.json)".into(),
            description: "Cursor IDE MCP JSON configuration (HTTP or local stdio bridge) and deeplink.".into(),
        },
        "kiro" => ClientInfo {
            id: "kiro".into(),
            label: "Kiro".into(),
            category: "ide".into(),
            format: "json".into(),
            transports: vec!["http".into(), "stdio".into()],
            default_transport: "http".into(),
            config_path: "~/.kiro/settings/mcp.json (Windows: %USERPROFILE%\\.kiro\\settings\\mcp.json)".into(),
            description: "Kiro IDE MCP JSON configuration with read-only autoApprove list.".into(),
        },
        "windsurf" => ClientInfo {
            id: "windsurf".into(),
            label: "Windsurf".into(),
            category: "ide".into(),
            format: "json".into(),
            transports: vec!["http".into(), "stdio".into()],
            default_transport: "http".into(),
            config_path: "~/.codeium/windsurf/mcp_config.json (Windows: %USERPROFILE%\\.codeium\\windsurf\\mcp_config.json)".into(),
            description: "Windsurf MCP JSON configuration (serverUrl HTTP or local stdio bridge).".into(),
        },
        "openclaw" => ClientInfo {
            id: "openclaw".into(),
            label: "OpenClaw".into(),
            category: "agent".into(),
            format: "json".into(),
            transports: vec!["http".into(), "stdio".into()],
            default_transport: "http".into(),
            config_path: "OpenClaw MCP configuration (mcpServers JSON)".into(),
            description: "OpenClaw Agent JSON mcpServers configuration (Streamable HTTP or local stdio bridge).".into(),
        },
        "skill_http" => ClientInfo {
            id: "skill_http".into(),
            label: "Skill HTTP API".into(),
            category: "http".into(),
            format: "shell".into(),
            transports: vec!["http".into()],
            default_transport: "http".into(),
            config_path: "skills/memobaton-http/SKILL.md".into(),
            description: "Stateless HTTP Skill API snippets using curl, Python stdlib, and MEMOBATON_TOKEN env setup.".into(),
        },
        _ => return None,
    };
    Some(info)
}

/// Return metadata for all supported client configuration generators.
pub fn supported_clients() -> Vec<ClientInfo> {
    SUPPORTED_ORDER
        .iter()
        .filter_map(|id| client_info_for(id))
        .collect()
}

/// Render a token-free connection template for a single client and backend MCP URL.
///
/// `url` must pass [`crate::stdio::validate_url`] (HTTPS, loopback or private LAN HTTP ending in `/mcp`).
pub fn render_client_config(
    client: &str,
    url: &str,
    transport: Option<&str>,
) -> Result<RenderedConfig, String> {
    let validated = crate::stdio::validate_url(url).map_err(|e| e.to_string())?;
    let mcp_url = validated.to_string();
    let api_base_url = skill_api_base(&mcp_url);

    let normalized_client = normalize_client_id(client);
    let info = client_info_for(&normalized_client)
        .ok_or_else(|| format!("unsupported client: {client}"))?;

    let chosen_transport = match transport {
        Some(raw) => raw.trim().to_ascii_lowercase(),
        None => info.default_transport.clone(),
    };
    if !info.transports.iter().any(|t| t == &chosen_transport) {
        return Err(format!(
            "unsupported transport '{}' for client '{}' (supported: {})",
            chosen_transport,
            info.id,
            info.transports.join(", ")
        ));
    }

    let token_placeholder = format!("${{{TOKEN_ENV}}}");
    let auth_header = format!("Bearer {token_placeholder}");
    let env_setup_posix = format!("export {TOKEN_ENV}=\"<paste-token-here>\"");
    let env_setup_powershell = format!("$env:{TOKEN_ENV} = \"<paste-token-here>\"");
    let auth_note = format!(
        "No token is read or embedded. Set {TOKEN_ENV} in your client environment/secret store, or use OAuth 2.0 where the client supports it."
    );
    let common_notes = vec![
        format!("Export {TOKEN_ENV} locally before launching the client; never paste plaintext tokens into shared chats or version control."),
        format!("Call `{PROBE_TOOL}` on first connect and on policy updates (`initialize` / `_memobaton_update` / 403), then apply active sync_policy directly without re-asking. Pass `project_id` and/or `repo`/`workspace_path` plus `session_title` when reporting project work; redact concrete secrets as `[REDACTED]` instead of skipping sessions. Never write test dialogues."),
    ];

    let stdio_json = pretty_json(&json!({
        "mcpServers": {
            SERVER_NAME: stdio_json_entry(&mcp_url)
        }
    }));

    let mut rendered = RenderedConfig {
        client: info.id.clone(),
        label: info.label.clone(),
        transport: chosen_transport.clone(),
        format: info.format.clone(),
        mcp_url: mcp_url.clone(),
        api_base_url: api_base_url.clone(),
        config_path: info.config_path.clone(),
        content: String::new(),
        cli_command: None,
        stdio_config: None,
        deeplink: None,
        python_snippet: None,
        curl_snippet: None,
        env_var: TOKEN_ENV.to_string(),
        env_setup_posix,
        env_setup_powershell,
        auth_note,
        probe_tool: PROBE_TOOL.to_string(),
        notes: common_notes,
    };

    match info.id.as_str() {
        "codex" => {
            let stdio_toml = codex_stdio_toml(&mcp_url);
            rendered.stdio_config = Some(stdio_toml.clone());
            if chosen_transport == "stdio" {
                rendered.content = stdio_toml;
                rendered.cli_command = Some(format!(
                    "codex mcp add {SERVER_NAME} -- memobaton-server stdio --url {}",
                    shell_quote(&mcp_url)
                ));
            } else {
                rendered.content = codex_http_toml(&mcp_url);
                rendered.cli_command = Some(format!(
                    "codex mcp add {SERVER_NAME} --url {} --bearer-token-env-var {TOKEN_ENV}",
                    shell_quote(&mcp_url)
                ));
            }
            rendered.notes.push(
                "For remote HTTPS backends, Codex can also authenticate via OAuth instead of a static bearer token env var.".into(),
            );
        }
        "claude_desktop" => {
            rendered.content = stdio_json.clone();
            rendered.stdio_config = Some(stdio_json);
            rendered.notes.push(
                "Claude Desktop launches `memobaton-server stdio` directly; ensure `memobaton-server` is on PATH or replace with its full binary path.".into(),
            );
            rendered.notes.push(
                "If Claude Desktop does not expand `${MEMOBATON_TOKEN}` in its JSON `env` map, remove the `env` block and supply MEMOBATON_TOKEN from the launch environment/secret manager.".into(),
            );
        }
        "claude_code" => {
            rendered.stdio_config = Some(stdio_json.clone());
            if chosen_transport == "stdio" {
                rendered.content = stdio_json;
                rendered.cli_command = Some(format!(
                    "claude mcp add --scope user --transport stdio {SERVER_NAME} -- memobaton-server stdio --url {}",
                    shell_quote(&mcp_url)
                ));
            } else {
                let entry = json!({
                    "type": "http",
                    "url": mcp_url,
                    "headers": {
                        "Authorization": auth_header
                    }
                });
                rendered.content = pretty_json(&json!({
                    "mcpServers": {
                        SERVER_NAME: entry
                    }
                }));
                rendered.cli_command = Some(format!(
                    "claude mcp add --scope user --transport http {SERVER_NAME} {} --header \"Authorization: Bearer ${TOKEN_ENV}\"",
                    shell_quote(&mcp_url),
                ));
            }
            rendered.notes.push(
                "For remote HTTPS backends, Claude Code also supports OAuth login when configured on the server.".into(),
            );
        }
        "cursor" => {
            rendered.stdio_config = Some(stdio_json.clone());
            if chosen_transport == "stdio" {
                rendered.content = stdio_json;
            } else {
                let entry = json!({
                    "url": mcp_url,
                    "headers": {
                        "Authorization": auth_header
                    }
                });
                rendered.content = pretty_json(&json!({
                    "mcpServers": {
                        SERVER_NAME: entry
                    }
                }));
                let b64 = BASE64_STANDARD.encode(compact_json(&entry).as_bytes());
                rendered.deeplink = Some(format!(
                    "cursor://anysphere.cursor-deeplink/mcp/install?name={SERVER_NAME}&config={}",
                    percent_encode(&b64)
                ));
            }
        }
        "kiro" => {
            rendered.stdio_config = Some(stdio_json.clone());
            if chosen_transport == "stdio" {
                let mut entry = stdio_json_entry(&mcp_url);
                entry["disabled"] = json!(false);
                entry["autoApprove"] = json!(READ_TOOLS);
                rendered.content = pretty_json(&json!({
                    "mcpServers": {
                        SERVER_NAME: entry
                    }
                }));
            } else {
                let entry = json!({
                    "url": mcp_url,
                    "headers": {
                        "Authorization": auth_header
                    },
                    "disabled": false,
                    "autoApprove": READ_TOOLS
                });
                rendered.content = pretty_json(&json!({
                    "mcpServers": {
                        SERVER_NAME: entry
                    }
                }));
                let query = format!(
                    "name={}&config={}",
                    percent_encode(SERVER_NAME),
                    percent_encode(&compact_json(&entry))
                );
                rendered.deeplink = Some(format!("https://kiro.dev/launch/mcp/add?{query}"));
            }
        }
        "windsurf" => {
            rendered.stdio_config = Some(stdio_json.clone());
            if chosen_transport == "stdio" {
                rendered.content = stdio_json;
            } else {
                let entry = json!({
                    "serverUrl": mcp_url,
                    "headers": {
                        "Authorization": auth_header
                    }
                });
                rendered.content = pretty_json(&json!({
                    "mcpServers": {
                        SERVER_NAME: entry
                    }
                }));
            }
        }
        "openclaw" => {
            rendered.stdio_config = Some(stdio_json.clone());
            if chosen_transport == "stdio" {
                rendered.content = stdio_json;
            } else {
                let entry = json!({
                    "url": mcp_url,
                    "transport": "streamable-http",
                    "headers": {
                        "Authorization": auth_header
                    }
                });
                rendered.content = pretty_json(&json!({
                    "mcpServers": {
                        SERVER_NAME: entry
                    }
                }));
            }
        }
        "skill_http" => {
            let curl = skill_curl_snippet(&api_base_url);
            let python = skill_python_snippet(&api_base_url);
            rendered.curl_snippet = Some(curl.clone());
            rendered.python_snippet = Some(python.clone());
            rendered.content = format!(
                "# 1) Environment setup (do not commit or echo your token)\n{}\n\n# 2) Probe permissions with curl\n{}\n\n# 3) Python stdlib example\n{}",
                rendered.env_setup_posix, curl, python
            );
            rendered.notes.push(
                "Skill HTTP clients call stateless endpoints under `/api/skill/tools/<tool_name>` with `Authorization: Bearer $MEMOBATON_TOKEN`.".into(),
            );
        }
        other => return Err(format!("unsupported client: {other}")),
    }

    Ok(rendered)
}

/// Render default templates for all supported clients for a single backend MCP URL.
pub fn render_all_templates(url: &str) -> Result<Vec<RenderedConfig>, String> {
    // Fail fast on URL validation before iterating.
    crate::stdio::validate_url(url).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(SUPPORTED_ORDER.len());
    for id in SUPPORTED_ORDER {
        out.push(render_client_config(id, url, None)?);
    }
    Ok(out)
}

fn skill_api_base(mcp_url: &str) -> String {
    let base = mcp_url.strip_suffix("/mcp").unwrap_or(mcp_url);
    format!("{base}/api/skill")
}

fn stdio_json_entry(mcp_url: &str) -> Value {
    json!({
        "command": "memobaton-server",
        "args": ["stdio", "--url", mcp_url],
        "env": {
            TOKEN_ENV: format!("${{{TOKEN_ENV}}}")
        }
    })
}

fn codex_http_toml(mcp_url: &str) -> String {
    format!(
        "[mcp_servers.{SERVER_NAME}]\nurl = {}\nbearer_token_env_var = \"{TOKEN_ENV}\"\n",
        json!(mcp_url)
    )
}

fn codex_stdio_toml(mcp_url: &str) -> String {
    format!(
        "[mcp_servers.{SERVER_NAME}]\ncommand = \"memobaton-server\"\nargs = [\"stdio\", \"--url\", {}]\nenv_vars = [\"{TOKEN_ENV}\"]\n",
        json!(mcp_url)
    )
}

fn skill_curl_snippet(api_base_url: &str) -> String {
    let probe_url = format!("{api_base_url}/tools/{PROBE_TOOL}");
    format!(
        "curl -sS -X POST {} \\\n  -H \"Authorization: Bearer ${{{TOKEN_ENV}}}\" \\\n  -H \"Content-Type: application/json\" \\\n  -d '{{\"lang\":\"zh\"}}'",
        shell_quote(&probe_url)
    )
}

fn skill_python_snippet(api_base_url: &str) -> String {
    let probe_url = format!("{api_base_url}/tools/{PROBE_TOOL}");
    format!(
        r#"import json, os, urllib.request

token = os.environ["{TOKEN_ENV}"]
req = urllib.request.Request(
    {url_lit},
    data=json.dumps({{"lang": "zh"}}).encode("utf-8"),
    headers={{
        "Authorization": f"Bearer {{token}}",
        "Content-Type": "application/json",
    }},
    method="POST",
)
with urllib.request.urlopen(req, timeout=30) as resp:
    print(json.dumps(json.loads(resp.read().decode("utf-8")), ensure_ascii=False, indent=2))"#,
        url_lit = json!(probe_url)
    )
}

fn pretty_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("serializing static JSON value")
}

fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).expect("serializing static JSON value")
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'@')
        })
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0f));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL_URL: &str = "http://127.0.0.1:8766/mcp";
    const HTTPS_URL: &str = "https://mem.example.com/mcp";

    #[test]
    fn supported_clients_contains_all_required_ids() {
        let clients = supported_clients();
        let ids: Vec<&str> = clients.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "codex",
                "claude_desktop",
                "claude_code",
                "cursor",
                "kiro",
                "windsurf",
                "openclaw",
                "skill_http"
            ]
        );
    }

    #[test]
    fn rejects_invalid_or_insecure_urls() {
        let bad_urls = [
            "http://example.com/mcp",
            "http://192.168.1.10.example.com/mcp",
            "http://172.32.0.1/mcp",
            "http://169.254.169.254/mcp",
            "http://[2001:db8::1]/mcp",
            "http://10.0.0.1@public.example/mcp",
            "http://127.0.0.1:8766/wrong",
            "http://127.0.0.1:8766",
            "https://user:pass@mem.example.com/mcp",
            "https://mem.example.com/mcp?token=secret",
            "https://mem.example.com/mcp#frag",
            "ftp://127.0.0.1:8766/mcp",
            "not-a-url",
        ];
        for bad in bad_urls {
            assert!(
                render_client_config("codex", bad, None).is_err(),
                "expected error for URL {bad}"
            );
            assert!(
                render_all_templates(bad).is_err(),
                "expected error for URL {bad}"
            );
        }
    }

    #[test]
    fn accepts_loopback_private_lan_http_and_https_urls() {
        for ok in [
            "http://127.0.0.1:8766/mcp",
            "http://localhost:8766/mcp",
            "http://[::1]:8766/mcp",
            "http://192.168.1.10:8766/mcp",
            "http://172.31.0.12/mcp",
            "http://10.0.0.9/mcp",
            "http://[fd12::2]:8766/mcp",
            HTTPS_URL,
        ] {
            let rendered = render_client_config("codex", ok, None).unwrap();
            assert_eq!(rendered.mcp_url, ok);
            let skill = render_client_config("skill_http", ok, None).unwrap();
            assert_eq!(skill.api_base_url, ok.replace("/mcp", "/api/skill"));
        }
    }

    #[test]
    fn rejects_unknown_client_and_unsupported_transport() {
        assert!(render_client_config("unknown_app", LOCAL_URL, None).is_err());
        assert!(render_client_config("skill_http", LOCAL_URL, Some("stdio")).is_err());
        assert!(render_client_config("claude_desktop", LOCAL_URL, Some("http")).is_err());
    }

    #[test]
    fn normalizes_kebab_case_aliases() {
        let a = render_client_config("claude-desktop", LOCAL_URL, None).unwrap();
        assert_eq!(a.client, "claude_desktop");
        let b = render_client_config("claude-code", LOCAL_URL, None).unwrap();
        assert_eq!(b.client, "claude_code");
        let c = render_client_config("skill-http", LOCAL_URL, None).unwrap();
        assert_eq!(c.client, "skill_http");
    }

    #[test]
    fn codex_http_and_stdio_never_embed_plaintext_tokens() {
        let http = render_client_config("codex", HTTPS_URL, Some("http")).unwrap();
        assert!(http
            .content
            .contains("bearer_token_env_var = \"MEMOBATON_TOKEN\""));
        assert!(http.content.contains(HTTPS_URL));
        assert!(!http.content.contains("lk_"));
        assert!(http
            .cli_command
            .as_deref()
            .unwrap()
            .contains("--bearer-token-env-var MEMOBATON_TOKEN"));

        let stdio = render_client_config("codex", LOCAL_URL, Some("stdio")).unwrap();
        assert!(stdio.content.contains("command = \"memobaton-server\""));
        assert!(stdio.content.contains("\"stdio\""));
        assert!(stdio.content.contains("env_vars = [\"MEMOBATON_TOKEN\"]"));
        assert!(!stdio.content.contains("lk_"));
    }

    #[test]
    fn json_clients_emit_valid_json_with_placeholders() {
        for (client, transport) in [
            ("claude_desktop", Some("stdio")),
            ("claude_code", Some("http")),
            ("claude_code", Some("stdio")),
            ("cursor", Some("http")),
            ("cursor", Some("stdio")),
            ("kiro", Some("http")),
            ("kiro", Some("stdio")),
            ("windsurf", Some("http")),
            ("windsurf", Some("stdio")),
            ("openclaw", Some("http")),
            ("openclaw", Some("stdio")),
        ] {
            let rendered = render_client_config(client, LOCAL_URL, transport).unwrap();
            let parsed: Value = serde_json::from_str(&rendered.content)
                .unwrap_or_else(|e| panic!("{client} ({transport:?}) invalid JSON: {e}"));
            assert!(
                parsed.pointer("/mcpServers/memobaton").is_some(),
                "{client} ({transport:?}) missing mcpServers.memobaton"
            );
            assert!(rendered.content.contains("MEMOBATON_TOKEN"));
            assert!(!rendered.content.contains("lk_"));
        }
    }

    #[test]
    fn claude_code_and_windsurf_and_kiro_specific_fields() {
        let cc = render_client_config("claude_code", HTTPS_URL, Some("http")).unwrap();
        let cli = cc.cli_command.as_deref().unwrap();
        assert!(cli.starts_with("claude mcp add"));
        assert!(cli.contains("\"Authorization: Bearer $MEMOBATON_TOKEN\""));
        assert!(!cli.contains("'$MEMOBATON_TOKEN'"));
        assert!(cc.stdio_config.is_some());

        let ws = render_client_config("windsurf", HTTPS_URL, Some("http")).unwrap();
        let ws_val: Value = serde_json::from_str(&ws.content).unwrap();
        assert_eq!(
            ws_val
                .pointer("/mcpServers/memobaton/serverUrl")
                .and_then(Value::as_str),
            Some(HTTPS_URL)
        );

        let kiro = render_client_config("kiro", HTTPS_URL, Some("http")).unwrap();
        let kiro_val: Value = serde_json::from_str(&kiro.content).unwrap();
        assert!(kiro_val
            .pointer("/mcpServers/memobaton/autoApprove")
            .is_some());
        assert!(kiro
            .deeplink
            .as_deref()
            .unwrap()
            .starts_with("https://kiro.dev/launch/mcp/add?"));

        let oc = render_client_config("openclaw", HTTPS_URL, Some("http")).unwrap();
        let oc_val: Value = serde_json::from_str(&oc.content).unwrap();
        assert_eq!(
            oc_val
                .pointer("/mcpServers/memobaton/transport")
                .and_then(Value::as_str),
            Some("streamable-http")
        );
    }

    #[test]
    fn skill_http_includes_curl_python_and_env_setup() {
        let skill = render_client_config("skill_http", HTTPS_URL, None).unwrap();
        assert_eq!(skill.api_base_url, "https://mem.example.com/api/skill");
        let curl = skill.curl_snippet.as_deref().unwrap();
        assert!(curl.contains("curl "));
        assert!(curl.contains("/api/skill/tools/get_my_permissions"));
        assert!(curl.contains("${MEMOBATON_TOKEN}"));

        let py = skill.python_snippet.as_deref().unwrap();
        assert!(py.contains("urllib.request"));
        assert!(py.contains("os.environ[\"MEMOBATON_TOKEN\"]"));
        assert!(py.contains("/api/skill/tools/get_my_permissions"));
        assert!(!skill.content.contains("lk_"));
    }

    #[test]
    fn render_all_templates_covers_every_supported_client() {
        let all = render_all_templates(LOCAL_URL).unwrap();
        assert_eq!(all.len(), supported_clients().len());
        for item in &all {
            assert_eq!(item.mcp_url, LOCAL_URL);
            assert_eq!(item.env_var, TOKEN_ENV);
            assert_eq!(item.probe_tool, PROBE_TOOL);
            assert!(item.content.contains(TOKEN_ENV));
            assert!(!item.content.contains("lk_"));
        }
    }
}

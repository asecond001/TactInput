//! One-click Cloudflare Workers zero-knowledge WebSocket relay provisioner (`TokenVane` UX).
//!
//! Supports two frictionless provisioning modes using pure native WinHTTP (`winhttp_api_request`)
//! or the local `wrangler` CLI (zero `reqwest`/`tokio` bloat):
//! - `ProvisionMode::WranglerCli`: `wrangler whoami` -> optional browser `wrangler login` ->
//!   `wrangler deploy` -> `wrangler secret put RELAY_TOKEN`
//! - `ProvisionMode::CloudflareApi`: Cloudflare v4 REST API auto-detects Account ID, creates or
//!   reads `workers.dev` subdomain, uploads `RoomRelayDO` Worker script + `RELAY_TOKEN` secret,
//!   and enables `workers.dev` routing idempotently.

use std::fs;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::config::{generate_room_secret, DaemonFileConfig, RelayAuthMode, RoutingMode};
use crate::updater::winhttp_api_request;

pub const DEFAULT_WORKER_SCRIPT_NAME: &str = "tactinput-relay-worker";
pub const WORKER_COMPATIBILITY_DATE: &str = "2026-03-01";
const CF_API_BASE: &str = "https://api.cloudflare.com/client/v4";

pub const EMBEDDED_RELAY_INDEX_JS: &str =
    include_str!("../../../services/cf-relay-worker/bundle/index.js");
pub const EMBEDDED_RELAY_ROOM_JS: &str =
    include_str!("../../../services/cf-relay-worker/bundle/room.js");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvisionMode {
    WranglerCli,
    CloudflareApi,
}

impl ProvisionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WranglerCli => "wrangler_cli",
            Self::CloudflareApi => "cloudflare_api",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProvisionStep {
    Preparing,
    CheckingAuth,
    BrowserLogin,
    ResolvingAccount,
    Deploying,
    WritingSecret,
    Saving,
    VerifyingHealth,
}

impl ProvisionStep {
    pub const fn status_label(self) -> &'static str {
        match self {
            Self::Preparing => "正在准备 Cloudflare Relay Worker 部署包...",
            Self::CheckingAuth => "正在检查 Wrangler 登录状态...",
            Self::BrowserLogin => "正在打开浏览器进行 Cloudflare 授权登录...",
            Self::ResolvingAccount => "正在识别 Cloudflare Account ID 与 workers.dev 域名...",
            Self::Deploying => "正在上传 TactInput 零知识中继 Worker...",
            Self::WritingSecret => "正在写入 RELAY_TOKEN 安全凭证并启用域名...",
            Self::Saving => "正在保存配置并生成配对二维码...",
            Self::VerifyingHealth => "正在验证云端中继连通性 (/health)...",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudSyncProvisionRequest {
    pub mode: ProvisionMode,
    pub worker_name: Option<String>,
    pub cf_api_token: Option<String>,
    pub cf_account_id: Option<String>,
    pub existing_relay_token: Option<String>,
    pub existing_room_secret: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionedWorkerArtifacts {
    pub worker_name: String,
    pub http_url: String,
    pub ws_url: String,
    pub relay_token: String,
    pub room_secret: String,
    pub health_ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WranglerCmdOutput {
    pub success: bool,
    pub status_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Transport abstraction for Cloudflare API + health probe (WinHTTP in prod, mock in unit tests).
pub trait CloudflareApiTransport: Send + Sync {
    fn request(
        &self,
        method: &str,
        url: &str,
        bearer_token: Option<&str>,
        content_type: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<(u16, String), String>;
}

/// Subprocess runner abstraction for Wrangler CLI (real OS `Command` in prod, mock in tests).
pub trait WranglerCliRunner: Send + Sync {
    fn run_wrangler(
        &self,
        cwd: &Path,
        args: &[&str],
        stdin_data: Option<&[u8]>,
        interactive_login: bool,
    ) -> Result<WranglerCmdOutput, String>;
}

#[derive(Default, Clone, Copy)]
pub struct WinHttpCfApiTransport;

impl CloudflareApiTransport for WinHttpCfApiTransport {
    fn request(
        &self,
        method: &str,
        url: &str,
        bearer_token: Option<&str>,
        content_type: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<(u16, String), String> {
        winhttp_api_request(method, url, bearer_token, content_type, body)
            .map_err(|e| format!("HTTP 请求失败：{e}"))
    }
}

#[derive(Default, Clone, Copy)]
pub struct SystemWranglerRunner;

impl WranglerCliRunner for SystemWranglerRunner {
    fn run_wrangler(
        &self,
        cwd: &Path,
        args: &[&str],
        stdin_data: Option<&[u8]>,
        interactive_login: bool,
    ) -> Result<WranglerCmdOutput, String> {
        // Prefer direct `wrangler`, fall back to `npx wrangler` via `cmd /C`.
        let mut cmd = if interactive_login {
            let mut c = Command::new("cmd");
            c.arg("/C").arg("npx").arg("--yes").arg("wrangler@latest");
            c.args(args);
            c
        } else {
            let mut c = Command::new("cmd");
            c.arg("/C").arg("npx").arg("--yes").arg("wrangler@latest");
            c.args(args);
            c.creation_flags(CREATE_NO_WINDOW.0);
            c
        };
        cmd.current_dir(cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if stdin_data.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });

        let mut child = cmd.spawn().map_err(|e| {
            format!("无法启动 Wrangler CLI（请确认已安装 Node.js / npm，或改用 Cloudflare API 令牌模式）：{e}")
        })?;
        if let Some(bytes) = stdin_data {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(bytes);
            }
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("等待 Wrangler 执行完成失败：{e}"))?;
        Ok(WranglerCmdOutput {
            success: out.status.success(),
            status_code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

pub fn normalize_worker_script_name(raw: Option<&str>) -> Result<String, String> {
    let trimmed = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_WORKER_SCRIPT_NAME);
    let lower = trimmed.to_ascii_lowercase();
    if lower.len() > 63
        || !lower
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || lower.starts_with('-')
        || lower.ends_with('-')
    {
        return Err(
            "Worker 名称仅允许小写字母、数字和连字符，且须以字母/数字开头和结尾".to_string(),
        );
    }
    Ok(lower)
}

/// Convert `https://xxx.workers.dev` (or `http://...` / `wss://...`) into a TactInput relay WebSocket URL.
pub fn to_relay_ws_url(raw_url: &str) -> Result<String, String> {
    let trimmed = raw_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("中继 URL 不能为空".to_string());
    }
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else {
        format!("wss://{trimmed}")
    };
    if ws_base.ends_with("/ws") {
        Ok(ws_base)
    } else {
        Ok(format!("{ws_base}/ws"))
    }
}

pub fn provision_worker_sync<F>(
    req: &CloudSyncProvisionRequest,
    mut on_step: F,
) -> Result<ProvisionedWorkerArtifacts, String>
where
    F: FnMut(ProvisionStep),
{
    let transport = WinHttpCfApiTransport;
    let runner = SystemWranglerRunner;
    provision_worker_with(&transport, &runner, req, &mut on_step)
}

pub fn provision_worker_with<F>(
    transport: &dyn CloudflareApiTransport,
    wrangler: &dyn WranglerCliRunner,
    req: &CloudSyncProvisionRequest,
    on_step: &mut F,
) -> Result<ProvisionedWorkerArtifacts, String>
where
    F: FnMut(ProvisionStep),
{
    on_step(ProvisionStep::Preparing);
    let worker_name = normalize_worker_script_name(req.worker_name.as_deref())?;
    let relay_token = req
        .existing_relay_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| generate_room_secret()[..48].to_string());
    let room_secret = req
        .existing_room_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(generate_room_secret);

    let http_url = match req.mode {
        ProvisionMode::CloudflareApi => {
            let cf_token = req
                .cf_api_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "请填写 Cloudflare API 令牌".to_string())?;
            provision_via_cloudflare_api(
                transport,
                cf_token,
                req.cf_account_id.as_deref(),
                &worker_name,
                &relay_token,
                on_step,
            )?
        }
        ProvisionMode::WranglerCli => {
            provision_via_wrangler_cli(wrangler, &worker_name, &relay_token, on_step)?
        }
    };

    let ws_url = to_relay_ws_url(&http_url)?;
    on_step(ProvisionStep::VerifyingHealth);
    let health_url = format!("{}/health", http_url.trim_end_matches('/'));
    let health_ok = transport
        .request("GET", &health_url, None, None, None)
        .map(|(st, _)| (200..300).contains(&st))
        .unwrap_or(false);

    Ok(ProvisionedWorkerArtifacts {
        worker_name,
        http_url,
        ws_url,
        relay_token,
        room_secret,
        health_ok,
    })
}

/// Apply provisioned relay & E2EE settings cleanly into a [`DaemonFileConfig`].
pub fn apply_provisioned_to_daemon_config(
    cfg: &mut DaemonFileConfig,
    artifacts: &ProvisionedWorkerArtifacts,
) {
    cfg.secret = Some(artifacts.room_secret.clone());
    cfg.relay = Some(artifacts.ws_url.clone());
    cfg.set_relay_auth(RelayAuthMode::BearerToken, &artifacts.relay_token);
    cfg.no_lan_discovery = Some(false);
    if cfg.routing.is_none() {
        cfg.routing = Some(RoutingMode::LanFirst);
    }
    cfg.mirror_to_relay_when_connected = Some(true);
}

fn provision_via_cloudflare_api<F>(
    transport: &dyn CloudflareApiTransport,
    cf_token: &str,
    explicit_account_id: Option<&str>,
    worker_name: &str,
    relay_token: &str,
    on_step: &mut F,
) -> Result<String, String>
where
    F: FnMut(ProvisionStep),
{
    on_step(ProvisionStep::ResolvingAccount);
    let account_id = if let Some(acc) = explicit_account_id.map(str::trim).filter(|s| !s.is_empty())
    {
        acc.to_string()
    } else {
        let (status, body) = transport.request(
            "GET",
            &format!("{CF_API_BASE}/accounts?per_page=5"),
            Some(cf_token),
            None,
            None,
        )?;
        let json = parse_cf_success_json(status, &body)?;
        json.get("result")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|acc| acc.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .ok_or_else(|| {
                "无法识别 Cloudflare Account ID，请确认 API 令牌包含 Account:Read 与 Workers Scripts:Edit 权限"
                    .to_string()
            })?
    };

    let subdomain_url = format!("{CF_API_BASE}/accounts/{account_id}/workers/subdomain");
    let (sub_status, sub_body) =
        transport.request("GET", &subdomain_url, Some(cf_token), None, None)?;
    let existing_subdomain = if (200..300).contains(&sub_status) {
        parse_cf_success_json(sub_status, &sub_body)?
            .get("result")
            .and_then(|r| r.get("subdomain"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    } else if sub_status == 404 {
        None
    } else {
        return Err(format!(
            "读取 workers.dev 子域名失败 ({})",
            parse_cf_v4_error(sub_status, &sub_body)
        ));
    };

    let subdomain = match existing_subdomain {
        Some(s) => s,
        None => {
            let suffix: String = account_id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(8)
                .collect::<String>()
                .to_ascii_lowercase();
            let candidate = format!("tactinput-{suffix}");
            let put_body = serde_json::to_vec(&json!({ "subdomain": candidate }))
                .map_err(|e| e.to_string())?;
            let (put_status, put_resp) = transport.request(
                "PUT",
                &subdomain_url,
                Some(cf_token),
                Some("application/json"),
                Some(&put_body),
            )?;
            if (200..300).contains(&put_status) {
                parse_cf_success_json(put_status, &put_resp)
                    .ok()
                    .and_then(|v| {
                        v.get("result")
                            .and_then(|r| r.get("subdomain"))
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                    })
                    .unwrap_or(candidate)
            } else {
                return Err(
                    "请先在 Cloudflare 控制台 Workers & Pages 中激活一次默认 workers.dev 子域名后重试"
                        .to_string(),
                );
            }
        }
    };

    let settings_url =
        format!("{CF_API_BASE}/accounts/{account_id}/workers/scripts/{worker_name}/settings");
    let (settings_status, settings_body) =
        transport.request("GET", &settings_url, Some(cf_token), None, None)?;
    let already_migrated = if settings_status == 200 {
        serde_json::from_str::<Value>(&settings_body)
            .ok()
            .and_then(|v| {
                v.get("result")
                    .and_then(|r| r.get("migration_tag"))
                    .and_then(Value::as_str)
                    .map(|tag| !tag.trim().is_empty())
            })
            .unwrap_or(false)
    } else {
        false
    };

    on_step(ProvisionStep::Deploying);
    let script_url = format!("{CF_API_BASE}/accounts/{account_id}/workers/scripts/{worker_name}");
    let boundary = format!(
        "----TactInputRelayBoundary{}",
        &generate_room_secret()[..16]
    );
    let content_type = format!("multipart/form-data; boundary={boundary}");

    let include_migration = !already_migrated;
    let meta = build_worker_metadata_json(relay_token, include_migration)?;
    let payload = build_worker_multipart_body(
        &boundary,
        &meta,
        EMBEDDED_RELAY_INDEX_JS,
        EMBEDDED_RELAY_ROOM_JS,
    );

    let (mut upload_status, mut upload_body) = transport.request(
        "PUT",
        &script_url,
        Some(cf_token),
        Some(&content_type),
        Some(&payload),
    )?;
    if include_migration && is_migration_precondition_error(upload_status, &upload_body) {
        let retry_meta = build_worker_metadata_json(relay_token, false)?;
        let retry_payload = build_worker_multipart_body(
            &boundary,
            &retry_meta,
            EMBEDDED_RELAY_INDEX_JS,
            EMBEDDED_RELAY_ROOM_JS,
        );
        (upload_status, upload_body) = transport.request(
            "PUT",
            &script_url,
            Some(cf_token),
            Some(&content_type),
            Some(&retry_payload),
        )?;
    }
    parse_cf_success_json(upload_status, &upload_body)?;

    on_step(ProvisionStep::WritingSecret);
    let enable_url =
        format!("{CF_API_BASE}/accounts/{account_id}/workers/scripts/{worker_name}/subdomain");
    let enable_body = serde_json::to_vec(&json!({ "enabled": true })).map_err(|e| e.to_string())?;
    let (enable_status, enable_resp) = transport.request(
        "POST",
        &enable_url,
        Some(cf_token),
        Some("application/json"),
        Some(&enable_body),
    )?;
    parse_cf_success_json(enable_status, &enable_resp)?;

    Ok(format!("https://{worker_name}.{subdomain}.workers.dev"))
}

struct TempProvisionDir(PathBuf);

impl TempProvisionDir {
    fn create() -> Result<Self, String> {
        let suffix = &generate_room_secret()[..12];
        let dir = std::env::temp_dir().join(format!("tactinput-relay-worker-{suffix}"));
        fs::create_dir_all(&dir).map_err(|e| format!("创建临时部署目录失败：{e}"))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempProvisionDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn provision_via_wrangler_cli<F>(
    wrangler: &dyn WranglerCliRunner,
    worker_name: &str,
    relay_token: &str,
    on_step: &mut F,
) -> Result<String, String>
where
    F: FnMut(ProvisionStep),
{
    let temp = TempProvisionDir::create()?;
    let toml = format!(
        "name = \"{worker_name}\"\nmain = \"index.js\"\ncompatibility_date = \"{WORKER_COMPATIBILITY_DATE}\"\nworkers_dev = true\n\n[[durable_objects.bindings]]\nname = \"ROOM_HUB\"\nclass_name = \"RoomRelayDO\"\n\n[[migrations]]\ntag = \"v1\"\nnew_sqlite_classes = [\"RoomRelayDO\"]\n"
    );
    fs::write(temp.path().join("wrangler.toml"), toml)
        .map_err(|e| format!("写入 wrangler.toml 失败：{e}"))?;
    fs::write(temp.path().join("index.js"), EMBEDDED_RELAY_INDEX_JS)
        .map_err(|e| format!("写入 index.js 失败：{e}"))?;
    fs::write(temp.path().join("room.js"), EMBEDDED_RELAY_ROOM_JS)
        .map_err(|e| format!("写入 room.js 失败：{e}"))?;

    on_step(ProvisionStep::CheckingAuth);
    let whoami = wrangler.run_wrangler(temp.path(), &["whoami"], None, false)?;
    if !is_wrangler_authenticated(&whoami) {
        on_step(ProvisionStep::BrowserLogin);
        let login = wrangler.run_wrangler(temp.path(), &["login"], None, true)?;
        if !login.success {
            return Err(format!(
                "Wrangler 浏览器授权未完成（{}），可重试或切换至 Cloudflare API 令牌模式",
                summarize_wrangler_error(&login)
            ));
        }
    }

    on_step(ProvisionStep::Deploying);
    let deploy = wrangler.run_wrangler(temp.path(), &["deploy"], None, false)?;
    if !deploy.success {
        return Err(format!(
            "Wrangler 部署失败：{}",
            summarize_wrangler_error(&deploy)
        ));
    }
    let combined = format!("{}\n{}", deploy.stdout, deploy.stderr);
    let worker_url = extract_deployed_workers_dev_url(&combined, worker_name)?;

    on_step(ProvisionStep::WritingSecret);
    let secret = wrangler.run_wrangler(
        temp.path(),
        &["secret", "put", "RELAY_TOKEN"],
        Some(relay_token.as_bytes()),
        false,
    )?;
    if !secret.success {
        return Err(format!(
            "写入 RELAY_TOKEN 失败：{}",
            summarize_wrangler_error(&secret)
        ));
    }

    Ok(worker_url)
}

fn is_wrangler_authenticated(out: &WranglerCmdOutput) -> bool {
    if !out.success {
        return false;
    }
    let lower = format!("{}\n{}", out.stdout, out.stderr).to_ascii_lowercase();
    !lower.contains("not authenticated") && !lower.contains("run `wrangler login`")
}

fn summarize_wrangler_error(out: &WranglerCmdOutput) -> String {
    let trimmed = format!("{}\n{}", out.stderr, out.stdout).trim().to_string();
    if trimmed.is_empty() {
        out.status_code
            .map_or_else(|| "未知错误".to_string(), |c| format!("退出码 {c}"))
    } else {
        trimmed.chars().take(220).collect()
    }
}

pub fn extract_deployed_workers_dev_url(output: &str, worker_name: &str) -> Result<String, String> {
    let expected_prefix = format!("{}.", worker_name.to_ascii_lowercase());
    let mut fallback: Option<String> = None;
    let mut pos = 0;
    while let Some(rel) = output[pos..].find("https://") {
        let abs = pos + rel;
        let rest = &output[abs..];
        let end = rest
            .find(|c: char| {
                !(c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':' | '/'))
            })
            .unwrap_or(rest.len());
        let raw = rest[..end].trim_end_matches(['.', '/', ',', ';', ')', ']', '"', '\'']);
        let after_scheme = raw.strip_prefix("https://").unwrap_or("");
        let host = after_scheme.split('/').next().unwrap_or("");
        let lower_host = host.to_ascii_lowercase();
        if lower_host.ends_with(".workers.dev") {
            let normalized = format!("https://{host}");
            if lower_host.starts_with(&expected_prefix) {
                return Ok(normalized);
            }
            if fallback.is_none() {
                fallback = Some(normalized);
            }
        }
        pos = abs + "https://".len();
    }
    fallback.ok_or_else(|| "Wrangler 部署已完成但未能在输出中识别 workers.dev 地址".to_string())
}

pub fn build_worker_metadata_json(
    relay_token: &str,
    include_migration: bool,
) -> Result<String, String> {
    let mut meta = json!({
        "main_module": "index.js",
        "compatibility_date": WORKER_COMPATIBILITY_DATE,
        "bindings": [
            {
                "type": "durable_object_namespace",
                "name": "ROOM_HUB",
                "class_name": "RoomRelayDO"
            },
            {
                "type": "secret_text",
                "name": "RELAY_TOKEN",
                "text": relay_token
            }
        ]
    });
    if include_migration {
        if let Some(obj) = meta.as_object_mut() {
            obj.insert(
                "migrations".to_string(),
                json!({
                    "new_tag": "v1",
                    "new_sqlite_classes": ["RoomRelayDO"]
                }),
            );
        }
    }
    serde_json::to_string(&meta).map_err(|e| e.to_string())
}

pub fn build_worker_multipart_body(
    boundary: &str,
    metadata_json: &str,
    index_js: &str,
    room_js: &str,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(
        metadata_json.len() + index_js.len() + room_js.len() + boundary.len() * 4 + 256,
    );
    let push_part = |buf: &mut Vec<u8>, header: &str, content: &str| {
        buf.extend_from_slice(b"--");
        buf.extend_from_slice(boundary.as_bytes());
        buf.extend_from_slice(b"\r\n");
        buf.extend_from_slice(header.as_bytes());
        buf.extend_from_slice(b"\r\n\r\n");
        buf.extend_from_slice(content.as_bytes());
        buf.extend_from_slice(b"\r\n");
    };
    push_part(
        &mut body,
        "Content-Disposition: form-data; name=\"metadata\"\r\nContent-Type: application/json",
        metadata_json,
    );
    push_part(
        &mut body,
        "Content-Disposition: form-data; name=\"index.js\"; filename=\"index.js\"\r\nContent-Type: application/javascript+module",
        index_js,
    );
    push_part(
        &mut body,
        "Content-Disposition: form-data; name=\"room.js\"; filename=\"room.js\"\r\nContent-Type: application/javascript+module",
        room_js,
    );
    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"--\r\n");
    body
}

fn parse_cf_v4_error(status: u16, body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(msg) = v
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
        {
            return format!("HTTP {status}: {msg}");
        }
    }
    format!("HTTP {status}")
}

fn parse_cf_success_json(status: u16, body: &str) -> Result<Value, String> {
    if !(200..300).contains(&status) {
        return Err(parse_cf_v4_error(status, body));
    }
    let v: Value =
        serde_json::from_str(body).map_err(|e| format!("解析 Cloudflare 响应失败：{e}"))?;
    if v.get("success").and_then(Value::as_bool) == Some(false) {
        return Err(parse_cf_v4_error(status, body));
    }
    Ok(v)
}

fn is_migration_precondition_error(status: u16, body: &str) -> bool {
    status == 400
        && (body.contains("10090")
            || body.to_ascii_lowercase().contains("migration")
            || body.to_ascii_lowercase().contains("already exists"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MockCfTransport {
        calls: Mutex<Vec<(String, String)>>,
    }

    impl CloudflareApiTransport for MockCfTransport {
        fn request(
            &self,
            method: &str,
            url: &str,
            _bearer_token: Option<&str>,
            _content_type: Option<&str>,
            _body: Option<&[u8]>,
        ) -> Result<(u16, String), String> {
            self.calls
                .lock()
                .unwrap()
                .push((method.to_string(), url.to_string()));
            if url.ends_with("/accounts?per_page=5") {
                Ok((
                    200,
                    r#"{"success":true,"result":[{"id":"acc_123456"}]}"#.into(),
                ))
            } else if url.ends_with("/workers/subdomain") && method == "GET" {
                Ok((
                    200,
                    r#"{"success":true,"result":{"subdomain":"mydev"}}"#.into(),
                ))
            } else if url.ends_with("/settings") {
                Ok((404, r#"{"success":false}"#.into()))
            } else if url.ends_with("/scripts/tactinput-relay-worker") && method == "PUT" {
                Ok((200, r#"{"success":true,"result":{}}"#.into()))
            } else if url.ends_with("/subdomain") && method == "POST" {
                Ok((200, r#"{"success":true,"result":{"enabled":true}}"#.into()))
            } else if url.ends_with("/health") {
                Ok((200, r#"{"status":"ok"}"#.into()))
            } else {
                Ok((404, "unexpected".into()))
            }
        }
    }

    struct MockWrangler {
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl WranglerCliRunner for MockWrangler {
        fn run_wrangler(
            &self,
            _cwd: &Path,
            args: &[&str],
            _stdin_data: Option<&[u8]>,
            _interactive_login: bool,
        ) -> Result<WranglerCmdOutput, String> {
            self.calls
                .lock()
                .unwrap()
                .push(args.iter().map(ToString::to_string).collect());
            if args == ["whoami"] {
                Ok(WranglerCmdOutput {
                    success: true,
                    status_code: Some(0),
                    stdout: "You are logged in".into(),
                    stderr: String::new(),
                })
            } else if args == ["deploy"] {
                Ok(WranglerCmdOutput {
                    success: true,
                    status_code: Some(0),
                    stdout: "Uploaded\nPublished\n  https://tactinput-relay-worker.demo-dev.workers.dev\n".into(),
                    stderr: String::new(),
                })
            } else {
                Ok(WranglerCmdOutput {
                    success: true,
                    status_code: Some(0),
                    stdout: "Success".into(),
                    stderr: String::new(),
                })
            }
        }
    }

    #[test]
    fn cloudflare_api_provision_mock_end_to_end() {
        let cf = MockCfTransport {
            calls: Mutex::new(Vec::new()),
        };
        let wr = MockWrangler {
            calls: Mutex::new(Vec::new()),
        };
        let mut steps = Vec::new();
        let res = provision_worker_with(
            &cf,
            &wr,
            &CloudSyncProvisionRequest {
                mode: ProvisionMode::CloudflareApi,
                worker_name: None,
                cf_api_token: Some("cf-tok-xyz".into()),
                cf_account_id: None,
                existing_relay_token: None,
                existing_room_secret: None,
            },
            &mut |s| steps.push(s),
        )
        .expect("cf api provision");
        assert_eq!(
            res.http_url,
            "https://tactinput-relay-worker.mydev.workers.dev"
        );
        assert_eq!(
            res.ws_url,
            "wss://tactinput-relay-worker.mydev.workers.dev/ws"
        );
        assert!(res.health_ok);
        assert_eq!(res.room_secret.len(), 64);
        assert!(!res.relay_token.is_empty());
        assert!(steps.contains(&ProvisionStep::ResolvingAccount));
        assert!(steps.contains(&ProvisionStep::Deploying));
        assert!(steps.contains(&ProvisionStep::WritingSecret));
    }

    #[test]
    fn wrangler_cli_provision_mock_end_to_end() {
        let cf = MockCfTransport {
            calls: Mutex::new(Vec::new()),
        };
        let wr = MockWrangler {
            calls: Mutex::new(Vec::new()),
        };
        let mut steps = Vec::new();
        let res = provision_worker_with(
            &cf,
            &wr,
            &CloudSyncProvisionRequest {
                mode: ProvisionMode::WranglerCli,
                worker_name: None,
                cf_api_token: None,
                cf_account_id: None,
                existing_relay_token: Some("tok-fixed".into()),
                existing_room_secret: Some("sec-fixed".into()),
            },
            &mut |s| steps.push(s),
        )
        .expect("wrangler provision");
        assert_eq!(
            res.ws_url,
            "wss://tactinput-relay-worker.demo-dev.workers.dev/ws"
        );
        assert_eq!(res.relay_token, "tok-fixed");
        assert_eq!(res.room_secret, "sec-fixed");
        assert!(res.health_ok);
    }
}

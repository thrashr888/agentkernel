use tauri::State;

use crate::state::AppState;
use crate::types::{AuditLogEntry, CreateSandboxRequest, ExtendTtlResponse, SandboxInfo};

/// List all sandboxes.
#[tauri::command(rename_all = "snake_case")]
pub async fn list_sandboxes(state: State<'_, AppState>) -> Result<Vec<SandboxInfo>, String> {
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();
    client.list_sandboxes().await.map_err(|e| e.to_string())
}

/// Get details for a single sandbox.
#[tauri::command(rename_all = "snake_case")]
pub async fn get_sandbox(name: String, state: State<'_, AppState>) -> Result<SandboxInfo, String> {
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();
    client.get_sandbox(&name).await.map_err(|e| e.to_string())
}

/// Resolve a sandbox's managed SSH URL on the machine running this app.
#[tauri::command(rename_all = "snake_case")]
pub async fn get_sandbox_ssh_url(
    name: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let client = {
        let settings = state.settings.lock().map_err(|e| e.to_string())?;
        let local = settings.active().is_some_and(|entry| {
            super::server::owns_local_server(entry)
                && !entry
                    .ssh_tunnel
                    .as_ref()
                    .is_some_and(|tunnel| tunnel.enabled)
        });
        if !local {
            return Err(
                "SSH URL copying is only available on the app-managed local server.".into(),
            );
        }
        // Build from the same settings snapshot used for the locality check.
        AppState::client_from_settings(&settings)
    };
    client
        .get_sandbox_ssh_url(&name)
        .await
        .map_err(|e| e.to_string())
}

/// Feature availability is derived from the app-owned process and its live
/// private socket, not the URL in desktop settings.
#[tauri::command(rename_all = "snake_case")]
pub fn managed_local_ssh_available(
    state: State<'_, AppState>,
    server: State<'_, super::server::ServerProcess>,
) -> bool {
    #[cfg(target_os = "macos")]
    {
        server.managed_ssh_client(&state).is_some()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (state, server);
        false
    }
}

/// Fail closed when the exact desktop-owned Unix control channel or server
/// capability is unavailable. Never use the settings-derived TCP API client.
#[tauri::command(rename_all = "snake_case")]
pub async fn local_rex_available(
    state: State<'_, AppState>,
    server: State<'_, super::server::ServerProcess>,
) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    if let Some(client) = server.managed_ssh_client(&state) {
        return Ok(client.local_rex_available().await.unwrap_or(false));
    }
    let _ = (state, server);
    Ok(false)
}

/// Set a running sandbox up as a Rex remote host and bring Rex forward.
///
/// The server (over the app-owned Unix socket) writes the `ak-<name>` SSH
/// alias and copies the key proxy into SSH sessions. Rex has no link for
/// adding a host, so the app copies the address and opens Rex's server list,
/// or opens a new session if the host is already saved in Rex.
#[tauri::command(rename_all = "snake_case")]
pub async fn open_in_rex(
    name: String,
    install_rex: Option<bool>,
    add_agent_keys: Option<Vec<String>>,
    state: State<'_, AppState>,
    server: State<'_, super::server::ServerProcess>,
) -> Result<crate::types::OpenInRexResult, String> {
    #[cfg(target_os = "macos")]
    {
        let client = server.managed_ssh_client(&state).ok_or(
            "Open in Rex needs the app-managed local server. Switch to it in the server menu.",
        )?;
        let prepared = client
            .open_in_rex(
                &name,
                install_rex.unwrap_or(false),
                &add_agent_keys.unwrap_or_default(),
            )
            .await
            .map_err(|e| e.to_string())?;
        if prepared.status == "rex_missing" || prepared.status == "restart_needed" {
            return Ok(crate::types::OpenInRexResult {
                url: prepared.url,
                alias: prepared.alias,
                key_proxy: false,
                ssh_config_changed: false,
                opened: prepared.status,
                copied: false,
                claude_key_available: false,
                claude_ready: false,
                agent_keys_available: Vec::new(),
                agents_ready: Vec::new(),
            });
        }
        let copied = copy_to_clipboard(&prepared.url);
        let opened = open_rex_for(&prepared.alias)?;
        Ok(crate::types::OpenInRexResult {
            url: prepared.url,
            alias: prepared.alias,
            key_proxy: prepared.key_proxy,
            ssh_config_changed: prepared.ssh_config_changed,
            opened,
            copied,
            claude_key_available: prepared.claude_key_available,
            claude_ready: prepared.claude_ready,
            agent_keys_available: prepared.agent_keys_available,
            agents_ready: prepared.agents_ready,
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (name, install_rex, add_agent_keys, state, server);
        Err("Open in Rex is only available on macOS.".into())
    }
}

#[cfg(target_os = "macos")]
fn copy_to_clipboard(text: &str) -> bool {
    use std::io::Write;
    let Ok(mut child) = std::process::Command::new("/usr/bin/pbcopy")
        .stdin(std::process::Stdio::piped())
        .spawn()
    else {
        return false;
    };
    let wrote = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
    child.wait().is_ok_and(|status| status.success()) && wrote
}

/// Open a session on the saved Rex host, or show Rex's servers to add it.
#[cfg(target_os = "macos")]
fn open_rex_for(alias: &str) -> Result<String, String> {
    // The alias is `ak-` plus a validated sandbox name, so it is safe to
    // place inside an AppleScript string.
    if !alias
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err("Invalid Rex host alias.".into());
    }
    let script = format!(
        "tell application \"Rex\"\n\
         \tactivate\n\
         \ttry\n\
         \t\tset h to first host whose name contains \"{alias}\"\n\
         \t\tnew session on h\n\
         \t\treturn \"session\"\n\
         \ton error\n\
         \t\treturn \"add_host\"\n\
         \tend try\n\
         end tell"
    );
    let output = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .output();
    let session = matches!(&output, Ok(out) if out.status.success()
        && String::from_utf8_lossy(&out.stdout).trim() == "session");
    if session {
        return Ok("session".into());
    }
    let status = std::process::Command::new("/usr/bin/open")
        .arg("rex://settings/servers")
        .status()
        .map_err(|e| format!("Couldn't open Rex: {e}"))?;
    if !status.success() {
        let fallback = std::process::Command::new("/usr/bin/open")
            .args(["-b", "com.superlogical.rex"])
            .status()
            .map_err(|e| format!("Couldn't open Rex: {e}"))?;
        if !fallback.success() {
            return Err(
                "Rex for Mac isn't installed. Get it from https://www.superlogical.com/rex".into(),
            );
        }
    }
    Ok("add_host".into())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn create_local_rex(
    name: String,
    state: State<'_, AppState>,
    server: State<'_, super::server::ServerProcess>,
) -> Result<crate::types::LocalRexSandbox, String> {
    #[cfg(target_os = "macos")]
    {
        let client = server
            .managed_ssh_client(&state)
            .ok_or("Rex sandbox creation requires the running app-owned local server.")?;
        return client
            .create_local_rex(&name)
            .await
            .map_err(|e| e.to_string());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (name, state, server);
        Err("Local Rex sandbox creation is unavailable on this platform.".into())
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_prepared_rex(
    state: State<'_, AppState>,
    server: State<'_, super::server::ServerProcess>,
) -> Result<Vec<crate::types::PreparedRexSandbox>, String> {
    #[cfg(target_os = "macos")]
    {
        let client = server
            .managed_ssh_client(&state)
            .ok_or("Prepared Rex sandboxes require the running app-owned local server.")?;
        return client
            .list_prepared_rex()
            .await
            .map_err(|error| error.to_string());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (state, server);
        Err("Prepared Rex sandboxes are unavailable on this platform.".into())
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn reopen_prepared_rex(
    name: String,
    state: State<'_, AppState>,
    server: State<'_, super::server::ServerProcess>,
) -> Result<crate::types::LocalRexSandbox, String> {
    #[cfg(target_os = "macos")]
    {
        let client = server
            .managed_ssh_client(&state)
            .ok_or("Prepared Rex sandboxes require the running app-owned local server.")?;
        return client
            .reopen_prepared_rex(&name)
            .await
            .map_err(|error| error.to_string());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (name, state, server);
        Err("Prepared Rex sandboxes are unavailable on this platform.".into())
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn remove_prepared_rex(
    name: String,
    state: State<'_, AppState>,
    server: State<'_, super::server::ServerProcess>,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let client = server
            .managed_ssh_client(&state)
            .ok_or("Prepared Rex sandboxes require the running app-owned local server.")?;
        return client
            .remove_prepared_rex(&name)
            .await
            .map_err(|error| error.to_string());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (name, state, server);
        Err("Prepared Rex sandboxes are unavailable on this platform.".into())
    }
}

/// Create a new sandbox.
///
/// Resolves `secret_mappings` (env_var → host) from host environment variables
/// and merges them into the `secrets` vec before forwarding to the API.
/// The original `secret_mappings` are also forwarded so the API can persist
/// which secrets the template expects (even if they aren't configured yet).
#[tauri::command(rename_all = "snake_case")]
pub async fn create_sandbox(
    mut req: CreateSandboxRequest,
    state: State<'_, AppState>,
    server: State<'_, super::server::ServerProcess>,
) -> Result<SandboxInfo, String> {
    // Resolve template secret_mappings from host env vars
    if !req.secret_mappings.is_empty() {
        let existing_keys: std::collections::HashSet<String> = req
            .secrets
            .iter()
            .filter_map(|s| s.split('=').next().map(String::from))
            .collect();
        for (env_var, target_host) in &req.secret_mappings {
            // Skip if already provided as an explicit secret binding
            if existing_keys.contains(env_var.as_str()) {
                continue;
            }
            if let Ok(val) = std::env::var(env_var) {
                req.secrets
                    .push(format!("{}={}:{}", env_var, val, target_host));
            }
        }
        // Keep secret_mappings — the API persists them for UI display
    }

    if req.managed_local_ssh == Some(true) {
        #[cfg(target_os = "macos")]
        {
            let client = server.managed_ssh_client(&state).ok_or(
                "Managed SSH is unavailable: select a running server started by this desktop app.",
            )?;
            return client.create_sandbox(&req).await.map_err(|e| e.to_string());
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = server;
            return Err("Managed local SSH is unavailable on this desktop platform.".into());
        }
    }
    // Ordinary remote/TCP Create never sends the opt-in field, even if false.
    req.managed_local_ssh = None;
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();
    client.create_sandbox(&req).await.map_err(|e| e.to_string())
}

/// Remove a sandbox.
#[tauri::command(rename_all = "snake_case")]
pub async fn remove_sandbox(name: String, state: State<'_, AppState>) -> Result<(), String> {
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();
    client
        .remove_sandbox(&name)
        .await
        .map_err(|e| e.to_string())
}

/// Start a stopped sandbox.
#[tauri::command(rename_all = "snake_case")]
pub async fn start_sandbox(name: String, state: State<'_, AppState>) -> Result<(), String> {
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();
    client.start_sandbox(&name).await.map_err(|e| e.to_string())
}

/// Stop a running sandbox.
#[tauri::command(rename_all = "snake_case")]
pub async fn stop_sandbox(name: String, state: State<'_, AppState>) -> Result<(), String> {
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();
    client.stop_sandbox(&name).await.map_err(|e| e.to_string())
}

/// Get audit logs for a sandbox.
#[tauri::command(rename_all = "snake_case")]
pub async fn get_sandbox_logs(
    name: String,
    state: State<'_, AppState>,
) -> Result<Vec<AuditLogEntry>, String> {
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();
    client
        .get_sandbox_logs(&name)
        .await
        .map_err(|e| e.to_string())
}

/// Open an interactive terminal session to a running sandbox.
#[tauri::command(rename_all = "snake_case")]
pub async fn open_terminal(name: String, _state: State<'_, AppState>) -> Result<(), String> {
    // Use `container exec` for Apple Containers (interactive shell)
    // Container names are prefixed with "agentkernel-"
    let exec_cmd = format!("container exec -it agentkernel-{} /bin/sh", name);

    // Open Terminal.app with the command on macOS
    std::process::Command::new("osascript")
        .args([
            "-e",
            &format!(
                "tell application \"Terminal\"\n    activate\n    do script \"{}\"\nend tell",
                exec_cmd
            ),
        ])
        .spawn()
        .map_err(|e| format!("Failed to open terminal: {}", e))?;

    Ok(())
}

/// Quickstart: create a sandbox with an agent, install it, and open a terminal running the agent.
#[tauri::command(rename_all = "snake_case")]
pub async fn quickstart_agent(
    agent: String,
    name: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let sandbox_name = name;

    let client = state.client.lock().map_err(|e| e.to_string())?.clone();

    // Map agent → CLI command and secret bindings (env_var, host)
    // The proxy intercepts HTTPS to these hosts and injects the real API key,
    // which also enables LLM usage tracking via the intercept layer.
    let (agent_cmd, secret_defs): (&str, &[(&str, &str)]) = match agent.as_str() {
        "claude" => ("claude", &[("ANTHROPIC_API_KEY", "api.anthropic.com")]),
        "gemini" => (
            "gemini",
            &[
                ("GOOGLE_API_KEY", "generativelanguage.googleapis.com"),
                ("GEMINI_API_KEY", "generativelanguage.googleapis.com"),
            ],
        ),
        "codex" => ("codex", &[("OPENAI_API_KEY", "api.openai.com")]),
        "opencode" => (
            "opencode",
            &[
                ("ANTHROPIC_API_KEY", "api.anthropic.com"),
                ("OPENAI_API_KEY", "api.openai.com"),
            ],
        ),
        "amp" => ("amp", &[("ANTHROPIC_API_KEY", "api.anthropic.com")]),
        "pi" => (
            "pi",
            &[
                ("ANTHROPIC_API_KEY", "api.anthropic.com"),
                ("OPENAI_API_KEY", "api.openai.com"),
            ],
        ),
        "copilot" => ("copilot", &[("GITHUB_TOKEN", "api.github.com")]),
        _ => return Err(format!("Unknown agent: {}", agent)),
    };
    // Amp and Copilot publish glibc-native packages; the other npm agents are
    // verified on Alpine 3.24. This only affects newly created sandboxes.
    let image = match agent.as_str() {
        "amp" | "copilot" => "node:24-bookworm-slim",
        _ => "node:24-alpine3.24",
    };

    // Build secret bindings from host env vars (format: KEY=value:host)
    let mut secrets = Vec::new();
    for &(var, host) in secret_defs {
        if let Ok(val) = std::env::var(var) {
            secrets.push(format!("{}={}:{}", var, val, host));
        }
    }

    // Create sandbox with agent field + secret bindings for LLM proxy
    let req = CreateSandboxRequest {
        managed_local_ssh: None,
        name: sandbox_name.clone(),
        backend: None,
        image: Some(image.to_string()),
        vcpus: Some(2),
        memory_mb: Some(1024),
        ports: vec![],
        secret_files: vec![],
        profile: Some(crate::types::SecurityProfile::Moderate),
        source_url: None,
        source_ref: None,
        volumes: None,
        agent: Some(agent.clone()),
        secrets,
        init_script: None,
        secret_mappings: std::collections::BTreeMap::new(),
        created_from_template: None,
        template_help_text: None,
        labels: std::collections::BTreeMap::new(),
        description: None,
    };

    client
        .create_sandbox(&req)
        .await
        .map_err(|e| format!("Failed to create sandbox: {}", e))?;

    let container_name = format!("agentkernel-{}", sandbox_name);
    let exec_cmd = format!("container exec -it {} {}", container_name, agent_cmd);

    // Open Terminal.app with the agent command
    std::process::Command::new("osascript")
        .args([
            "-e",
            &format!(
                "tell application \"Terminal\"\n    activate\n    do script \"{}\"\nend tell",
                exec_cmd
            ),
        ])
        .spawn()
        .map_err(|e| format!("Failed to open terminal: {}", e))?;

    Ok(sandbox_name)
}

/// Export a sandbox filesystem as a tar.gz archive.
#[tauri::command(rename_all = "snake_case")]
pub async fn export_sandbox(name: String, state: State<'_, AppState>) -> Result<String, String> {
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();

    // Create tar.gz inside the container
    let archive_path = "/tmp/sandbox-export.tar.gz";
    let cmd = vec![
        "sh".to_string(),
        "-c".to_string(),
        format!(
            "tar czf {} --exclude=/proc --exclude=/sys --exclude=/dev --exclude={} -C / .",
            archive_path, archive_path
        ),
    ];
    client
        .exec_in_sandbox(&name, cmd, vec![], None)
        .await
        .map_err(|e| format!("Failed to create archive: {}", e))?;

    // Read the archive out via the files API
    let data = client
        .read_file(&name, archive_path)
        .await
        .map_err(|e| format!("Failed to read archive: {}", e))?;

    // Save to Downloads directory
    let downloads = dirs::download_dir().unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    let dest = downloads.join(format!("{}.tar.gz", name));

    // Decode base64 content if needed
    if data.encoding == "base64" {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let bytes = STANDARD
            .decode(&data.content)
            .map_err(|e| format!("Failed to decode: {}", e))?;
        std::fs::write(&dest, bytes).map_err(|e| format!("Failed to write: {}", e))?;
    } else {
        std::fs::write(&dest, data.content.as_bytes())
            .map_err(|e| format!("Failed to write: {}", e))?;
    }

    // Clean up inside container
    let _ = client
        .exec_in_sandbox(
            &name,
            vec!["rm".to_string(), "-f".to_string(), archive_path.to_string()],
            vec![],
            None,
        )
        .await;

    Ok(dest.to_string_lossy().to_string())
}

/// Extend a sandbox's time-to-live.
#[tauri::command(rename_all = "snake_case")]
pub async fn extend_ttl(
    name: String,
    by: String,
    state: State<'_, AppState>,
) -> Result<ExtendTtlResponse, String> {
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();
    client
        .extend_ttl(&name, &by)
        .await
        .map_err(|e| e.to_string())
}

/// Update sandbox metadata (labels, description, etc.).
#[tauri::command(rename_all = "snake_case")]
pub async fn update_sandbox(
    name: String,
    labels: Option<std::collections::HashMap<String, String>>,
    description: Option<String>,
    state: State<'_, AppState>,
) -> Result<SandboxInfo, String> {
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();
    client
        .update_sandbox(&name, labels, description)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn resize_sandbox(
    name: String,
    vcpus: Option<u32>,
    memory_mb: Option<u64>,
    state: State<'_, AppState>,
) -> Result<SandboxInfo, String> {
    let client = state.client.lock().map_err(|e| e.to_string())?.clone();
    client
        .resize_sandbox(&name, vcpus, memory_mb)
        .await
        .map_err(|e| e.to_string())
}

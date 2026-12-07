//! "Open in Rex": turn a running local sandbox into a Rex for Mac remote host.
//!
//! The pieces here are pure so they can be tested without a sandbox:
//! the sshd `SetEnv` block that carries the secret proxy into SSH sessions,
//! the managed `~/.ssh` alias with a pinned host key, and the one `Include`
//! line added to the user's SSH config.
//!
//! The real API key never enters the sandbox: only the proxy address, its CA
//! bundle and the `ak-proxy-managed` placeholder are copied into sshd.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// The value the guest sees in place of a real secret.
pub const PROXY_PLACEHOLDER: &str = "ak-proxy-managed";

/// The SSH login user inside managed sandboxes.
pub const SSH_USER: &str = "sandbox";

/// Markers around the block appended to the guest's sshd_config.
pub const SSHD_BEGIN: &str = "# >>> agentkernel open-in-rex proxy env";
pub const SSHD_END: &str = "# <<< agentkernel open-in-rex proxy env";

/// Include line added once, at the top of `~/.ssh/config`.
pub const INCLUDE_LINE: &str = "Include ~/.agentkernel/ssh/rex/*.conf";

/// Variables that point a guest at the secret proxy. Their values are
/// addresses and file paths, never secrets.
const PROXY_VARS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "http_proxy",
    "https_proxy",
    "NO_PROXY",
    "no_proxy",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
];

/// The Rex host alias for a sandbox, such as `ak-claude-bot`.
pub fn host_alias(name: &str) -> String {
    format!("ak-{name}")
}

/// The address to paste into Rex's Add Remote Host.
pub fn rex_url(name: &str) -> String {
    format!("ssh://{SSH_USER}@{}", host_alias(name))
}

fn safe_setenv_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value
            .chars()
            .all(|c| c.is_ascii_graphic() && c != '"' && c != '\\' && c != '\'')
}

fn safe_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit())
}

/// Parse `env -0` output from the guest into name/value pairs.
pub fn parse_env0(output: &str) -> Vec<(String, String)> {
    output
        .split('\0')
        .filter_map(|entry| {
            let entry = entry.trim_start_matches('\n');
            let (name, value) = entry.split_once('=')?;
            safe_env_name(name).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

/// Build the sshd `SetEnv` block from the guest's container environment.
///
/// Only proxy addresses, CA paths, and variables whose value is exactly the
/// proxy placeholder are copied. Anything else, including a real key that
/// somehow reached the guest env, is left out.
pub fn sshd_setenv_block(env: &[(String, String)]) -> String {
    let mut lines = vec![SSHD_BEGIN.to_string()];
    let mut seen = std::collections::BTreeSet::new();
    for (name, value) in env {
        let wanted = PROXY_VARS.contains(&name.as_str()) || value == PROXY_PLACEHOLDER;
        if wanted && safe_env_name(name) && safe_setenv_value(value) && seen.insert(name.clone()) {
            lines.push(format!("SetEnv {name}={value}"));
        }
    }
    lines.push(SSHD_END.to_string());
    lines.join("\n") + "\n"
}

/// Whether the guest env routes HTTPS through the secret proxy at all.
pub fn has_proxy(env: &[(String, String)]) -> bool {
    env.iter()
        .any(|(name, _)| name == "HTTPS_PROXY" || name == "https_proxy")
}

/// A provider key that agent CLIs in a sandbox use, routed through the secret
/// proxy. The vault key name is also the env var the guest sees, holding only
/// the placeholder; the proxy adds the real key on requests to `hosts`.
/// Agents share providers (Pi, OpenCode and Hermes read several), so keys
/// are per provider. Keep this in step with docs/agents/index.md.
pub struct ProviderKey {
    /// Short id used by the API, such as "anthropic".
    pub id: &'static str,
    /// Display name, such as "Anthropic".
    pub provider: &'static str,
    /// Agents on docs/agents that use this key.
    pub agents: &'static [&'static str],
    /// Vault keys to use, in order of preference. Each is also an env var
    /// name the agents read.
    pub vault_keys: &'static [&'static str],
    /// Hosts the proxy adds the key to.
    pub hosts: &'static [&'static str],
    /// Header for the key; `None` means `Authorization: Bearer <key>`.
    pub header: Option<&'static str>,
}

pub const PROVIDER_KEYS: &[ProviderKey] = &[
    ProviderKey {
        id: "anthropic",
        provider: "Anthropic",
        agents: &["Claude Code", "Amp", "Pi", "OpenCode", "Hermes Agent"],
        vault_keys: &["ANTHROPIC_API_KEY"],
        hosts: &["api.anthropic.com"],
        header: Some("x-api-key"),
    },
    ProviderKey {
        id: "openai",
        provider: "OpenAI",
        agents: &["Codex", "Pi", "OpenCode", "Hermes Agent", "Symphony"],
        vault_keys: &["OPENAI_API_KEY"],
        hosts: &["api.openai.com"],
        header: None,
    },
    ProviderKey {
        id: "gemini",
        provider: "Google Gemini",
        agents: &["Gemini CLI", "Antigravity CLI", "Pi", "OpenCode"],
        vault_keys: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        hosts: &["generativelanguage.googleapis.com"],
        header: Some("x-goog-api-key"),
    },
    // Copilot CLI reads COPILOT_GITHUB_TOKEN, GH_TOKEN, then GITHUB_TOKEN,
    // checks the token at api.github.com, then calls the Copilot API.
    ProviderKey {
        id: "github",
        provider: "GitHub Copilot",
        agents: &["Copilot CLI"],
        vault_keys: &["COPILOT_GITHUB_TOKEN", "GITHUB_TOKEN"],
        hosts: &[
            "api.github.com",
            "api.githubcopilot.com",
            "api.individual.githubcopilot.com",
            "api.business.githubcopilot.com",
            "api.enterprise.githubcopilot.com",
        ],
        header: None,
    },
    ProviderKey {
        id: "openrouter",
        provider: "OpenRouter",
        agents: &["Hermes Agent", "OpenCode"],
        vault_keys: &["OPENROUTER_API_KEY"],
        hosts: &["openrouter.ai"],
        header: None,
    },
];

impl ProviderKey {
    /// Secret bindings (CLI form) for this key under `vault_key`.
    pub fn bindings(&self, vault_key: &str) -> Vec<String> {
        self.hosts
            .iter()
            .map(|host| match self.header {
                Some(header) => format!("{vault_key}:{host}:{header}"),
                None => format!("{vault_key}:{host}"),
            })
            .collect()
    }

    /// Whether any binding already sends a key to one of these hosts.
    pub fn is_bound(&self, bindings: &[String]) -> bool {
        bindings.iter().any(|raw| {
            crate::proxy::SecretBinding::parse_cli(raw)
                .map(|(b, _)| {
                    self.hosts
                        .iter()
                        .any(|h| b.target_host.eq_ignore_ascii_case(h))
                })
                .unwrap_or(false)
        })
    }

    /// Whether the guest env holds this key as the proxy placeholder.
    pub fn is_live(&self, env: &[(String, String)]) -> bool {
        env.iter().any(|(name, value)| {
            self.vault_keys.contains(&name.as_str()) && value == PROXY_PLACEHOLDER
        })
    }
}

/// Parses `add_agent_keys`: `all`, `1`, or a comma list of provider ids.
pub fn requested_providers(value: &str) -> Vec<&'static str> {
    let value = value.trim();
    if value.is_empty() {
        return Vec::new();
    }
    if value == "1" || value.eq_ignore_ascii_case("all") {
        return PROVIDER_KEYS.iter().map(|p| p.id).collect();
    }
    PROVIDER_KEYS
        .iter()
        .map(|p| p.id)
        .filter(|id| value.split(',').any(|v| v.trim().eq_ignore_ascii_case(id)))
        .collect()
}

pub const ANTHROPIC: &str = "anthropic";
pub const OPENAI: &str = "openai";

/// Shell run inside the guest (as root) so Claude Code starts signed in with
/// the proxy's placeholder key instead of showing the login picker: it marks
/// onboarding done and pre-approves the placeholder (Claude Code stores the
/// last 20 characters of approved keys). `$1` is the SSH user and `$2` the
/// placeholder. Uses node to merge into an existing ~/.claude.json; without
/// node it only writes a missing file.
pub const CLAUDE_ONBOARD_SCRIPT: &str = r##"set -e
u="$1"; key="$2"
home=$(awk -F: -v u="$u" '$1 == u { print $6 }' /etc/passwd)
[ -n "$home" ] && [ -d "$home" ] || exit 3
f="$home/.claude.json"
if command -v node >/dev/null 2>&1; then
  node -e '
const fs = require("fs");
const [f, key] = process.argv.slice(1);
let c = {};
try { c = JSON.parse(fs.readFileSync(f, "utf8")); } catch (e) {}
if (typeof c !== "object" || c === null || Array.isArray(c)) c = {};
c.hasCompletedOnboarding = true;
const r = (c.customApiKeyResponses && typeof c.customApiKeyResponses === "object") ? c.customApiKeyResponses : {};
const tail = key.slice(-20);
r.approved = Array.isArray(r.approved) ? r.approved : [];
if (!r.approved.includes(tail)) r.approved.push(tail);
r.rejected = Array.isArray(r.rejected) ? r.rejected.filter((k) => k !== tail) : [];
c.customApiKeyResponses = r;
fs.writeFileSync(f, JSON.stringify(c, null, 2) + "\n", { mode: 0o600 });
' "$f" "$key"
elif [ ! -s "$f" ]; then
  printf '{"hasCompletedOnboarding":true,"customApiKeyResponses":{"approved":["%s"],"rejected":[]}}\n' "$key" > "$f"
else
  exit 4
fi
chown "$u" "$f" 2>/dev/null || true
chmod 600 "$f"
"##;

/// Shell run inside the guest (as root) so Codex starts signed in with the
/// proxy's placeholder key: writes `~/.codex/auth.json` in API-key mode, the
/// same file `codex login --with-api-key` writes. An existing auth.json (for
/// example a ChatGPT sign-in) is left alone. `$1` is the SSH user and `$2`
/// the placeholder.
pub const CODEX_ONBOARD_SCRIPT: &str = r##"set -e
u="$1"; key="$2"
home=$(awk -F: -v u="$u" '$1 == u { print $6 }' /etc/passwd)
[ -n "$home" ] && [ -d "$home" ] || exit 3
d="$home/.codex"; f="$d/auth.json"
[ -s "$f" ] && exit 0
mkdir -p "$d"
printf '{\n  "auth_mode": "apikey",\n  "OPENAI_API_KEY": "%s"\n}\n' "$key" > "$f"
chown "$u" "$d" "$f" 2>/dev/null || true
chmod 700 "$d"; chmod 600 "$f"
"##;

/// Shell run inside the guest (as root) that replaces the managed block in
/// sshd_config, checks the config, and reloads sshd. The block is passed as
/// the first argument so nothing is interpolated into the script.
pub const SSHD_APPLY_SCRIPT: &str = r##"set -e
conf=/etc/ssh/sshd_config
test -f "$conf"
tmp=$(mktemp)
awk -v b="# >>> agentkernel open-in-rex proxy env" -v e="# <<< agentkernel open-in-rex proxy env" '
  $0 == b { skip = 1; next }
  $0 == e { skip = 0; next }
  !skip { print }' "$conf" > "$tmp"
printf '\n%s' "$1" >> "$tmp"
/usr/sbin/sshd -t -f "$tmp"
cat "$tmp" > "$conf"
rm -f "$tmp"
if [ -s /run/sshd/agentkernel.pid ]; then
  kill -HUP "$(cat /run/sshd/agentkernel.pid)"
else
  pkill -HUP -x sshd 2>/dev/null || killall -HUP sshd 2>/dev/null || true
fi
"##;

/// Checks the guest has what Rex needs. Prints `rex=<path>` or exits 3.
pub const REX_CHECK_SCRIPT: &str = r#"for p in "$(command -v rex 2>/dev/null)" /usr/bin/rex /usr/local/bin/rex; do
  if [ -n "$p" ] && [ -x "$p" ]; then echo "rex=$p"; exit 0; fi
done
exit 3
"#;

/// Installs the Rex binary (no services) from Superlogical's stable channel.
/// Fetches curl first when the image lacks it, as on Alpine.
pub const REX_INSTALL_SCRIPT: &str = r#"set -e
if ! command -v curl >/dev/null 2>&1; then
  if command -v apk >/dev/null 2>&1; then apk add --no-cache curl >/dev/null
  elif command -v apt-get >/dev/null 2>&1; then apt-get update -qq >/dev/null && apt-get install -y -qq curl ca-certificates >/dev/null
  elif command -v dnf >/dev/null 2>&1; then dnf install -y -q curl >/dev/null
  else echo "No curl and no package manager to install it." >&2; exit 4
  fi
fi
curl -fsSL https://pkgs.superlogical.com/rex/install.sh | sh -s -- --tarball --channel stable
"#;

/// Validate the guest's ed25519 host public key and return `type key`.
pub fn parse_host_key(pubkey: &str) -> Result<String> {
    let mut parts = pubkey.split_whitespace();
    let kind = parts.next().context("Empty host key")?;
    let key = parts.next().context("Host key has no key data")?;
    if kind != "ssh-ed25519" {
        bail!("Unexpected host key type '{kind}'");
    }
    if key.len() < 60
        || key.len() > 120
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
    {
        bail!("Host key data is not valid base64");
    }
    Ok(format!("{kind} {key}"))
}

/// Where the managed SSH files for Rex live.
#[derive(Debug, Clone)]
pub struct RexPaths {
    /// `~/.agentkernel/ssh/rex`
    pub dir: PathBuf,
    /// `~/.agentkernel/ssh/<name>` (key and certificate, shared with `ssh connect`)
    pub key_dir: PathBuf,
    /// `~/.ssh/config`
    pub user_ssh_config: PathBuf,
}

impl RexPaths {
    pub fn for_home(home: &Path, name: &str) -> Self {
        Self {
            dir: home.join(".agentkernel").join("ssh").join("rex"),
            key_dir: home.join(".agentkernel").join("ssh").join(name),
            user_ssh_config: home.join(".ssh").join("config"),
        }
    }

    pub fn conf(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.conf"))
    }

    pub fn known_hosts(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.known_hosts"))
    }
}

fn ssh_path(path: &Path) -> Result<String> {
    let text = path.to_str().context("SSH path is not UTF-8")?;
    if text.contains(['"', '\n', '\r']) {
        bail!("SSH path contains characters ssh_config can't hold");
    }
    Ok(format!("\"{text}\""))
}

/// Render the `Host ak-<name>` block. The host key is pinned in its own
/// known_hosts file, so `StrictHostKeyChecking yes` never prompts.
pub fn render_host_block(name: &str, host: &str, port: u16, paths: &RexPaths) -> Result<String> {
    crate::validation::validate_sandbox_name(name)?;
    let ip_ok = host.parse::<std::net::IpAddr>().is_ok();
    if !ip_ok {
        bail!("Sandbox SSH host must be an IP address, got '{host}'");
    }
    let alias = host_alias(name);
    Ok(format!(
        "# Managed by AgentKernel (Open in Rex). Rewritten on each Open in Rex.\n\
         Host {alias}\n\
         \x20   HostName {host}\n\
         \x20   Port {port}\n\
         \x20   User {SSH_USER}\n\
         \x20   IdentityFile {key}\n\
         \x20   CertificateFile {cert}\n\
         \x20   IdentitiesOnly yes\n\
         \x20   HostKeyAlias {alias}\n\
         \x20   UserKnownHostsFile {known}\n\
         \x20   StrictHostKeyChecking yes\n\
         \x20   ServerAliveInterval 30\n",
        key = ssh_path(&paths.key_dir.join("client_key"))?,
        cert = ssh_path(&paths.key_dir.join("client_key-cert.pub"))?,
        known = ssh_path(&paths.known_hosts(name))?,
    ))
}

/// The known_hosts line pinning the sandbox's host key under its alias.
pub fn known_hosts_line(name: &str, host_key: &str) -> Result<String> {
    Ok(format!(
        "{} {}\n",
        host_alias(name),
        parse_host_key(host_key)?
    ))
}

/// Return the user's SSH config with the managed Include at the top, or
/// `None` when it is already there. `Include` must come before any `Host`
/// block, or it would only apply inside that block.
pub fn with_include(existing: &str) -> Option<String> {
    if existing.lines().any(|line| line.trim() == INCLUDE_LINE) {
        return None;
    }
    let mut out = String::from("# Added by AgentKernel for Open in Rex\n");
    out.push_str(INCLUDE_LINE);
    out.push_str("\n\n");
    out.push_str(existing);
    Some(out)
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("Could not set permissions on {}", path.display()))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

/// Write a file through a temp file and rename, with the given mode.
fn write_private(path: &Path, content: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().context("Path has no parent")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("Could not create {}", parent.display()))?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    std::fs::write(&tmp, content).with_context(|| format!("Could not write {}", tmp.display()))?;
    set_mode(&tmp, mode)?;
    std::fs::rename(&tmp, path).with_context(|| format!("Could not write {}", path.display()))
}

/// Inputs for writing the managed SSH files on the host.
pub struct HostFiles<'a> {
    pub name: &'a str,
    pub host: &'a str,
    pub port: u16,
    pub host_key: &'a str,
    pub client_private_key: &'a str,
    pub client_cert: &'a str,
}

/// Write the key, certificate, alias and pinned host key, then add the
/// Include line to `~/.ssh/config` (after saving a backup) if it's missing.
/// Returns whether `~/.ssh/config` was changed.
pub fn write_host_files(paths: &RexPaths, files: &HostFiles<'_>) -> Result<bool> {
    let block = render_host_block(files.name, files.host, files.port, paths)?;
    let known = known_hosts_line(files.name, files.host_key)?;

    std::fs::create_dir_all(&paths.key_dir)?;
    set_mode(&paths.key_dir, 0o700)?;
    std::fs::create_dir_all(&paths.dir)?;
    set_mode(&paths.dir, 0o700)?;

    write_private(
        &paths.key_dir.join("client_key"),
        files.client_private_key.as_bytes(),
        0o600,
    )?;
    write_private(
        &paths.key_dir.join("client_key-cert.pub"),
        files.client_cert.as_bytes(),
        0o644,
    )?;
    write_private(&paths.known_hosts(files.name), known.as_bytes(), 0o600)?;
    write_private(&paths.conf(files.name), block.as_bytes(), 0o600)?;

    let existing = match std::fs::read_to_string(&paths.user_ssh_config) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("Could not read {}", paths.user_ssh_config.display()));
        }
    };
    let Some(updated) = with_include(&existing) else {
        return Ok(false);
    };
    if !existing.is_empty() {
        let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S");
        let backup = paths
            .user_ssh_config
            .with_file_name(format!("config.bak-agentkernel-{stamp}"));
        std::fs::copy(&paths.user_ssh_config, &backup)
            .with_context(|| format!("Could not back up to {}", backup.display()))?;
        set_mode(&backup, 0o600)?;
    } else if let Some(ssh_dir) = paths.user_ssh_config.parent() {
        std::fs::create_dir_all(ssh_dir)?;
        set_mode(ssh_dir, 0o700)?;
    }
    write_private(&paths.user_ssh_config, updated.as_bytes(), 0o600)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    fn provider(id: &str) -> &'static ProviderKey {
        PROVIDER_KEYS.iter().find(|k| k.id == id).unwrap()
    }

    #[test]
    fn provider_key_bindings_and_detection() {
        let anthropic = provider(ANTHROPIC);
        let b = anthropic.bindings("ANTHROPIC_API_KEY");
        assert_eq!(b, vec!["ANTHROPIC_API_KEY:api.anthropic.com:x-api-key"]);
        let (parsed, inline) = crate::proxy::SecretBinding::parse_cli(&b[0]).unwrap();
        assert!(inline.is_none());
        assert_eq!(parsed.header_name, "x-api-key");
        assert_eq!(parsed.header_prefix, "");
        assert!(anthropic.is_bound(&b));
        assert!(anthropic.is_bound(&["MY_KEY:API.anthropic.com".to_string()]));
        assert!(!anthropic.is_bound(&["OPENAI_API_KEY:api.openai.com".to_string()]));

        let b = provider(OPENAI).bindings("OPENAI_API_KEY");
        assert_eq!(b, vec!["OPENAI_API_KEY:api.openai.com"]);
        let (parsed, _) = crate::proxy::SecretBinding::parse_cli(&b[0]).unwrap();
        assert_eq!(parsed.header_name, "Authorization");
        assert_eq!(parsed.header_prefix, "Bearer ");

        let b = provider("gemini").bindings("GEMINI_API_KEY");
        let (parsed, _) = crate::proxy::SecretBinding::parse_cli(&b[0]).unwrap();
        assert_eq!(parsed.header_name, "x-goog-api-key");

        let github = provider("github");
        let b = github.bindings("GITHUB_TOKEN");
        assert_eq!(b.len(), github.hosts.len());
        assert!(b.contains(&"GITHUB_TOKEN:api.github.com".to_string()));
        assert!(github.is_bound(&b));

        for p in PROVIDER_KEYS {
            assert!(!p.agents.is_empty() && !p.hosts.is_empty() && !p.vault_keys.is_empty());
            for raw in p.bindings(p.vault_keys[0]) {
                let (parsed, inline) = crate::proxy::SecretBinding::parse_cli(&raw).unwrap();
                assert!(inline.is_none(), "{raw}");
                assert_eq!(parsed.secret_key, p.vault_keys[0]);
            }
        }
    }

    #[test]
    fn provider_key_live_only_with_placeholder() {
        let openai = provider(OPENAI);
        let env = vec![("OPENAI_API_KEY".to_string(), PROXY_PLACEHOLDER.to_string())];
        assert!(openai.is_live(&env));
        let real = vec![("OPENAI_API_KEY".to_string(), "sk-real".to_string())];
        assert!(!openai.is_live(&real));
        let env = vec![(
            "COPILOT_GITHUB_TOKEN".to_string(),
            PROXY_PLACEHOLDER.to_string(),
        )];
        assert!(provider("github").is_live(&env));
        assert!(
            PROXY_PLACEHOLDER.len() <= 20,
            "Claude Code stores the last 20 chars"
        );
    }

    #[test]
    fn requested_providers_parsing() {
        assert_eq!(requested_providers("").len(), 0);
        assert_eq!(requested_providers("1").len(), PROVIDER_KEYS.len());
        assert_eq!(requested_providers("ALL").len(), PROVIDER_KEYS.len());
        assert_eq!(
            requested_providers("openai, github"),
            vec!["openai", "github"]
        );
        assert_eq!(requested_providers("nope"), Vec::<&str>::new());
    }

    use super::*;

    const REAL_KEY: &str = "sk-ant-api03-REALSECRETVALUE";

    fn env() -> Vec<(String, String)> {
        vec![
            ("PATH".into(), "/usr/bin".into()),
            ("HTTPS_PROXY".into(), "http://192.168.64.1:41234".into()),
            ("https_proxy".into(), "http://192.168.64.1:41234".into()),
            (
                "NODE_EXTRA_CA_CERTS".into(),
                "/etc/agentkernel/proxy-ca.pem".into(),
            ),
            ("ANTHROPIC_API_KEY".into(), PROXY_PLACEHOLDER.into()),
            ("OPENAI_API_KEY".into(), REAL_KEY.into()),
            ("GITHUB_TOKEN".into(), "ghp_shouldnotleak".into()),
        ]
    }

    #[test]
    fn setenv_block_carries_proxy_and_placeholder_only() {
        let block = sshd_setenv_block(&env());
        assert!(block.starts_with(SSHD_BEGIN));
        assert!(block.trim_end().ends_with(SSHD_END));
        assert!(block.contains("SetEnv HTTPS_PROXY=http://192.168.64.1:41234\n"));
        assert!(block.contains("SetEnv NODE_EXTRA_CA_CERTS=/etc/agentkernel/proxy-ca.pem\n"));
        assert!(block.contains("SetEnv ANTHROPIC_API_KEY=ak-proxy-managed\n"));
        assert!(!block.contains(REAL_KEY));
        assert!(!block.contains("ghp_"));
        assert!(!block.contains("PATH="));
    }

    #[test]
    fn setenv_block_drops_values_sshd_would_misparse() {
        let env = vec![
            ("HTTPS_PROXY".into(), "http://a b".into()),
            ("NO_PROXY".into(), "x\"y".into()),
        ];
        let block = sshd_setenv_block(&env);
        assert!(!block.contains("SetEnv"));
    }

    #[test]
    fn parses_env0_output() {
        let parsed = parse_env0("A=1\0HTTPS_PROXY=http://x:1\0bad name=2\0\0");
        assert_eq!(
            parsed,
            vec![
                ("A".to_string(), "1".to_string()),
                ("HTTPS_PROXY".to_string(), "http://x:1".to_string())
            ]
        );
        assert!(has_proxy(&parsed));
    }

    #[test]
    fn host_block_pins_key_and_uses_managed_cert() {
        let paths = RexPaths::for_home(Path::new("/Users/me"), "claude-bot");
        let block = render_host_block("claude-bot", "192.168.64.5", 22, &paths).unwrap();
        assert!(block.contains("Host ak-claude-bot\n"));
        assert!(block.contains("HostName 192.168.64.5\n"));
        assert!(block.contains("Port 22\n"));
        assert!(block.contains("User sandbox\n"));
        assert!(
            block.contains("IdentityFile \"/Users/me/.agentkernel/ssh/claude-bot/client_key\"\n")
        );
        assert!(block.contains("StrictHostKeyChecking yes\n"));
        assert!(block.contains(
            "UserKnownHostsFile \"/Users/me/.agentkernel/ssh/rex/claude-bot.known_hosts\"\n"
        ));
        assert!(!block.contains("StrictHostKeyChecking no"));
    }

    #[test]
    fn host_block_rejects_hostnames_and_bad_names() {
        let paths = RexPaths::for_home(Path::new("/h"), "x");
        assert!(render_host_block("x", "evil.example\nHost *", 22, &paths).is_err());
        assert!(render_host_block("bad name", "127.0.0.1", 22, &paths).is_err());
    }

    #[test]
    fn known_hosts_line_validates_key() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGq1n1u6d0mYc1Yb0Xv8m4v0bD0p1s2t3u4v5w6x7y8z root@sandbox";
        let line = known_hosts_line("claude-bot", key).unwrap();
        assert_eq!(
            line,
            "ak-claude-bot ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGq1n1u6d0mYc1Yb0Xv8m4v0bD0p1s2t3u4v5w6x7y8z\n"
        );
        assert!(known_hosts_line("x", "ssh-rsa AAAA").is_err());
        assert!(known_hosts_line("x", "ssh-ed25519 not*base64").is_err());
    }

    #[test]
    fn include_goes_first_and_only_once() {
        let updated = with_include("Host github.com\n    User git\n").unwrap();
        let first_directive = updated
            .lines()
            .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .unwrap();
        assert_eq!(first_directive, INCLUDE_LINE);
        assert!(updated.ends_with("Host github.com\n    User git\n"));
        assert!(with_include(&updated).is_none());
    }

    #[test]
    fn url_and_alias() {
        assert_eq!(rex_url("claude-bot"), "ssh://sandbox@ak-claude-bot");
    }

    #[test]
    fn writes_files_and_backs_up_ssh_config() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh/config"), "Host gh\n  User git\n").unwrap();
        let paths = RexPaths::for_home(home, "claude-bot");
        let key =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGq1n1u6d0mYc1Yb0Xv8m4v0bD0p1s2t3u4v5w6x7y8z";
        let files = HostFiles {
            name: "claude-bot",
            host: "127.0.0.1",
            port: 32768,
            host_key: key,
            client_private_key: "PRIVATE",
            client_cert: "CERT",
        };
        assert!(write_host_files(&paths, &files).unwrap());
        // Second run leaves ~/.ssh/config alone.
        assert!(!write_host_files(&paths, &files).unwrap());
        let config = std::fs::read_to_string(home.join(".ssh/config")).unwrap();
        assert_eq!(config.matches(INCLUDE_LINE).count(), 1);
        assert!(config.ends_with("Host gh\n  User git\n"));
        let backups: Vec<_> = std::fs::read_dir(home.join(".ssh"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.bak-agentkernel-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert!(paths.conf("claude-bot").exists());
        assert!(
            std::fs::read_to_string(paths.known_hosts("claude-bot"))
                .unwrap()
                .starts_with("ak-claude-bot ssh-ed25519 ")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.key_dir.join("client_key"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}

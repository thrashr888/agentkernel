//! Setup and installation management for agentkernel.
//!
//! Handles downloading/building kernel, rootfs, and Firecracker.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::plugin_installer;

/// Supported runtime versions used for fresh AgentKernel installations.
/// Existing user-provided binaries and kernel images are detected before these
/// defaults are used, so upgrading AgentKernel does not replace explicit picks.
pub const DEFAULT_FIRECRACKER_VERSION: &str = "v1.16.1";
pub const DEFAULT_CLOUD_HYPERVISOR_VERSION: &str = "v53.0";
pub const DEFAULT_KERNEL_VERSION: &str = "6.18.45";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FirecrackerRelease {
    arch: &'static str,
    sha256: &'static str,
}

fn firecracker_release(arch: &str) -> Result<FirecrackerRelease> {
    match arch {
        "x86_64" => Ok(FirecrackerRelease {
            arch: "x86_64",
            sha256: "382a02a869e4d6d5cb14c40577f9545e8458021ea8b0b2d3fc10ec14d9c242e6",
        }),
        "aarch64" => Ok(FirecrackerRelease {
            arch: "aarch64",
            sha256: "8d0e69f6d6f9a1724551f607f18504052c16c1828ee3d4d7b6e6c73380871e0e",
        }),
        other => bail!("Unsupported Firecracker architecture: {other}"),
    }
}

fn firecracker_asset_name(release: FirecrackerRelease) -> String {
    format!(
        "firecracker-{}-{}.tgz",
        DEFAULT_FIRECRACKER_VERSION, release.arch
    )
}

fn firecracker_download_url(release: FirecrackerRelease) -> String {
    format!(
        "https://github.com/firecracker-microvm/firecracker/releases/download/{}/{}",
        DEFAULT_FIRECRACKER_VERSION,
        firecracker_asset_name(release)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CloudHypervisorRelease {
    arch: &'static str,
    sha256: &'static str,
}

fn cloud_hypervisor_supported(os: &str, arch: &str) -> bool {
    os == "linux" && arch == "x86_64"
}

fn cloud_hypervisor_release(arch: &str) -> Result<CloudHypervisorRelease> {
    match arch {
        "x86_64" => Ok(CloudHypervisorRelease {
            arch: "x86_64",
            sha256: "448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc",
        }),
        "aarch64" => Ok(CloudHypervisorRelease {
            arch: "aarch64",
            sha256: "f192b510eea1c710cbc439d716bb0573c223fc463dbe3e6523788a2b7ef62850",
        }),
        other => bail!("Unsupported Cloud Hypervisor architecture: {other}"),
    }
}

fn cloud_hypervisor_asset_name(release: CloudHypervisorRelease) -> String {
    if release.arch == "x86_64" {
        "cloud-hypervisor-static".to_string()
    } else {
        "cloud-hypervisor-static-aarch64".to_string()
    }
}

fn cloud_hypervisor_download_url(release: CloudHypervisorRelease) -> String {
    format!(
        "https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/{}/{}",
        DEFAULT_CLOUD_HYPERVISOR_VERSION,
        cloud_hypervisor_asset_name(release)
    )
}

/// Runtime options for rootfs
pub const RUNTIMES: &[(&str, &str)] = &[
    ("base", "Minimal Alpine Linux (~64MB)"),
    ("python", "Python 3.12 with pip (~256MB)"),
    ("node", "Node.js 20 LTS with npm (~256MB)"),
    ("go", "Go toolchain (~512MB)"),
    ("rust", "Rust with Cargo (~512MB)"),
    ("k8s-node", "Liquid Metal Ubuntu Kubernetes node (~1.5GB)"),
];

/// Setup configuration
#[allow(dead_code)]
pub struct SetupConfig {
    pub data_dir: PathBuf,
    pub kernel_version: String,
    pub runtimes: Vec<String>,
    pub install_firecracker: bool,
    pub install_cloud_hypervisor: bool,
}

impl Default for SetupConfig {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
            kernel_version: DEFAULT_KERNEL_VERSION.to_string(),
            runtimes: vec!["base".to_string()],
            install_firecracker: true,
            install_cloud_hypervisor: cloud_hypervisor_supported(
                std::env::consts::OS,
                std::env::consts::ARCH,
            ),
        }
    }
}

/// Get the default data directory
pub fn default_data_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".local/share/agentkernel")
    } else {
        PathBuf::from("/usr/local/share/agentkernel")
    }
}

/// Check what components are installed
pub fn check_installation() -> SetupStatus {
    let data_dir = default_data_dir();

    // Check KVM status - distinguish between "not present" and "permission denied"
    let kvm_path = std::path::PathBuf::from("/dev/kvm");
    let kvm_exists = kvm_path.exists();
    let kvm_accessible = check_kvm();
    let kvm_permission_denied = kvm_exists && !kvm_accessible;

    SetupStatus {
        kernel_installed: find_kernel(&data_dir).is_some(),
        rootfs_base_installed: data_dir.join("images/rootfs/base.ext4").exists(),
        rootfs_python_installed: data_dir.join("images/rootfs/python.ext4").exists(),
        rootfs_node_installed: data_dir.join("images/rootfs/node.ext4").exists(),
        firecracker_installed: find_firecracker().is_some(),
        cloud_hypervisor_installed: find_cloud_hypervisor().is_some(),
        kvm_available: kvm_accessible,
        kvm_permission_denied,
        docker_available: check_docker(),
        apple_containers_available: check_apple_containers(),
        macos_version_supported: check_macos_version(),
    }
}

/// Installation status
#[derive(Debug)]
#[allow(dead_code)]
pub struct SetupStatus {
    pub kernel_installed: bool,
    pub rootfs_base_installed: bool,
    pub rootfs_python_installed: bool,
    pub rootfs_node_installed: bool,
    pub firecracker_installed: bool,
    pub cloud_hypervisor_installed: bool,
    pub kvm_available: bool,
    /// True if /dev/kvm exists but user lacks permission to access it
    pub kvm_permission_denied: bool,
    pub docker_available: bool,
    /// True if Apple containers CLI is installed (macOS 26+)
    pub apple_containers_available: bool,
    /// True if macOS version supports Apple containers (26+)
    pub macos_version_supported: bool,
}

impl SetupStatus {
    pub fn is_ready(&self) -> bool {
        // For Firecracker/CH backend, we need kernel + rootfs
        let vmm_ready = self.kvm_available && self.kernel_installed && self.rootfs_base_installed;

        // For container backends (Docker/Apple), just need the backend available
        let container_ready = self.docker_available || self.apple_containers_available;

        // If KVM is available, require VMM assets
        if self.kvm_available {
            return vmm_ready;
        }

        container_ready
    }

    pub fn print(&self) {
        println!("Setup Status:");
        println!(
            "  Kernel:      {}",
            if self.kernel_installed {
                "installed"
            } else {
                "not installed"
            }
        );
        println!(
            "  Rootfs base: {}",
            if self.rootfs_base_installed {
                "installed"
            } else {
                "not installed"
            }
        );
        println!(
            "  Firecracker: {}",
            if self.firecracker_installed {
                "installed"
            } else {
                "not installed"
            }
        );
        println!(
            "  Cloud Hypervisor: {}",
            if self.cloud_hypervisor_installed {
                "installed"
            } else {
                "not installed"
            }
        );
        // Show KVM status with helpful message if permission denied
        let kvm_status = if self.kvm_available {
            "available"
        } else if self.kvm_permission_denied {
            "permission denied"
        } else {
            "not available"
        };
        println!("  KVM:         {}", kvm_status);

        // Show guidance for KVM permission issues
        if self.kvm_permission_denied {
            println!();
            println!("  ⚠️  /dev/kvm exists but you don't have permission to access it.");
            println!("  Fix with: sudo usermod -aG kvm $USER && newgrp kvm");
        }

        println!(
            "  Docker:      {}",
            if self.docker_available {
                "available"
            } else {
                "not available"
            }
        );

        // Show Apple containers status on macOS
        if cfg!(target_os = "macos") {
            let apple_status = if self.apple_containers_available {
                "available"
            } else if self.macos_version_supported {
                "not installed (macOS 26+ detected)"
            } else {
                "not available (requires macOS 26+)"
            };
            println!("  Apple Containers: {}", apple_status);

            // Show installation hint if macOS 26+ but CLI not installed
            if self.macos_version_supported && !self.apple_containers_available {
                println!();
                println!("  💡 Apple Containers provides VM-level isolation on macOS.");
                println!("  Install from: https://github.com/apple/container/releases");
            }
        }
    }
}

/// Find installed kernel
fn find_kernel(data_dir: &Path) -> Option<PathBuf> {
    let kernel_dir = data_dir.join("images/kernel");
    if kernel_dir.exists()
        && let Ok(entries) = std::fs::read_dir(&kernel_dir)
    {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with("vmlinux-") && name_str.ends_with("-agentkernel") {
                return Some(entry.path());
            }
        }
    }
    None
}

/// Find Cloud Hypervisor binary
fn find_cloud_hypervisor() -> Option<PathBuf> {
    let data_dir = default_data_dir();
    let local_ch = data_dir.join("bin/cloud-hypervisor");
    if local_ch.exists() {
        return Some(local_ch);
    }
    None
}

/// Find Firecracker binary
fn find_firecracker() -> Option<PathBuf> {
    // Check agentkernel's own bin directory first
    let data_dir = default_data_dir();
    let local_fc = data_dir.join("bin/firecracker");
    if local_fc.exists() {
        return Some(local_fc);
    }

    // Check PATH
    if let Ok(output) = Command::new("which").arg("firecracker").output()
        && output.status.success()
    {
        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !path.is_empty() {
            return Some(PathBuf::from(path));
        }
    }

    // Check common locations
    let locations = ["/usr/local/bin/firecracker", "/usr/bin/firecracker"];

    for loc in locations {
        let path = PathBuf::from(loc);
        if path.exists() {
            return Some(path);
        }
    }

    None
}

/// Check if KVM is available and accessible
///
/// Returns true only if /dev/kvm exists AND the current user has read/write access.
/// This prevents the confusing case where status says "KVM: available" but operations fail.
fn check_kvm() -> bool {
    let kvm_path = std::path::PathBuf::from("/dev/kvm");
    if !kvm_path.exists() {
        return false;
    }

    // Check if we can actually access KVM (not just that it exists)
    // Try to open with read/write to verify permissions
    #[cfg(unix)]
    {
        use std::fs::OpenOptions;
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&kvm_path)
            .is_ok()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Check if Docker is available
fn check_docker() -> bool {
    Command::new("docker")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Check if Apple containers CLI is installed
fn check_apple_containers() -> bool {
    Command::new("container")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Check if macOS version supports Apple containers (26+)
fn check_macos_version() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }

    Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .and_then(|output| {
            String::from_utf8(output.stdout).ok().and_then(|version| {
                version
                    .trim()
                    .split('.')
                    .next()
                    .and_then(|major| major.parse::<u32>().ok())
                    .map(|major| major >= 26)
            })
        })
        .unwrap_or(false)
}

/// Initialize Apple containers system (start service and download kernel if needed)
fn initialize_apple_containers() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if crate::backend::apple::apple_system_running() {
            println!("  Apple container system already running");
            return Ok(());
        }

        crate::backend::apple::start_apple_system()?;
        println!("  Apple container system started");

        // Pre-pull alpine image for faster first run
        println!("  Pre-pulling alpine:3.24 image...");
        let _ = Command::new("container")
            .args(["image", "pull", "alpine:3.24"])
            .output();

        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    bail!("Apple containers are only available on macOS")
}

/// Prompt user to select from options
#[allow(dead_code)]
pub fn prompt_select(prompt: &str, options: &[(&str, &str)], default: usize) -> Result<usize> {
    println!("\n{}", prompt);
    for (i, (name, desc)) in options.iter().enumerate() {
        let marker = if i == default { " (recommended)" } else { "" };
        println!("  {}. {} - {}{}", i + 1, name, desc, marker);
    }

    print!("\nEnter choice [{}]: ", default + 1);
    io::stdout().flush()?;

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let input = input.trim();

    if input.is_empty() {
        return Ok(default);
    }

    match input.parse::<usize>() {
        Ok(n) if n >= 1 && n <= options.len() => Ok(n - 1),
        _ => {
            println!("Invalid choice, using default.");
            Ok(default)
        }
    }
}

/// Prompt user for yes/no
pub fn prompt_yes_no(prompt: &str, default: bool) -> Result<bool> {
    let default_str = if default { "Y/n" } else { "y/N" };
    print!("{} [{}]: ", prompt, default_str);
    io::stdout().flush()?;

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let input = input.trim().to_lowercase();

    if input.is_empty() {
        return Ok(default);
    }

    Ok(input == "y" || input == "yes")
}

/// Prompt user to select multiple options
pub fn prompt_multi_select(
    prompt: &str,
    options: &[(&str, &str)],
    defaults: &[usize],
) -> Result<Vec<usize>> {
    println!("\n{}", prompt);
    for (i, (name, desc)) in options.iter().enumerate() {
        let marker = if defaults.contains(&i) { " *" } else { "" };
        println!("  {}. {} - {}{}", i + 1, name, desc, marker);
    }
    println!("\n  (* = selected by default)");

    print!("Enter choices (comma-separated) or press Enter for defaults: ");
    io::stdout().flush()?;

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let input = input.trim();

    if input.is_empty() {
        return Ok(defaults.to_vec());
    }

    let mut selected = Vec::new();
    for part in input.split(',') {
        let part = part.trim();
        if let Ok(n) = part.parse::<usize>()
            && n >= 1
            && n <= options.len()
            && !selected.contains(&(n - 1))
        {
            selected.push(n - 1);
        }
    }

    if selected.is_empty() {
        return Ok(defaults.to_vec());
    }

    Ok(selected)
}

fn validate_runtime(runtime: &str) -> Result<()> {
    if !RUNTIMES.iter().any(|(name, _)| *name == runtime) {
        bail!(
            "Unsupported setup runtime '{runtime}'; choose one of: {}",
            RUNTIMES
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(())
}

/// Run the interactive setup
pub async fn run_setup(non_interactive: bool, runtimes: Option<Vec<String>>) -> Result<()> {
    // Validate before installation checks, downloads, or privileged Docker work.
    if let Some(requested) = &runtimes {
        if requested.is_empty() {
            bail!("At least one setup runtime must be supplied");
        }
        for runtime in requested {
            validate_runtime(runtime)?;
        }
    }
    println!("=== Agentkernel Setup ===\n");

    let status = check_installation();
    status.print();

    if status.is_ready() && non_interactive && runtimes.is_none() {
        println!("\nAgentkernel is already set up and ready to use!");
        warn_about_stale_rootfs(&default_data_dir());
        offer_plugin_install(non_interactive)?;
        return Ok(());
    }

    // Check platform requirements
    if !status.kvm_available && !status.docker_available {
        println!("\nWarning: Neither KVM nor Docker is available.");
        println!("  - On Linux: Ensure /dev/kvm exists and is accessible");
        println!("  - On macOS: Install Docker Desktop");
        if !non_interactive && !prompt_yes_no("Continue anyway?", false)? {
            return Ok(());
        }
    }

    let data_dir = default_data_dir();
    println!("\nInstall location: {}", data_dir.display());

    // Determine what to install
    let mut install_kernel = !status.kernel_installed;
    let mut install_firecracker = !status.firecracker_installed;
    let cloud_hypervisor_supported =
        cloud_hypervisor_supported(std::env::consts::OS, std::env::consts::ARCH);
    let mut install_cloud_hypervisor =
        cloud_hypervisor_supported && !status.cloud_hypervisor_installed;
    let mut runtimes_to_install: Vec<String> = Vec::new();

    if let Some(r) = runtimes {
        runtimes_to_install = r;
    } else if non_interactive {
        // Non-interactive: install everything needed
        if !status.rootfs_base_installed {
            runtimes_to_install.push("base".to_string());
        }
    } else {
        // Interactive mode: ask user
        if !status.kernel_installed {
            install_kernel = prompt_yes_no("\nBuild and install kernel?", true)?;
        }

        if !status.firecracker_installed {
            install_firecracker = prompt_yes_no("Download and install Firecracker?", true)?;
        }

        if cloud_hypervisor_supported && !status.cloud_hypervisor_installed {
            install_cloud_hypervisor =
                prompt_yes_no("Download and install Cloud Hypervisor?", true)?;
        }

        // Ask which runtimes to install
        let runtime_options: Vec<(&str, &str)> = RUNTIMES.to_vec();
        let defaults = vec![0]; // base is default

        let selected = prompt_multi_select(
            "Which runtimes would you like to install?",
            &runtime_options,
            &defaults,
        )?;

        for idx in selected {
            let runtime = RUNTIMES[idx].0;
            let rootfs_path = data_dir.join(format!("images/rootfs/{}.ext4", runtime));
            if !rootfs_path.exists() {
                runtimes_to_install.push(runtime.to_string());
            }
        }
    }

    if status.is_ready()
        && !install_kernel
        && !install_firecracker
        && !install_cloud_hypervisor
        && runtimes_to_install.is_empty()
    {
        println!("Agentkernel is already set up and ready to use!\n");
        warn_about_stale_rootfs(&data_dir);
    } else {
        // Create directories
        std::fs::create_dir_all(data_dir.join("images/kernel"))?;
        std::fs::create_dir_all(data_dir.join("images/rootfs"))?;
        std::fs::create_dir_all(data_dir.join("bin"))?;

        // Check for Docker (needed for building)
        if (install_kernel || !runtimes_to_install.is_empty()) && !status.docker_available {
            bail!(
                "Docker is required to build kernel and rootfs images. Please install Docker first."
            );
        }
    }

    // Install kernel
    if install_kernel {
        println!("\n==> Building kernel...");
        build_kernel(&data_dir).await?;
    }

    // Install runtimes
    for runtime in &runtimes_to_install {
        println!("\n==> Building {} rootfs...", runtime);
        build_rootfs(&data_dir, runtime).await?;
    }

    // Install Firecracker
    if install_firecracker {
        println!("\n==> Installing Firecracker...");
        install_firecracker_binary(&data_dir).await?;
    }

    // Install Cloud Hypervisor
    if install_cloud_hypervisor {
        println!("\n==> Installing Cloud Hypervisor...");
        install_cloud_hypervisor_binary(&data_dir).await?;
    }

    // Pre-pull Docker images for faster container startup
    if status.docker_available {
        println!("\n==> Pre-pulling Docker images...");
        if let Err(e) = prepull_docker_images(false) {
            eprintln!("Warning: Failed to pre-pull some images: {}", e);
        }
    }

    // Initialize Apple containers system if available
    if status.macos_version_supported && status.apple_containers_available {
        println!("\n==> Initializing Apple container system...");
        if let Err(e) = initialize_apple_containers() {
            eprintln!("Warning: Failed to initialize Apple containers: {}", e);
        }
    }

    println!("\n=== Setup Complete ===");

    // Re-check status after installation
    let final_status = check_installation();

    // Offer verification test if Firecracker backend is available
    if final_status.kernel_installed
        && final_status.rootfs_base_installed
        && final_status.firecracker_installed
    {
        if final_status.kvm_available {
            if !non_interactive {
                println!();
                if prompt_yes_no("Run a quick verification test?", true)? {
                    run_verification_test(&data_dir).await?;
                }
            }
        } else if final_status.kvm_permission_denied {
            println!(
                "\n⚠️  KVM permission denied - you need to fix this before using Firecracker."
            );
            println!("\nTo fix KVM permissions:");
            println!("  1. Add yourself to the kvm group:");
            println!("     sudo usermod -aG kvm $USER");
            println!("  2. Apply the group change (choose one):");
            println!("     - Log out and back in, OR");
            println!("     - Run: newgrp kvm");
            println!("     - Run commands with: sg kvm -c 'agentkernel start ...'");
            println!("\nAfter fixing permissions, run: agentkernel setup --verify");
        }
    }

    offer_plugin_install(non_interactive)?;

    println!("\nYou can now create sandboxes with:");
    println!("  agentkernel create my-sandbox");
    println!("  agentkernel start my-sandbox");

    Ok(())
}

/// Build the kernel
async fn build_kernel(data_dir: &Path) -> Result<()> {
    build_kernel_with_docker(data_dir, Path::new("docker")).await
}

// Keep a single source-build path for every architecture. An explicit executable
// makes the orchestration testable without downloading or compiling a kernel.
async fn build_kernel_with_docker(data_dir: &Path, docker: &Path) -> Result<()> {
    // Find the build script in the source directory or use embedded version
    let script_content = include_str!("../images/build/build-kernel.sh");
    let config_content = include_str!("../images/kernel/microvm.config");

    // Create temp directory for build
    let build_context = tempfile::tempdir().context("Failed to create kernel build directory")?;
    let temp_dir = build_context.path();

    // Write build script and config
    let script_path = temp_dir.join("build-kernel.sh");
    let config_path = temp_dir.join("microvm.config");
    std::fs::write(&script_path, script_content)?;
    std::fs::write(&config_path, config_content)?;

    // Make script executable
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))?;
    }

    // Build Docker image
    let dockerfile = r#"
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y \
    build-essential bc bison flex libelf-dev libssl-dev curl xz-utils cpio \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY build-kernel.sh /build/
COPY microvm.config /kernel/
RUN chmod +x /build/build-kernel.sh
RUN mkdir -p /kernel
ENV BUILD_DIR=/tmp/kernel-build
ENTRYPOINT ["/build/build-kernel.sh"]
CMD ["__AGENTKERNEL_DEFAULT_KERNEL__"]
"#;

    let dockerfile_path = temp_dir.join("Dockerfile");
    std::fs::write(
        &dockerfile_path,
        dockerfile.replace("__AGENTKERNEL_DEFAULT_KERNEL__", DEFAULT_KERNEL_VERSION),
    )?;

    // Build the Docker image
    let status = Command::new(docker)
        .args(["build", "-t", "agentkernel-kernel-builder", "."])
        .current_dir(temp_dir)
        .status()
        .context("Failed to build kernel builder Docker image")?;

    if !status.success() {
        bail!("Failed to build kernel builder Docker image");
    }

    // Run the build
    let kernel_dir = data_dir.join("images/kernel");
    std::fs::create_dir_all(&kernel_dir)?;

    // Copy config to kernel dir BEFORE running Docker (volume mount shadows image contents)
    std::fs::write(kernel_dir.join("microvm.config"), config_content)?;

    let status = Command::new(docker)
        .args([
            "run",
            "--rm",
            "-v",
            &format!("{}:/kernel", kernel_dir.display()),
            "agentkernel-kernel-builder",
            DEFAULT_KERNEL_VERSION,
        ])
        .status()
        .context("Failed to run kernel build")?;

    if !status.success() {
        bail!("Kernel build failed");
    }

    println!("Kernel installed to: {}", kernel_dir.display());
    Ok(())
}

const GUEST_AGENT_MAIN_SOURCE: &str = include_str!("embedded/guest_agent_main.rs");
const GUEST_AGENT_PTY_SOURCE: &str = include_str!("embedded/guest_agent_pty.rs");
const GUEST_AGENT_CARGO_SOURCE: &str = include_str!("embedded/guest_agent_cargo.toml");
// Keep the canonical optional Docker gate in the outer CLI crate: Cargo
// omits nested crates from the CLI package. The guest crate uses these same
// sources, but the ordinary Firecracker setup does not build the gate.
const GUEST_AGENT_REX_GATE_MAIN_SOURCE: &str = include_str!("embedded/docker_rex_gate/main.rs");
const GUEST_AGENT_REX_GATE_SUPERVISOR_SOURCE: &str =
    include_str!("embedded/docker_rex_gate/supervisor.rs");

// Keep the build image at least as new as the declared guest MSRV.
const GUEST_AGENT_DOCKERFILE: &str = r#"
FROM rust:1.89-alpine AS builder
RUN apk add --no-cache musl-dev
WORKDIR /build
COPY . .
RUN cargo build --release --bin agent --target x86_64-unknown-linux-musl 2>/dev/null || cargo build --release --bin agent
RUN cp target/*/release/agent /agent || cp target/release/agent /agent

FROM scratch
COPY --from=builder /agent /agent
CMD ["/agent"]
"#;

/// Embedded guest-agent sources in the layout the Docker build expects.
const GUEST_AGENT_SOURCES: [(&str, &str); 5] = [
    ("Cargo.toml", GUEST_AGENT_CARGO_SOURCE),
    ("src/main.rs", GUEST_AGENT_MAIN_SOURCE),
    ("src/pty.rs", GUEST_AGENT_PTY_SOURCE),
    (
        "src/docker_rex_gate/main.rs",
        GUEST_AGENT_REX_GATE_MAIN_SOURCE,
    ),
    (
        "src/docker_rex_gate/supervisor.rs",
        GUEST_AGENT_REX_GATE_SUPERVISOR_SOURCE,
    ),
];

/// Sidecar next to `bin/agent` recording which embedded sources built it.
const GUEST_AGENT_DIGEST_FILE: &str = "agent.source-sha256";

/// SHA-256 over the embedded guest-agent sources.
///
/// `agentkernel setup` used to reuse any existing `bin/agent` forever, so a
/// rootfs rebuilt by a newer binary could still ship an agent from an older
/// one (for example without the loopback bring-up from #215, leaving
/// 127.0.0.1 unreachable in the guest). A change in this digest forces a
/// rebuild.
fn embedded_guest_agent_source_digest() -> String {
    let mut hasher = Sha256::new();
    for (relative_path, contents) in GUEST_AGENT_SOURCES {
        hasher.update(relative_path.as_bytes());
        hasher.update([0u8]);
        hasher.update(contents.as_bytes());
        hasher.update([0u8]);
    }
    hex::encode(hasher.finalize())
}

/// True when `bin/agent` exists and was built from the embedded sources this
/// binary carries. A missing sidecar means an agent of unknown origin, which
/// counts as stale.
fn guest_agent_is_current(data_dir: &Path) -> bool {
    let bin_dir = data_dir.join("bin");
    if !bin_dir.join("agent").is_file() {
        return false;
    }
    std::fs::read_to_string(bin_dir.join(GUEST_AGENT_DIGEST_FILE))
        .map(|recorded| recorded.trim() == embedded_guest_agent_source_digest())
        .unwrap_or(false)
}

/// Digest of everything setup bakes into a `runtime` rootfs from this
/// binary: the guest-agent sources and the init script.
fn guest_payload_digest(runtime: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(embedded_guest_agent_source_digest().as_bytes());
    hasher.update([0u8]);
    hasher.update(guest_init_script(runtime).as_bytes());
    hex::encode(hasher.finalize())
}

/// Sidecar next to `images/rootfs/<runtime>.ext4` recording its payload digest.
fn rootfs_payload_digest_path(data_dir: &Path, runtime: &str) -> PathBuf {
    data_dir.join(format!("images/rootfs/{runtime}.ext4.guest-sha256"))
}

/// Installed runtimes whose rootfs was built by an older binary, or before
/// payload digests were recorded. Setup does not rebuild them on its own, but
/// it says so, because a stale rootfs boots with stale guest behaviour.
fn stale_rootfs_runtimes(data_dir: &Path) -> Vec<&'static str> {
    RUNTIMES
        .iter()
        .map(|(runtime, _)| *runtime)
        .filter(|runtime| {
            let rootfs = data_dir.join(format!("images/rootfs/{runtime}.ext4"));
            rootfs.is_file()
                && std::fs::read_to_string(rootfs_payload_digest_path(data_dir, runtime))
                    .map(|recorded| recorded.trim() != guest_payload_digest(runtime))
                    .unwrap_or(true)
        })
        .collect()
}

fn warn_about_stale_rootfs(data_dir: &Path) {
    let stale = stale_rootfs_runtimes(data_dir);
    if stale.is_empty() {
        return;
    }
    println!(
        "\nNote: these rootfs images were built with older guest code: {}",
        stale.join(", ")
    );
    println!("  Rebuild them so guests get the current init script and agent:");
    println!("  agentkernel setup -y --runtimes {}", stale.join(","));
}

fn write_guest_agent_build_context(build_dir: &Path) -> Result<()> {
    for (relative_path, contents) in GUEST_AGENT_SOURCES {
        let path = build_dir.join(relative_path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, contents).with_context(|| {
            format!(
                "Failed to write embedded guest agent source: {}",
                path.display()
            )
        })?;
    }

    Ok(())
}

/// Build the guest agent binary for inclusion in rootfs
///
/// Cross-compiles the guest agent to x86_64-unknown-linux-musl for static linking.
async fn build_guest_agent(data_dir: &Path) -> Result<()> {
    let bin_dir = data_dir.join("bin");
    std::fs::create_dir_all(&bin_dir)?;

    // Create a clean build context so stale source files cannot mask packaging errors.
    let temp_dir =
        tempfile::tempdir().context("Failed to create temporary guest agent build directory")?;
    write_guest_agent_build_context(temp_dir.path())?;

    std::fs::write(temp_dir.path().join("Dockerfile"), GUEST_AGENT_DOCKERFILE)?;

    // Build in Docker
    let status = Command::new("docker")
        .args(["build", "-t", "agentkernel-guest-builder", "."])
        .current_dir(temp_dir.path())
        .status()
        .context("Failed to build guest agent Docker image")?;

    if !status.success() {
        bail!("Failed to build guest agent Docker image");
    }

    // Extract the binary using docker cp
    // First remove any existing temp container
    let _ = Command::new("docker")
        .args(["rm", "-f", "agentkernel-guest-tmp"])
        .output();

    // Create a temporary container from the built image
    let status = Command::new("docker")
        .args([
            "create",
            "--name",
            "agentkernel-guest-tmp",
            "agentkernel-guest-builder",
        ])
        .status()
        .context("Failed to create temp container")?;

    if !status.success() {
        bail!("Failed to create temp container for guest agent");
    }

    // Copy the binary out
    let status = Command::new("docker")
        .args([
            "cp",
            "agentkernel-guest-tmp:/agent",
            &bin_dir.join("agent").to_string_lossy(),
        ])
        .status()
        .context("Failed to extract guest agent binary")?;

    // Clean up temp container
    let _ = Command::new("docker")
        .args(["rm", "-f", "agentkernel-guest-tmp"])
        .output();

    if !status.success() {
        bail!("Failed to extract guest agent binary");
    }

    // Make executable and verify the binary is valid
    let agent_path = bin_dir.join("agent");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if agent_path.exists() {
            std::fs::set_permissions(&agent_path, std::fs::Permissions::from_mode(0o755))?;
        }
    }

    // Verify the binary is non-empty (catches build failures like wrong Rust edition)
    let agent_size = std::fs::metadata(&agent_path).map(|m| m.len()).unwrap_or(0);
    if agent_size == 0 {
        bail!(
            "Guest agent binary is empty (0 bytes). This usually means the Rust build failed.\n\
             Check that guest-agent/Cargo.toml uses a supported Rust edition (2021, not 2024)."
        );
    }
    if agent_size < 10000 {
        eprintln!(
            "Warning: Guest agent binary is unusually small ({} bytes). It may not work correctly.",
            agent_size
        );
    }

    std::fs::write(
        bin_dir.join(GUEST_AGENT_DIGEST_FILE),
        format!("{}\n", embedded_guest_agent_source_digest()),
    )
    .context("Failed to record the guest agent source digest")?;

    println!(
        "Guest agent built: {} ({} bytes)",
        agent_path.display(),
        agent_size
    );
    Ok(())
}

/// Init script baked into a setup-built rootfs. It must bring up `lo`:
/// the guest kernel leaves loopback down, and the KVM smoke gate pings
/// 127.0.0.1 inside the guest.
fn guest_init_script(runtime: &str) -> &'static str {
    if runtime == "k8s-node" {
        r#"#!/bin/sh
export PATH=/bin:/sbin:/usr/bin:/usr/sbin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev 2>/dev/null || true
hostname agentkernel
# The kernel leaves lo down; guest tools expect 127.0.0.1 to work.
ip link set lo up 2>/dev/null || ifconfig lo 127.0.0.1 up 2>/dev/null || true

# Start guest agent in background if available
if [ -x /usr/bin/agent ]; then
    /usr/bin/agent &
    echo "Guest agent started"
fi

echo "Agentkernel guest ready, handing over to systemd..."
exec /sbin/init
"#
    } else {
        r#"#!/bin/busybox sh
/bin/busybox mount -t proc proc /proc
/bin/busybox mount -t sysfs sysfs /sys
/bin/busybox mount -t devtmpfs devtmpfs /dev 2>/dev/null || true
/bin/busybox hostname agentkernel
# The kernel leaves lo down; guest tools expect 127.0.0.1 to work.
/bin/busybox ip link set lo up 2>/dev/null || /bin/busybox ifconfig lo 127.0.0.1 up 2>/dev/null || true

# Start guest agent in background if available
if [ -x /usr/bin/agent ]; then
    /usr/bin/agent &
    AGENT_PID=$!
    echo "Guest agent started"
fi

echo "Agentkernel guest ready"
if [ $# -gt 0 ]; then
    exec "$@"
elif [ -n "$AGENT_PID" ]; then
    wait $AGENT_PID
else
    exec /bin/busybox sh
fi
"#
    }
}

/// Build a rootfs image
async fn build_rootfs(data_dir: &Path, runtime: &str) -> Result<()> {
    validate_runtime(runtime)?;
    let rootfs_dir = data_dir.join("images/rootfs");
    std::fs::create_dir_all(&rootfs_dir)?;

    // Build the guest agent when it is missing or was built from older
    // embedded sources. Reusing a stale agent is how a freshly built rootfs
    // ends up without fixes this binary already carries.
    if !guest_agent_is_current(data_dir) {
        println!("Building guest agent...");
        build_guest_agent(data_dir).await?;
    }

    // Size based on runtime
    let size_mb = match runtime {
        "base" => 64,
        "python" | "node" => 256,
        "go" | "rust" => 512,
        "k8s-node" => 3072,
        _ => 256,
    };

    // Packages based on runtime
    let packages = match runtime {
        "python" => "python3 py3-pip",
        "node" => "nodejs npm",
        "go" => "go",
        "rust" => "rust cargo",
        _ => "",
    };

    // Create temp directory for build
    let temp_dir = std::env::temp_dir().join("agentkernel-rootfs-build");
    std::fs::create_dir_all(&temp_dir)?;

    let mut extra_docker_args = vec![];
    let build_script_core = if runtime == "k8s-node" {
        println!("  Pulling k8s-node OS image from liquidmetal-dev (GHCR)...");
        let image = "ghcr.io/liquidmetal-dev/capmvm-k8s-ubuntu-22.04:1.30.14";

        let status = Command::new("docker")
            .args(["pull", image])
            .status()
            .context("Failed to pull OS image")?;

        if !status.success() {
            bail!("Failed to pull OS image from GHCR");
        }

        let container_name = "agentkernel-k8s-extract-tmp";
        let _ = Command::new("docker")
            .args(["rm", "-f", container_name])
            .output();

        let status = Command::new("docker")
            .args(["create", "--name", container_name, image])
            .status()?;

        if !status.success() {
            bail!("Failed to create temp container for OS extraction");
        }

        let tar_path = temp_dir.join("rootfs.tar");
        let status = Command::new("docker")
            .args(["export", "-o", tar_path.to_str().unwrap(), container_name])
            .status()?;

        let _ = Command::new("docker")
            .args(["rm", "-f", container_name])
            .output();

        if !status.success() {
            bail!("Failed to export OS filesystem");
        }

        extra_docker_args.push("-v".to_string());
        extra_docker_args.push(format!("{}:/rootfs.tar:ro", tar_path.display()));

        r#"
echo "Extracting Liquid Metal k8s-node OS image..."
tar -xf /rootfs.tar -C "$MOUNT_DIR" || true
"#
        .to_string()
    } else {
        r#"
echo "Installing Alpine base system..."
apk -X https://dl-cdn.alpinelinux.org/alpine/v3.24/main \
    -X https://dl-cdn.alpinelinux.org/alpine/v3.24/community \
    -U --allow-untrusted --root "$MOUNT_DIR" --initdb \
    add alpine-base busybox-static $PACKAGES || true
"#
        .to_string()
    };

    // Create init script
    let init_script = guest_init_script(runtime);

    let build_script = format!(
        r#"#!/bin/sh
set -eu

# Install required tools
apk add --no-cache e2fsprogs

ROOTFS_IMG="/output/{runtime}.ext4"
MOUNT_DIR="/mnt/rootfs"
SIZE_MB={size_mb}
PACKAGES="{packages}"

echo "Populating rootfs directory..."
mkdir -p "$MOUNT_DIR"
{build_script_core}

mkdir -p "$MOUNT_DIR"/{{dev,proc,sys,tmp,run,root,app,usr/bin}}
chmod 1777 "$MOUNT_DIR/tmp"

# Copy guest agent if available
if [ -f /agent-bin/agent ]; then
    cp /agent-bin/agent "$MOUNT_DIR/usr/bin/agent"
    chmod +x "$MOUNT_DIR/usr/bin/agent"
    echo "Guest agent installed"
fi

# Create device nodes
mknod -m 622 "$MOUNT_DIR/dev/console" c 5 1 || true
mknod -m 666 "$MOUNT_DIR/dev/null" c 1 3 || true
mknod -m 666 "$MOUNT_DIR/dev/zero" c 1 5 || true
mknod -m 666 "$MOUNT_DIR/dev/tty" c 5 0 || true
mknod -m 666 "$MOUNT_DIR/dev/random" c 1 8 || true
mknod -m 666 "$MOUNT_DIR/dev/urandom" c 1 9 || true

# Create init script that starts the guest agent
cat > "$MOUNT_DIR/init" << 'INIT'
{init_script}
INIT
chmod +x "$MOUNT_DIR/init"

# Set up /etc files
echo "agentkernel" > "$MOUNT_DIR/etc/hostname"
echo "root:x:0:0:root:/root:/bin/sh" > "$MOUNT_DIR/etc/passwd"
echo "root:x:0:" > "$MOUNT_DIR/etc/group"

echo "Creating ext4 image from populated directory..."
dd if=/dev/zero of="$ROOTFS_IMG" bs=1M count=$SIZE_MB 2>/dev/null
mkfs.ext4 -d "$MOUNT_DIR" "$ROOTFS_IMG"

# Fix ownership so Firecracker can access the file
if [ -n "$HOST_UID" ] && [ -n "$HOST_GID" ]; then
    chown "$HOST_UID:$HOST_GID" "$ROOTFS_IMG"
fi

echo "Rootfs created: $ROOTFS_IMG"
ls -lh "$ROOTFS_IMG"
"#,
        runtime = runtime,
        size_mb = size_mb,
        packages = packages
    );

    // Create temp directory
    let temp_dir = std::env::temp_dir().join("agentkernel-rootfs-build");
    std::fs::create_dir_all(&temp_dir)?;

    let script_path = temp_dir.join("build.sh");
    std::fs::write(&script_path, &build_script)?;

    // Run build in Docker
    // SECURITY NOTE: Building rootfs images requires privileged access to create
    // loop devices and mount filesystems. This is only used during setup, not
    // during normal sandbox operation. The build runs a minimal Alpine container
    // with a controlled script. For production deployments, consider using
    // pre-built images instead of building locally.
    eprintln!("  (Building with privileged Docker - required for loop device access)");

    // Get current user's UID/GID to fix ownership after build
    let uid = Command::new("id")
        .args(["-u"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "1000".to_string());
    let gid = Command::new("id")
        .args(["-g"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "1000".to_string());

    let mut docker_cmd = Command::new("docker");
    docker_cmd.args([
        "run",
        "--rm",
        "--privileged",
        "-e",
        &format!("HOST_UID={}", uid),
        "-e",
        &format!("HOST_GID={}", gid),
        // Security: Mount build script as read-only to prevent tampering
        "-v",
        &format!("{}:/output", rootfs_dir.display()),
        "-v",
        &format!("{}:/build.sh:ro", script_path.display()),
        "-v",
        &format!("{}:/agent-bin:ro", data_dir.join("bin").display()),
    ]);

    docker_cmd.args(extra_docker_args);

    let status = docker_cmd
        .args(["alpine:3.24", "/bin/sh", "/build.sh"])
        .status()
        .context("Failed to run rootfs build")?;

    if !status.success() {
        bail!("Rootfs build failed for {}", runtime);
    }

    // Fix ownership - Docker creates files as root, but we need user access for Firecracker
    let rootfs_path = rootfs_dir.join(format!("{}.ext4", runtime));
    #[cfg(unix)]
    {
        use std::os::unix::fs::chown;
        if let (Some(uid), Some(gid)) = (
            std::env::var("UID").ok().and_then(|s| s.parse().ok()),
            std::env::var("GID")
                .ok()
                .or_else(|| std::env::var("GROUPS").ok())
                .and_then(|s| s.split_whitespace().next().and_then(|g| g.parse().ok())),
        ) {
            let _ = chown(&rootfs_path, Some(uid), Some(gid));
        } else {
            // Fallback: try to get uid/gid from the id command
            if let Ok(output) = Command::new("id").args(["-u"]).output()
                && output.status.success()
            {
                let uid: u32 = String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .parse()
                    .unwrap_or(1000);
                if let Ok(output) = Command::new("id").args(["-g"]).output()
                    && output.status.success()
                {
                    let gid: u32 = String::from_utf8_lossy(&output.stdout)
                        .trim()
                        .parse()
                        .unwrap_or(1000);
                    let _ = chown(&rootfs_path, Some(uid), Some(gid));
                }
            }
        }
    }

    std::fs::write(
        rootfs_payload_digest_path(data_dir, runtime),
        format!("{}\n", guest_payload_digest(runtime)),
    )
    .context("Failed to record the rootfs guest payload digest")?;

    println!(
        "Rootfs installed to: {}/{}.ext4",
        rootfs_dir.display(),
        runtime
    );
    Ok(())
}

/// Run a quick verification test to ensure Firecracker can boot
async fn run_verification_test(data_dir: &Path) -> Result<()> {
    println!("\n==> Running verification test...");

    let kernel_path = find_kernel(data_dir).ok_or_else(|| anyhow::anyhow!("Kernel not found"))?;
    let rootfs_path = data_dir.join("images/rootfs/base.ext4");
    let firecracker_path = data_dir.join("bin/firecracker");

    if !rootfs_path.exists() {
        bail!("Rootfs not found: {}", rootfs_path.display());
    }
    if !firecracker_path.exists() {
        bail!("Firecracker not found: {}", firecracker_path.display());
    }

    println!("  Kernel: {}", kernel_path.display());
    println!("  Rootfs: {}", rootfs_path.display());
    println!("  Firecracker: {}", firecracker_path.display());

    // Create a test using our vmm module
    // For now, just verify the files exist and are accessible
    let kernel_size = std::fs::metadata(&kernel_path)?.len();
    let rootfs_size = std::fs::metadata(&rootfs_path)?.len();
    let fc_size = std::fs::metadata(&firecracker_path)?.len();

    println!("\n  Kernel size: {} bytes", kernel_size);
    println!("  Rootfs size: {} bytes", rootfs_size);
    println!("  Firecracker size: {} bytes", fc_size);

    // Basic sanity checks
    if kernel_size < 1_000_000 {
        eprintln!("  ⚠️  Kernel seems too small, might not be built correctly");
    }
    if rootfs_size < 10_000_000 {
        eprintln!("  ⚠️  Rootfs seems too small, might not be built correctly");
    }

    // Check guest agent in rootfs (would require mounting, skip for now)
    let agent_path = data_dir.join("bin/agent");
    if agent_path.exists() {
        let agent_size = std::fs::metadata(&agent_path)?.len();
        println!("  Guest agent: {} bytes", agent_size);
        if agent_size > 0 {
            println!("\n✓ All components look good!");
            println!(
                "\nNote: Full boot test requires KVM access. Create and start a sandbox to test:"
            );
            println!("  agentkernel create test-sandbox");
            println!("  agentkernel start test-sandbox");
            println!("  agentkernel exec test-sandbox -- echo 'Hello from microVM!'");
        }
    } else {
        eprintln!("  ⚠️  Guest agent not found at {}", agent_path.display());
    }

    Ok(())
}

/// Detect installed agents and offer to install plugins.
fn offer_plugin_install(non_interactive: bool) -> Result<()> {
    let uninstalled = plugin_installer::detect_uninstalled_plugins();
    if uninstalled.is_empty() {
        return Ok(());
    }

    println!("\n==> Agent plugins");
    println!(
        "Detected agents without plugins: {}",
        uninstalled
            .iter()
            .map(|t| t.name())
            .collect::<Vec<_>>()
            .join(", ")
    );

    let should_install = if non_interactive {
        true
    } else {
        prompt_yes_no("Install agent plugins now?", true)?
    };

    if should_install {
        if let Err(e) = plugin_installer::install_detected_plugins(&uninstalled) {
            eprintln!("Warning: Failed to install some plugins: {}", e);
        }
    } else {
        println!("  Skipped. Run later with: agentkernel plugin install <agent>");
    }

    Ok(())
}

/// Common Docker images to pre-pull for faster container startup
const DOCKER_IMAGES: &[&str] = &[
    "alpine:3.24",        // Default pool image
    "python:3.12-alpine", // Python runtime
    "node:20-alpine",     // Node.js runtime
    "golang:1.22-alpine", // Go runtime
    "rust:1.85-alpine",   // Rust runtime
];

/// Pre-pull common Docker images to avoid download delays during sandbox creation
pub fn prepull_docker_images(quiet: bool) -> Result<()> {
    if !check_docker() {
        if !quiet {
            println!("Docker not available, skipping image pre-pull");
        }
        return Ok(());
    }

    if !quiet {
        println!("Pre-pulling common Docker images for faster startup...");
    }

    for image in DOCKER_IMAGES {
        if !quiet {
            print!("  Pulling {}... ", image);
            io::stdout().flush()?;
        }

        let output = Command::new("docker")
            .args(["pull", "-q", image])
            .output()
            .context("Failed to pull Docker image")?;

        if output.status.success() {
            if !quiet {
                println!("done");
            }
        } else if !quiet {
            println!("failed (will be pulled on first use)");
        }
    }

    Ok(())
}

/// Install Firecracker binary
async fn install_firecracker_binary(data_dir: &Path) -> Result<()> {
    let bin_dir = data_dir.join("bin");
    std::fs::create_dir_all(&bin_dir)?;

    // Detect architecture
    let arch = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        bail!("Unsupported architecture");
    };

    let release = firecracker_release(arch)?;
    let asset_name = firecracker_asset_name(release);
    let url = firecracker_download_url(release);

    println!(
        "Downloading Firecracker {} for {}...",
        DEFAULT_FIRECRACKER_VERSION, arch
    );

    let temp_dir =
        tempfile::tempdir().context("Failed to create Firecracker download directory")?;
    let archive_path = temp_dir.path().join(&asset_name);
    let status = Command::new("curl")
        .args(["-fsSL", "--output"])
        .arg(&archive_path)
        .arg(&url)
        .status()
        .context("Failed to download Firecracker")?;

    if !status.success() {
        bail!("Failed to download Firecracker");
    }

    let archive = std::fs::read(&archive_path).context("Failed to read Firecracker archive")?;
    let actual_sha256 = hex::encode(Sha256::digest(&archive));
    if actual_sha256 != release.sha256 {
        bail!(
            "Firecracker archive checksum mismatch: expected {}, got {}",
            release.sha256,
            actual_sha256
        );
    }

    let status = Command::new("tar")
        .args(["-xzf"])
        .arg(&archive_path)
        .arg("-C")
        .arg(temp_dir.path())
        .status()
        .context("Failed to extract Firecracker")?;
    if !status.success() {
        bail!("Failed to extract Firecracker");
    }

    let extracted = temp_dir.path().join(format!(
        "release-{}-{}/firecracker-{}-{}",
        DEFAULT_FIRECRACKER_VERSION, arch, DEFAULT_FIRECRACKER_VERSION, arch
    ));
    let firecracker_path = bin_dir.join("firecracker");
    std::fs::copy(&extracted, &firecracker_path).with_context(|| {
        format!(
            "Failed to install Firecracker binary from {}",
            extracted.display()
        )
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&firecracker_path, std::fs::Permissions::from_mode(0o755))?;
    }

    println!("Firecracker installed to: {}", firecracker_path.display());

    // Add to PATH hint
    println!("\nAdd to your PATH:");
    println!("  export PATH=\"{}:$PATH\"", bin_dir.display());

    Ok(())
}

/// Install Cloud Hypervisor binary
async fn install_cloud_hypervisor_binary(data_dir: &Path) -> Result<()> {
    if !cloud_hypervisor_supported(std::env::consts::OS, std::env::consts::ARCH) {
        bail!("Cloud Hypervisor is currently supported only on Linux x86_64");
    }

    let bin_dir = data_dir.join("bin");
    std::fs::create_dir_all(&bin_dir)?;

    let arch = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        bail!("Unsupported architecture");
    };

    let release = cloud_hypervisor_release(arch)?;
    let url = cloud_hypervisor_download_url(release);

    println!(
        "Downloading Cloud Hypervisor {} for {}...",
        DEFAULT_CLOUD_HYPERVISOR_VERSION, arch
    );

    let temp_dir =
        tempfile::tempdir().context("Failed to create Cloud Hypervisor download directory")?;
    let binary_path = temp_dir.path().join("cloud-hypervisor");

    let status = Command::new("curl")
        .args(["-fsSL", "--output"])
        .arg(&binary_path)
        .arg(&url)
        .status()
        .context("Failed to download Cloud Hypervisor")?;

    if !status.success() {
        bail!("Failed to download Cloud Hypervisor");
    }

    let binary = std::fs::read(&binary_path).context("Failed to read Cloud Hypervisor binary")?;
    let actual_sha256 = hex::encode(Sha256::digest(&binary));
    if actual_sha256 != release.sha256 {
        bail!(
            "Cloud Hypervisor binary checksum mismatch: expected {}, got {}",
            release.sha256,
            actual_sha256
        );
    }

    let target_path = bin_dir.join("cloud-hypervisor");
    std::fs::copy(&binary_path, &target_path).with_context(|| {
        format!(
            "Failed to install Cloud Hypervisor binary from {}",
            binary_path.display()
        )
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target_path, std::fs::Permissions::from_mode(0o755))?;
    }

    println!("Cloud Hypervisor installed to: {}", target_path.display());
    println!(
        "Set CLOUD_HYPERVISOR_KERNEL to a separately provisioned compatible PVH ELF or bzImage \
         with PCI and virtio support built in. The shared Firecracker kernel is not compatible."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn runtime_inputs_are_allowlisted_before_shell_interpolation() {
        for (runtime, _) in super::RUNTIMES {
            assert!(super::validate_runtime(runtime).is_ok());
        }
        for runtime in [
            "",
            "unknown",
            "../base",
            "base/other",
            "$(touch /tmp/owned)",
            "base; id",
            "base\"",
            " base",
            "BASE",
        ] {
            assert!(
                super::validate_runtime(runtime).is_err(),
                "accepted {runtime:?}"
            );
        }
    }

    #[tokio::test]
    async fn setup_rejects_bad_runtime_inputs_before_side_effects() {
        for runtimes in [vec![], vec!["base".into(), "$(id)".into()]] {
            assert!(super::run_setup(true, Some(runtimes)).await.is_err());
        }
    }

    use super::*;

    #[test]
    fn guest_agent_digest_tracks_every_embedded_source() {
        let digest = embedded_guest_agent_source_digest();
        assert_eq!(digest.len(), 64);
        assert_eq!(digest, embedded_guest_agent_source_digest());
        let mut hasher = Sha256::new();
        for (relative_path, contents) in GUEST_AGENT_SOURCES {
            hasher.update(relative_path.as_bytes());
            hasher.update([0u8]);
            hasher.update(contents.as_bytes());
            hasher.update([0u8]);
        }
        assert_eq!(digest, hex::encode(hasher.finalize()));
        assert_eq!(GUEST_AGENT_SOURCES.len(), 5);
    }

    #[test]
    fn guest_agent_without_matching_digest_is_stale() {
        let data_dir = tempfile::tempdir().unwrap();
        let bin_dir = data_dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        assert!(!guest_agent_is_current(data_dir.path()), "no agent at all");

        std::fs::write(bin_dir.join("agent"), b"\x7fELF").unwrap();
        assert!(
            !guest_agent_is_current(data_dir.path()),
            "an agent with no recorded digest must be rebuilt"
        );

        std::fs::write(bin_dir.join(GUEST_AGENT_DIGEST_FILE), "0".repeat(64)).unwrap();
        assert!(
            !guest_agent_is_current(data_dir.path()),
            "an agent built from other sources must be rebuilt"
        );

        std::fs::write(
            bin_dir.join(GUEST_AGENT_DIGEST_FILE),
            format!("{}\n", embedded_guest_agent_source_digest()),
        )
        .unwrap();
        assert!(guest_agent_is_current(data_dir.path()));
    }

    #[test]
    fn rootfs_without_matching_payload_digest_is_reported_stale() {
        let data_dir = tempfile::tempdir().unwrap();
        let rootfs_dir = data_dir.path().join("images/rootfs");
        std::fs::create_dir_all(&rootfs_dir).unwrap();
        assert!(stale_rootfs_runtimes(data_dir.path()).is_empty());

        std::fs::write(rootfs_dir.join("base.ext4"), b"ext4").unwrap();
        std::fs::write(rootfs_dir.join("python.ext4"), b"ext4").unwrap();
        assert_eq!(
            stale_rootfs_runtimes(data_dir.path()),
            vec!["base", "python"]
        );

        std::fs::write(
            rootfs_payload_digest_path(data_dir.path(), "base"),
            format!("{}\n", guest_payload_digest("base")),
        )
        .unwrap();
        assert_eq!(stale_rootfs_runtimes(data_dir.path()), vec!["python"]);

        // The payload digest covers the init script, so runtimes with
        // different init scripts never share one.
        assert_ne!(
            guest_payload_digest("base"),
            guest_payload_digest("k8s-node")
        );
    }

    #[test]
    fn guest_init_scripts_bring_up_loopback_before_agent() {
        for runtime in ["base", "python", "k8s-node"] {
            let script = guest_init_script(runtime);
            let lo = script
                .find("link set lo up")
                .unwrap_or_else(|| panic!("{runtime} init leaves lo down"));
            let agent = script.find("/usr/bin/agent &").unwrap();
            assert!(lo < agent, "{runtime} init starts agent before lo is up");
        }
    }

    #[test]
    fn cloud_hypervisor_setup_is_limited_to_supported_hosts() {
        assert!(cloud_hypervisor_supported("linux", "x86_64"));
        for (os, arch) in [
            ("linux", "aarch64"),
            ("linux", "riscv64"),
            ("macos", "x86_64"),
            ("macos", "aarch64"),
            ("windows", "x86_64"),
        ] {
            assert!(!cloud_hypervisor_supported(os, arch));
        }
        assert_eq!(
            SetupConfig::default().install_cloud_hypervisor,
            cloud_hypervisor_supported(std::env::consts::OS, std::env::consts::ARCH)
        );
    }

    #[test]
    fn guest_agent_msrv_matches_embedded_build() {
        let manifest: toml::Value = toml::from_str(GUEST_AGENT_CARGO_SOURCE).unwrap();
        assert_eq!(manifest["package"]["rust-version"].as_str(), Some("1.89"));
        assert!(GUEST_AGENT_DOCKERFILE.contains("FROM rust:1.89-alpine AS builder"));
        let dir = tempfile::tempdir().unwrap();
        write_guest_agent_build_context(dir.path()).unwrap();
        for (path, expected) in [
            ("Cargo.toml", GUEST_AGENT_CARGO_SOURCE),
            ("src/main.rs", GUEST_AGENT_MAIN_SOURCE),
            ("src/pty.rs", GUEST_AGENT_PTY_SOURCE),
            (
                "src/docker_rex_gate/main.rs",
                GUEST_AGENT_REX_GATE_MAIN_SOURCE,
            ),
            (
                "src/docker_rex_gate/supervisor.rs",
                GUEST_AGENT_REX_GATE_SUPERVISOR_SOURCE,
            ),
        ] {
            assert_eq!(
                std::fs::read_to_string(dir.path().join(path)).unwrap(),
                expected
            );
        }
        assert!(GUEST_AGENT_DOCKERFILE.contains("cargo build --release --bin agent"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn kernel_setup_builds_verified_source_without_prebuilt_download() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let docker = temp.path().join("docker");
        let log = temp.path().join("docker.log");
        let script = format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{}'
case "$1" in
    build)
        # Check the actual staged source build and pinned version, not a label
        # applied to a downloaded binary.
        grep -F 'https://cdn.kernel.org/pub/linux/kernel/' build-kernel.sh
        grep -F 'sha256sum -c -' build-kernel.sh
        grep -F 'make -j"$NPROC" vmlinux' build-kernel.sh
        grep -F 'CMD ["{}"]' Dockerfile
        test -s microvm.config
        ;;
    run)
        test "$5" = agentkernel-kernel-builder
        test "$6" = '{}'
        ;;
    *) exit 97 ;;
esac
"#,
            log.display(),
            DEFAULT_KERNEL_VERSION,
            DEFAULT_KERNEL_VERSION
        );
        std::fs::write(&docker, script).unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        build_with_fake_docker(temp.path(), &docker).await.unwrap();
        let calls = std::fs::read_to_string(log).unwrap();
        assert_eq!(calls.lines().count(), 2);
        assert!(calls.starts_with("build -t agentkernel-kernel-builder .\n"));
        assert!(calls.contains(&format!(
            "agentkernel-kernel-builder {DEFAULT_KERNEL_VERSION}\n"
        )));
        assert_eq!(
            std::fs::read_to_string(temp.path().join("images/kernel/microvm.config")).unwrap(),
            include_str!("../images/kernel/microvm.config")
        );
    }

    /// Runs `build_kernel_with_docker` against a fake `docker` script the test
    /// just wrote. Another test thread can fork while that script's write fd is
    /// still open, so the kernel refuses to exec it (ETXTBSY) until that child
    /// execs or exits. The exec never started then, so retrying is safe.
    #[cfg(unix)]
    async fn build_with_fake_docker(data_dir: &Path, docker: &Path) -> Result<()> {
        for _ in 0..100 {
            match build_kernel_with_docker(data_dir, docker).await {
                Err(error)
                    if error.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|io| io.kind() == std::io::ErrorKind::ExecutableFileBusy)
                    }) =>
                {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                result => return result,
            }
        }
        build_kernel_with_docker(data_dir, docker).await
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn kernel_setup_does_not_fall_back_after_source_build_failure() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let docker = temp.path().join("docker");
        let log = temp.path().join("docker.log");
        std::fs::write(
            &docker,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 7\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = build_with_fake_docker(temp.path(), &docker)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Failed to build kernel builder"));
        assert_eq!(std::fs::read_to_string(log).unwrap().lines().count(), 1);
    }

    #[test]
    fn supported_runtime_defaults_match_verified_release_metadata() {
        assert_eq!(
            SetupConfig::default().kernel_version,
            DEFAULT_KERNEL_VERSION
        );
        assert_eq!(DEFAULT_FIRECRACKER_VERSION, "v1.16.1");

        let x86 = firecracker_release("x86_64").unwrap();
        assert_eq!(
            firecracker_asset_name(x86),
            "firecracker-v1.16.1-x86_64.tgz"
        );
        assert_eq!(x86.sha256.len(), 64);

        let arm = firecracker_release("aarch64").unwrap();
        assert_eq!(
            firecracker_asset_name(arm),
            "firecracker-v1.16.1-aarch64.tgz"
        );
        assert_eq!(arm.sha256.len(), 64);
        assert!(firecracker_release("riscv64").is_err());
    }

    #[test]
    fn packaging_defaults_do_not_drift_from_setup() {
        let kernel_script = include_str!("../images/build/build-kernel.sh");
        let kernel_dockerfile = include_str!("../images/build/Dockerfile.kernel-builder");
        let kvm_dockerfile = include_str!("../docker/Dockerfile.kvm-host");

        assert!(kernel_script.contains(&format!(
            "KERNEL_VERSION=\"${{1:-{DEFAULT_KERNEL_VERSION}}}\""
        )));
        assert!(
            kernel_script
                .contains("30fa4a56579ca614ac125a12614f7f6466f87ab1278aef7b951dd74156deab33")
        );
        assert!(kernel_dockerfile.contains(&format!("CMD [\"{DEFAULT_KERNEL_VERSION}\"]")));
        assert!(kvm_dockerfile.contains(&format!(
            "ARG FIRECRACKER_VERSION={DEFAULT_FIRECRACKER_VERSION}"
        )));
        for arch in ["x86_64", "aarch64"] {
            assert!(kvm_dockerfile.contains(firecracker_release(arch).unwrap().sha256));
        }
    }

    #[test]
    fn guest_agent_build_context_materializes_declared_modules() {
        let temp_dir = tempfile::tempdir().expect("create temporary build context");
        write_guest_agent_build_context(temp_dir.path()).expect("write guest agent build context");

        let cargo_toml = temp_dir.path().join("Cargo.toml");
        let main_rs = temp_dir.path().join("src/main.rs");
        assert!(cargo_toml.is_file());
        assert!(main_rs.is_file());

        let main_source = std::fs::read_to_string(main_rs).expect("read staged main.rs");
        for module in main_source.lines().filter_map(|line| {
            line.trim()
                .strip_prefix("mod ")
                .and_then(|module| module.strip_suffix(';'))
        }) {
            let source_dir = temp_dir.path().join("src");
            let flat_module = source_dir.join(format!("{module}.rs"));
            let nested_module = source_dir.join(module).join("mod.rs");
            assert!(
                flat_module.is_file() || nested_module.is_file(),
                "declared module `{module}` was not materialized in the build context"
            );
        }
    }
}

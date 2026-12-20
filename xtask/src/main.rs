#![forbid(unsafe_code)]

mod ico;
mod manifest;
mod wix;

use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result, bail};

pub(crate) const ICON_RELATIVE_PATH: &str = "assets/icons/snapmob.ico";
pub(crate) const STAGE_DIR: &str = "target/msi/stage";
const WXS_RELATIVE_PATH: &str = "packaging/wix/snapmob.wxs";
const LICENSE_RTF_RELATIVE_PATH: &str = "packaging/wix/License.rtf";

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        print_usage();
        bail!("missing xtask subcommand");
    };
    if let Some(extra) = args.next() {
        print_usage();
        bail!("unexpected argument: {extra}");
    }

    let root = workspace_root()?;
    match command.as_str() {
        "check" => run_check(&root),
        "msi" => run_msi(&root),
        "-h" | "--help" | "help" => {
            print_usage();
            Ok(())
        }
        other => {
            print_usage();
            bail!("unknown xtask subcommand: {other}");
        }
    }
}

fn print_usage() {
    eprintln!("Usage: cargo xtask <check|msi>");
    eprintln!("  check  Run rustfmt, clippy (-D warnings), and workspace tests");
    eprintln!(
        "  msi    Run check, release build, manifest staging/verification, and WiX MSI build"
    );
}

pub(crate) fn workspace_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .context("xtask manifest directory does not have a workspace root parent")
}

fn cargo_program() -> OsString {
    env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

pub(crate) fn run_command(program: &Path, args: &[&str], cwd: &Path, label: &str) -> Result<()> {
    eprintln!("==> {label}");
    let status = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .status()
        .with_context(|| format!("failed to launch `{}` for {label}", program.display()))?;
    if !status.success() {
        bail!("{label} failed with exit status {status}");
    }
    Ok(())
}

fn run_check(root: &Path) -> Result<()> {
    let cargo = PathBuf::from(cargo_program());
    run_command(&cargo, &["fmt", "--check"], root, "cargo fmt --check")?;
    run_command(
        &cargo,
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
        root,
        "cargo clippy --workspace --all-targets --locked -- -D warnings",
    )?;
    run_command(
        &cargo,
        &["test", "--locked", "--workspace"],
        root,
        "cargo test --locked --workspace",
    )?;
    Ok(())
}

fn run_msi(root: &Path) -> Result<()> {
    run_check(root)?;

    let cargo_toml_path = root.join("Cargo.toml");
    let cargo_toml = fs::read_to_string(&cargo_toml_path)
        .with_context(|| format!("could not read {}", cargo_toml_path.display()))?;
    let version = read_workspace_version(&cargo_toml)?;

    let icon_path = root.join(ICON_RELATIVE_PATH);
    ico::validate_ico_file(&icon_path)?;

    let cargo = PathBuf::from(cargo_program());
    run_command(
        &cargo,
        &["build", "--locked", "--release", "-p", "snapmob"],
        root,
        "cargo build --locked --release -p snapmob",
    )?;

    let staged_exe = stage_release_binary(root)?;
    let mt_path = manifest::locate_mt_exe()?;
    manifest::embed_and_verify_manifest(root, &mt_path, &staged_exe, &version)?;

    wix::ensure_wix_available(root)?;

    let msi_dir = root.join("target/msi");
    fs::create_dir_all(&msi_dir)
        .with_context(|| format!("could not create {}", msi_dir.display()))?;

    let output_msi = PathBuf::from(format!("target/msi/SnapMOB-{version}-x64.msi"));
    let staged_exe_rel = PathBuf::from(format!("{STAGE_DIR}/snapmob.exe"));
    let wix_args = wix::build_wix_args(
        Path::new(WXS_RELATIVE_PATH),
        &version,
        &staged_exe_rel,
        Path::new(ICON_RELATIVE_PATH),
        Path::new(LICENSE_RTF_RELATIVE_PATH),
        &output_msi,
    );
    let wix_arg_refs: Vec<&str> = wix_args.iter().map(String::as_str).collect();
    run_command(Path::new("wix"), &wix_arg_refs, root, "wix build MSI")?;

    let full_output_msi = root.join(&output_msi);
    let metadata = fs::metadata(&full_output_msi).with_context(|| {
        format!(
            "WiX reported success, but output MSI was not found at {}",
            full_output_msi.display()
        )
    })?;
    if metadata.len() == 0 {
        bail!("output MSI is empty at {}", full_output_msi.display());
    }
    eprintln!(
        "Built MSI: {} ({} bytes)",
        full_output_msi.display(),
        metadata.len()
    );
    Ok(())
}

fn read_workspace_version(cargo_toml_content: &str) -> Result<String> {
    let manifest: toml::Value =
        toml::from_str(cargo_toml_content).context("could not parse workspace Cargo.toml")?;
    let version = manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("package"))
        .and_then(|package| package.get("version"))
        .and_then(toml::Value::as_str)
        .context("workspace.package.version missing or not a string in Cargo.toml")?;
    if version.trim().is_empty() {
        bail!("workspace.package.version must not be empty");
    }
    Ok(version.to_owned())
}

fn stage_release_binary(root: &Path) -> Result<PathBuf> {
    let release_exe = root.join("target/release/snapmob.exe");
    if !release_exe.is_file() {
        bail!(
            "release binary not found at {}; build snapmob first",
            release_exe.display()
        );
    }

    let stage_dir = root.join(STAGE_DIR);
    fs::create_dir_all(&stage_dir)
        .with_context(|| format!("could not create staging directory {}", stage_dir.display()))?;

    let staged_exe = stage_dir.join("snapmob.exe");
    fs::copy(&release_exe, &staged_exe).with_context(|| {
        format!(
            "could not copy {} to {}",
            release_exe.display(),
            staged_exe.display()
        )
    })?;
    Ok(staged_exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_read_workspace_version_from_cargo_toml() {
        let synthetic = "[workspace.package]\nversion = \"1.2.3\"\n";
        assert_eq!(
            read_workspace_version(synthetic).expect("parse synthetic version"),
            "1.2.3"
        );
        assert!(read_workspace_version("[workspace.package]\nversion = \"\"\n").is_err());

        let root = workspace_root().expect("workspace root");
        let cargo_toml =
            fs::read_to_string(root.join("Cargo.toml")).expect("read workspace Cargo.toml");
        let version = read_workspace_version(&cargo_toml).expect("parse workspace version");
        assert_eq!(version, env!("CARGO_PKG_VERSION"));
    }
}

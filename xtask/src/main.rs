#![forbid(unsafe_code)]

use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context as _, Result, bail};

const REQUIRED_ICO_SIZES: [u16; 5] = [16, 24, 32, 48, 256];
const MANIFEST_RELATIVE_PATH: &str = "assets/manifest/raymob.exe.manifest";
const ICON_RELATIVE_PATH: &str = "assets/icons/raymob.ico";
const WXS_RELATIVE_PATH: &str = "packaging/wix/raymob.wxs";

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

fn workspace_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .context("xtask manifest directory does not have a workspace root parent")
}

fn cargo_program() -> OsString {
    env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

fn run_command(program: &Path, args: &[&str], cwd: &Path, label: &str) -> Result<()> {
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
    validate_ico_file(&icon_path)?;

    let cargo = PathBuf::from(cargo_program());
    run_command(
        &cargo,
        &["build", "--locked", "--release", "-p", "raymob"],
        root,
        "cargo build --locked --release -p raymob",
    )?;

    let staged_exe = stage_release_binary(root)?;
    let mt_path = locate_mt_exe()?;
    embed_and_verify_manifest(root, &mt_path, &staged_exe, &version)?;

    ensure_wix_available(root)?;

    let msi_dir = root.join("target/msi");
    fs::create_dir_all(&msi_dir)
        .with_context(|| format!("could not create {}", msi_dir.display()))?;

    let output_msi = PathBuf::from(format!("target/msi/RayMOB-{version}-x64.msi"));
    let wix_args = build_wix_args(
        Path::new(WXS_RELATIVE_PATH),
        &version,
        Path::new("target/msi/stage/raymob.exe"),
        Path::new(ICON_RELATIVE_PATH),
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

fn build_wix_args(
    wxs_path: &Path,
    version: &str,
    binary_path: &Path,
    icon_path: &Path,
    output_msi_path: &Path,
) -> Vec<String> {
    vec![
        "build".to_owned(),
        wxs_path.display().to_string(),
        "-arch".to_owned(),
        "x64".to_owned(),
        "-d".to_owned(),
        format!("Version={version}"),
        "-d".to_owned(),
        format!("BinaryPath={}", binary_path.display()),
        "-d".to_owned(),
        format!("IconPath={}", icon_path.display()),
        "-o".to_owned(),
        output_msi_path.display().to_string(),
    ]
}

fn stage_release_binary(root: &Path) -> Result<PathBuf> {
    let release_exe = root.join("target/release/raymob.exe");
    if !release_exe.is_file() {
        bail!(
            "release binary not found at {}; build raymob first",
            release_exe.display()
        );
    }

    let stage_dir = root.join("target/msi/stage");
    fs::create_dir_all(&stage_dir)
        .with_context(|| format!("could not create staging directory {}", stage_dir.display()))?;

    let staged_exe = stage_dir.join("raymob.exe");
    fs::copy(&release_exe, &staged_exe).with_context(|| {
        format!(
            "could not copy {} to {}",
            release_exe.display(),
            staged_exe.display()
        )
    })?;
    Ok(staged_exe)
}

fn locate_mt_exe() -> Result<PathBuf> {
    if let Some(found) = find_executable_on_path("mt.exe") {
        return Ok(found);
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Some(found) = find_newest_sdk_mt_exe(kits_bin)? {
        return Ok(found);
    }

    bail!(
        "could not locate mt.exe on PATH or under {}; install the Windows 10/11 SDK",
        kits_bin.display()
    )
}

fn find_executable_on_path(exe_name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_newest_sdk_mt_exe(kits_bin: &Path) -> Result<Option<PathBuf>> {
    if !kits_bin.is_dir() {
        return Ok(None);
    }

    let mut candidates: Vec<(Vec<u32>, PathBuf)> = Vec::new();
    for entry in fs::read_dir(kits_bin).with_context(|| {
        format!(
            "could not read Windows Kits directory {}",
            kits_bin.display()
        )
    })? {
        let entry = entry?;
        let dir_name = entry.file_name();
        let Some(name_str) = dir_name.to_str() else {
            continue;
        };
        let Some(parsed_version) = parse_numeric_version(name_str) else {
            continue;
        };
        let mt_candidate = entry.path().join("x64").join("mt.exe");
        if mt_candidate.is_file() {
            candidates.push((parsed_version, mt_candidate));
        }
    }

    candidates.sort_by(|(lhs, _), (rhs, _)| lhs.cmp(rhs));
    Ok(candidates.pop().map(|(_, path)| path))
}

fn parse_numeric_version(text: &str) -> Option<Vec<u32>> {
    let parts: Option<Vec<u32>> = text
        .split('.')
        .map(|part| part.parse::<u32>().ok())
        .collect();
    parts.filter(|segments| !segments.is_empty())
}

fn embed_and_verify_manifest(
    root: &Path,
    mt_path: &Path,
    staged_exe: &Path,
    version: &str,
) -> Result<()> {
    let manifest_path = root.join(MANIFEST_RELATIVE_PATH);
    if !manifest_path.is_file() {
        bail!(
            "application manifest not found at {}",
            manifest_path.display()
        );
    }

    let manifest_arg = manifest_path.display().to_string();
    let output_resource = format!("-outputresource:{};#1", staged_exe.display());
    run_command(
        mt_path,
        &["-nologo", "-manifest", &manifest_arg, &output_resource],
        root,
        "mt.exe embed application manifest (#1)",
    )?;

    let extracted_path = root.join("target/msi/stage/embedded.manifest");
    let input_resource = format!("-inputresource:{};#1", staged_exe.display());
    let out_arg = format!("-out:{}", extracted_path.display());
    run_command(
        mt_path,
        &["-nologo", &input_resource, &out_arg],
        root,
        "mt.exe extract embedded manifest (#1)",
    )?;

    let extracted_xml = fs::read_to_string(&extracted_path).with_context(|| {
        format!(
            "could not read extracted manifest at {}",
            extracted_path.display()
        )
    })?;
    validate_embedded_manifest_xml(&extracted_xml, version)
        .context("embedded manifest verification failed")?;
    Ok(())
}

fn validate_embedded_manifest_xml(xml: &str, expected_version: &str) -> Result<()> {
    if !xml.contains("MOB.RayMOB") {
        bail!("embedded manifest is missing assemblyIdentity name \"MOB.RayMOB\"");
    }

    let expected_quad = to_quad_version(expected_version);
    let expected_version_attr = format!("version=\"{expected_quad}\"");
    if !xml.contains(&expected_version_attr) {
        bail!(
            "embedded manifest assemblyIdentity version does not match {expected_quad} \
             (expected `{expected_version_attr}`)"
        );
    }

    if !xml.contains("Microsoft.Windows.Common-Controls") || !xml.contains("6.0.0.0") {
        bail!("embedded manifest is missing Microsoft.Windows.Common-Controls 6.0.0.0 dependency");
    }

    if !xml.contains("PerMonitorV2") {
        bail!("embedded manifest is missing PerMonitorV2 dpiAwareness");
    }

    Ok(())
}

fn to_quad_version(version: &str) -> String {
    let segment_count = version.split('.').count();
    if segment_count == 3 {
        format!("{version}.0")
    } else {
        version.to_owned()
    }
}

fn ensure_wix_available(root: &Path) -> Result<()> {
    let status = Command::new("wix")
        .arg("--version")
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("WiX Toolset (`wix`) was not found on PATH; install WiX v5 (`dotnet tool install --global wix`)")?;
    if !status.success() {
        bail!("`wix --version` exited with {status}");
    }
    Ok(())
}

fn validate_ico_file(icon_path: &Path) -> Result<()> {
    let bytes = fs::read(icon_path)
        .with_context(|| format!("could not read icon at {}", icon_path.display()))?;
    let resolutions = parse_ico_resolutions(&bytes)
        .with_context(|| format!("invalid ICO file at {}", icon_path.display()))?;
    for required in REQUIRED_ICO_SIZES {
        if !resolutions.contains(&(required, required)) {
            bail!(
                "{} is missing required {required}x{required} resolution (found: {resolutions:?})",
                icon_path.display()
            );
        }
    }
    Ok(())
}

fn parse_ico_resolutions(bytes: &[u8]) -> Result<Vec<(u16, u16)>> {
    if bytes.len() < 6 {
        bail!("ICO file is shorter than 6-byte header");
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let image_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    if reserved != 0 || image_type != 1 || count == 0 {
        bail!("invalid ICO header (reserved={reserved}, type={image_type}, count={count})");
    }

    let dir_end = 6 + count * 16;
    if bytes.len() < dir_end {
        bail!(
            "ICO directory truncated: need {dir_end} bytes, got {}",
            bytes.len()
        );
    }

    let mut resolutions = Vec::with_capacity(count);
    for idx in 0..count {
        let base = 6 + idx * 16;
        let width = match bytes[base] {
            0 => 256,
            other => u16::from(other),
        };
        let height = match bytes[base + 1] {
            0 => 256,
            other => u16::from(other),
        };
        let payload_len = usize::try_from(u32::from_le_bytes([
            bytes[base + 8],
            bytes[base + 9],
            bytes[base + 10],
            bytes[base + 11],
        ]))
        .context("ICO entry length overflow")?;
        let payload_offset = usize::try_from(u32::from_le_bytes([
            bytes[base + 12],
            bytes[base + 13],
            bytes[base + 14],
            bytes[base + 15],
        ]))
        .context("ICO entry offset overflow")?;

        if payload_len == 0
            || payload_offset
                .checked_add(payload_len)
                .is_none_or(|end| end > bytes.len())
        {
            bail!(
                "ICO entry {idx} ({width}x{height}) has invalid payload range \
                 offset={payload_offset}, len={payload_len}, total={}",
                bytes.len()
            );
        }

        resolutions.push((width, height));
    }

    Ok(resolutions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_read_workspace_version_from_cargo_toml() {
        let root = workspace_root().expect("workspace root");
        let cargo_toml =
            fs::read_to_string(root.join("Cargo.toml")).expect("read workspace Cargo.toml");
        let version = read_workspace_version(&cargo_toml).expect("parse workspace version");
        assert_eq!(version, "0.1.0");
    }

    #[test]
    fn test_build_wix_args_includes_required_defines_and_output() {
        let args = build_wix_args(
            Path::new("packaging/wix/raymob.wxs"),
            "0.1.0",
            Path::new("target/msi/stage/raymob.exe"),
            Path::new("assets/icons/raymob.ico"),
            Path::new("target/msi/RayMOB-0.1.0-x64.msi"),
        );
        assert_eq!(
            args,
            vec![
                "build",
                "packaging/wix/raymob.wxs",
                "-arch",
                "x64",
                "-d",
                "Version=0.1.0",
                "-d",
                "BinaryPath=target/msi/stage/raymob.exe",
                "-d",
                "IconPath=assets/icons/raymob.ico",
                "-o",
                "target/msi/RayMOB-0.1.0-x64.msi",
            ]
        );
    }

    #[test]
    fn test_validate_embedded_manifest_xml() {
        let root = workspace_root().expect("workspace root");
        let valid = fs::read_to_string(root.join(MANIFEST_RELATIVE_PATH)).expect("read manifest");
        validate_embedded_manifest_xml(&valid, "0.1.0").expect("valid manifest passes");

        let missing_identity = valid.replace("MOB.RayMOB", "Other.App");
        assert!(
            validate_embedded_manifest_xml(&missing_identity, "0.1.0").is_err(),
            "missing MOB.RayMOB must fail"
        );

        let wrong_version = valid.replace("0.1.0.0", "0.2.0.0");
        assert!(
            validate_embedded_manifest_xml(&wrong_version, "0.1.0").is_err(),
            "mismatched assemblyIdentity version must fail"
        );

        let wrong_common_controls = valid.replace("6.0.0.0", "5.0.0.0");
        assert!(
            validate_embedded_manifest_xml(&wrong_common_controls, "0.1.0").is_err(),
            "wrong Common-Controls version must fail"
        );

        let missing_dpi = valid.replace("PerMonitorV2", "System");
        assert!(
            validate_embedded_manifest_xml(&missing_dpi, "0.1.0").is_err(),
            "missing PerMonitorV2 must fail"
        );
    }

    #[test]
    fn test_raymob_ico_contains_all_required_resolutions() {
        let root = workspace_root().expect("workspace root");
        let ico_bytes = fs::read(root.join(ICON_RELATIVE_PATH)).expect("read raymob.ico");
        let resolutions = parse_ico_resolutions(&ico_bytes).expect("parse ICO directory");
        for required in REQUIRED_ICO_SIZES {
            assert!(
                resolutions.contains(&(required, required)),
                "missing {required}x{required} in raymob.ico; found {resolutions:?}"
            );
        }
    }
}

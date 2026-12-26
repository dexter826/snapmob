#![forbid(unsafe_code)]

mod ico;
mod manifest;
mod wix;

use std::{
    env,
    ffi::{OsStr, OsString},
    fmt, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result, bail};
use sha2::{Digest as _, Sha256};

pub(crate) const ICON_RELATIVE_PATH: &str = "assets/icons/snapmob.ico";
pub(crate) const STAGE_DIR: &str = "target/msi/stage";
pub(crate) const WXS_RELATIVE_PATH: &str = "packaging/wix/snapmob.wxs";
const LICENSE_RTF_RELATIVE_PATH: &str = "packaging/wix/License.rtf";
const MSI_DIR: &str = "target/msi";
const CHECKSUMS_FILENAME: &str = "SHA256SUMS.txt";
const WINDOWS_TARGET: &str = "x86_64-pc-windows-msvc";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReleaseVersion {
    major: u8,
    minor: u8,
    patch: u16,
}

impl ReleaseVersion {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        if raw.is_empty() || raw.trim() != raw {
            bail!("version `{raw}` must not be empty or have surrounding whitespace");
        }

        let parts: Vec<&str> = raw.split('.').collect();
        let [major_str, minor_str, patch_str] = parts.as_slice() else {
            bail!("version `{raw}` must use exact `<major>.<minor>.<patch>` format");
        };

        let major = parse_u8_component(major_str, "major", raw)?;
        let minor = parse_u8_component(minor_str, "minor", raw)?;
        let patch = parse_u16_component(patch_str, "patch", raw)?;
        Ok(Self {
            major,
            minor,
            patch,
        })
    }

    pub(crate) fn quad_version(self) -> String {
        format!("{}.{}.{}.0", self.major, self.minor, self.patch)
    }

    pub(crate) fn msi_filename(self) -> String {
        format!("SnapMOB-{self}-x64.msi")
    }
}

impl fmt::Display for ReleaseVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

fn validate_numeric_segment(segment: &str, name: &str, raw: &str) -> Result<()> {
    if segment.is_empty() || !segment.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!("version `{raw}` has non-numeric {name} component `{segment}`");
    }
    if segment.len() > 1 && segment.starts_with('0') {
        bail!("version `{raw}` has leading zero in {name} component `{segment}`");
    }
    Ok(())
}

fn parse_u8_component(segment: &str, name: &str, raw: &str) -> Result<u8> {
    validate_numeric_segment(segment, name, raw)?;
    segment.parse::<u8>().with_context(|| {
        format!(
            "version `{raw}` {name} component `{segment}` exceeds Windows Installer limit (255)"
        )
    })
}

fn parse_u16_component(segment: &str, name: &str, raw: &str) -> Result<u16> {
    validate_numeric_segment(segment, name, raw)?;
    segment.parse::<u16>().with_context(|| {
        format!(
            "version `{raw}` {name} component `{segment}` exceeds Windows Installer limit (65535)"
        )
    })
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        print_usage();
        bail!("missing xtask subcommand");
    };

    let root = workspace_root()?;
    match command.as_str() {
        "check" => {
            ensure_no_extra_args(&mut args)?;
            run_check(&root)
        }
        "msi" => {
            ensure_no_extra_args(&mut args)?;
            run_msi(&root)
        }
        "checksums" => {
            ensure_no_extra_args(&mut args)?;
            run_checksums(&root)
        }
        "print-version" => {
            ensure_no_extra_args(&mut args)?;
            let version = load_workspace_version(&root)?;
            println!("{version}");
            Ok(())
        }
        "verify-release-tag" => {
            let Some(tag) = args.next() else {
                print_usage();
                bail!("missing required `<tag>` argument for verify-release-tag");
            };
            ensure_no_extra_args(&mut args)?;
            run_verify_release_tag(&root, &tag)
        }
        "-h" | "--help" | "help" => {
            ensure_no_extra_args(&mut args)?;
            print_usage();
            Ok(())
        }
        other => {
            print_usage();
            bail!("unknown xtask subcommand: {other}");
        }
    }
}

fn ensure_no_extra_args(args: &mut impl Iterator<Item = String>) -> Result<()> {
    if let Some(extra) = args.next() {
        print_usage();
        bail!("unexpected argument: {extra}");
    }
    Ok(())
}

fn print_usage() {
    eprintln!("Usage: cargo xtask <check|msi|checksums|print-version|verify-release-tag <tag>>");
    eprintln!("  check                     Run rustfmt, clippy (-D warnings), and workspace tests");
    eprintln!(
        "  msi                       Run pre-flight checks, check, release build, manifest verification, WiX MSI build, and SHA-256 checksums"
    );
    eprintln!(
        "  checksums                 Generate LF target/msi/SHA256SUMS.txt for the workspace-version MSI"
    );
    eprintln!("  print-version             Print validated workspace version to stdout");
    eprintln!(
        "  verify-release-tag <tag>  Verify `v<major>.<minor>.<patch>` tag matches workspace Cargo.toml"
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

fn cargo_target_dir(root: &Path) -> PathBuf {
    match env::var_os("CARGO_TARGET_DIR").filter(|value| !value.is_empty()) {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                root.join(path)
            }
        }
        None => root.join("target"),
    }
}

pub(crate) fn run_command<I, S>(program: &Path, args: I, cwd: &Path, label: &str) -> Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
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
    run_command(&cargo, ["fmt", "--check"], root, "cargo fmt --check")?;
    run_command(
        &cargo,
        [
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
        ["test", "--locked", "--workspace"],
        root,
        "cargo test --locked --workspace",
    )?;
    Ok(())
}

fn run_verify_release_tag(root: &Path, tag: &str) -> Result<()> {
    let version = load_workspace_version(root)?;
    verify_release_tag(tag, version)?;
    eprintln!("Verified release tag `{tag}` matches workspace version {version}");
    Ok(())
}

fn verify_release_tag(tag: &str, expected: ReleaseVersion) -> Result<()> {
    let Some(version_part) = tag.strip_prefix('v') else {
        bail!("release tag `{tag}` must start with a single `v` prefix (expected `v{expected}`)");
    };
    let parsed = ReleaseVersion::parse(version_part).with_context(|| {
        format!("release tag `{tag}` must match strict `v<major>.<minor>.<patch>` format")
    })?;
    if parsed != expected {
        bail!(
            "release tag `{tag}` ({parsed}) does not match Cargo.toml workspace version `{expected}` (expected `v{expected}`)"
        );
    }
    Ok(())
}

fn run_checksums(root: &Path) -> Result<()> {
    let version = load_workspace_version(root)?;
    let msi_dir = root.join(MSI_DIR);
    let (checksums_path, digest) = write_msi_checksums(&msi_dir, version)?;
    eprintln!(
        "Wrote checksums: {} ({digest}  {})",
        checksums_path.display(),
        version.msi_filename()
    );
    Ok(())
}

fn run_msi(root: &Path) -> Result<()> {
    // Pre-flight checks run before compilation so missing tools/inputs fail fast.
    let version = load_workspace_version(root)?;
    ico::validate_ico_file(&root.join(ICON_RELATIVE_PATH))?;
    ensure_file_exists(&root.join(WXS_RELATIVE_PATH), "WiX source")?;
    ensure_file_exists(&root.join(LICENSE_RTF_RELATIVE_PATH), "WiX license RTF")?;
    let mt_path = manifest::locate_mt_exe()?;
    wix::ensure_wix_available(root)?;

    run_check(root)?;

    let cargo = PathBuf::from(cargo_program());
    run_command(
        &cargo,
        [
            "build",
            "--locked",
            "--release",
            "--target",
            WINDOWS_TARGET,
            "-p",
            "snapmob",
        ],
        root,
        &format!("cargo build --locked --release --target {WINDOWS_TARGET} -p snapmob"),
    )?;

    let staged_exe_rel = stage_release_binary(root)?;
    manifest::embed_and_verify_manifest(root, &mt_path, &staged_exe_rel, version)?;

    let msi_dir = root.join(MSI_DIR);
    fs::create_dir_all(&msi_dir)
        .with_context(|| format!("could not create {}", msi_dir.display()))?;

    let output_msi_rel = Path::new(MSI_DIR).join(version.msi_filename());
    let full_output_msi = root.join(&output_msi_rel);
    remove_file_if_exists(&full_output_msi, "pre-existing MSI")?;
    remove_file_if_exists(&msi_dir.join(CHECKSUMS_FILENAME), "stale SHA256SUMS.txt")?;

    let wix_args = wix::build_wix_args(
        Path::new(WXS_RELATIVE_PATH),
        version,
        &staged_exe_rel,
        Path::new(ICON_RELATIVE_PATH),
        Path::new(LICENSE_RTF_RELATIVE_PATH),
        &output_msi_rel,
    );
    run_command(Path::new("wix"), &wix_args, root, "wix build MSI")?;

    let metadata = fs::metadata(&full_output_msi).with_context(|| {
        format!(
            "WiX reported success, but output MSI was not found at {}",
            full_output_msi.display()
        )
    })?;
    if metadata.len() == 0 {
        bail!("output MSI is empty at {}", full_output_msi.display());
    }

    let (checksums_path, digest) = write_msi_checksums(&msi_dir, version)?;
    eprintln!(
        "Built MSI: {} ({} bytes)",
        full_output_msi.display(),
        metadata.len()
    );
    eprintln!(
        "Wrote checksums: {} ({digest}  {})",
        checksums_path.display(),
        version.msi_filename()
    );
    Ok(())
}

fn ensure_file_exists(path: &Path, label: &str) -> Result<()> {
    if !path.is_file() {
        bail!("required {label} file not found at {}", path.display());
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path, label: &str) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => {
            Err(err).with_context(|| format!("could not remove {label} at {}", path.display()))
        }
    }
}

fn load_workspace_version(root: &Path) -> Result<ReleaseVersion> {
    let cargo_toml_path = root.join("Cargo.toml");
    let cargo_toml = fs::read_to_string(&cargo_toml_path)
        .with_context(|| format!("could not read {}", cargo_toml_path.display()))?;
    read_workspace_version(&cargo_toml)
}

fn read_workspace_version(cargo_toml_content: &str) -> Result<ReleaseVersion> {
    let manifest: toml::Value =
        toml::from_str(cargo_toml_content).context("could not parse workspace Cargo.toml")?;
    let version = manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("package"))
        .and_then(|package| package.get("version"))
        .and_then(toml::Value::as_str)
        .context("workspace.package.version missing or not a string in Cargo.toml")?;
    ReleaseVersion::parse(version)
}

fn stage_release_binary(root: &Path) -> Result<PathBuf> {
    let release_exe = cargo_target_dir(root)
        .join(WINDOWS_TARGET)
        .join("release")
        .join("snapmob.exe");
    if !release_exe.is_file() {
        bail!(
            "release binary not found at {}; build snapmob for `{WINDOWS_TARGET}` first",
            release_exe.display()
        );
    }

    let stage_dir = root.join(STAGE_DIR);
    if stage_dir.exists() {
        fs::remove_dir_all(&stage_dir).with_context(|| {
            format!(
                "could not remove stale staging directory {}",
                stage_dir.display()
            )
        })?;
    }
    fs::create_dir_all(&stage_dir)
        .with_context(|| format!("could not create staging directory {}", stage_dir.display()))?;

    let staged_exe_rel = Path::new(STAGE_DIR).join("snapmob.exe");
    let staged_exe = root.join(&staged_exe_rel);
    fs::copy(&release_exe, &staged_exe).with_context(|| {
        format!(
            "could not copy {} to {}",
            release_exe.display(),
            staged_exe.display()
        )
    })?;
    Ok(staged_exe_rel)
}

fn write_msi_checksums(msi_dir: &Path, version: ReleaseVersion) -> Result<(PathBuf, String)> {
    let msi_filename = version.msi_filename();
    let msi_path = msi_dir.join(&msi_filename);
    let metadata = fs::metadata(&msi_path).with_context(|| {
        format!(
            "expected MSI not found at {} (refusing wildcard lookup)",
            msi_path.display()
        )
    })?;
    if !metadata.is_file() || metadata.len() == 0 {
        bail!(
            "expected MSI at {} is empty or not a regular file",
            msi_path.display()
        );
    }

    let mut file = fs::File::open(&msi_path)
        .with_context(|| format!("could not open {} for hashing", msi_path.display()))?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)
        .with_context(|| format!("could not hash {}", msi_path.display()))?;
    let digest = hex::encode(hasher.finalize());

    let checksums_path = msi_dir.join(CHECKSUMS_FILENAME);
    let line = format!("{digest}  {msi_filename}\n");
    fs::write(&checksums_path, line.as_bytes()).with_context(|| {
        format!(
            "could not write checksums file to {}",
            checksums_path.display()
        )
    })?;
    Ok((checksums_path, digest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_release_version_parse_and_limits() {
        let parsed = ReleaseVersion::parse("0.2.1").expect("parse 0.2.1");
        assert_eq!(parsed.to_string(), "0.2.1");
        assert_eq!(parsed.quad_version(), "0.2.1.0");
        assert_eq!(parsed.msi_filename(), "SnapMOB-0.2.1-x64.msi");

        let max_valid = ReleaseVersion::parse("255.255.65535").expect("parse max MSI version");
        assert_eq!(max_valid.quad_version(), "255.255.65535.0");
        assert_eq!(
            ReleaseVersion::parse("0.0.0")
                .expect("parse 0.0.0")
                .quad_version(),
            "0.0.0.0"
        );

        for invalid in [
            "",
            " 0.2.1",
            "0.2.1 ",
            "0.2",
            "0.2.1.0",
            "0.2.1-rc.1",
            "0.2.1+build.1",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.00",
            "+1.2.3",
            "1.-2.3",
            "256.0.0",
            "0.256.0",
            "0.0.65536",
            "v0.2.1",
        ] {
            assert!(
                ReleaseVersion::parse(invalid).is_err(),
                "version `{invalid}` must be rejected"
            );
        }
    }

    #[test]
    fn test_verify_release_tag() {
        let expected = ReleaseVersion::parse("0.2.1").expect("parse version");
        verify_release_tag("v0.2.1", expected).expect("matching tag must pass");

        for invalid in [
            "0.2.1",
            "vv0.2.1",
            "vvv0.2.1",
            "v0.2.1-rc.1",
            "v0.2.1+meta",
            "v00.2.1",
            "v0.02.1",
            "v0.2.0",
            "v0.2.2",
            " v0.2.1",
            "v0.2.1 ",
            "",
        ] {
            assert!(
                verify_release_tag(invalid, expected).is_err(),
                "tag `{invalid}` must be rejected"
            );
        }
    }

    #[test]
    fn test_read_workspace_version_from_cargo_toml() {
        let synthetic = "[workspace.package]\nversion = \"1.2.3\"\n";
        assert_eq!(
            read_workspace_version(synthetic).expect("parse synthetic version"),
            ReleaseVersion::parse("1.2.3").expect("parse 1.2.3")
        );
        assert!(read_workspace_version("[workspace.package]\nversion = \"\"\n").is_err());

        let root = workspace_root().expect("workspace root");
        let cargo_toml =
            fs::read_to_string(root.join("Cargo.toml")).expect("read workspace Cargo.toml");
        let version = read_workspace_version(&cargo_toml).expect("parse workspace version");
        assert_eq!(version.to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn test_write_msi_checksums_exact_file_and_lf_only() {
        let temp = tempfile::tempdir().expect("create tempdir");
        let version = ReleaseVersion::parse("0.2.1").expect("parse version");

        // Decoy MSI with a different version must never be picked up.
        fs::write(temp.path().join("SnapMOB-9.9.9-x64.msi"), b"decoy").expect("write decoy");
        assert!(
            write_msi_checksums(temp.path(), version).is_err(),
            "missing expected version MSI must fail even if another MSI exists"
        );

        let expected_path = temp.path().join("SnapMOB-0.2.1-x64.msi");
        fs::write(&expected_path, b"snapmob-msi-test-payload").expect("write test MSI");
        let (checksums_path, digest) =
            write_msi_checksums(temp.path(), version).expect("write checksums");

        let expected_digest = hex::encode(Sha256::digest(b"snapmob-msi-test-payload"));
        assert_eq!(digest, expected_digest);

        let raw = fs::read(&checksums_path).expect("read SHA256SUMS.txt");
        assert!(
            !raw.contains(&b'\r'),
            "SHA256SUMS.txt must use LF line endings only"
        );
        assert_eq!(
            String::from_utf8(raw).expect("valid UTF-8"),
            format!("{expected_digest}  SnapMOB-0.2.1-x64.msi\n")
        );
    }
}

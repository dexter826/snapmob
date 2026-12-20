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

fn build_wix_args(
    wxs_path: &Path,
    version: &str,
    binary_path: &Path,
    icon_path: &Path,
    license_rtf_path: &Path,
    output_msi_path: &Path,
) -> Vec<String> {
    vec![
        "build".to_owned(),
        wxs_path.display().to_string(),
        "-arch".to_owned(),
        "x64".to_owned(),
        "-ext".to_owned(),
        "WixToolset.UI.wixext".to_owned(),
        "-ext".to_owned(),
        "WixToolset.Util.wixext".to_owned(),
        "-d".to_owned(),
        format!("Version={version}"),
        "-d".to_owned(),
        format!("BinaryPath={}", binary_path.display()),
        "-d".to_owned(),
        format!("IconPath={}", icon_path.display()),
        "-d".to_owned(),
        format!("LicenseRtfPath={}", license_rtf_path.display()),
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
    let source_manifest = fs::read_to_string(&manifest_path).with_context(|| {
        format!(
            "could not read application manifest at {}",
            manifest_path.display()
        )
    })?;
    let synced_manifest = synchronize_manifest_version(&source_manifest, version)
        .context("could not synchronize application manifest version")?;

    let staged_manifest_path = root.join("target/msi/stage/raymob.exe.manifest");
    fs::write(&staged_manifest_path, synced_manifest).with_context(|| {
        format!(
            "could not write staged manifest to {}",
            staged_manifest_path.display()
        )
    })?;

    let manifest_arg = staged_manifest_path.display().to_string();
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

struct XmlTagSpan {
    end: usize,
    attr_start: usize,
    attr_end: usize,
    self_closing: bool,
}

struct XmlAttr {
    name: String,
    value: String,
    val_start: usize,
    val_end: usize,
}

fn validate_embedded_manifest_xml(xml: &str, expected_version: &str) -> Result<()> {
    let clean = strip_xml_comments(xml)?;
    validate_xml_structure(&clean)?;

    let expected_quad = to_quad_version(expected_version);
    let identities = collect_assembly_identities(&clean)?;

    let has_app_identity = identities.iter().any(|attrs| {
        attr_value(attrs, "name") == Some("MOB.RayMOB")
            && attr_value(attrs, "version") == Some(expected_quad.as_str())
    });
    if !has_app_identity {
        bail!(
            "embedded manifest is missing <assemblyIdentity> with name=\"MOB.RayMOB\" \
             and version=\"{expected_quad}\""
        );
    }

    let has_common_controls = identities.iter().any(|attrs| {
        attr_value(attrs, "name") == Some("Microsoft.Windows.Common-Controls")
            && attr_value(attrs, "version") == Some("6.0.0.0")
    });
    if !has_common_controls {
        bail!(
            "embedded manifest is missing <assemblyIdentity> with \
             name=\"Microsoft.Windows.Common-Controls\" and version=\"6.0.0.0\""
        );
    }

    let dpi_values = extract_element_text_values(&clean, "dpiAwareness")?;
    if !dpi_values.iter().any(|value| value == "PerMonitorV2") {
        bail!("embedded manifest is missing <dpiAwareness>PerMonitorV2</dpiAwareness>");
    }

    Ok(())
}

fn synchronize_manifest_version(manifest_xml: &str, version: &str) -> Result<String> {
    let expected_quad = to_quad_version(version);
    let tags = find_opening_tags(manifest_xml, "assemblyIdentity")?;
    let mut replacement_span: Option<(usize, usize)> = None;

    for tag in tags {
        let attrs = parse_xml_attributes(&manifest_xml[tag.attr_start..tag.attr_end])?;
        if attr_value(&attrs, "name") == Some("MOB.RayMOB") {
            let ver_attr = attrs
                .iter()
                .find(|attr| attr.name == "version")
                .context("MOB.RayMOB <assemblyIdentity> is missing version attribute")?;
            replacement_span = Some((
                tag.attr_start + ver_attr.val_start,
                tag.attr_start + ver_attr.val_end,
            ));
            break;
        }
    }

    let (start, end) = replacement_span
        .context("manifest is missing <assemblyIdentity> with name=\"MOB.RayMOB\"")?;
    let mut updated = String::with_capacity(manifest_xml.len() + expected_quad.len());
    updated.push_str(&manifest_xml[..start]);
    updated.push_str(&expected_quad);
    updated.push_str(&manifest_xml[end..]);

    validate_embedded_manifest_xml(&updated, version)?;
    Ok(updated)
}

fn strip_xml_comments(xml: &str) -> Result<String> {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        let before = &rest[..start];
        if before.contains("-->") {
            bail!("malformed XML: unexpected comment terminator `-->`");
        }
        out.push_str(before);
        let after_open = &rest[start + 4..];
        let Some(end) = after_open.find("-->") else {
            bail!("malformed XML: unclosed comment `<!--`");
        };
        rest = &after_open[end + 3..];
    }
    if rest.contains("-->") {
        bail!("malformed XML: unexpected comment terminator `-->`");
    }
    out.push_str(rest);
    Ok(out)
}

fn validate_xml_structure(clean_xml: &str) -> Result<()> {
    let mut in_tag = false;
    let mut quote: Option<u8> = None;

    for byte in clean_xml.bytes() {
        match (in_tag, quote, byte) {
            (false, _, b'<') => in_tag = true,
            (false, _, b'>') => bail!("malformed XML: unexpected `>` outside tag"),
            (true, None, b'"' | b'\'') => quote = Some(byte),
            (true, Some(q), b) if b == q => quote = None,
            (true, None, b'<') => bail!("malformed XML: unclosed tag before `<`"),
            (true, None, b'>') => in_tag = false,
            _ => {}
        }
    }

    if in_tag || quote.is_some() {
        bail!("malformed XML: truncated tag or unterminated attribute quote");
    }

    let assembly_opens = find_opening_tags(clean_xml, "assembly")?;
    if assembly_opens.is_empty() || !clean_xml.contains("</assembly>") {
        bail!("malformed XML: missing balanced <assembly>...</assembly> root element");
    }

    Ok(())
}

fn find_opening_tags(xml: &str, tag_name: &str) -> Result<Vec<XmlTagSpan>> {
    let bytes = xml.as_bytes();
    let mut spans = Vec::new();
    let mut pos = 0;

    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            pos += 1;
            continue;
        }
        // ASCII `<` (0x3C) is always a UTF-8 character boundary.
        if xml[pos..].starts_with("<!--") {
            let Some(end_rel) = xml[pos + 4..].find("-->") else {
                bail!("malformed XML: unclosed comment `<!--`");
            };
            pos = pos + 4 + end_rel + 3;
            continue;
        }

        let tag_end = find_tag_close(bytes, pos + 1)?;
        let inner = &xml[pos + 1..tag_end];
        let trimmed = inner.trim_start();

        if !trimmed.starts_with('/') && !trimmed.starts_with('?') && !trimmed.starts_with('!') {
            let name_len = trimmed
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(trimmed.len());
            if &trimmed[..name_len] == tag_name {
                let lead_ws = inner.len() - trimmed.len();
                let attr_start = pos + 1 + lead_ws + name_len;
                let trimmed_end = inner.trim_end();
                let self_closing = trimmed_end.ends_with('/');
                let attr_end = if self_closing {
                    pos + 1 + trimmed_end.len() - 1
                } else {
                    tag_end
                };
                spans.push(XmlTagSpan {
                    end: tag_end + 1,
                    attr_start,
                    attr_end,
                    self_closing,
                });
            }
        }

        pos = tag_end + 1;
    }

    Ok(spans)
}

fn find_tag_close(bytes: &[u8], mut pos: usize) -> Result<usize> {
    let mut quote: Option<u8> = None;
    while pos < bytes.len() {
        match (quote, bytes[pos]) {
            (None, b'"' | b'\'') => quote = Some(bytes[pos]),
            (Some(q), b) if b == q => quote = None,
            (None, b'<') => bail!("malformed XML: unexpected `<` inside tag"),
            (None, b'>') => return Ok(pos),
            _ => {}
        }
        pos += 1;
    }
    bail!("malformed XML: unclosed tag `<`")
}

fn parse_xml_attributes(raw: &str) -> Result<Vec<XmlAttr>> {
    let bytes = raw.as_bytes();
    let mut attrs = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &raw[name_start..i];
        if name.is_empty() {
            bail!("malformed XML attribute in `{raw}`");
        }

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            bail!("malformed XML: missing `=` after attribute `{name}`");
        }
        i += 1;

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            bail!("malformed XML: missing opening quote for attribute `{name}`");
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            bail!("malformed XML: unterminated quote for attribute `{name}`");
        }
        let val_end = i;
        i += 1;

        attrs.push(XmlAttr {
            name: name.to_owned(),
            value: raw[val_start..val_end].to_owned(),
            val_start,
            val_end,
        });
    }

    Ok(attrs)
}

fn attr_value<'a>(attrs: &'a [XmlAttr], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|attr| attr.name == name)
        .map(|attr| attr.value.as_str())
}

fn collect_assembly_identities(clean_xml: &str) -> Result<Vec<Vec<XmlAttr>>> {
    let tags = find_opening_tags(clean_xml, "assemblyIdentity")?;
    let mut results = Vec::with_capacity(tags.len());
    for tag in tags {
        if !tag.self_closing {
            let after = clean_xml[tag.end..].trim_start();
            if !after.starts_with("</assemblyIdentity>") {
                bail!("malformed XML: non-self-closing <assemblyIdentity> missing closing tag");
            }
        }
        results.push(parse_xml_attributes(
            &clean_xml[tag.attr_start..tag.attr_end],
        )?);
    }
    Ok(results)
}

fn extract_element_text_values(clean_xml: &str, tag_name: &str) -> Result<Vec<String>> {
    let closing_tag = format!("</{tag_name}>");
    let tags = find_opening_tags(clean_xml, tag_name)?;
    let mut values = Vec::with_capacity(tags.len());

    for tag in tags {
        if tag.self_closing {
            continue;
        }
        let rest = &clean_xml[tag.end..];
        let Some(next_lt) = rest.find('<') else {
            bail!("malformed XML: unclosed <{tag_name}> element");
        };
        if !rest[next_lt..].starts_with(&closing_tag) {
            bail!("malformed XML: expected {closing_tag} closing <{tag_name}>");
        }
        values.push(rest[..next_lt].trim().to_owned());
    }

    Ok(values)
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

    const SAMPLE_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
    <assemblyIdentity type="win32" name="MOB.RayMOB" version="0.1.0.0" processorArchitecture="amd64" />
    <dependency>
        <dependentAssembly>
            <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls"
                version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" />
        </dependentAssembly>
    </dependency>
    <application xmlns="urn:schemas-microsoft-com:asm.v3">
        <windowsSettings>
            <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
            <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
        </windowsSettings>
    </application>
</assembly>"#;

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

    #[test]
    fn test_build_wix_args_includes_required_defines_and_output() {
        let args = build_wix_args(
            Path::new("packaging/wix/raymob.wxs"),
            "0.2.0",
            Path::new("target/msi/stage/raymob.exe"),
            Path::new("assets/icons/raymob.ico"),
            Path::new("packaging/wix/License.rtf"),
            Path::new("target/msi/RayMOB-0.2.0-x64.msi"),
        );
        assert_eq!(
            args,
            vec![
                "build",
                "packaging/wix/raymob.wxs",
                "-arch",
                "x64",
                "-ext",
                "WixToolset.UI.wixext",
                "-ext",
                "WixToolset.Util.wixext",
                "-d",
                "Version=0.2.0",
                "-d",
                "BinaryPath=target/msi/stage/raymob.exe",
                "-d",
                "IconPath=assets/icons/raymob.ico",
                "-d",
                "LicenseRtfPath=packaging/wix/License.rtf",
                "-o",
                "target/msi/RayMOB-0.2.0-x64.msi",
            ]
        );
    }

    #[test]
    fn test_synchronize_manifest_version_updates_only_app_identity() {
        let synced =
            synchronize_manifest_version(SAMPLE_MANIFEST, "0.2.0").expect("sync manifest version");
        validate_embedded_manifest_xml(&synced, "0.2.0")
            .expect("synced manifest validates for 0.2.0");
        assert!(
            validate_embedded_manifest_xml(&synced, "0.1.0").is_err(),
            "old version should no longer match after sync"
        );
    }

    #[test]
    fn test_validate_embedded_manifest_xml() {
        validate_embedded_manifest_xml(SAMPLE_MANIFEST, "0.1.0").expect("valid manifest passes");

        // mt.exe expands self-closing assemblyIdentity tags to explicit closing tags.
        let mt_expanded = SAMPLE_MANIFEST
            .replace(
                "processorArchitecture=\"amd64\" />",
                "processorArchitecture=\"amd64\"></assemblyIdentity>",
            )
            .replace(
                "publicKeyToken=\"6595b64144ccf1df\" />",
                "publicKeyToken=\"6595b64144ccf1df\"></assemblyIdentity>",
            );
        // mt.exe prefixes extracted manifests with a UTF-8 BOM (\u{feff}) and expands tags.
        let mt_expanded_with_bom = format!("\u{feff}<!-- tiếng Việt -->\n{mt_expanded}");
        validate_embedded_manifest_xml(&mt_expanded_with_bom, "0.1.0")
            .expect("UTF-8 BOM and multibyte comments must validate cleanly");
        synchronize_manifest_version(&mt_expanded_with_bom, "0.3.0")
            .expect("UTF-8 BOM and multibyte comments must synchronize cleanly");

        let root = workspace_root().expect("workspace root");
        let repo_manifest =
            fs::read_to_string(root.join(MANIFEST_RELATIVE_PATH)).expect("read repo manifest");
        let synced_repo = synchronize_manifest_version(&repo_manifest, env!("CARGO_PKG_VERSION"))
            .expect("sync repo manifest");
        validate_embedded_manifest_xml(&synced_repo, env!("CARGO_PKG_VERSION"))
            .expect("repo manifest synced to workspace version passes");

        let missing_identity = SAMPLE_MANIFEST.replace("MOB.RayMOB", "Other.App");
        assert!(
            validate_embedded_manifest_xml(&missing_identity, "0.1.0").is_err(),
            "missing MOB.RayMOB must fail"
        );

        let wrong_version = SAMPLE_MANIFEST.replace("0.1.0.0", "0.2.0.0");
        assert!(
            validate_embedded_manifest_xml(&wrong_version, "0.1.0").is_err(),
            "mismatched assemblyIdentity version must fail"
        );

        let wrong_common_controls = SAMPLE_MANIFEST.replace("6.0.0.0", "5.0.0.0");
        assert!(
            validate_embedded_manifest_xml(&wrong_common_controls, "0.1.0").is_err(),
            "wrong Common-Controls version must fail"
        );

        let missing_dpi = SAMPLE_MANIFEST.replace("PerMonitorV2", "System");
        assert!(
            validate_embedded_manifest_xml(&missing_dpi, "0.1.0").is_err(),
            "missing PerMonitorV2 must fail"
        );
    }

    #[test]
    fn test_validate_embedded_manifest_rejects_swapped_commented_wrong_tag_and_malformed_xml() {
        // 1. Swapped versions across MOB.RayMOB and Microsoft.Windows.Common-Controls.
        let swapped = SAMPLE_MANIFEST
            .replace("version=\"0.1.0.0\"", "version=\"TEMP_VER\"")
            .replace("version=\"6.0.0.0\"", "version=\"0.1.0.0\"")
            .replace("version=\"TEMP_VER\"", "version=\"6.0.0.0\"");
        assert!(
            validate_embedded_manifest_xml(&swapped, "0.1.0").is_err(),
            "swapped versions between assemblyIdentity elements must fail"
        );

        // 2. Commented-out identity or dpiAwareness must be ignored and fail validation.
        let commented_identity = SAMPLE_MANIFEST.replace(
            "<assemblyIdentity type=\"win32\" name=\"MOB.RayMOB\" version=\"0.1.0.0\" processorArchitecture=\"amd64\" />",
            "<!-- <assemblyIdentity type=\"win32\" name=\"MOB.RayMOB\" version=\"0.1.0.0\" processorArchitecture=\"amd64\" /> -->",
        );
        assert!(
            validate_embedded_manifest_xml(&commented_identity, "0.1.0").is_err(),
            "commented-out MOB.RayMOB identity must fail"
        );

        let commented_dpi = SAMPLE_MANIFEST.replace(
            "<dpiAwareness xmlns=\"http://schemas.microsoft.com/SMI/2016/WindowsSettings\">PerMonitorV2</dpiAwareness>",
            "<!-- <dpiAwareness xmlns=\"http://schemas.microsoft.com/SMI/2016/WindowsSettings\">PerMonitorV2</dpiAwareness> -->",
        );
        assert!(
            validate_embedded_manifest_xml(&commented_dpi, "0.1.0").is_err(),
            "commented-out dpiAwareness must fail"
        );

        // 3. PerMonitorV2 inside wrong tag (<dpiAware> instead of <dpiAwareness>).
        let wrong_dpi_tag = SAMPLE_MANIFEST
            .replace(
                "<dpiAware xmlns=\"http://schemas.microsoft.com/SMI/2005/WindowsSettings\">true</dpiAware>",
                "<dpiAware xmlns=\"http://schemas.microsoft.com/SMI/2005/WindowsSettings\">PerMonitorV2</dpiAware>",
            )
            .replace(
                "<dpiAwareness xmlns=\"http://schemas.microsoft.com/SMI/2016/WindowsSettings\">PerMonitorV2</dpiAwareness>",
                "",
            );
        assert!(
            validate_embedded_manifest_xml(&wrong_dpi_tag, "0.1.0").is_err(),
            "PerMonitorV2 inside <dpiAware> rather than <dpiAwareness> must fail"
        );

        // 4. Truncated / malformed XML.
        let truncated = SAMPLE_MANIFEST.replace("</assembly>", "");
        assert!(
            validate_embedded_manifest_xml(&truncated, "0.1.0").is_err(),
            "truncated XML missing </assembly> must fail"
        );

        let unclosed_comment = format!("{SAMPLE_MANIFEST}\n<!-- unclosed");
        assert!(
            validate_embedded_manifest_xml(&unclosed_comment, "0.1.0").is_err(),
            "unclosed XML comment must fail"
        );

        let unclosed_dpi = SAMPLE_MANIFEST.replace("</dpiAwareness>", "");
        assert!(
            validate_embedded_manifest_xml(&unclosed_dpi, "0.1.0").is_err(),
            "unclosed <dpiAwareness> tag must fail"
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

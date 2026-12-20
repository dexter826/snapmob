mod xml;

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};

use self::xml::{
    attr_value, collect_assembly_identities, extract_element_text_values, find_opening_tags,
    parse_xml_attributes, strip_xml_comments, validate_xml_structure,
};
use crate::{STAGE_DIR, run_command};

const MANIFEST_RELATIVE_PATH: &str = "assets/manifest/snapmob.exe.manifest";

pub(crate) fn locate_mt_exe() -> Result<PathBuf> {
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

pub(crate) fn embed_and_verify_manifest(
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

    let stage_dir = root.join(STAGE_DIR);
    let staged_manifest_path = stage_dir.join("snapmob.exe.manifest");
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

    let extracted_path = stage_dir.join("embedded.manifest");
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
    let clean = strip_xml_comments(xml)?;
    validate_xml_structure(&clean)?;

    let expected_quad = to_quad_version(expected_version);
    let identities = collect_assembly_identities(&clean)?;

    let has_app_identity = identities.iter().any(|attrs| {
        attr_value(attrs, "name") == Some("MOB.SnapMOB")
            && attr_value(attrs, "version") == Some(expected_quad.as_str())
    });
    if !has_app_identity {
        bail!(
            "embedded manifest is missing <assemblyIdentity> with name=\"MOB.SnapMOB\" \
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
        if attr_value(&attrs, "name") == Some("MOB.SnapMOB") {
            let ver_attr = attrs
                .iter()
                .find(|attr| attr.name == "version")
                .context("MOB.SnapMOB <assemblyIdentity> is missing version attribute")?;
            replacement_span = Some((
                tag.attr_start + ver_attr.val_start,
                tag.attr_start + ver_attr.val_end,
            ));
            break;
        }
    }

    let (start, end) = replacement_span
        .context("manifest is missing <assemblyIdentity> with name=\"MOB.SnapMOB\"")?;
    let mut updated = String::with_capacity(manifest_xml.len() + expected_quad.len());
    updated.push_str(&manifest_xml[..start]);
    updated.push_str(&expected_quad);
    updated.push_str(&manifest_xml[end..]);

    validate_embedded_manifest_xml(&updated, version)?;
    Ok(updated)
}

fn to_quad_version(version: &str) -> String {
    let segment_count = version.split('.').count();
    if segment_count == 3 {
        format!("{version}.0")
    } else {
        version.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_root;

    const SAMPLE_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
    <assemblyIdentity type="win32" name="MOB.SnapMOB" version="0.1.0.0" processorArchitecture="amd64" />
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

        let missing_identity = SAMPLE_MANIFEST.replace("MOB.SnapMOB", "Other.App");
        assert!(
            validate_embedded_manifest_xml(&missing_identity, "0.1.0").is_err(),
            "missing MOB.SnapMOB must fail"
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
        // 1. Swapped versions across MOB.SnapMOB and Microsoft.Windows.Common-Controls.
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
            "<assemblyIdentity type=\"win32\" name=\"MOB.SnapMOB\" version=\"0.1.0.0\" processorArchitecture=\"amd64\" />",
            "<!-- <assemblyIdentity type=\"win32\" name=\"MOB.SnapMOB\" version=\"0.1.0.0\" processorArchitecture=\"amd64\" /> -->",
        );
        assert!(
            validate_embedded_manifest_xml(&commented_identity, "0.1.0").is_err(),
            "commented-out MOB.SnapMOB identity must fail"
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
}

use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use roxmltree::{Document, Node};

use crate::{ReleaseVersion, STAGE_DIR, run_command};

const MANIFEST_RELATIVE_PATH: &str = "assets/manifest/snapmob.exe.manifest";
const NS_ASM_V1: &str = "urn:schemas-microsoft-com:asm.v1";
const NS_ASM_V3: &str = "urn:schemas-microsoft-com:asm.v3";
const NS_COMPAT_V1: &str = "urn:schemas-microsoft-com:compatibility.v1";
const NS_SMI_2016: &str = "http://schemas.microsoft.com/SMI/2016/WindowsSettings";
const WIN10_11_SUPPORTED_OS_ID: &str = "{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}";

pub(crate) fn locate_mt_exe() -> Result<PathBuf> {
    if let Some(found) = find_executable_on_path("mt.exe") {
        return Ok(found);
    }

    if let Some(sdk_ver_bin) = env::var_os("WindowsSdkVerBinPath").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(sdk_ver_bin).join("x64").join("mt.exe");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    if let Some(sdk_dir) = env::var_os("WindowsSdkDir").filter(|v| !v.is_empty())
        && let Some(found) = find_newest_sdk_mt_exe(&PathBuf::from(sdk_dir).join("bin"))?
    {
        return Ok(found);
    }

    if let Some(program_files_x86) = env::var_os("ProgramFiles(x86)").filter(|v| !v.is_empty()) {
        let kits_bin = PathBuf::from(program_files_x86).join(r"Windows Kits\10\bin");
        if let Some(found) = find_newest_sdk_mt_exe(&kits_bin)? {
            return Ok(found);
        }
    }

    let fallback_kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Some(found) = find_newest_sdk_mt_exe(fallback_kits_bin)? {
        return Ok(found);
    }

    bail!(
        "could not locate mt.exe on PATH, WindowsSdkVerBinPath, WindowsSdkDir, or under {}; \
         install the Windows 10/11 SDK",
        fallback_kits_bin.display()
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
    if text.is_empty() {
        return None;
    }
    let parts: Option<Vec<u32>> = text
        .split('.')
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            part.parse::<u32>().ok()
        })
        .collect();
    parts.filter(|segments| !segments.is_empty())
}

pub(crate) fn embed_and_verify_manifest(
    root: &Path,
    mt_path: &Path,
    staged_exe_rel: &Path,
    version: ReleaseVersion,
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

    let staged_manifest_rel = Path::new(STAGE_DIR).join("snapmob.exe.manifest");
    let staged_manifest_path = root.join(&staged_manifest_rel);
    fs::write(&staged_manifest_path, synced_manifest).with_context(|| {
        format!(
            "could not write staged manifest to {}",
            staged_manifest_path.display()
        )
    })?;

    // Pass workspace-relative paths to mt.exe so semicolons in parent workspace directories
    // cannot break `-outputresource:<file>;#1` / `-inputresource:<file>;#1` argument parsing.
    let mut output_resource = OsString::from("-outputresource:");
    output_resource.push(staged_exe_rel.as_os_str());
    output_resource.push(";#1");

    run_command(
        mt_path,
        [
            OsStr::new("-nologo"),
            OsStr::new("-manifest"),
            staged_manifest_rel.as_os_str(),
            output_resource.as_os_str(),
        ],
        root,
        "mt.exe embed application manifest (#1)",
    )?;

    let extracted_rel = Path::new(STAGE_DIR).join("embedded.manifest");
    let mut input_resource = OsString::from("-inputresource:");
    input_resource.push(staged_exe_rel.as_os_str());
    input_resource.push(";#1");

    let mut out_arg = OsString::from("-out:");
    out_arg.push(extracted_rel.as_os_str());

    run_command(
        mt_path,
        [
            OsStr::new("-nologo"),
            input_resource.as_os_str(),
            out_arg.as_os_str(),
        ],
        root,
        "mt.exe extract embedded manifest (#1)",
    )?;

    let extracted_path = root.join(&extracted_rel);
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

fn has_tag(node: Node<'_, '_>, namespace: &str, local_name: &str) -> bool {
    node.is_element()
        && node.tag_name().namespace() == Some(namespace)
        && node.tag_name().name() == local_name
}

fn child_elements<'a, 'input>(
    parent: Node<'a, 'input>,
    namespace: &'a str,
    local_name: &'a str,
) -> impl Iterator<Item = Node<'a, 'input>> + 'a {
    parent
        .children()
        .filter(move |child| has_tag(*child, namespace, local_name))
}

fn validate_embedded_manifest_xml(xml: &str, expected_version: ReleaseVersion) -> Result<()> {
    let body = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let doc = Document::parse(body).context("manifest is not well-formed XML")?;
    let root = doc.root_element();

    if !has_tag(root, NS_ASM_V1, "assembly") || root.attribute("manifestVersion") != Some("1.0") {
        bail!("manifest root must be <assembly xmlns=\"{NS_ASM_V1}\" manifestVersion=\"1.0\">");
    }

    let expected_quad = expected_version.quad_version();
    let has_app_identity = child_elements(root, NS_ASM_V1, "assemblyIdentity").any(|node| {
        node.attribute("type") == Some("win32")
            && node.attribute("name") == Some("MOB.SnapMOB")
            && node.attribute("version") == Some(expected_quad.as_str())
            && node.attribute("processorArchitecture") == Some("amd64")
    });
    if !has_app_identity {
        bail!(
            "manifest is missing direct <assemblyIdentity> with type=\"win32\", \
             name=\"MOB.SnapMOB\", version=\"{expected_quad}\", processorArchitecture=\"amd64\""
        );
    }

    let has_common_controls = child_elements(root, NS_ASM_V1, "dependency")
        .flat_map(|dep| child_elements(dep, NS_ASM_V1, "dependentAssembly"))
        .flat_map(|dep_asm| child_elements(dep_asm, NS_ASM_V1, "assemblyIdentity"))
        .any(|node| {
            node.attribute("type") == Some("win32")
                && node.attribute("name") == Some("Microsoft.Windows.Common-Controls")
                && node.attribute("version") == Some("6.0.0.0")
                && node.attribute("publicKeyToken") == Some("6595b64144ccf1df")
        });
    if !has_common_controls {
        bail!(
            "manifest is missing <dependency>/<dependentAssembly>/<assemblyIdentity> for \
             Microsoft.Windows.Common-Controls 6.0.0.0 (publicKeyToken=6595b64144ccf1df)"
        );
    }

    let has_per_monitor_v2 = child_elements(root, NS_ASM_V3, "application")
        .flat_map(|app| child_elements(app, NS_ASM_V3, "windowsSettings"))
        .flat_map(|settings| child_elements(settings, NS_SMI_2016, "dpiAwareness"))
        .any(|node| node.text().map(str::trim) == Some("PerMonitorV2"));
    if !has_per_monitor_v2 {
        bail!(
            "manifest is missing <application>/<windowsSettings>/<dpiAwareness>PerMonitorV2</dpiAwareness> \
             with namespaces `{NS_ASM_V3}` and `{NS_SMI_2016}`"
        );
    }

    let has_trust_info = child_elements(root, NS_ASM_V3, "trustInfo")
        .flat_map(|ti| child_elements(ti, NS_ASM_V3, "security"))
        .flat_map(|sec| child_elements(sec, NS_ASM_V3, "requestedPrivileges"))
        .flat_map(|privs| child_elements(privs, NS_ASM_V3, "requestedExecutionLevel"))
        .any(|node| {
            node.attribute("level") == Some("asInvoker")
                && node.attribute("uiAccess") == Some("false")
        });
    if !has_trust_info {
        bail!(
            "manifest is missing <trustInfo>/<security>/<requestedPrivileges>/<requestedExecutionLevel \
             level=\"asInvoker\" uiAccess=\"false\" /> in namespace `{NS_ASM_V3}`"
        );
    }

    let has_win10_11_compat = child_elements(root, NS_COMPAT_V1, "compatibility")
        .flat_map(|compat| child_elements(compat, NS_COMPAT_V1, "application"))
        .flat_map(|app| child_elements(app, NS_COMPAT_V1, "supportedOS"))
        .any(|node| node.attribute("Id") == Some(WIN10_11_SUPPORTED_OS_ID));
    if !has_win10_11_compat {
        bail!(
            "manifest is missing <compatibility>/<application>/<supportedOS \
             Id=\"{WIN10_11_SUPPORTED_OS_ID}\" /> in namespace `{NS_COMPAT_V1}`"
        );
    }

    Ok(())
}

fn synchronize_manifest_version(manifest_xml: &str, version: ReleaseVersion) -> Result<String> {
    let body = manifest_xml
        .strip_prefix('\u{feff}')
        .unwrap_or(manifest_xml);
    let doc = Document::parse(body).context("manifest is not well-formed XML")?;
    let root = doc.root_element();
    if !has_tag(root, NS_ASM_V1, "assembly") {
        bail!("manifest root must be <assembly xmlns=\"{NS_ASM_V1}\">");
    }

    let app_identity = child_elements(root, NS_ASM_V1, "assemblyIdentity")
        .find(|node| node.attribute("name") == Some("MOB.SnapMOB"))
        .context("manifest is missing direct <assemblyIdentity> with name=\"MOB.SnapMOB\"")?;
    let version_attr = app_identity
        .attributes()
        .find(|attr| attr.namespace().is_none() && attr.name() == "version")
        .context("MOB.SnapMOB <assemblyIdentity> is missing version attribute")?;

    let range = version_attr.range_value();
    let expected_quad = version.quad_version();
    let mut updated = String::with_capacity(body.len() + expected_quad.len());
    updated.push_str(&body[..range.start]);
    updated.push_str(&expected_quad);
    updated.push_str(&body[range.end..]);

    validate_embedded_manifest_xml(&updated, version)?;
    Ok(updated)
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
    <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
        <security>
            <requestedPrivileges>
                <requestedExecutionLevel level="asInvoker" uiAccess="false" />
            </requestedPrivileges>
        </security>
    </trustInfo>
    <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
        <application>
            <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}" />
        </application>
    </compatibility>
    <application xmlns="urn:schemas-microsoft-com:asm.v3">
        <windowsSettings>
            <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
            <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
        </windowsSettings>
    </application>
</assembly>"#;

    fn ver(text: &str) -> ReleaseVersion {
        ReleaseVersion::parse(text).expect("valid test version")
    }

    #[test]
    fn test_committed_manifest_matches_workspace_version_directly() {
        let root = workspace_root().expect("workspace root");
        let repo_manifest =
            fs::read_to_string(root.join(MANIFEST_RELATIVE_PATH)).expect("read repo manifest");
        let workspace_version = ver(env!("CARGO_PKG_VERSION"));
        validate_embedded_manifest_xml(&repo_manifest, workspace_version).expect(
            "committed assets/manifest/snapmob.exe.manifest must validate without pre-sync",
        );
    }

    #[test]
    fn test_synchronize_manifest_version_updates_only_app_identity() {
        let synced = synchronize_manifest_version(SAMPLE_MANIFEST, ver("0.2.0"))
            .expect("sync manifest version");
        validate_embedded_manifest_xml(&synced, ver("0.2.0"))
            .expect("synced manifest validates for 0.2.0");
        assert!(
            validate_embedded_manifest_xml(&synced, ver("0.1.0")).is_err(),
            "old version should no longer match after sync"
        );
    }

    #[test]
    fn test_validate_embedded_manifest_xml_and_prefixed_namespaces() {
        validate_embedded_manifest_xml(SAMPLE_MANIFEST, ver("0.1.0"))
            .expect("valid manifest passes");

        // mt.exe expands self-closing tags, prefixes UTF-8 BOM, and may emit namespace prefixes.
        let prefixed = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
            <!-- tiếng Việt -->\n\
            <assembly xmlns=\"urn:schemas-microsoft-com:asm.v1\" \
                      xmlns:asmv3=\"urn:schemas-microsoft-com:asm.v3\" \
                      xmlns:compat=\"urn:schemas-microsoft-com:compatibility.v1\" \
                      xmlns:ws2016=\"http://schemas.microsoft.com/SMI/2016/WindowsSettings\" \
                      manifestVersion=\"1.0\">\
                <assemblyIdentity type=\"win32\" name=\"MOB.SnapMOB\" version=\"0.1.0.0\" processorArchitecture=\"amd64\"></assemblyIdentity>\
                <dependency><dependentAssembly>\
                    <assemblyIdentity type=\"win32\" name=\"Microsoft.Windows.Common-Controls\" version=\"6.0.0.0\" processorArchitecture=\"*\" publicKeyToken=\"6595b64144ccf1df\"></assemblyIdentity>\
                </dependentAssembly></dependency>\
                <asmv3:trustInfo><asmv3:security><asmv3:requestedPrivileges>\
                    <asmv3:requestedExecutionLevel level=\"asInvoker\" uiAccess=\"false\"></asmv3:requestedExecutionLevel>\
                </asmv3:requestedPrivileges></asmv3:security></asmv3:trustInfo>\
                <compat:compatibility><compat:application>\
                    <compat:supportedOS Id=\"{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}\"></compat:supportedOS>\
                </compat:application></compat:compatibility>\
                <asmv3:application><asmv3:windowsSettings>\
                    <ws2016:dpiAwareness>PerMonitorV2</ws2016:dpiAwareness>\
                </asmv3:windowsSettings></asmv3:application>\
            </assembly>";
        validate_embedded_manifest_xml(prefixed, ver("0.1.0"))
            .expect("prefixed namespaces and UTF-8 BOM must validate");
        synchronize_manifest_version(prefixed, ver("0.3.0"))
            .expect("prefixed namespaces and UTF-8 BOM must synchronize cleanly");
    }

    #[test]
    fn test_validate_embedded_manifest_rejects_bad_identities_and_dpi() {
        // Missing/wrong app identity fields.
        for bad in [
            SAMPLE_MANIFEST.replace("MOB.SnapMOB", "Other.App"),
            SAMPLE_MANIFEST.replace("0.1.0.0", "0.2.0.0"),
            SAMPLE_MANIFEST.replace(
                "processorArchitecture=\"amd64\"",
                "processorArchitecture=\"x86\"",
            ),
            SAMPLE_MANIFEST.replace("6.0.0.0", "5.0.0.0"),
            SAMPLE_MANIFEST.replace("6595b64144ccf1df", "0000000000000000"),
            SAMPLE_MANIFEST
                .replace("version=\"0.1.0.0\"", "version=\"TEMP_VER\"")
                .replace("version=\"6.0.0.0\"", "version=\"0.1.0.0\"")
                .replace("version=\"TEMP_VER\"", "version=\"6.0.0.0\""),
            SAMPLE_MANIFEST.replace(
                "<assemblyIdentity type=\"win32\" name=\"MOB.SnapMOB\" version=\"0.1.0.0\" processorArchitecture=\"amd64\" />",
                "<!-- commented -->",
            ),
            SAMPLE_MANIFEST.replace("PerMonitorV2", "System"),
            SAMPLE_MANIFEST.replace(
                "http://schemas.microsoft.com/SMI/2016/WindowsSettings",
                "http://schemas.microsoft.com/SMI/2005/WindowsSettings",
            ),
        ] {
            assert!(validate_embedded_manifest_xml(&bad, ver("0.1.0")).is_err());
        }
    }

    #[test]
    fn test_validate_embedded_manifest_rejects_bad_trust_compat_and_xml() {
        for bad in [
            SAMPLE_MANIFEST.replace("asInvoker", "requireAdministrator"),
            SAMPLE_MANIFEST.replace("uiAccess=\"false\"", "uiAccess=\"true\""),
            SAMPLE_MANIFEST.replace(
                WIN10_11_SUPPORTED_OS_ID,
                "{35138b9a-5d96-4fbd-8e2d-a2440225f93a}",
            ),
            SAMPLE_MANIFEST.replace("</assembly>", ""),
            format!("{SAMPLE_MANIFEST}\n<!-- unclosed"),
        ] {
            assert!(validate_embedded_manifest_xml(&bad, ver("0.1.0")).is_err());
        }
    }

    #[test]
    fn test_parse_numeric_version() {
        assert_eq!(
            parse_numeric_version("10.0.26100.0"),
            Some(vec![10, 0, 26100, 0])
        );
        assert_eq!(
            parse_numeric_version("10.0.9999.0"),
            Some(vec![10, 0, 9999, 0])
        );
        assert!(parse_numeric_version("10.0.26100.0") > parse_numeric_version("10.0.9999.0"));
        assert_eq!(parse_numeric_version(""), None);
        assert_eq!(parse_numeric_version("10.0..0"), None);
        assert_eq!(parse_numeric_version("10.0.26100-beta"), None);
        assert_eq!(parse_numeric_version("+10.0"), None);
        assert_eq!(parse_numeric_version("x64"), None);
    }

    #[test]
    fn test_find_newest_sdk_mt_exe() {
        let temp = tempfile::tempdir().expect("create tempdir");
        let kits_bin = temp.path();

        for rel in [
            "10.0.9999.0/x64/mt.exe",
            "10.0.19041.0/x64/mt.exe",
            "10.0.26100.0/x64/mt.exe",
            "not-a-version/x64/mt.exe",
        ] {
            let path = kits_bin.join(rel);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(&path, b"stub").expect("write stub mt.exe");
        }
        // Higher version directory without x64/mt.exe must be ignored.
        fs::create_dir_all(kits_bin.join("10.0.99999.0/x64")).expect("mkdir empty higher sdk");

        let found = find_newest_sdk_mt_exe(kits_bin)
            .expect("scan sdk dir")
            .expect("should find newest mt.exe");
        assert_eq!(
            found,
            kits_bin.join("10.0.26100.0").join("x64").join("mt.exe")
        );
        assert_eq!(
            find_newest_sdk_mt_exe(&kits_bin.join("does-not-exist")).expect("missing dir ok"),
            None
        );
    }
}

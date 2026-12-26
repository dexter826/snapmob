use std::{ffi::OsString, path::Path, process::Command};

use anyhow::{Context as _, Result, bail};

use crate::ReleaseVersion;

const REQUIRED_WIX_EXTENSIONS: [&str; 2] = ["WixToolset.UI.wixext", "WixToolset.Util.wixext"];
const WIX_INSTALL_COMMAND: &str = "dotnet tool install --global wix --version 5.0.2";
const WIX_EXTENSION_COMMAND: &str =
    "wix extension add -g WixToolset.UI.wixext/5.0.2 WixToolset.Util.wixext/5.0.2";

pub(crate) fn ensure_wix_available(root: &Path) -> Result<()> {
    let version_output = Command::new("wix")
        .arg("--version")
        .current_dir(root)
        .output()
        .with_context(|| {
            format!(
                "WiX Toolset (`wix`) was not found on PATH; install WiX v5 via:\n  \
                 {WIX_INSTALL_COMMAND}\n  {WIX_EXTENSION_COMMAND}"
            )
        })?;
    if !version_output.status.success() {
        let details = format_command_output(&version_output.stdout, &version_output.stderr);
        bail!(
            "`wix --version` exited with {}{details}\nInstall WiX v5 via:\n  \
             {WIX_INSTALL_COMMAND}\n  {WIX_EXTENSION_COMMAND}",
            version_output.status
        );
    }

    let version_stdout = String::from_utf8_lossy(&version_output.stdout);
    validate_wix_version(&version_stdout)?;

    let ext_output = Command::new("wix")
        .args(["extension", "list", "-g"])
        .current_dir(root)
        .output()
        .context("failed to run `wix extension list -g`")?;
    if !ext_output.status.success() {
        let details = format_command_output(&ext_output.stdout, &ext_output.stderr);
        bail!(
            "`wix extension list -g` exited with {}{details}\nInstall required extensions via:\n  \
             {WIX_EXTENSION_COMMAND}",
            ext_output.status
        );
    }

    let ext_stdout = String::from_utf8_lossy(&ext_output.stdout);
    validate_wix_extensions(&ext_stdout)?;
    Ok(())
}

fn format_command_output(stdout: &[u8], stderr: &[u8]) -> String {
    let stderr_text = String::from_utf8_lossy(stderr).trim().to_owned();
    if !stderr_text.is_empty() {
        return format!("\nstderr: {stderr_text}");
    }
    let stdout_text = String::from_utf8_lossy(stdout).trim().to_owned();
    if !stdout_text.is_empty() {
        return format!("\nstdout: {stdout_text}");
    }
    String::new()
}

fn validate_wix_version(stdout: &str) -> Result<()> {
    let first_line = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if !first_line.starts_with("5.") {
        bail!(
            "expected WiX Toolset v5 (`5.*`), found `{first_line}`.\nInstall WiX v5 via:\n  \
             {WIX_INSTALL_COMMAND}\n  {WIX_EXTENSION_COMMAND}"
        );
    }
    Ok(())
}

fn validate_wix_extensions(stdout: &str) -> Result<()> {
    let installed: Vec<&str> = stdout
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    let missing: Vec<&str> = REQUIRED_WIX_EXTENSIONS
        .iter()
        .copied()
        .filter(|required| !installed.contains(required))
        .collect();
    if !missing.is_empty() {
        bail!(
            "missing required global WiX v5 extension(s): {}.\nInstall them via:\n  \
             {WIX_EXTENSION_COMMAND}",
            missing.join(", ")
        );
    }
    Ok(())
}

pub(crate) fn build_wix_args(
    wxs_path: &Path,
    version: ReleaseVersion,
    binary_path: &Path,
    icon_path: &Path,
    license_rtf_path: &Path,
    output_msi_path: &Path,
) -> Vec<OsString> {
    let mut binary_define = OsString::from("BinaryPath=");
    binary_define.push(binary_path.as_os_str());

    let mut icon_define = OsString::from("IconPath=");
    icon_define.push(icon_path.as_os_str());

    let mut license_define = OsString::from("LicenseRtfPath=");
    license_define.push(license_rtf_path.as_os_str());

    vec![
        OsString::from("build"),
        wxs_path.as_os_str().to_os_string(),
        OsString::from("-arch"),
        OsString::from("x64"),
        OsString::from("-ext"),
        OsString::from("WixToolset.UI.wixext"),
        OsString::from("-ext"),
        OsString::from("WixToolset.Util.wixext"),
        OsString::from("-d"),
        OsString::from(format!("Version={version}")),
        OsString::from("-d"),
        binary_define,
        OsString::from("-d"),
        icon_define,
        OsString::from("-d"),
        license_define,
        OsString::from("-o"),
        output_msi_path.as_os_str().to_os_string(),
    ]
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{WXS_RELATIVE_PATH, workspace_root};

    #[test]
    fn test_build_wix_args_includes_required_defines_and_output() {
        let version = ReleaseVersion::parse("0.2.1").expect("parse version");
        let args = build_wix_args(
            Path::new("packaging/wix/snapmob.wxs"),
            version,
            Path::new("target/msi/stage/snapmob.exe"),
            Path::new("assets/icons/snapmob.ico"),
            Path::new("packaging/wix/License.rtf"),
            Path::new("target/msi/SnapMOB-0.2.1-x64.msi"),
        );
        let expected: Vec<OsString> = [
            "build",
            "packaging/wix/snapmob.wxs",
            "-arch",
            "x64",
            "-ext",
            "WixToolset.UI.wixext",
            "-ext",
            "WixToolset.Util.wixext",
            "-d",
            "Version=0.2.1",
            "-d",
            "BinaryPath=target/msi/stage/snapmob.exe",
            "-d",
            "IconPath=assets/icons/snapmob.ico",
            "-d",
            "LicenseRtfPath=packaging/wix/License.rtf",
            "-o",
            "target/msi/SnapMOB-0.2.1-x64.msi",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
    }

    #[test]
    fn test_validate_wix_version_and_extensions() {
        validate_wix_version("5.0.2+aa65968c\r\n").expect("WiX 5.0.2 must pass");
        assert!(validate_wix_version("4.0.5+abc").is_err());
        assert!(validate_wix_version("").is_err());

        let valid_exts = "WixToolset.UI.wixext 5.0.2\r\nWixToolset.Util.wixext 5.0.2\r\n";
        validate_wix_extensions(valid_exts).expect("both extensions present must pass");
        assert!(validate_wix_extensions("WixToolset.UI.wixext 5.0.2\n").is_err());
        assert!(validate_wix_extensions("WixToolset.Util.wixext 5.0.2\n").is_err());
        assert!(validate_wix_extensions("").is_err());
    }

    fn read_snapmob_wxs() -> String {
        let root = workspace_root().expect("workspace root");
        fs::read_to_string(root.join(WXS_RELATIVE_PATH)).expect("read snapmob.wxs")
    }

    #[test]
    fn test_snapmob_wxs_package_upgrade_and_shutdown_invariants() {
        let wxs_xml = read_snapmob_wxs();
        let doc = roxmltree::Document::parse(&wxs_xml).expect("parse snapmob.wxs as valid XML");

        let package = doc
            .descendants()
            .find(|node| node.has_tag_name("Package"))
            .expect("missing <Package>");
        assert_eq!(package.attribute("Scope"), Some("perUser"));
        assert_eq!(package.attribute("Version"), Some("$(var.Version)"));

        let major_upgrade = doc
            .descendants()
            .find(|node| node.has_tag_name("MajorUpgrade"))
            .expect("missing <MajorUpgrade>");
        assert_eq!(
            major_upgrade.attribute("Schedule"),
            Some("afterInstallInitialize")
        );

        let aumid_prop = doc
            .descendants()
            .find(|node| {
                node.has_tag_name("ShortcutProperty")
                    && node.attribute("Key") == Some("System.AppUserModel.ID")
            })
            .expect("missing AppUserModelID ShortcutProperty");
        assert_eq!(aumid_prop.attribute("Value"), Some("MOB.SnapMOB"));

        assert!(
            !doc.descendants().any(|node| {
                node.is_element()
                    && node
                        .attributes()
                        .any(|attr| attr.value().contains("WixQuietExec64"))
            }),
            "snapmob.wxs must not use deprecated WixQuietExec64"
        );
        assert!(
            !doc.descendants().any(|node| {
                node.is_element() && node.attributes().any(|attr| attr.value().contains("/FI"))
            }),
            "snapmob.wxs must not use Entra-ID-broken taskkill /FI filter"
        );

        let has_graceful_quit = doc.descendants().any(|node| {
            node.is_element()
                && node.attribute("Property") == Some("WixQuietExecCmdLine")
                && node.attribute("Value").is_some_and(|val| {
                    val.contains("[INSTALLFOLDER]snapmob.exe") && val.contains("--quit")
                })
        });
        assert!(
            has_graceful_quit,
            "snapmob.wxs must invoke graceful `[INSTALLFOLDER]snapmob.exe --quit`"
        );

        let has_fast_taskkill = doc.descendants().any(|node| {
            node.is_element()
                && node.attribute("Property") == Some("WixQuietExecCmdLine")
                && node.attribute("Value").is_some_and(|val| {
                    val.contains("taskkill.exe") && val.contains("/F /IM snapmob.exe")
                })
        });
        assert!(
            has_fast_taskkill,
            "snapmob.wxs must include fast per-user fallback taskkill"
        );

        let quiet_exec_actions: Vec<_> = doc
            .descendants()
            .filter(|node| {
                node.has_tag_name("CustomAction")
                    && node.attribute("DllEntry") == Some("WixQuietExec")
            })
            .collect();
        assert_eq!(quiet_exec_actions.len(), 4);
        for action in quiet_exec_actions {
            assert_eq!(
                action.attribute("BinaryRef"),
                Some("Wix4UtilCA_$(sys.BUILDARCHSHORT)")
            );
        }
    }

    #[test]
    fn test_snapmob_wxs_quit_gate_and_sequence_ordering() {
        let wxs_xml = read_snapmob_wxs();
        let doc = roxmltree::Document::parse(&wxs_xml).expect("parse snapmob.wxs as valid XML");

        let timeout_prop = doc
            .descendants()
            .find(|node| {
                node.has_tag_name("Property")
                    && node.attribute("Id") == Some("WixQuietExecCmdTimeout")
            })
            .expect("missing <Property Id=\"WixQuietExecCmdTimeout\">");
        assert_eq!(timeout_prop.attribute("Value"), Some("8000"));

        let supports_quit_prop = doc
            .descendants()
            .find(|node| {
                node.has_tag_name("Property")
                    && node.attribute("Id") == Some("INSTALLED_SUPPORTS_QUIT")
            })
            .expect("missing <Property Id=\"INSTALLED_SUPPORTS_QUIT\">");
        let reg_search = supports_quit_prop
            .children()
            .find(|node| node.has_tag_name("RegistrySearch"))
            .expect("INSTALLED_SUPPORTS_QUIT must contain <RegistrySearch>");
        assert_eq!(reg_search.attribute("Root"), Some("HKCU"));
        assert_eq!(reg_search.attribute("Key"), Some(r"Software\MOB\SnapMOB"));
        assert_eq!(reg_search.attribute("Name"), Some("SupportsQuit"));
        assert_eq!(reg_search.attribute("Type"), Some("raw"));

        let main_component = doc
            .descendants()
            .find(|node| {
                node.has_tag_name("Component") && node.attribute("Id") == Some("MainExecutable")
            })
            .expect("missing <Component Id=\"MainExecutable\">");
        let reg_values: Vec<_> = main_component
            .children()
            .filter(|node| node.has_tag_name("RegistryValue"))
            .collect();
        let key_paths: Vec<_> = reg_values
            .iter()
            .filter(|node| node.attribute("KeyPath") == Some("yes"))
            .collect();
        assert_eq!(
            key_paths.len(),
            1,
            "MainExecutable must have InstallDir as sole KeyPath"
        );
        assert_eq!(key_paths[0].attribute("Name"), Some("InstallDir"));

        let supports_quit_reg = reg_values
            .iter()
            .find(|node| node.attribute("Name") == Some("SupportsQuit"))
            .expect("MainExecutable must write SupportsQuit RegistryValue");
        assert_eq!(supports_quit_reg.attribute("Root"), Some("HKCU"));
        assert_eq!(
            supports_quit_reg.attribute("Key"),
            Some(r"Software\MOB\SnapMOB")
        );
        assert_eq!(supports_quit_reg.attribute("Type"), Some("integer"));
        assert_eq!(supports_quit_reg.attribute("Value"), Some("1"));
        assert_ne!(supports_quit_reg.attribute("KeyPath"), Some("yes"));

        let seq = doc
            .descendants()
            .find(|node| node.has_tag_name("InstallExecuteSequence"))
            .expect("missing <InstallExecuteSequence>");
        let custom_action = |action: &str| {
            seq.children()
                .find(|node| {
                    node.has_tag_name("Custom") && node.attribute("Action") == Some(action)
                })
                .unwrap_or_else(|| panic!("missing <Custom Action=\"{action}\">"))
        };

        let set_graceful = custom_action("SetGracefulStopCmdLine");
        assert_eq!(
            set_graceful.attribute("Before"),
            Some("GracefulStopSnapMob")
        );
        assert_eq!(
            set_graceful.attribute("Condition"),
            Some("NOT UPGRADINGPRODUCTCODE AND INSTALLED_SUPPORTS_QUIT")
        );

        let graceful = custom_action("GracefulStopSnapMob");
        assert_eq!(graceful.attribute("Before"), Some("SetForceStopCmdLine"));
        assert_eq!(
            graceful.attribute("Condition"),
            Some("NOT UPGRADINGPRODUCTCODE AND INSTALLED_SUPPORTS_QUIT")
        );

        let set_force = custom_action("SetForceStopCmdLine");
        assert_eq!(set_force.attribute("Before"), Some("ForceStopSnapMob"));
        assert_eq!(
            set_force.attribute("Condition"),
            Some("NOT UPGRADINGPRODUCTCODE")
        );

        let force = custom_action("ForceStopSnapMob");
        assert_eq!(force.attribute("Before"), Some("InstallValidate"));
        assert_eq!(
            force.attribute("Condition"),
            Some("NOT UPGRADINGPRODUCTCODE")
        );
    }

    #[test]
    fn test_snapmob_wxs_uninstall_cleanup_and_defines() {
        let wxs_xml = read_snapmob_wxs();
        let doc = roxmltree::Document::parse(&wxs_xml).expect("parse snapmob.wxs as valid XML");

        let has_run_cleanup = doc.descendants().any(|node| {
            node.has_tag_name("SetProperty")
                && node.attribute("Id") == Some("RemoveStartupRunValue")
                && node.attribute("Value").is_some_and(|val| {
                    val.contains(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run")
                        && val.contains("/v SnapMOB")
                })
        });
        assert!(
            has_run_cleanup,
            "snapmob.wxs must clean HKCU\\...\\Run\\SnapMOB"
        );

        let has_startup_approved_cleanup = doc.descendants().any(|node| {
            node.has_tag_name("SetProperty")
                && node.attribute("Id") == Some("RemoveStartupApprovedValue")
                && node.attribute("Value").is_some_and(|val| {
                    val.contains(
                        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
                    ) && val.contains("/v SnapMOB")
                })
        });
        assert!(
            has_startup_approved_cleanup,
            "snapmob.wxs must clean HKCU\\...\\StartupApproved\\Run\\SnapMOB"
        );

        let version = ReleaseVersion::parse("0.2.1").expect("parse version");
        let wix_args = build_wix_args(
            Path::new(WXS_RELATIVE_PATH),
            version,
            Path::new("target/msi/stage/snapmob.exe"),
            Path::new("assets/icons/snapmob.ico"),
            Path::new("packaging/wix/License.rtf"),
            Path::new("target/msi/SnapMOB-0.2.1-x64.msi"),
        );
        let mut define_keys = Vec::new();
        let mut iter = wix_args.iter();
        while let Some(arg) = iter.next() {
            if arg == "-d" {
                let def = iter
                    .next()
                    .expect("-d must have value")
                    .to_str()
                    .expect("UTF-8 define");
                let (key, _) = def.split_once('=').expect("-d must contain =");
                define_keys.push(key.to_owned());
            }
        }
        assert_eq!(
            define_keys,
            vec!["Version", "BinaryPath", "IconPath", "LicenseRtfPath"]
        );
        for key in define_keys {
            let token = format!("$(var.{key})");
            assert!(
                wxs_xml.contains(&token),
                "snapmob.wxs is missing WiX variable reference `{token}`"
            );
        }
    }
}

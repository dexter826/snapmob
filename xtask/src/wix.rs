use std::{
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context as _, Result, bail};

pub(crate) fn ensure_wix_available(root: &Path) -> Result<()> {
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

pub(crate) fn build_wix_args(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_wix_args_includes_required_defines_and_output() {
        let args = build_wix_args(
            Path::new("packaging/wix/snapmob.wxs"),
            "0.2.0",
            Path::new("target/msi/stage/snapmob.exe"),
            Path::new("assets/icons/snapmob.ico"),
            Path::new("packaging/wix/License.rtf"),
            Path::new("target/msi/SnapMOB-0.2.0-x64.msi"),
        );
        assert_eq!(
            args,
            vec![
                "build",
                "packaging/wix/snapmob.wxs",
                "-arch",
                "x64",
                "-ext",
                "WixToolset.UI.wixext",
                "-ext",
                "WixToolset.Util.wixext",
                "-d",
                "Version=0.2.0",
                "-d",
                "BinaryPath=target/msi/stage/snapmob.exe",
                "-d",
                "IconPath=assets/icons/snapmob.ico",
                "-d",
                "LicenseRtfPath=packaging/wix/License.rtf",
                "-o",
                "target/msi/SnapMOB-0.2.0-x64.msi",
            ]
        );
    }
}

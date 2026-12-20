use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Context as _, Result};
use gpui::{App, MenuItem, actions};
use gpui_tray::{Icon, Tray};
use image::ImageFormat;

const APP_NAME: &str = "SnapMOB";
const TRAY_NORMAL_PNG: &[u8] = include_bytes!("../../../assets/icons/tray_normal.png");
const TRAY_PAUSED_PNG: &[u8] = include_bytes!("../../../assets/icons/tray_paused.png");

actions!(
    snapmob_tray,
    [TogglePopup, OpenPopup, TogglePause, OpenSettings, QuitApp]
);

#[derive(Clone)]
pub struct TrayController {
    tray: Tray,
    normal_icon: Icon,
    paused_icon: Icon,
}

impl TrayController {
    /// Initializes the native Windows system tray icon and English context menu.
    ///
    /// # Errors
    /// Returns an error if the embedded icon cannot be decoded or the system tray fails to register.
    pub fn new(paused: &Arc<AtomicBool>, cx: &mut App) -> Result<Self> {
        let normal_icon = decode_tray_icon(TRAY_NORMAL_PNG, "assets/icons/tray_normal.png")?;
        let paused_icon = decode_tray_icon(TRAY_PAUSED_PNG, "assets/icons/tray_paused.png")?;

        let initial_paused = paused.load(Ordering::Acquire);
        let initial_icon = if initial_paused {
            paused_icon.clone()
        } else {
            normal_icon.clone()
        };

        let menu_paused = Arc::clone(paused);
        let tray = Tray::builder()
            .icon(initial_icon)
            .title(APP_NAME)
            .tooltip(tooltip_for_state(initial_paused))
            .on_activate(TogglePopup)
            .menu(move |_| build_tray_menu(menu_paused.load(Ordering::Acquire)))
            .build(cx)
            .context("could not build system tray")?;

        Ok(Self {
            tray,
            normal_icon,
            paused_icon,
        })
    }

    pub fn set_paused(&self, paused: bool, cx: &mut App) {
        let icon = if paused {
            self.paused_icon.clone()
        } else {
            self.normal_icon.clone()
        };
        if let Err(err) = self.tray.set_icon(icon, cx) {
            tracing::warn!("could not update tray icon: {err}");
        }
        if let Err(err) = self.tray.set_tooltip(Some(tooltip_for_state(paused)), cx) {
            tracing::warn!("could not update tray tooltip: {err}");
        }
        if let Err(err) = self.tray.refresh_menu(cx) {
            tracing::warn!("could not refresh tray menu: {err}");
        }
    }

    pub fn close(&self, cx: &mut App) {
        let _ = self.tray.close(cx);
    }
}

fn tooltip_for_state(paused: bool) -> &'static str {
    if paused {
        "SnapMOB — Monitoring Paused"
    } else {
        APP_NAME
    }
}

fn build_tray_menu(paused: bool) -> Vec<MenuItem> {
    let pause_label = if paused {
        "✓ Pause Monitoring"
    } else {
        "Pause Monitoring"
    };
    vec![
        MenuItem::action("Open SnapMOB", OpenPopup),
        MenuItem::action(pause_label, TogglePause),
        MenuItem::action("Settings...", OpenSettings),
        MenuItem::separator(),
        MenuItem::action("Quit SnapMOB", QuitApp),
    ]
}

fn decode_png_rgba(bytes: &[u8], asset_label: &str) -> Result<(Vec<u8>, u32, u32)> {
    let decoded = image::load_from_memory_with_format(bytes, ImageFormat::Png)
        .with_context(|| format!("could not decode {asset_label}"))?;
    let rgba = decoded.into_rgba8();
    let (width, height) = rgba.dimensions();
    Ok((rgba.into_raw(), width, height))
}

fn decode_tray_icon(bytes: &[u8], asset_label: &str) -> Result<Icon> {
    let (rgba, width, height) = decode_png_rgba(bytes, asset_label)?;
    Icon::from_rgba(rgba, width, height)
        .build()
        .with_context(|| format!("could not build tray icon from {asset_label}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_embedded_tray_pngs_are_32x32_and_distinct() {
        let (normal, nw, nh) =
            decode_png_rgba(TRAY_NORMAL_PNG, "tray_normal.png").expect("normal tray PNG decodes");
        let (paused, pw, ph) =
            decode_png_rgba(TRAY_PAUSED_PNG, "tray_paused.png").expect("paused tray PNG decodes");

        assert_eq!((nw, nh), (32, 32));
        assert_eq!((pw, ph), (32, 32));
        assert_ne!(normal, paused, "paused tray icon must differ from normal");
    }
}

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Context as _, Result};
use gpui::{App, MenuItem, actions};
use gpui_tray::{Icon, Tray};
use image::{ImageFormat, imageops::FilterType};

const APP_NAME: &str = "RayMOB";
const TRAY_ICON_SIZE: u32 = 32;
const APP_ICON_ICO: &[u8] = include_bytes!("../../../assets/icons/raymob.ico");

actions!(raymob_tray, [OpenPopup, TogglePause, OpenSettings, QuitApp]);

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
        let normal_rgba = decode_base_icon_rgba()?;
        let paused_rgba = derive_paused_icon_rgba(&normal_rgba);

        let normal_icon = Icon::from_rgba(normal_rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE)
            .build()
            .context("could not build normal tray icon")?;
        let paused_icon = Icon::from_rgba(paused_rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE)
            .build()
            .context("could not build paused tray icon")?;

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
            .on_activate(OpenPopup)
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
        "RayMOB — Monitoring Paused"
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
        MenuItem::action("Open RayMOB", OpenPopup),
        MenuItem::action(pause_label, TogglePause),
        MenuItem::action("Settings...", OpenSettings),
        MenuItem::separator(),
        MenuItem::action("Quit RayMOB", QuitApp),
    ]
}

fn decode_base_icon_rgba() -> Result<Vec<u8>> {
    let decoded = image::load_from_memory_with_format(APP_ICON_ICO, ImageFormat::Ico)
        .context("could not decode assets/icons/raymob.ico")?;
    let resized = if decoded.width() == TRAY_ICON_SIZE && decoded.height() == TRAY_ICON_SIZE {
        decoded.into_rgba8()
    } else {
        decoded
            .resize_exact(TRAY_ICON_SIZE, TRAY_ICON_SIZE, FilterType::Lanczos3)
            .into_rgba8()
    };
    Ok(resized.into_raw())
}

/// Derives a distinct paused 32x32 RGBA tray icon: desaturated/dimmed base with an amber
/// circular pause badge in the lower-right corner.
fn derive_paused_icon_rgba(normal: &[u8]) -> Vec<u8> {
    let mut out = normal.to_vec();

    // Desaturate and dim base icon slightly so the paused state is clear at 16px-32px.
    for pixel in out.as_chunks_mut::<4>().0 {
        let lum =
            (u16::from(pixel[0]) * 77 + u16::from(pixel[1]) * 150 + u16::from(pixel[2]) * 29) >> 8;
        #[allow(clippy::cast_possible_truncation)]
        let gray = (lum * 7 / 10) as u8;
        pixel[0] = gray;
        pixel[1] = gray;
        pixel[2] = gray;
    }

    // Draw an amber circular badge (radius 7.5px centered at (23, 23)) with two dark pause bars.
    let size = TRAY_ICON_SIZE;
    let cx = 23u32;
    let cy = 23u32;
    for y in 15..size {
        for x in 15..size {
            let dx = x.abs_diff(cx);
            let dy = y.abs_diff(cy);
            let dist_sq = dx * dx + dy * dy;
            if dist_sq <= 64 {
                let offset = ((y * size + x) * 4) as usize;
                let in_left_bar = (20..=21).contains(&x) && (19..=27).contains(&y);
                let in_right_bar = (25..=26).contains(&x) && (19..=27).contains(&y);
                if in_left_bar || in_right_bar {
                    out[offset..offset + 4].copy_from_slice(&[24, 24, 28, 255]);
                } else if dist_sq <= 52 {
                    out[offset..offset + 4].copy_from_slice(&[245, 166, 35, 255]);
                } else {
                    out[offset..offset + 4].copy_from_slice(&[30, 30, 34, 255]);
                }
            }
        }
    }

    out
}

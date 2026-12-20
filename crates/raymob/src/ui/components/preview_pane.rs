use std::sync::Arc;

use gpui::{
    FontWeight, IntoElement, ObjectFit, ParentElement, RenderImage, Styled, StyledImage, div, img,
    prelude::*, px, rgba,
};
use raymob_core::domain::{ClipItem, ClipPayload};

use crate::{coordinator::LinkPreviewRender, ui::theme::ThemePalette};

const MAX_TEXT_PREVIEW_BYTES: usize = 32 * 1024;
const MAX_VISIBLE_FILE_ROWS: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorFormats {
    pub hex: String,
    pub rgb: String,
    pub hsl: String,
}

impl ColorFormats {
    #[must_use]
    pub fn from_rgba(rgba: [u8; 4]) -> Self {
        let [r, g, b, a] = rgba;
        let rf = f64::from(r) / 255.0;
        let gf = f64::from(g) / 255.0;
        let bf = f64::from(b) / 255.0;

        let max = rf.max(gf).max(bf);
        let min = rf.min(gf).min(bf);
        let delta = max - min;
        let lightness = f64::midpoint(max, min);

        let saturation = if delta == 0.0 {
            0.0
        } else {
            delta / (1.0 - 2.0f64.mul_add(lightness, -1.0).abs())
        };

        let hue = if delta == 0.0 {
            0.0
        } else if (max - rf).abs() < f64::EPSILON {
            60.0 * (((gf - bf) / delta).rem_euclid(6.0))
        } else if (max - gf).abs() < f64::EPSILON {
            60.0 * ((bf - rf) / delta + 2.0)
        } else {
            60.0 * ((rf - gf) / delta + 4.0)
        };

        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let h_deg = (hue.round() as u32) % 360;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let s_pct = (saturation * 100.0).round().clamp(0.0, 100.0) as u32;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let l_pct = (lightness * 100.0).round().clamp(0.0, 100.0) as u32;

        if a == 255 {
            Self {
                hex: format!("#{r:02X}{g:02X}{b:02X}"),
                rgb: format!("rgb({r}, {g}, {b})"),
                hsl: format!("hsl({h_deg}, {s_pct}%, {l_pct}%)"),
            }
        } else {
            let af = f64::from(a) / 255.0;
            Self {
                hex: format!("#{r:02X}{g:02X}{b:02X}{a:02X}"),
                rgb: format!("rgba({r}, {g}, {b}, {af:.2})"),
                hsl: format!("hsla({h_deg}, {s_pct}%, {l_pct}%, {af:.2})"),
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub enum ImagePreviewState {
    #[default]
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

pub fn render_preview_pane(
    item: Option<&ClipItem>,
    image_preview: &ImagePreviewState,
    link_preview: Option<&LinkPreviewRender>,
    palette: &ThemePalette,
) -> impl IntoElement {
    let Some(item) = item else {
        return div()
            .id("preview-pane-empty")
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child("Select a clipboard item to preview"),
            );
    };

    let body = match &item.payload {
        ClipPayload::Text { text, .. } => render_text_preview(text, palette).into_any_element(),
        ClipPayload::Link { url } => {
            render_link_preview(url.as_str(), link_preview, palette).into_any_element()
        }
        ClipPayload::Email { address } => {
            render_email_preview(address.as_str(), palette).into_any_element()
        }
        ClipPayload::Color { raw, rgba } => {
            render_color_preview(raw, *rgba, palette).into_any_element()
        }
        ClipPayload::Image { width, height, .. } => {
            render_image_preview(*width, *height, image_preview, palette).into_any_element()
        }
        ClipPayload::File { paths, .. } => render_file_preview(paths, palette).into_any_element(),
    };

    div()
        .id("preview-pane-scroll")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .p_4()
        .child(body)
}

fn render_text_preview(text: &str, palette: &ThemePalette) -> impl IntoElement {
    let (display, truncated) = truncate_utf8_preview(text, MAX_TEXT_PREVIEW_BYTES);
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .w_full()
                .text_size(px(13.0))
                .line_height(px(20.0))
                .text_color(palette.text_primary)
                .child(display.to_owned()),
        )
        .when(truncated, |el| {
            el.child(
                div()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child("Preview truncated — full text will be pasted"),
            )
        })
}

fn render_link_preview(
    url: &str,
    link_preview: Option<&LinkPreviewRender>,
    palette: &ThemePalette,
) -> impl IntoElement {
    let card = if let Some(lp) = link_preview
        && (lp.og_image.is_some() || lp.title.is_some() || lp.description.is_some())
    {
        div()
            .p_3()
            .rounded(px(8.0))
            .bg(palette.surface_elevated)
            .border_1()
            .border_color(palette.border)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .when_some(lp.og_image.as_ref(), |el, og| {
                el.child(
                    div()
                        .w_full()
                        .rounded(px(6.0))
                        .overflow_hidden()
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            img(Arc::clone(og))
                                .w_full()
                                .max_h(px(164.0))
                                .rounded(px(6.0))
                                .object_fit(ObjectFit::Contain),
                        ),
                )
            })
            .when_some(lp.title.as_deref(), |el, title| {
                el.child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(title.to_owned()),
                )
            })
            .when_some(lp.description.as_deref(), |el, description| {
                el.child(
                    div()
                        .text_xs()
                        .line_height(px(17.0))
                        .text_color(palette.text_secondary)
                        .child(description.to_owned()),
                )
            })
            .child(
                div()
                    .text_xs()
                    .line_height(px(16.0))
                    .text_color(palette.badge_link)
                    .child(url.to_owned()),
            )
    } else {
        div()
            .px_3()
            .py(px(10.0))
            .rounded(px(8.0))
            .bg(palette.surface_elevated)
            .border_1()
            .border_color(palette.border)
            .child(
                div()
                    .text_size(px(13.5))
                    .line_height(px(20.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.badge_link)
                    .child(url.to_owned()),
            )
    };

    div().w_full().flex().flex_col().gap_3().child(card).child(
        div()
            .text_xs()
            .text_color(palette.text_muted)
            .child("Press Enter to paste link or Ctrl+Enter to copy"),
    )
}

fn render_email_preview(address: &str, palette: &ThemePalette) -> impl IntoElement {
    div().w_full().flex().flex_col().gap_3().child(
        div()
            .px_3()
            .py(px(12.0))
            .rounded(px(8.0))
            .bg(palette.surface_elevated)
            .border_1()
            .border_color(palette.border)
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(26.0))
                    .h(px(26.0))
                    .rounded(px(6.0))
                    .bg(palette.badge_email.opacity(0.18))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette.badge_email)
                    .child("@"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(address.to_owned()),
            ),
    )
}

fn render_color_preview(
    raw: &str,
    rgba_bytes: [u8; 4],
    palette: &ThemePalette,
) -> impl IntoElement {
    let formats = ColorFormats::from_rgba(rgba_bytes);
    let swatch_color = rgba(u32::from_be_bytes(rgba_bytes));

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .w_full()
                .h(px(104.0))
                .rounded(px(10.0))
                .bg(swatch_color)
                .border_1()
                .border_color(palette.border),
        )
        .child(
            div()
                .w_full()
                .rounded(px(8.0))
                .bg(palette.surface_elevated)
                .border_1()
                .border_color(palette.border)
                .p_3()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(color_value_row("HEX", formats.hex, palette))
                .child(color_value_row("RGB", formats.rgb, palette))
                .child(color_value_row("HSL", formats.hsl, palette))
                .child(color_value_row("Raw", raw.trim().to_owned(), palette)),
        )
}

fn color_value_row(
    label: &'static str,
    value: impl IntoElement,
    palette: &ThemePalette,
) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_muted)
                .child(label),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .child(value),
        )
}

fn render_image_preview(
    width: u32,
    height: u32,
    state: &ImagePreviewState,
    palette: &ThemePalette,
) -> impl IntoElement {
    div()
        .w_full()
        .h(px(230.0))
        .rounded(px(8.0))
        .bg(palette.surface_elevated)
        .border_1()
        .border_color(palette.border)
        .p_2()
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .child(match state {
            ImagePreviewState::Ready(render_image) => img(Arc::clone(render_image))
                .max_w_full()
                .max_h(px(214.0))
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            ImagePreviewState::Loading => div()
                .text_xs()
                .text_color(palette.text_muted)
                .child(format!("Loading preview ({width} × {height})..."))
                .into_any_element(),
            ImagePreviewState::Failed => div()
                .text_xs()
                .text_color(palette.warning)
                .child("Image preview unavailable")
                .into_any_element(),
        })
}

fn render_file_preview(paths: &[std::path::PathBuf], palette: &ThemePalette) -> impl IntoElement {
    let total = paths.len();
    let header = if total == 1 {
        "1 File".to_owned()
    } else {
        format!("{total} Files")
    };

    let mut list = div().w_full().flex().flex_col().gap(px(6.0));
    for path in paths.iter().take(MAX_VISIBLE_FILE_ROWS) {
        let name = path
            .file_name()
            .unwrap_or_else(|| path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let full = path.to_string_lossy().into_owned();
        list = list.child(
            div()
                .w_full()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(palette.surface_elevated)
                .border_1()
                .border_color(palette.border)
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(palette.text_muted)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(full),
                ),
        );
    }

    if total > MAX_VISIBLE_FILE_ROWS {
        list = list.child(
            div()
                .text_xs()
                .text_color(palette.text_muted)
                .child(format!(
                    "… and {} more files",
                    total - MAX_VISIBLE_FILE_ROWS
                )),
        );
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_secondary)
                        .child(header),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(palette.text_muted)
                        .child("Shift+Enter pastes paths"),
                ),
        )
        .child(list)
}

fn truncate_utf8_preview(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

#[cfg(test)]
mod tests {
    use super::ColorFormats;

    #[test]
    fn test_color_preview_formats_hex_rgb_hsl() {
        let opaque = ColorFormats::from_rgba([0x1E, 0x1E, 0x2E, 0xFF]);
        assert_eq!(opaque.hex, "#1E1E2E");
        assert_eq!(opaque.rgb, "rgb(30, 30, 46)");
        assert_eq!(opaque.hsl, "hsl(240, 21%, 15%)");

        let red = ColorFormats::from_rgba([255, 0, 0, 255]);
        assert_eq!(red.hex, "#FF0000");
        assert_eq!(red.rgb, "rgb(255, 0, 0)");
        assert_eq!(red.hsl, "hsl(0, 100%, 50%)");

        let translucent = ColorFormats::from_rgba([0x1E, 0x1E, 0x2E, 0x80]);
        assert_eq!(translucent.hex, "#1E1E2E80");
        assert_eq!(translucent.rgb, "rgba(30, 30, 46, 0.50)");
        assert_eq!(translucent.hsl, "hsla(240, 21%, 15%, 0.50)");
    }
}

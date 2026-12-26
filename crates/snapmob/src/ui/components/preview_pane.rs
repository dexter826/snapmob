use std::{rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, Div, Entity, FontWeight, Hsla, IntoElement, ObjectFit, ParentElement, Pixels,
    RenderImage, Styled, StyledImage, Window, div, img, prelude::*, px, rgba,
};
use gpui_component::input::{Input, InputState};
use snapmob_core::domain::{ClipItem, ClipPayload};

use crate::{coordinator::LinkPreviewRender, ui::theme::ThemePalette};

pub const MAX_TEXT_PREVIEW_BYTES: usize = 32 * 1024;
const MAX_VISIBLE_FILE_ROWS: usize = 200;

pub type CopyTextCallback = Rc<dyn Fn(String, &mut Window, &mut App)>;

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
        let (rf, gf, bf) = (
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
        );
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
        let (h_deg, s_pct, l_pct) = (
            (hue.round() as u32) % 360,
            (saturation * 100.0).round().clamp(0.0, 100.0) as u32,
            (lightness * 100.0).round().clamp(0.0, 100.0) as u32,
        );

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
    preview_input: &Entity<InputState>,
    on_copy_text: &CopyTextCallback,
    palette: &ThemePalette,
) -> AnyElement {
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
            )
            .into_any_element();
    };

    let body = match &item.payload {
        ClipPayload::Text { text, .. } => {
            return render_text_preview(
                text.len() > MAX_TEXT_PREVIEW_BYTES,
                preview_input,
                palette,
            )
            .into_any_element();
        }
        ClipPayload::Link { url } => {
            render_link_preview(url.as_str(), link_preview, preview_input, palette)
                .into_any_element()
        }
        ClipPayload::Email { address } => {
            render_email_preview(address.as_str(), preview_input, palette).into_any_element()
        }
        ClipPayload::Color(color) => {
            render_color_preview(color.raw(), color.rgba(), on_copy_text, palette)
                .into_any_element()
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
        .into_any_element()
}

fn elevated_card(palette: &ThemePalette) -> Div {
    div()
        .w_full()
        .rounded(px(8.0))
        .bg(palette.surface_elevated)
        .border_1()
        .border_color(palette.border)
}

fn media_frame(palette: &ThemePalette) -> Div {
    elevated_card(palette)
        .p_2()
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
}

fn truncated_line(size_px: f32, color: Hsla, text: String) -> Div {
    div()
        .text_size(px(size_px))
        .text_color(color)
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(text)
}

fn selectable_preview_input(preview_input: &Entity<InputState>, palette: &ThemePalette) -> Input {
    Input::new(preview_input)
        .appearance(false)
        .bordered(false)
        .disabled(true)
        .w_full()
        .p_0()
        .font_family(palette.mono_font)
}

fn selectable_input_height(
    text_len: usize,
    chars_per_line: usize,
    max_lines: u16,
    line_px: f32,
) -> Pixels {
    let lines = u16::try_from(text_len.max(1).div_ceil(chars_per_line))
        .unwrap_or(max_lines)
        .clamp(1, max_lines);
    px(f32::from(lines) * line_px + 4.0)
}

fn render_text_preview(
    truncated: bool,
    preview_input: &Entity<InputState>,
    palette: &ThemePalette,
) -> impl IntoElement {
    div()
        .id("preview-pane-text")
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .p_4()
        .gap_2()
        .child(
            div().flex_1().min_h_0().w_full().child(
                selectable_preview_input(preview_input, palette)
                    .h_full()
                    .text_size(px(12.5))
                    .text_color(palette.text_primary),
            ),
        )
        .when(truncated, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child("Preview truncated — full text will be pasted"),
            )
        })
}

fn render_link_preview(
    url: &str,
    link_preview: Option<&LinkPreviewRender>,
    preview_input: &Entity<InputState>,
    palette: &ThemePalette,
) -> impl IntoElement {
    if let Some(og) = link_preview.and_then(|lp| lp.og_image.as_ref()) {
        return media_frame(palette).min_h(px(230.0)).child(
            img(Arc::clone(og))
                .max_w_full()
                .max_h(px(214.0))
                .rounded(px(6.0))
                .object_fit(ObjectFit::Contain),
        );
    }

    let title = link_preview.and_then(|lp| lp.title.as_deref());
    let (font_px, line_px, max_lines, weight) = if title.is_some() {
        (12.0, 18.0, 6, FontWeight::NORMAL)
    } else {
        (12.5, 19.0, 8, FontWeight::MEDIUM)
    };

    elevated_card(palette)
        .px_3()
        .py(px(10.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .when_some(title, |el, heading| {
            el.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(heading.to_owned()),
            )
        })
        .child(
            selectable_preview_input(preview_input, palette)
                .h(selectable_input_height(url.len(), 42, max_lines, line_px))
                .text_size(px(font_px))
                .line_height(px(line_px))
                .font_weight(weight)
                .text_color(palette.badge_link),
        )
}

fn render_email_preview(
    address: &str,
    preview_input: &Entity<InputState>,
    palette: &ThemePalette,
) -> impl IntoElement {
    elevated_card(palette)
        .px_3()
        .py(px(12.0))
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(26.0))
                .h(px(26.0))
                .flex_shrink_0()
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
            div().flex_1().min_w_0().child(
                selectable_preview_input(preview_input, palette)
                    .h(selectable_input_height(address.len(), 36, 3, 20.0))
                    .text_size(px(13.0))
                    .line_height(px(20.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary),
            ),
        )
}

fn render_color_preview(
    raw: &str,
    rgba_bytes: [u8; 4],
    on_copy_text: &CopyTextCallback,
    palette: &ThemePalette,
) -> impl IntoElement {
    let formats = ColorFormats::from_rgba(rgba_bytes);
    let rows = [
        ("color-row-hex", "HEX", formats.hex),
        ("color-row-rgb", "RGB", formats.rgb),
        ("color-row-hsl", "HSL", formats.hsl),
        ("color-row-raw", "Raw", raw.trim().to_owned()),
    ];
    let mut table = elevated_card(palette).p_2().flex().flex_col().gap(px(2.0));
    for (id, label, value) in rows {
        table = table.child(color_value_row(id, label, value, on_copy_text, palette));
    }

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
                .bg(rgba(u32::from_be_bytes(rgba_bytes)))
                .border_1()
                .border_color(palette.border),
        )
        .child(table)
}

fn color_value_row(
    id: &'static str,
    label: &'static str,
    value: String,
    on_copy_text: &CopyTextCallback,
    palette: &ThemePalette,
) -> impl IntoElement {
    let copy_cb = Rc::clone(on_copy_text);
    let copy_value = value.clone();
    let hover_bg = palette.hover_bg;

    div()
        .id(id)
        .w_full()
        .px(px(6.0))
        .py(px(4.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg))
        .on_click(move |_event, window, cx| copy_cb(copy_value.clone(), window, cx))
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
                .font_family(palette.mono_font)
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
    media_frame(palette).h(px(230.0)).child(match state {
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
    let header = format!("{total} {}", if total == 1 { "File" } else { "Files" });

    let mut list = div().w_full().flex().flex_col().gap(px(6.0));
    for path in paths.iter().take(MAX_VISIBLE_FILE_ROWS) {
        let name = path
            .file_name()
            .unwrap_or_else(|| path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let full = path.to_string_lossy().into_owned();
        list = list.child(
            elevated_card(palette)
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    truncated_line(12.5, palette.text_primary, name)
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(
                    truncated_line(11.0, palette.text_muted, full).font_family(palette.mono_font),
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

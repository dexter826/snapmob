use std::rc::Rc;

use gpui::{
    App, ClickEvent, FontWeight, IntoElement, MouseButton, MouseDownEvent, ParentElement, Styled,
    Window, div, prelude::*, px,
};

use crate::ui::{
    assets::{UiIcon, render_icon},
    components::footer_bar::keycap,
    theme::ThemePalette,
};

pub type AppMenuCallback = Rc<dyn Fn(AppMenuAction, &mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppMenuAction {
    TogglePause,
    OpenSettings,
    Quit,
}

const APP_MENU_ACTIONS: [AppMenuAction; 3] = [
    AppMenuAction::TogglePause,
    AppMenuAction::OpenSettings,
    AppMenuAction::Quit,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AppMenuState {
    highlighted_index: usize,
}

impl AppMenuState {
    pub fn reset(&mut self) {
        self.highlighted_index = 0;
    }

    pub fn move_prev(&mut self) {
        if self.highlighted_index == 0 {
            self.highlighted_index = APP_MENU_ACTIONS.len() - 1;
        } else {
            self.highlighted_index -= 1;
        }
    }

    pub fn move_next(&mut self) {
        self.highlighted_index = (self.highlighted_index + 1) % APP_MENU_ACTIONS.len();
    }

    #[must_use]
    pub const fn highlighted_action(self) -> AppMenuAction {
        APP_MENU_ACTIONS[self.highlighted_index]
    }
}

struct AppMenuRowSpec {
    action: AppMenuAction,
    icon: UiIcon,
    label: &'static str,
    shortcut: Option<&'static str>,
    is_destructive: bool,
}

pub fn render_app_menu(
    state: AppMenuState,
    is_paused: bool,
    palette: &ThemePalette,
    on_select: &AppMenuCallback,
    on_dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let pause_row = AppMenuRowSpec {
        action: AppMenuAction::TogglePause,
        icon: if is_paused {
            UiIcon::Play
        } else {
            UiIcon::Pause
        },
        label: if is_paused {
            "Resume Monitoring"
        } else {
            "Pause Monitoring"
        },
        shortcut: None,
        is_destructive: false,
    };
    let settings_row = AppMenuRowSpec {
        action: AppMenuAction::OpenSettings,
        icon: UiIcon::Settings,
        label: "Settings\u{2026}",
        shortcut: Some("Ctrl+,"),
        is_destructive: false,
    };
    let quit_row = AppMenuRowSpec {
        action: AppMenuAction::Quit,
        icon: UiIcon::Power,
        label: "Quit SnapMOB",
        shortcut: None,
        is_destructive: true,
    };

    let dismiss_left = Rc::new(on_dismiss);
    let dismiss_right = Rc::clone(&dismiss_left);

    div()
        .id("app-menu-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            dismiss_left(event, window, cx);
        })
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            dismiss_right(event, window, cx);
        })
        .child(
            div()
                .id("app-menu-popover")
                .absolute()
                .bottom(px(42.0))
                .left(px(12.0))
                .w(px(236.0))
                .p(px(6.0))
                .rounded(px(9.0))
                .bg(palette.surface_elevated)
                .border_1()
                .border_color(palette.border)
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(render_app_menu_row(
                    0,
                    &pause_row,
                    state.highlighted_index == 0,
                    palette,
                    Rc::clone(on_select),
                ))
                .child(render_app_menu_row(
                    1,
                    &settings_row,
                    state.highlighted_index == 1,
                    palette,
                    Rc::clone(on_select),
                ))
                .child(div().my(px(4.0)).h(px(1.0)).w_full().bg(palette.border))
                .child(render_app_menu_row(
                    2,
                    &quit_row,
                    state.highlighted_index == 2,
                    palette,
                    Rc::clone(on_select),
                )),
        )
}

fn render_app_menu_row(
    idx: usize,
    row: &AppMenuRowSpec,
    is_highlighted: bool,
    palette: &ThemePalette,
    on_select: AppMenuCallback,
) -> impl IntoElement {
    let action = row.action;
    let row_bg = if is_highlighted {
        palette.selection_bg
    } else {
        gpui::transparent_black()
    };
    let text_color = if row.is_destructive {
        palette.danger
    } else if is_highlighted {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    let hover = palette.hover_bg;

    div()
        .id(("app-menu-row", idx))
        .h(px(32.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .bg(row_bg)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(move |_event: &ClickEvent, window, cx| {
            on_select(action, window, cx);
        })
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(render_icon(row.icon, 14.0, text_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_xs()
                        .font_weight(if is_highlighted {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(text_color)
                        .child(row.label),
                ),
        )
        .when_some(row.shortcut, |el, shortcut| {
            el.child(keycap(shortcut, palette))
        })
}

#[cfg(test)]
mod tests {
    use super::{AppMenuAction, AppMenuState};

    #[test]
    fn test_app_menu_navigation_wraps_cleanly() {
        let mut state = AppMenuState::default();
        assert_eq!(state.highlighted_action(), AppMenuAction::TogglePause);

        state.move_prev();
        assert_eq!(state.highlighted_action(), AppMenuAction::Quit);

        state.move_next();
        assert_eq!(state.highlighted_action(), AppMenuAction::TogglePause);

        state.move_next();
        assert_eq!(state.highlighted_action(), AppMenuAction::OpenSettings);

        state.move_next();
        assert_eq!(state.highlighted_action(), AppMenuAction::Quit);

        state.reset();
        assert_eq!(state.highlighted_action(), AppMenuAction::TogglePause);
    }
}

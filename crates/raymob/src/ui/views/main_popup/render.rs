use std::rc::Rc;

use gpui::{
    App, ClickEvent, Context, IntoElement, ParentElement, Render, Styled, Window, div, prelude::*,
    px, relative, uniform_list,
};
use raymob_core::{domain::TypeFilter, ports::PasteMode};

use super::{ActiveOverlay, MainPopupView, footer_shows_actions, should_render_settings_body};
use crate::ui::{
    components::{
        action_panel::{ActionExecuteCallback, ActionKind, render_action_panel},
        clip_list::{ListRow, render_entry_row, render_section_header},
        confirm_dialog::{
            ConfirmAction, ConfirmActionCallback, ConfirmDialogKind, ConfirmDialogState,
            render_confirm_dialog,
        },
        footer_bar::render_footer_bar,
        metadata_pane::render_metadata_pane,
        preview_pane::render_preview_pane,
        search_bar::render_search_bar,
        type_filter_popover::{FilterSelectCallback, render_type_filter_popover},
    },
    views::settings::{SettingsAction, SettingsActionCallback, render_settings_view},
};

impl MainPopupView {
    fn render_left_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let row_count = self.list_state.rows().len();

        let content = if row_count == 0 {
            let empty_msg = if self.total_items == 0 {
                "No clipboard items yet"
            } else {
                "No matching items"
            };
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px_4()
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.text_muted)
                        .child(empty_msg),
                )
                .into_any_element()
        } else {
            let view = cx.entity().downgrade();
            uniform_list("clip-history-list", row_count, move |range, _window, cx| {
                let Some(entity) = view.upgrade() else {
                    return Vec::new();
                };
                let this = entity.read(cx);
                let rows = this.list_state.rows();
                let selected_row = this.list_state.selected_row_index();
                let palette = this.palette;

                range
                    .filter_map(|row_index| {
                        let row = rows.get(row_index)?;
                        match row {
                            ListRow::SectionHeader(kind) => {
                                Some(render_section_header(*kind, &palette).into_any_element())
                            }
                            ListRow::Entry(entry) => {
                                let is_selected = selected_row == Some(row_index);
                                let click_view = entity.downgrade();
                                let el = render_entry_row(row_index, entry, is_selected, &palette)
                                    .on_click(move |event: &ClickEvent, window, cx| {
                                        let Some(entity) = click_view.upgrade() else {
                                            return;
                                        };
                                        entity.update(cx, |this, cx| {
                                            this.select_row_index(row_index, window, cx);
                                            if event.click_count() >= 2 {
                                                this.paste_selected(PasteMode::Default, window, cx);
                                            }
                                        });
                                    });
                                Some(el.into_any_element())
                            }
                        }
                    })
                    .collect()
            })
            .track_scroll(self.list_scroll.clone())
            .size_full()
            .into_any_element()
        };

        div()
            .w(relative(0.42))
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .py_1()
            .child(content)
    }

    fn render_right_pane(&self) -> impl IntoElement {
        let palette = self.palette;
        let source_icon = self
            .selected_item
            .as_ref()
            .and_then(|item| item.source_app.icon_key.as_deref())
            .and_then(|key| self.icon_cache.get(key));

        div()
            .flex_1()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(render_preview_pane(
                self.selected_item.as_ref(),
                &self.image_preview,
                &palette,
            ))
            .child(div().h(px(1.0)).w_full().bg(palette.border))
            .child(render_metadata_pane(
                self.selected_item.as_ref(),
                source_icon,
                &palette,
            ))
    }

    fn render_active_overlay(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let palette = self.palette;
        let entity = cx.entity().downgrade();

        match self.active_overlay {
            ActiveOverlay::None | ActiveOverlay::Settings => None,
            ActiveOverlay::TypeFilter => {
                let on_select: FilterSelectCallback = Rc::new(
                    move |filter: TypeFilter, window: &mut Window, cx: &mut App| {
                        if let Some(view) = entity.upgrade() {
                            view.update(cx, |this, cx| {
                                this.apply_type_filter(filter, window, cx);
                            });
                        }
                    },
                );
                Some(
                    render_type_filter_popover(
                        self.type_filter_state,
                        self.filter,
                        &palette,
                        &on_select,
                        cx.listener(|this, _event, window, cx| this.close_overlay(window, cx)),
                    )
                    .into_any_element(),
                )
            }
            ActiveOverlay::ActionPanel => {
                let actions = self.current_filtered_actions();
                self.action_panel_state.clamp(actions.len());
                let on_execute: ActionExecuteCallback =
                    Rc::new(move |kind: ActionKind, window: &mut Window, cx: &mut App| {
                        if let Some(view) = entity.upgrade() {
                            view.update(cx, |this, cx| {
                                this.execute_context_action(kind, window, cx);
                            });
                        }
                    });
                Some(
                    render_action_panel(
                        &actions,
                        self.action_panel_state,
                        &self.action_filter_input,
                        &palette,
                        &on_execute,
                        cx.listener(|this, _event, window, cx| this.close_overlay(window, cx)),
                    )
                    .into_any_element(),
                )
            }
            ActiveOverlay::ConfirmDeletePinned(_) | ActiveOverlay::ConfirmDeleteAll => {
                let fallback_kind = match self.active_overlay {
                    ActiveOverlay::ConfirmDeletePinned(id) => ConfirmDialogKind::DeletePinned(id),
                    _ => ConfirmDialogKind::DeleteAll,
                };
                let state = self
                    .confirm_dialog_state
                    .unwrap_or_else(|| ConfirmDialogState::new(fallback_kind));
                let on_action: ConfirmActionCallback = Rc::new(
                    move |action: ConfirmAction, window: &mut Window, cx: &mut App| {
                        if let Some(view) = entity.upgrade() {
                            view.update(cx, |this, cx| {
                                this.execute_confirm_action(action, window, cx);
                            });
                        }
                    },
                );
                Some(
                    render_confirm_dialog(
                        state,
                        &palette,
                        &on_action,
                        cx.listener(|this, _event, window, cx| this.close_overlay(window, cx)),
                    )
                    .into_any_element(),
                )
            }
        }
    }

    fn render_settings_body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let palette = self.palette;
        let entity = cx.entity().downgrade();
        let on_action: SettingsActionCallback = Rc::new(
            move |action: SettingsAction, window: &mut Window, cx: &mut App| {
                if let Some(view) = entity.upgrade() {
                    view.update(cx, |this, cx| {
                        this.handle_settings_action(action, window, cx);
                    });
                }
            },
        );
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(render_settings_view(
                &self.config,
                self.active_hotkey_backend,
                &self.settings_state,
                &palette,
                &on_action,
            ))
            .into_any_element()
    }

    fn render_main_body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let palette = self.palette;
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(render_search_bar(
                &self.search_input,
                self.filter,
                self.active_overlay == ActiveOverlay::TypeFilter,
                &palette,
                cx.listener(|this, _event, window, cx| {
                    this.toggle_type_filter_overlay(window, cx);
                }),
            ))
            .child(div().h(px(1.0)).w_full().bg(palette.border))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(self.render_left_pane(cx))
                    .child(div().w(px(1.0)).h_full().bg(palette.border))
                    .child(self.render_right_pane()),
            )
            .into_any_element()
    }
}

impl Render for MainPopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show_settings =
            should_render_settings_body(self.active_overlay, self.confirm_return_to_settings);
        if self.pending_settings_input_sync && show_settings {
            self.pending_settings_input_sync = false;
            self.settings_state
                .sync_numeric_inputs_from_config(&self.config, window, cx);
        }

        let palette = self.palette;
        let surface_bg = palette.window_surface(self.backdrop_active);
        let has_selection = self.list_state.selected_id().is_some();
        let show_actions =
            footer_shows_actions(self.active_overlay, self.confirm_return_to_settings);

        let body = if show_settings {
            self.render_settings_body(cx)
        } else {
            self.render_main_body(cx)
        };

        let overlay = self.render_active_overlay(cx);

        div()
            .id("raymob-main-popup")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(surface_bg)
            .text_color(palette.text_primary)
            .border_1()
            .border_color(palette.border)
            .capture_key_down(cx.listener(Self::handle_key_down))
            .child(body)
            .child(div().h(px(1.0)).w_full().bg(palette.border))
            .child(render_footer_bar(
                self.active_target_name.as_deref(),
                has_selection,
                self.is_paused,
                self.active_overlay == ActiveOverlay::ActionPanel,
                show_actions,
                self.notification.as_ref(),
                &palette,
                cx.listener(|this, _event, window, cx| {
                    this.toggle_action_panel(window, cx);
                }),
            ))
            .children(overlay)
    }
}

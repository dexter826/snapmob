use std::rc::Rc;

use gpui::{
    App, ClickEvent, Context, Entity, Focusable, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Render, Styled, Window, div, prelude::*, px, relative, uniform_list,
};
use snapmob_core::{
    domain::{ClipPayload, TypeFilter},
    ports::PasteMode,
};

use super::{ActiveOverlay, MainPopupView, footer_shows_actions, should_render_settings_body};
use crate::ui::theme::ThemePalette;
use crate::ui::{
    components::{
        action_panel::{ActionExecuteCallback, ActionKind, render_action_panel},
        app_menu::{AppMenuAction, AppMenuCallback, render_app_menu},
        clip_list::{
            ClipListEntry, ListMediaMaps, ListRow, render_entry_row, render_section_header,
        },
        confirm_dialog::{
            ConfirmAction, ConfirmActionCallback, ConfirmDialogKind, ConfirmDialogState,
            render_confirm_dialog,
        },
        footer_bar::{FooterActionsMode, FooterBarProps, render_footer_bar, render_update_notice},
        metadata_pane::render_metadata_pane,
        preview_pane::{CopyTextCallback, render_preview_pane},
        search_bar::render_search_bar,
        type_filter_popover::{FilterSelectCallback, render_type_filter_popover},
    },
    views::settings::{SettingsAction, SettingsActionCallback, render_settings_view},
};

fn render_interactive_entry_row(
    row_index: usize,
    entry: &ClipListEntry,
    is_selected: bool,
    media: &ListMediaMaps<'_>,
    palette: &ThemePalette,
    entity: &Entity<MainPopupView>,
) -> impl IntoElement {
    let click_view = entity.downgrade();
    let right_click_view = entity.downgrade();
    render_entry_row(row_index, entry, is_selected, media, palette)
        .on_click(move |event: &ClickEvent, window, cx| {
            let Some(entity) = click_view.upgrade() else {
                return;
            };
            entity.update(cx, |this, cx| {
                window.focus(&this.search_input.focus_handle(cx));
                this.select_row_index(row_index, window, cx);
                if event.click_count() >= 2 {
                    this.paste_selected(PasteMode::Default, window, cx);
                }
            });
        })
        .on_mouse_down(
            MouseButton::Right,
            move |_event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let Some(entity) = right_click_view.upgrade() else {
                    return;
                };
                entity.update(cx, |this, cx| {
                    this.select_row_index(row_index, window, cx);
                    this.open_action_panel(window, cx);
                });
            },
        )
}

impl MainPopupView {
    fn render_left_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.appearance.palette;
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
                let palette = this.appearance.palette;
                let media = ListMediaMaps {
                    image_thumbnails: this.media.image_thumbnails.as_map(),
                    favicons: this.media.favicons.as_map(),
                };

                range
                    .filter_map(|row_index| {
                        let row = rows.get(row_index)?;
                        match row {
                            ListRow::SectionHeader(kind) => {
                                Some(render_section_header(*kind, &palette).into_any_element())
                            }
                            ListRow::Entry(entry) => Some(
                                render_interactive_entry_row(
                                    row_index,
                                    entry,
                                    selected_row == Some(row_index),
                                    &media,
                                    &palette,
                                    &entity,
                                )
                                .into_any_element(),
                            ),
                        }
                    })
                    .collect()
            })
            .track_scroll(self.list_scroll.clone())
            .on_scroll_wheel(cx.listener(|_this, _event, window, cx| {
                let weak = cx.entity().downgrade();
                window.defer(cx, move |_window, cx| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |this, _cx| this.request_missing_list_media());
                    }
                });
            }))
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

    fn render_right_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.appearance.palette;
        let source_icon = self
            .selected_item
            .as_ref()
            .and_then(|item| item.source_app.icon_key.as_deref())
            .and_then(|key| self.media.icon_cache.get(key));
        let link_preview = self
            .selected_item
            .as_ref()
            .and_then(|item| match &item.payload {
                ClipPayload::Link { url } => self.media.link_previews.get(url.as_str()),
                _ => None,
            });
        let entity = cx.entity().downgrade();
        let on_copy_text: CopyTextCallback =
            Rc::new(move |value: String, _window: &mut Window, cx: &mut App| {
                if let Some(view) = entity.upgrade() {
                    view.update(cx, |this, cx| this.copy_preview_text(value, cx));
                }
            });

        div()
            .flex_1()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(render_preview_pane(
                self.selected_item.as_ref(),
                &self.media.image_preview,
                link_preview,
                &self.preview_input,
                &on_copy_text,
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
        let palette = self.appearance.palette;
        let entity = cx.entity().downgrade();

        match self.overlay.active {
            ActiveOverlay::None | ActiveOverlay::Settings => None,
            ActiveOverlay::AppMenu => {
                let on_select: AppMenuCallback = Rc::new(
                    move |action: AppMenuAction, window: &mut Window, cx: &mut App| {
                        if let Some(view) = entity.upgrade() {
                            view.update(cx, |this, cx| {
                                this.execute_app_menu_action(action, window, cx);
                            });
                        }
                    },
                );
                Some(
                    render_app_menu(
                        self.overlay.app_menu,
                        self.is_paused,
                        &palette,
                        &on_select,
                        cx.listener(|this, _event, window, cx| this.close_overlay(window, cx)),
                    )
                    .into_any_element(),
                )
            }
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
                        self.overlay.type_filter,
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
                self.overlay.action_panel.clamp(actions.len());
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
                        self.overlay.action_panel,
                        &self.action_filter_input,
                        &palette,
                        &on_execute,
                        cx.listener(|this, _event, window, cx| this.close_overlay(window, cx)),
                    )
                    .into_any_element(),
                )
            }
            ActiveOverlay::ConfirmDeletePinned(_) | ActiveOverlay::ConfirmDeleteAll => {
                let fallback_kind = match self.overlay.active {
                    ActiveOverlay::ConfirmDeletePinned(id) => ConfirmDialogKind::DeletePinned(id),
                    _ => ConfirmDialogKind::DeleteAll,
                };
                let state = self
                    .overlay
                    .confirm_dialog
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
        let palette = self.appearance.palette;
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
        let palette = self.appearance.palette;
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
                self.overlay.active == ActiveOverlay::TypeFilter,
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
                    .child(self.render_right_pane(cx)),
            )
            .into_any_element()
    }
}

impl Render for MainPopupView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show_settings = should_render_settings_body(
            self.overlay.active,
            self.overlay.confirm_return_to_settings,
        );

        let palette = self.appearance.palette;
        let surface_bg = palette.window_surface(self.appearance.backdrop_active);
        let has_selection = self.list_state.selected_id().is_some();
        let show_actions =
            footer_shows_actions(self.overlay.active, self.overlay.confirm_return_to_settings);
        let body = if show_settings {
            self.render_settings_body(cx)
        } else {
            self.render_main_body(cx)
        };

        let overlay = self.render_active_overlay(cx);
        let update_notice = (!show_settings)
            .then_some(self.settings_state.updates.release_notice.as_ref())
            .flatten();

        let footer_props = FooterBarProps {
            active_target_name: self.active_target_name.as_deref(),
            is_paused: self.is_paused,
            is_app_menu_open: self.overlay.active == ActiveOverlay::AppMenu,
            actions_mode: if show_actions {
                FooterActionsMode::Actions {
                    has_selection,
                    is_open: self.overlay.active == ActiveOverlay::ActionPanel,
                }
            } else {
                FooterActionsMode::CloseHint
            },
            notification: self.notification.current.as_ref(),
            brand_icon: self.media.brand_icon.as_ref(),
        };

        div()
            .id("snapmob-main-popup")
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
            .when_some(update_notice, |el, notice| {
                el.child(render_update_notice(
                    notice,
                    &palette,
                    cx.listener(|this, _, window, cx| {
                        this.handle_settings_action(SettingsAction::OpenReleasePage, window, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.settings_state.updates.release_notice = None;
                        cx.notify();
                    }),
                ))
            })
            .child(div().h(px(1.0)).w_full().bg(palette.border))
            .child(render_footer_bar(
                &footer_props,
                &palette,
                cx.listener(|this, _event, window, cx| {
                    this.toggle_app_menu(window, cx);
                }),
                cx.listener(|this, _event, window, cx| {
                    this.toggle_action_panel(window, cx);
                }),
            ))
            .children(overlay)
    }
}

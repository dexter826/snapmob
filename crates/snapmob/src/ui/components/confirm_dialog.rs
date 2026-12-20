use std::rc::Rc;

use gpui::{
    App, ClickEvent, FontWeight, IntoElement, MouseButton, MouseDownEvent, ParentElement, Styled,
    Window, div, hsla, prelude::*, px,
};
use snapmob_core::{domain::ClipId, ports::DeleteAllScope};

use crate::ui::theme::ThemePalette;

pub type ConfirmActionCallback = Rc<dyn Fn(ConfirmAction, &mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmDialogKind {
    DeletePinned(ClipId),
    DeleteAll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmAction {
    Cancel,
    ConfirmDeletePinned(ClipId),
    ConfirmDeleteAll(DeleteAllScope),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonTone {
    Neutral,
    Accent,
    Danger,
}

#[derive(Clone, Copy, Debug)]
struct DialogButtonSpec {
    label: &'static str,
    action: ConfirmAction,
    tone: ButtonTone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfirmDialogState {
    kind: ConfirmDialogKind,
    focused_button: usize,
}

impl ConfirmDialogState {
    #[must_use]
    pub const fn new(kind: ConfirmDialogKind) -> Self {
        // Focus index 1 is always the safe/primary confirm action:
        // - DeletePinned: `Delete Pinned Entry` (Esc cancels)
        // - DeleteAll: `Delete Unpinned Entries` (safe default per Spec §5.5)
        Self {
            kind,
            focused_button: 1,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> ConfirmDialogKind {
        self.kind
    }

    pub fn move_prev(&mut self) {
        let count = self.button_count();
        if self.focused_button == 0 {
            self.focused_button = count - 1;
        } else {
            self.focused_button -= 1;
        }
    }

    pub fn move_next(&mut self) {
        self.focused_button = (self.focused_button + 1) % self.button_count();
    }

    #[must_use]
    pub fn selected_action(&self) -> ConfirmAction {
        let buttons = dialog_buttons(self.kind);
        buttons
            .get(self.focused_button)
            .map_or(ConfirmAction::Cancel, |spec| spec.action)
    }

    const fn button_count(&self) -> usize {
        match self.kind {
            ConfirmDialogKind::DeletePinned(_) => 2,
            ConfirmDialogKind::DeleteAll => 3,
        }
    }
}

fn dialog_buttons(kind: ConfirmDialogKind) -> Vec<DialogButtonSpec> {
    match kind {
        ConfirmDialogKind::DeletePinned(id) => vec![
            DialogButtonSpec {
                label: "Cancel",
                action: ConfirmAction::Cancel,
                tone: ButtonTone::Neutral,
            },
            DialogButtonSpec {
                label: "Delete Pinned Entry",
                action: ConfirmAction::ConfirmDeletePinned(id),
                tone: ButtonTone::Danger,
            },
        ],
        ConfirmDialogKind::DeleteAll => vec![
            DialogButtonSpec {
                label: "Cancel",
                action: ConfirmAction::Cancel,
                tone: ButtonTone::Neutral,
            },
            DialogButtonSpec {
                label: "Delete Unpinned Entries",
                action: ConfirmAction::ConfirmDeleteAll(DeleteAllScope::UnpinnedOnly),
                tone: ButtonTone::Accent,
            },
            DialogButtonSpec {
                label: "Delete All (Including Pinned)",
                action: ConfirmAction::ConfirmDeleteAll(DeleteAllScope::All),
                tone: ButtonTone::Danger,
            },
        ],
    }
}

pub fn render_confirm_dialog(
    state: ConfirmDialogState,
    palette: &ThemePalette,
    on_action: &ConfirmActionCallback,
    on_dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (title, body) = match state.kind() {
        ConfirmDialogKind::DeletePinned(_) => (
            "Delete Pinned Entry?",
            "This entry is pinned to your clipboard history. Deleting it permanently removes it and cannot be undone.",
        ),
        ConfirmDialogKind::DeleteAll => (
            "Delete Clipboard History?",
            "By default, pinned entries are kept safe. Choose whether to delete only unpinned entries or clear everything including pinned entries.",
        ),
    };

    let buttons = dialog_buttons(state.kind())
        .into_iter()
        .enumerate()
        .map(|(idx, spec)| {
            render_dialog_button(
                idx,
                spec,
                idx == state.focused_button,
                palette,
                Rc::clone(on_action),
            )
        });

    div()
        .id("confirm-dialog-backdrop")
        .absolute()
        .inset_0()
        .bg(hsla(
            0.0,
            0.0,
            0.0,
            if palette.is_dark { 0.54 } else { 0.30 },
        ))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, on_dismiss)
        .child(
            div()
                .id("confirm-dialog-card")
                .w(px(460.0))
                .p(px(20.0))
                .rounded(px(10.0))
                .bg(palette.surface_elevated)
                .border_1()
                .border_color(palette.border)
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .text_xs()
                        .line_height(px(18.0))
                        .text_color(palette.text_secondary)
                        .child(body),
                )
                .child(
                    div()
                        .pt(px(4.0))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .children(buttons),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(palette.text_muted)
                        .child("Tab / ← → to switch • Enter to confirm • Esc to cancel"),
                ),
        )
}

fn render_dialog_button(
    idx: usize,
    spec: DialogButtonSpec,
    is_focused: bool,
    palette: &ThemePalette,
    on_action: ConfirmActionCallback,
) -> impl IntoElement {
    let (bg, text_color, base_border) = match spec.tone {
        ButtonTone::Neutral => (palette.surface_subtle, palette.text_primary, palette.border),
        ButtonTone::Accent => (
            palette.accent.opacity(0.20),
            palette.accent,
            palette.accent.opacity(0.45),
        ),
        ButtonTone::Danger => (
            palette.danger.opacity(0.20),
            palette.danger,
            palette.danger.opacity(0.45),
        ),
    };
    let border_color = if is_focused {
        match spec.tone {
            ButtonTone::Danger => palette.danger,
            ButtonTone::Neutral | ButtonTone::Accent => palette.accent,
        }
    } else {
        base_border
    };
    let action = spec.action;

    div()
        .id(("confirm-dialog-btn", idx))
        .h(px(32.0))
        .px(px(12.0))
        .rounded(px(6.0))
        .bg(bg)
        .border_1()
        .border_color(border_color)
        .cursor_pointer()
        .hover(move |style| style.opacity(0.9))
        .on_click(move |_event: &ClickEvent, window, cx| {
            on_action(action, window, cx);
        })
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .font_weight(if is_focused {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(text_color)
        .child(spec.label)
}

#[cfg(test)]
mod tests {
    use snapmob_core::{domain::ClipId, ports::DeleteAllScope};

    use super::{ConfirmAction, ConfirmDialogKind, ConfirmDialogState};

    #[test]
    fn test_confirm_delete_all_defaults_to_unpinned_only_and_cycles() {
        let mut state = ConfirmDialogState::new(ConfirmDialogKind::DeleteAll);
        assert_eq!(
            state.selected_action(),
            ConfirmAction::ConfirmDeleteAll(DeleteAllScope::UnpinnedOnly)
        );

        state.move_next();
        assert_eq!(
            state.selected_action(),
            ConfirmAction::ConfirmDeleteAll(DeleteAllScope::All)
        );

        state.move_next();
        assert_eq!(state.selected_action(), ConfirmAction::Cancel);

        state.move_prev();
        assert_eq!(
            state.selected_action(),
            ConfirmAction::ConfirmDeleteAll(DeleteAllScope::All)
        );
    }

    #[test]
    fn test_confirm_delete_pinned_defaults_to_delete_pinned_and_switches_to_cancel() {
        let id = ClipId::new(7).expect("positive id");
        let mut state = ConfirmDialogState::new(ConfirmDialogKind::DeletePinned(id));
        assert_eq!(
            state.selected_action(),
            ConfirmAction::ConfirmDeletePinned(id)
        );

        state.move_prev();
        assert_eq!(state.selected_action(), ConfirmAction::Cancel);
    }
}

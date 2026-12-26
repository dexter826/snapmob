use std::rc::Rc;

use gpui::{
    App, Div, ElementId, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Stateful, Styled, Window, div,
};

/// Renders a full-bleed overlay backdrop that intercepts both left and right clicks to
/// dismiss the active overlay, preventing pointer events from bleeding through to rows below.
pub fn render_overlay_backdrop(
    id: impl Into<ElementId>,
    on_dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    content: impl IntoElement,
) -> Stateful<Div> {
    let dismiss_left = Rc::new(on_dismiss);
    let dismiss_right = Rc::clone(&dismiss_left);

    div()
        .id(id)
        .absolute()
        .inset_0()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            dismiss_left(event, window, cx);
        })
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            cx.stop_propagation();
            dismiss_right(event, window, cx);
        })
        .child(content)
}

/// Attaches left- and right-click `stop_propagation` guards to an overlay card/popover so
/// clicks inside the overlay never bubble to its dismiss backdrop or underlying rows.
pub fn guard_overlay_card(card: Stateful<Div>) -> Stateful<Div> {
    card.on_mouse_down(MouseButton::Left, |_event, _window, cx| {
        cx.stop_propagation();
    })
    .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
        cx.stop_propagation();
    })
}

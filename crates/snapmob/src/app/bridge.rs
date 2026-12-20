use crossbeam_channel::Receiver;
use gpui::{App, AsyncApp};
use snapmob_core::ports::HotkeyEvent;
use snapmob_platform::WindowTarget;

use super::{DesktopState, window};
use crate::coordinator::UiEvent;

fn spawn_channel_bridge<T, F>(channel: Receiver<T>, cx: &mut AsyncApp, mut on_message: F)
where
    T: Send + 'static,
    F: FnMut(T, &mut App) + 'static,
{
    cx.spawn(async move |cx| {
        loop {
            let rx = channel.clone();
            let Ok(message) = smol::unblock(move || rx.recv()).await else {
                break;
            };
            if cx.update(|cx| on_message(message, cx)).is_err() {
                break;
            }
        }
    })
    .detach();
}

pub(super) fn spawn_event_bridges(
    coordinator_events: Receiver<UiEvent>,
    hotkey_events: Option<Receiver<HotkeyEvent<WindowTarget>>>,
    wake_events: Receiver<()>,
    theme_changes: Receiver<bool>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx| {
        loop {
            let rx = coordinator_events.clone();
            let Ok(first) = smol::unblock(move || rx.recv()).await else {
                break;
            };
            let mut batch = vec![first];
            while let Ok(next) = coordinator_events.try_recv() {
                batch.push(next);
            }
            if cx
                .update(|cx| handle_coordinator_events(batch, cx))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();

    if let Some(hotkey_rx) = hotkey_events {
        spawn_channel_bridge(hotkey_rx, cx, |event, cx| {
            window::toggle_popup_with_target(event.target, cx);
        });
    }

    spawn_channel_bridge(wake_events, cx, |(), cx| {
        window::show_popup_with_target(None, cx);
    });

    spawn_channel_bridge(theme_changes, cx, |is_dark, cx| {
        window::apply_system_theme_change(is_dark, cx);
    });
}

/// Coalesces consecutive `UiEvent::StateUpdated` snapshots in a drained batch so only the latest
/// snapshot in each consecutive run is applied, while preserving order of all other events.
pub(crate) fn coalesce_ui_events(events: Vec<UiEvent>) -> Vec<UiEvent> {
    let mut coalesced = Vec::with_capacity(events.len());
    for event in events {
        if matches!(event, UiEvent::StateUpdated(_))
            && matches!(coalesced.last(), Some(UiEvent::StateUpdated(_)))
        {
            if let Some(last) = coalesced.last_mut() {
                *last = event;
            }
        } else {
            coalesced.push(event);
        }
    }
    coalesced
}

fn handle_coordinator_events(events: Vec<UiEvent>, cx: &mut App) {
    let events = coalesce_ui_events(events);
    let (popup_window, popup_view, current_appearance) = {
        let state = cx.global::<DesktopState>();
        (
            state.popup_window,
            state.popup_view.clone(),
            state.appearance,
        )
    };
    let mut pause_update = None;
    let mut latest_appearance = None;
    let mut resurface_popup = false;

    if let Err(err) = popup_window.update(cx, |_, window, cx| {
        for event in events {
            match &event {
                UiEvent::PauseChanged { is_paused } => {
                    pause_update = Some(*is_paused);
                }
                UiEvent::ConfigUpdated { config, .. } => {
                    latest_appearance = Some(config.appearance);
                }
                UiEvent::PasteCompleted {
                    surface_popup: true,
                    ..
                } => {
                    resurface_popup = true;
                }
                _ => {}
            }
            popup_view.update(cx, |view, cx| view.handle_ui_event(event, window, cx));
        }
    }) {
        tracing::warn!("failed to dispatch coordinator events to popup window: {err}");
    }

    if let Some(is_paused) = pause_update {
        let tray = cx.global::<DesktopState>().tray.clone();
        tray.set_paused(is_paused, cx);
    }

    if let Some(appearance) = latest_appearance
        && appearance != current_appearance
    {
        window::apply_appearance_change(appearance, cx);
    }

    if resurface_popup {
        window::show_popup_with_target(None, cx);
    }
}

#[cfg(test)]
mod tests {
    use snapmob_core::config::Config;

    use super::coalesce_ui_events;
    use crate::coordinator::{AppStateSnapshot, UiEvent, UiNotification};

    fn snapshot_event(total_items: usize) -> UiEvent {
        UiEvent::StateUpdated(AppStateSnapshot {
            rows: Vec::new(),
            total_items,
            is_paused: false,
            appearance: Config::default().appearance,
            is_unfiltered: true,
            link_media_epoch: 0,
        })
    }

    #[test]
    fn test_coalesce_ui_events_collapses_consecutive_snapshots_preserving_order() {
        let batch = vec![
            snapshot_event(1),
            snapshot_event(2),
            snapshot_event(3),
            UiEvent::PauseChanged { is_paused: true },
            snapshot_event(4),
            snapshot_event(5),
            UiEvent::Notification(UiNotification::info("Saved")),
            snapshot_event(6),
        ];

        let coalesced = coalesce_ui_events(batch);
        assert_eq!(coalesced.len(), 5);
        assert!(matches!(
            coalesced[0],
            UiEvent::StateUpdated(AppStateSnapshot { total_items: 3, .. })
        ));
        assert!(matches!(
            coalesced[1],
            UiEvent::PauseChanged { is_paused: true }
        ));
        assert!(matches!(
            coalesced[2],
            UiEvent::StateUpdated(AppStateSnapshot { total_items: 5, .. })
        ));
        assert!(matches!(coalesced[3], UiEvent::Notification(_)));
        assert!(matches!(
            coalesced[4],
            UiEvent::StateUpdated(AppStateSnapshot { total_items: 6, .. })
        ));
    }

    #[test]
    fn test_coalesce_ui_events_handles_empty_batch() {
        assert!(coalesce_ui_events(Vec::new()).is_empty());
    }
}

use std::thread::{self, JoinHandle};

use anyhow::{Context as _, Result};
use crossbeam_channel::{Receiver, Sender, bounded, never, select_biased};
use gpui::{App, Task};
use snapmob_core::{config::AppearanceConfig, ports::HotkeyEvent};
use snapmob_platform::WindowTarget;

use super::{DesktopState, window};
use crate::coordinator::UiEvent;

/// Maximum number of coordinator events drained per bridge tick so sustained bursts from
/// `snapmob-worker` and `snapmob-link-preview` cannot starve GPUI rendering or user input.
pub(crate) const MAX_COORDINATOR_BATCH: usize = 64;
const BRIDGE_OUTBOUND_CAPACITY: usize = 64;

pub(super) struct EventBridgeChannels {
    pub(super) coordinator_events: Receiver<UiEvent>,
    pub(super) hotkey_events: Option<Receiver<HotkeyEvent<WindowTarget>>>,
    pub(super) wake_events: Receiver<()>,
    pub(super) quit_events: Receiver<()>,
    pub(super) theme_changes: Receiver<bool>,
}

#[derive(Debug)]
pub(crate) enum BridgeMessage {
    Quit,
    Hotkey(HotkeyEvent<WindowTarget>),
    Wake,
    ThemeChanged(bool),
    CoordinatorBatch(Vec<UiEvent>),
}

/// Owns the single `"snapmob-ui-bridge"` multiplexer thread and its GPUI foreground consumer task.
/// Calling [`BridgeHandle::shutdown`] (or dropping the handle) stops both cleanly without leaking
/// threads or deadlocking on a full outbound channel.
pub(super) struct BridgeHandle {
    dispatch_task: Option<Task<()>>,
    stop_tx: Option<Sender<()>>,
    outbound_close: smol::channel::WeakSender<BridgeMessage>,
    thread: Option<JoinHandle<()>>,
}

impl BridgeHandle {
    pub(super) fn shutdown(&mut self) {
        // Cancel the GPUI foreground consumer first so zero further messages dispatch on the UI.
        drop(self.dispatch_task.take());
        // Wake `select_biased!` on the bridge thread with highest priority.
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.try_send(());
        }
        // Close the outbound async channel so any blocked `send_blocking` unblocks immediately.
        if let Some(tx) = self.outbound_close.upgrade() {
            tx.close();
        }
        if let Some(thread) = self.thread.take()
            && let Err(panic_payload) = thread.join()
        {
            tracing::error!("snapmob-ui-bridge thread panicked during shutdown: {panic_payload:?}");
        }
    }
}

impl Drop for BridgeHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Spawns the single lightweight `"snapmob-ui-bridge"` multiplexer thread and returns its RAII
/// handle alongside the single outbound async channel receiver.
pub(super) fn start_bridge_worker(
    channels: EventBridgeChannels,
) -> Result<(BridgeHandle, smol::channel::Receiver<BridgeMessage>)> {
    let (stop_tx, stop_rx) = bounded(1);
    let (out_tx, out_rx) = smol::channel::bounded(BRIDGE_OUTBOUND_CAPACITY);
    let outbound_close = out_tx.downgrade();

    let thread = thread::Builder::new()
        .name("snapmob-ui-bridge".into())
        .spawn(move || {
            run_bridge_thread(channels, &stop_rx, &out_tx);
        })
        .context("could not spawn snapmob-ui-bridge thread")?;

    let handle = BridgeHandle {
        dispatch_task: None,
        stop_tx: Some(stop_tx),
        outbound_close,
        thread: Some(thread),
    };
    Ok((handle, out_rx))
}

/// Starts the single-thread multiplexed event bridge and binds its single GPUI foreground consumer.
pub(super) fn spawn_event_bridge(
    channels: EventBridgeChannels,
    cx: &mut App,
) -> Result<BridgeHandle> {
    let (mut handle, out_rx) = start_bridge_worker(channels)?;
    let dispatch_task = cx.spawn(async move |cx| {
        while let Ok(message) = out_rx.recv().await {
            let is_batch = matches!(message, BridgeMessage::CoordinatorBatch(_));
            if cx
                .update(|cx| dispatch_bridge_message(message, cx))
                .is_err()
            {
                break;
            }
            if is_batch && !out_rx.is_empty() {
                // Yield back to the Windows message loop between capped coordinator batches so
                // sustained worker bursts never starve rendering or user input.
                smol::future::yield_now().await;
            }
        }
    });
    handle.dispatch_task = Some(dispatch_task);
    Ok(handle)
}

fn dispatch_bridge_message(message: BridgeMessage, cx: &mut App) {
    match message {
        BridgeMessage::Quit => cx.quit(),
        BridgeMessage::Hotkey(event) => window::toggle_popup_with_target(event.target, cx),
        BridgeMessage::Wake => window::show_popup_with_target(None, cx),
        BridgeMessage::ThemeChanged(is_dark) => window::apply_system_theme_change(is_dark, cx),
        BridgeMessage::CoordinatorBatch(batch) => handle_coordinator_events(batch, cx),
    }
}

fn run_bridge_thread(
    channels: EventBridgeChannels,
    stop_rx: &Receiver<()>,
    out_tx: &smol::channel::Sender<BridgeMessage>,
) {
    let mut quit_rx = Some(channels.quit_events);
    let mut hotkey_rx = channels.hotkey_events;
    let mut wake_rx = Some(channels.wake_events);
    let mut theme_rx = Some(channels.theme_changes);
    let mut coordinator_rx = Some(channels.coordinator_events);

    let never_quit = never::<()>();
    let never_hotkey = never::<HotkeyEvent<WindowTarget>>();
    let never_wake = never::<()>();
    let never_theme = never::<bool>();
    let never_coordinator = never::<UiEvent>();

    while quit_rx.is_some()
        || hotkey_rx.is_some()
        || wake_rx.is_some()
        || theme_rx.is_some()
        || coordinator_rx.is_some()
    {
        let quit = quit_rx.as_ref().unwrap_or(&never_quit);
        let hotkey = hotkey_rx.as_ref().unwrap_or(&never_hotkey);
        let wake = wake_rx.as_ref().unwrap_or(&never_wake);
        let theme = theme_rx.as_ref().unwrap_or(&never_theme);
        let coordinator = coordinator_rx.as_ref().unwrap_or(&never_coordinator);

        let message = select_biased! {
            recv(stop_rx) -> _ => break,
            recv(quit) -> res => if let Ok(()) = res {
                BridgeMessage::Quit
            } else {
                quit_rx = None;
                continue;
            },
            recv(hotkey) -> res => if let Ok(event) = res {
                BridgeMessage::Hotkey(event)
            } else {
                hotkey_rx = None;
                continue;
            },
            recv(wake) -> res => if let Ok(()) = res {
                BridgeMessage::Wake
            } else {
                wake_rx = None;
                continue;
            },
            recv(theme) -> res => if let Ok(is_dark) = res {
                BridgeMessage::ThemeChanged(is_dark)
            } else {
                theme_rx = None;
                continue;
            },
            recv(coordinator) -> res => if let Ok(first) = res {
                let batch = drain_coordinator_batch(first, coordinator, MAX_COORDINATOR_BATCH);
                BridgeMessage::CoordinatorBatch(batch)
            } else {
                coordinator_rx = None;
                continue;
            },
        };

        if out_tx.send_blocking(message).is_err() {
            break;
        }
    }

    out_tx.close();
}

/// Drains `first` plus up to `max_batch - 1` immediately available coordinator events from `rx`.
pub(crate) fn drain_coordinator_batch(
    first: UiEvent,
    rx: &Receiver<UiEvent>,
    max_batch: usize,
) -> Vec<UiEvent> {
    let cap = max_batch.max(1);
    let mut batch = Vec::with_capacity(cap.min(16));
    batch.push(first);
    while batch.len() < cap {
        match rx.try_recv() {
            Ok(next) => batch.push(next),
            Err(_) => break,
        }
    }
    batch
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

/// Shell-level side effects derived from a coordinator event batch independently of popup window
/// dispatch so tray pause state, DWM appearance updates, and paste notices are never dropped if
/// `popup_window.update` returns an error.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CoordinatorSideEffects {
    pub(crate) pause_update: Option<bool>,
    pub(crate) latest_appearance: Option<AppearanceConfig>,
    pub(crate) resurface_popup: bool,
}

pub(crate) fn extract_coordinator_side_effects(events: &[UiEvent]) -> CoordinatorSideEffects {
    let mut effects = CoordinatorSideEffects::default();
    for event in events {
        match event {
            UiEvent::PauseChanged { is_paused } => {
                effects.pause_update = Some(*is_paused);
            }
            UiEvent::ConfigUpdated { config, .. } => {
                effects.latest_appearance = Some(config.appearance);
            }
            UiEvent::PasteCompleted {
                surface_popup: true,
                ..
            } => {
                effects.resurface_popup = true;
            }
            _ => {}
        }
    }
    effects
}

fn handle_coordinator_events(events: Vec<UiEvent>, cx: &mut App) {
    let events = coalesce_ui_events(events);
    let side_effects = extract_coordinator_side_effects(&events);

    let Some((popup_window, popup_view, current_appearance)) =
        cx.try_global::<DesktopState>().map(|state| {
            (
                state.popup_window,
                state.popup_view.clone(),
                state.appearance,
            )
        })
    else {
        return;
    };

    if let Err(err) = popup_window.update(cx, |_, window, cx| {
        for event in events {
            popup_view.update(cx, |view, cx| view.handle_ui_event(event, window, cx));
        }
    }) {
        tracing::warn!("failed to dispatch coordinator events to popup window: {err}");
    }

    if let Some(is_paused) = side_effects.pause_update
        && let Some(tray) = cx
            .try_global::<DesktopState>()
            .map(|state| state.tray.clone())
    {
        tray.set_paused(is_paused, cx);
    }

    if let Some(appearance) = side_effects.latest_appearance
        && appearance != current_appearance
    {
        window::apply_appearance_change(appearance, cx);
    }

    if side_effects.resurface_popup {
        window::show_popup_with_target(None, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crossbeam_channel::{bounded, unbounded};
    use snapmob_core::{
        config::{AppearanceConfig, BackdropMode, Config, ThemeMode},
        ports::HotkeyEvent,
    };

    use super::{
        BRIDGE_OUTBOUND_CAPACITY, BridgeMessage, CoordinatorSideEffects, EventBridgeChannels,
        MAX_COORDINATOR_BATCH, coalesce_ui_events, drain_coordinator_batch,
        extract_coordinator_side_effects, start_bridge_worker,
    };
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

    fn recv_with_timeout(
        rx: &smol::channel::Receiver<BridgeMessage>,
        timeout: Duration,
    ) -> BridgeMessage {
        smol::block_on(async {
            smol::future::or(async { rx.recv().await.ok() }, async {
                smol::Timer::after(timeout).await;
                None
            })
            .await
        })
        .expect("expected bridge message before timeout")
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

    #[test]
    fn test_multiplexed_bridge_forwards_all_channels_and_shuts_down_cleanly() {
        let (coord_tx, coord_rx) = bounded(16);
        let (hotkey_tx, hotkey_rx) = bounded(16);
        let (wake_tx, wake_rx) = bounded(16);
        let (quit_tx, quit_rx) = bounded(16);
        let (theme_tx, theme_rx) = bounded(16);

        let (mut handle, out_rx) = start_bridge_worker(EventBridgeChannels {
            coordinator_events: coord_rx,
            hotkey_events: Some(hotkey_rx),
            wake_events: wake_rx,
            quit_events: quit_rx,
            theme_changes: theme_rx,
        })
        .expect("bridge worker starts");

        let timeout = Duration::from_secs(2);

        coord_tx
            .send(UiEvent::PauseChanged { is_paused: true })
            .expect("send coordinator event");
        assert!(matches!(
            recv_with_timeout(&out_rx, timeout),
            BridgeMessage::CoordinatorBatch(batch)
                if batch.len() == 1
                    && matches!(batch[0], UiEvent::PauseChanged { is_paused: true })
        ));

        hotkey_tx
            .send(HotkeyEvent { target: None })
            .expect("send hotkey event");
        assert!(matches!(
            recv_with_timeout(&out_rx, timeout),
            BridgeMessage::Hotkey(HotkeyEvent { target: None })
        ));

        wake_tx.send(()).expect("send wake event");
        assert!(matches!(
            recv_with_timeout(&out_rx, timeout),
            BridgeMessage::Wake
        ));

        theme_tx.send(false).expect("send theme change");
        assert!(matches!(
            recv_with_timeout(&out_rx, timeout),
            BridgeMessage::ThemeChanged(false)
        ));

        // Disconnecting one source channel must not stall or break remaining channels.
        drop(theme_tx);

        quit_tx.send(()).expect("send quit event");
        assert!(matches!(
            recv_with_timeout(&out_rx, timeout),
            BridgeMessage::Quit
        ));

        let start = Instant::now();
        handle.shutdown();
        // Idempotent second shutdown must also succeed immediately.
        handle.shutdown();
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "bridge shutdown must complete promptly"
        );
        assert!(
            out_rx.recv_blocking().is_err(),
            "outbound channel must close on bridge shutdown"
        );
    }

    #[test]
    fn test_multiplexed_bridge_shutdown_unblocks_when_outbound_channel_is_full() {
        let (coord_tx, coord_rx) = unbounded();
        let (_wake_tx, wake_rx) = bounded(4);
        let (_quit_tx, quit_rx) = bounded(4);
        let (_theme_tx, theme_rx) = bounded(4);

        // Pre-load enough events to fill `BRIDGE_OUTBOUND_CAPACITY` batches and force the bridge
        // thread to block in `out_tx.send_blocking(...)`.
        let total_events = MAX_COORDINATOR_BATCH * (BRIDGE_OUTBOUND_CAPACITY + 4);
        for index in 0..total_events {
            coord_tx
                .send(UiEvent::Notification(UiNotification::info(format!(
                    "burst-{index}"
                ))))
                .expect("queue burst event");
        }

        let (mut handle, out_rx_held_open) = start_bridge_worker(EventBridgeChannels {
            coordinator_events: coord_rx,
            hotkey_events: None,
            wake_events: wake_rx,
            quit_events: quit_rx,
            theme_changes: theme_rx,
        })
        .expect("bridge worker starts");

        // Wait briefly until the outbound queue reaches full capacity.
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while out_rx_held_open.len() < BRIDGE_OUTBOUND_CAPACITY && Instant::now() < wait_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }

        let start = Instant::now();
        handle.shutdown();
        drop(out_rx_held_open);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "shutdown must unblock bridge thread even when outbound channel is full"
        );
    }

    #[test]
    fn test_coordinator_batch_draining_caps_at_max_batch_without_loss() {
        // Direct unit check on `drain_coordinator_batch`.
        let (tx, rx) = unbounded();
        let total = MAX_COORDINATOR_BATCH * 2 + 15;
        for index in 1..=total {
            tx.send(snapshot_event(index)).expect("enqueue event");
        }

        let mut direct_sizes = Vec::new();
        let mut direct_totals = Vec::new();
        while let Ok(first) = rx.try_recv() {
            let batch = drain_coordinator_batch(first, &rx, MAX_COORDINATOR_BATCH);
            direct_sizes.push(batch.len());
            for event in batch {
                let UiEvent::StateUpdated(snapshot) = event else {
                    panic!("expected StateUpdated");
                };
                direct_totals.push(snapshot.total_items);
            }
        }
        assert_eq!(
            direct_sizes,
            vec![MAX_COORDINATOR_BATCH, MAX_COORDINATOR_BATCH, 15]
        );
        assert_eq!(direct_totals, (1..=total).collect::<Vec<_>>());

        // End-to-end check through the multiplexed bridge thread.
        let (coord_tx, coord_rx) = unbounded();
        let (_wake_tx, wake_rx) = bounded(4);
        let (_quit_tx, quit_rx) = bounded(4);
        let (_theme_tx, theme_rx) = bounded(4);

        for index in 1..=total {
            coord_tx
                .send(UiEvent::Notification(UiNotification::info(format!(
                    "{index}"
                ))))
                .expect("enqueue burst notification");
        }

        let (mut handle, out_rx) = start_bridge_worker(EventBridgeChannels {
            coordinator_events: coord_rx,
            hotkey_events: None,
            wake_events: wake_rx,
            quit_events: quit_rx,
            theme_changes: theme_rx,
        })
        .expect("bridge worker starts");

        let mut delivered = Vec::with_capacity(total);
        let mut batch_sizes = Vec::new();
        while delivered.len() < total {
            let BridgeMessage::CoordinatorBatch(batch) =
                recv_with_timeout(&out_rx, Duration::from_secs(2))
            else {
                panic!("expected CoordinatorBatch");
            };
            assert!(
                batch.len() <= MAX_COORDINATOR_BATCH,
                "batch size {} exceeded cap {}",
                batch.len(),
                MAX_COORDINATOR_BATCH
            );
            batch_sizes.push(batch.len());
            for event in batch {
                let UiEvent::Notification(notice) = event else {
                    panic!("expected Notification");
                };
                delivered.push(notice.message);
            }
        }

        assert_eq!(
            batch_sizes,
            vec![MAX_COORDINATOR_BATCH, MAX_COORDINATOR_BATCH, 15]
        );
        let expected: Vec<String> = (1..=total).map(|index| index.to_string()).collect();
        assert_eq!(delivered, expected);

        handle.shutdown();
    }

    #[test]
    fn test_extract_coordinator_side_effects_independent_of_window_update() {
        assert_eq!(
            extract_coordinator_side_effects(&[]),
            CoordinatorSideEffects::default()
        );

        let first_appearance = AppearanceConfig {
            theme: ThemeMode::Dark,
            backdrop: BackdropMode::Mica,
        };
        let latest_appearance = AppearanceConfig {
            theme: ThemeMode::Light,
            backdrop: BackdropMode::Acrylic,
        };

        let mut first_config = Config::default();
        first_config.appearance = first_appearance;
        let mut latest_config = Config::default();
        latest_config.appearance = latest_appearance;

        let batch = vec![
            UiEvent::PauseChanged { is_paused: true },
            UiEvent::ConfigUpdated {
                config: first_config,
                active_hotkey_backend: None,
            },
            UiEvent::PasteCompleted {
                notification: None,
                surface_popup: false,
            },
            UiEvent::PauseChanged { is_paused: false },
            UiEvent::ConfigUpdated {
                config: latest_config,
                active_hotkey_backend: None,
            },
            UiEvent::PasteCompleted {
                notification: Some(UiNotification::warning("Fallback")),
                surface_popup: true,
            },
            UiEvent::Notification(UiNotification::info("Saved")),
        ];

        let effects = extract_coordinator_side_effects(&batch);
        assert_eq!(
            effects,
            CoordinatorSideEffects {
                pause_update: Some(false),
                latest_appearance: Some(latest_appearance),
                resurface_popup: true,
            }
        );

        let no_surface_batch = vec![UiEvent::PasteCompleted {
            notification: None,
            surface_popup: false,
        }];
        assert_eq!(
            extract_coordinator_side_effects(&no_surface_batch),
            CoordinatorSideEffects::default()
        );
    }
}

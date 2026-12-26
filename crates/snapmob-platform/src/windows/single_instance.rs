// Single-instance named mutex and hidden HWND_MESSAGE wake listener require Win32 FFI.
#![allow(unsafe_code)]

use std::{
    panic::catch_unwind,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, bounded};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::WindowsAndMessaging::{
            DefWindowProcW, FindWindowExW, GWLP_USERDATA, GetWindowLongPtrW, HWND_MESSAGE,
            PostMessageW, WM_APP,
        },
    },
    core::HSTRING,
};

use super::{
    PlatformError,
    raii::{OwnedEvent, OwnedMutex, OwnedUserDataWindow, run_message_loop},
};

pub const DEFAULT_MUTEX_NAME: &str = r"Local\MOB.SnapMOB.SingleInstance";

const WM_WAKE: u32 = WM_APP + 1;
const WAKE_TOKEN: usize = 0x5241_594D;
const WM_QUIT_APP: u32 = WM_APP + 2;
const QUIT_TOKEN: usize = 0x5155_4954;
const WAKE_FIND_ATTEMPTS: usize = 20;
const WAKE_FIND_DELAY: Duration = Duration::from_millis(10);
const QUIT_POLL_INTERVAL: Duration = Duration::from_millis(25);

struct WakeWindowState {
    wake_tx: Sender<()>,
    quit_tx: Sender<()>,
}

/// Guards single-instance ownership and delivers wake and graceful quit signals from secondary
/// launches.
pub struct SingleInstanceGuard {
    stop: Arc<OwnedEvent>,
    worker: Option<JoinHandle<()>>,
    wake_rx: Receiver<()>,
    quit_rx: Receiver<()>,
    _mutex: OwnedMutex,
}

impl SingleInstanceGuard {
    /// Acquires the default `SnapMOB` single-instance mutex or wakes the existing instance.
    /// Returns `Ok(None)` when another instance is already running.
    ///
    /// # Errors
    /// Returns a platform error if the mutex or wake listener cannot be created.
    pub fn acquire_or_notify() -> Result<Option<Self>, PlatformError> {
        Self::acquire_or_notify_named(DEFAULT_MUTEX_NAME)
    }

    /// Acquires a named single-instance mutex or wakes its existing owner.
    /// Returns `Ok(None)` when another instance already owns `mutex_name`.
    ///
    /// # Errors
    /// Returns a platform error if `mutex_name` is invalid or Win32 setup fails.
    pub fn acquire_or_notify_named(mutex_name: &str) -> Result<Option<Self>, PlatformError> {
        validate_mutex_name(mutex_name)?;

        let wide_mutex = HSTRING::from(mutex_name);
        let (class_name, window_title) = wake_window_names(mutex_name);

        let Some(mutex) = OwnedMutex::try_create(&wide_mutex)? else {
            let _ = post_to_existing_instance(&class_name, &window_title, WM_WAKE, WAKE_TOKEN);
            return Ok(None);
        };

        let stop = Arc::new(OwnedEvent::create_manual_reset()?);
        let worker_stop = Arc::clone(&stop);
        let (wake_tx, wake_rx) = bounded(16);
        let (quit_tx, quit_rx) = bounded(4);
        let (ready_tx, ready_rx) = bounded(1);

        let worker = thread::Builder::new()
            .name("snapmob-single-instance".into())
            .spawn(move || {
                run_wake_thread(
                    &class_name,
                    &window_title,
                    wake_tx,
                    quit_tx,
                    &worker_stop,
                    &ready_tx,
                );
            })
            .map_err(PlatformError::SingleInstanceThread)?;

        let guard = Self {
            stop,
            worker: Some(worker),
            wake_rx,
            quit_rx,
            _mutex: mutex,
        };

        ready_rx
            .recv()
            .map_err(|_| PlatformError::SingleInstanceStopped)??;

        Ok(Some(guard))
    }

    /// Signals an already-running `SnapMOB` instance to shut down gracefully without acquiring the
    /// single-instance mutex. Returns `true` if a running instance was found and signaled.
    #[must_use]
    pub fn signal_existing_quit() -> bool {
        Self::signal_existing_quit_named(DEFAULT_MUTEX_NAME).unwrap_or(false)
    }

    /// Signals an already-running instance owning `mutex_name` to shut down gracefully without
    /// acquiring the mutex. Returns `Ok(true)` if an existing instance was found and signaled, or
    /// `Ok(false)` if none is running.
    ///
    /// # Errors
    /// Returns a platform error if `mutex_name` is invalid or querying the mutex fails.
    pub fn signal_existing_quit_named(mutex_name: &str) -> Result<bool, PlatformError> {
        validate_mutex_name(mutex_name)?;
        let wide_mutex = HSTRING::from(mutex_name);
        if !OwnedMutex::exists(&wide_mutex)? {
            return Ok(false);
        }
        let (class_name, window_title) = wake_window_names(mutex_name);
        Ok(post_to_existing_instance(
            &class_name,
            &window_title,
            WM_QUIT_APP,
            QUIT_TOKEN,
        ))
    }

    /// Signals an already-running `SnapMOB` instance to shut down gracefully and polls the named
    /// mutex until it exits or `timeout` elapses.
    ///
    /// Returns `Ok(true)` when no running instance remains (either none was running or it exited
    /// within `timeout`), or `Ok(false)` if an instance is still running after `timeout`.
    ///
    /// # Errors
    /// Returns a platform error if querying the mutex fails.
    pub fn signal_existing_quit_and_wait(timeout: Duration) -> Result<bool, PlatformError> {
        Self::signal_existing_quit_and_wait_named(DEFAULT_MUTEX_NAME, timeout)
    }

    /// Signals an already-running instance owning `mutex_name` to shut down gracefully and polls
    /// until the mutex is released or `timeout` elapses.
    ///
    /// Returns `Ok(true)` when no running instance remains (either none was running or it exited
    /// within `timeout`), or `Ok(false)` if the mutex is still held after `timeout`.
    ///
    /// # Errors
    /// Returns a platform error if `mutex_name` is invalid or querying the mutex fails.
    pub fn signal_existing_quit_and_wait_named(
        mutex_name: &str,
        timeout: Duration,
    ) -> Result<bool, PlatformError> {
        validate_mutex_name(mutex_name)?;
        let wide_mutex = HSTRING::from(mutex_name);
        if !OwnedMutex::exists(&wide_mutex)? {
            return Ok(true);
        }
        let (class_name, window_title) = wake_window_names(mutex_name);
        let _ = post_to_existing_instance(&class_name, &window_title, WM_QUIT_APP, QUIT_TOKEN);

        let deadline = Instant::now() + timeout;
        loop {
            if !OwnedMutex::exists(&wide_mutex)? {
                return Ok(true);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            let remaining = deadline.saturating_duration_since(now);
            thread::sleep(remaining.min(QUIT_POLL_INTERVAL));
        }
    }

    #[must_use]
    pub fn wake_events(&self) -> &Receiver<()> {
        &self.wake_rx
    }

    #[must_use]
    pub fn quit_events(&self) -> &Receiver<()> {
        &self.quit_rx
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            if self.stop.signal().is_ok() {
                let _ = worker.join();
            }
        }
    }
}

fn validate_mutex_name(mutex_name: &str) -> Result<(), PlatformError> {
    if mutex_name.is_empty() || mutex_name.contains('\0') {
        return Err(PlatformError::InvalidArgument(
            "single-instance mutex name must be non-empty without NUL bytes",
        ));
    }
    Ok(())
}

fn wake_window_names(mutex_name: &str) -> (HSTRING, HSTRING) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in mutex_name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    (
        HSTRING::from(format!("SnapMOBWakeWindow.{hash:016x}")),
        HSTRING::from(format!("SnapMOB.WakeWindow.{hash:016x}")),
    )
}

fn post_to_existing_instance(
    class_name: &HSTRING,
    window_title: &HSTRING,
    msg: u32,
    token: usize,
) -> bool {
    for attempt in 0..WAKE_FIND_ATTEMPTS {
        // SAFETY: Passing HWND_MESSAGE searches message-only windows; strings are valid UTF-16.
        if let Ok(hwnd) =
            unsafe { FindWindowExW(Some(HWND_MESSAGE), None, class_name, window_title) }
        {
            if !hwnd.0.is_null() {
                // SAFETY: PostMessageW posts asynchronously to the target window without blocking.
                if unsafe { PostMessageW(Some(hwnd), msg, WPARAM(token), LPARAM(0)) }.is_ok() {
                    return true;
                }
            }
        }
        if attempt + 1 < WAKE_FIND_ATTEMPTS {
            thread::sleep(WAKE_FIND_DELAY);
        }
    }
    false
}

fn run_wake_thread(
    class_name: &HSTRING,
    window_title: &HSTRING,
    wake_tx: Sender<()>,
    quit_tx: Sender<()>,
    stop: &OwnedEvent,
    ready_tx: &Sender<Result<(), PlatformError>>,
) {
    let state = Box::new(WakeWindowState { wake_tx, quit_tx });
    let _window = match create_wake_window(class_name, window_title, &state) {
        Ok(window) => {
            if ready_tx.send(Ok(())).is_err() {
                return;
            }
            window
        }
        Err(error) => {
            let _ = ready_tx.send(Err(error));
            return;
        }
    };

    run_message_loop(stop);
}

fn create_wake_window<'a>(
    class_name: &HSTRING,
    window_title: &HSTRING,
    state: &'a WakeWindowState,
) -> Result<OwnedUserDataWindow<'a, WakeWindowState>, PlatformError> {
    // SAFETY: `wake_wnd_proc` catches all panics, safely forwards messages when `GWLP_USERDATA`
    // is zero, and only reads `GWLP_USERDATA` as `*const WakeWindowState` while
    // `OwnedUserDataWindow<'a, WakeWindowState>` is alive.
    let window = unsafe {
        OwnedUserDataWindow::create_message_window(
            class_name.clone(),
            window_title,
            Some(wake_wnd_proc),
            state,
        )
    }?;
    Ok(window)
}

unsafe extern "system" fn wake_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = catch_unwind(|| {
        let is_wake = msg == WM_WAKE && wparam.0 == WAKE_TOKEN;
        let is_quit = msg == WM_QUIT_APP && wparam.0 == QUIT_TOKEN;
        if !is_wake && !is_quit {
            return false;
        }
        // SAFETY: `hwnd` is a live window owned by this thread.
        let raw_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WakeWindowState;
        // SAFETY: GWLP_USERDATA is either null or points to the heap-allocated `WakeWindowState`
        // (`Box<WakeWindowState>`) owned by `run_wake_thread` on this thread;
        // `OwnedUserDataWindow<'a, WakeWindowState>` enforces that `WindowUserDataGuard` clears
        // GWLP_USERDATA to 0 before HWND destruction or `state` drop.
        if let Some(state) = unsafe { raw_ptr.as_ref() } {
            if is_wake {
                let _ = state.wake_tx.try_send(());
            } else {
                let _ = state.quit_tx.try_send(());
            }
        }
        true
    })
    .unwrap_or(false);

    if handled {
        return LRESULT(0);
    }
    // SAFETY: Forward unhandled messages to the default Win32 window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::*;

    fn unique_mutex_name(tag: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!(
            r"Local\MOB.SnapMOB.Test.{tag}.{}.{nanos}",
            std::process::id()
        )
    }

    #[test]
    fn test_single_instance_mutex_blocks_second_acquire() {
        let name = unique_mutex_name("single");
        let first = SingleInstanceGuard::acquire_or_notify_named(&name)
            .expect("first acquire succeeds")
            .expect("first acquire owns mutex");

        let second = SingleInstanceGuard::acquire_or_notify_named(&name)
            .expect("second acquire succeeds with notify");
        assert!(second.is_none());

        first
            .wake_events()
            .recv_timeout(Duration::from_secs(2))
            .expect("primary instance receives wake notification from second instance");

        drop(first);

        let third = SingleInstanceGuard::acquire_or_notify_named(&name)
            .expect("third acquire succeeds after drop")
            .expect("third acquire owns mutex again");
        drop(third);
    }

    #[test]
    fn test_single_instance_rejects_invalid_mutex_name() {
        assert!(SingleInstanceGuard::acquire_or_notify_named("").is_err());
        assert!(SingleInstanceGuard::acquire_or_notify_named("Local\\Bad\0Name").is_err());
        assert!(SingleInstanceGuard::signal_existing_quit_named("").is_err());
        assert!(SingleInstanceGuard::signal_existing_quit_named("Local\\Bad\0Name").is_err());
        assert!(
            SingleInstanceGuard::signal_existing_quit_and_wait_named("", Duration::from_millis(10))
                .is_err()
        );
    }

    #[test]
    fn test_single_instance_quit_signal_notifies_primary_and_waits_for_exit() {
        let name = unique_mutex_name("quit");

        // No running instance: signal reports false, and signal-and-wait completes immediately.
        assert!(
            !SingleInstanceGuard::signal_existing_quit_named(&name)
                .expect("signal when absent succeeds")
        );
        assert!(
            SingleInstanceGuard::signal_existing_quit_and_wait_named(
                &name,
                Duration::from_millis(50)
            )
            .expect("signal_and_wait when absent succeeds")
        );

        let primary = SingleInstanceGuard::acquire_or_notify_named(&name)
            .expect("primary acquire succeeds")
            .expect("primary owns mutex");

        // Signaling an existing instance delivers on quit_events() without waking wake_events().
        assert!(
            SingleInstanceGuard::signal_existing_quit_named(&name)
                .expect("signal running primary succeeds")
        );
        primary
            .quit_events()
            .recv_timeout(Duration::from_secs(2))
            .expect("primary receives quit notification");
        assert!(primary.wake_events().try_recv().is_err());

        // If primary ignores quit, signal_existing_quit_and_wait_named times out with Ok(false).
        assert!(
            !SingleInstanceGuard::signal_existing_quit_and_wait_named(
                &name,
                Duration::from_millis(80)
            )
            .expect("timeout returns Ok(false)")
        );
        // Drain the quit event emitted by the timed-out attempt before handing off to a thread.
        let _ = primary.quit_events().recv_timeout(Duration::from_secs(1));

        // When primary drops upon receiving quit_events(), signal_existing_quit_and_wait_named
        // observes mutex release and returns Ok(true) promptly.
        let quitter = thread::spawn(move || {
            primary
                .quit_events()
                .recv_timeout(Duration::from_secs(2))
                .expect("primary thread receives quit notification");
            drop(primary);
        });

        let started = Instant::now();
        assert!(
            SingleInstanceGuard::signal_existing_quit_and_wait_named(&name, Duration::from_secs(3))
                .expect("signal_and_wait succeeds")
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "should return promptly after primary drops"
        );
        quitter.join().expect("primary thread exited cleanly");

        // Mutex is now free to reacquire.
        let reacquired = SingleInstanceGuard::acquire_or_notify_named(&name)
            .expect("reacquire succeeds after quit")
            .expect("reacquired mutex");
        drop(reacquired);
    }

    #[test]
    fn test_wake_window_resources_binds_state_lifetime() {
        fn assert_bound<'a>(
            class_name: &HSTRING,
            window_title: &HSTRING,
            state: &'a WakeWindowState,
        ) -> Result<OwnedUserDataWindow<'a, WakeWindowState>, PlatformError> {
            create_wake_window(class_name, window_title, state)
        }

        assert!(std::mem::needs_drop::<
            OwnedUserDataWindow<'_, WakeWindowState>,
        >());

        let (wake_tx, _wake_rx) = bounded(1);
        let (quit_tx, _quit_rx) = bounded(1);
        let state = Box::new(WakeWindowState { wake_tx, quit_tx });
        let (class_name, window_title) = wake_window_names(&unique_mutex_name("lifetime"));
        let window = assert_bound(&class_name, &window_title, &state).expect("create wake window");

        // SAFETY: Searching HWND_MESSAGE for the window just created on this thread.
        let hwnd = unsafe { FindWindowExW(Some(HWND_MESSAGE), None, &class_name, &window_title) }
            .expect("wake window exists while resources are live");
        assert_eq!(hwnd, window.hwnd());
        // SAFETY: `hwnd` is owned by this thread and live until `window` drops.
        let installed_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        assert_eq!(installed_ptr, std::ptr::from_ref(&*state) as isize);

        drop(window);
        // SAFETY: Searching HWND_MESSAGE after `window` dropped confirms teardown.
        let after_drop =
            unsafe { FindWindowExW(Some(HWND_MESSAGE), None, &class_name, &window_title) };
        assert!(after_drop.is_err() || after_drop.is_ok_and(|h| h.0.is_null()));
        drop(state);
    }
}

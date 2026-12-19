// Win32 handle ownership is implemented in this private module.
#![allow(unsafe_code)]

use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Threading::{CreateEventW, SetEvent},
    UI::WindowsAndMessaging::{HHOOK, UnhookWindowsHookEx},
};

pub(super) struct OwnedHandle(HANDLE);

// SAFETY: Kernel event handles can be signaled and waited on from any thread.
unsafe impl Send for OwnedHandle {}
// SAFETY: Concurrent waits and signals are synchronized by the kernel; the owner keeps the event live.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    pub(super) fn event() -> windows::core::Result<Self> {
        // SAFETY: No attributes or name are needed for the unnamed shutdown event.
        unsafe { CreateEventW(None, true, false, None) }.map(Self)
    }

    pub(super) const fn raw(&self) -> HANDLE {
        self.0
    }

    pub(super) fn signal(&self) -> windows::core::Result<()> {
        // SAFETY: self owns a live event created with EVENT_MODIFY_STATE access.
        unsafe { SetEvent(self.0) }
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the event handle and closes it once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(super) struct OwnedHhook(pub(super) HHOOK);

impl Drop for OwnedHhook {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the hook and drops on its installing thread.
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::GetHandleInformation;

    #[test]
    fn owned_handle_closes_event_on_drop() -> windows::core::Result<()> {
        let owned = OwnedHandle::event()?;
        let handle = owned.raw();
        let mut flags = 0;
        // SAFETY: The event is live and flags is a valid output.
        unsafe { GetHandleInformation(handle, &raw mut flags) }?;
        drop(owned);
        // SAFETY: GetHandleInformation validates a handle value, including a closed one.
        let result = unsafe { GetHandleInformation(handle, &raw mut flags) };
        assert!(result.is_err());
        Ok(())
    }
}

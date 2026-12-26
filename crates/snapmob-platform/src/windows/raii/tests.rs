#![allow(unsafe_code)]

use windows::{
    Win32::{
        Foundation::{GetHandleInformation, HGLOBAL},
        Security::Cryptography::CRYPT_INTEGER_BLOB,
    },
    core::HSTRING,
};

use super::*;

#[test]
fn owned_handle_closes_event_on_drop() -> windows::core::Result<()> {
    let owned = OwnedEvent::create_manual_reset()?;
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

#[test]
fn owned_mutex_releases_on_drop() -> windows::core::Result<()> {
    let name = HSTRING::from(format!(
        r"Local\MOB.SnapMOB.Test.RaiiMutex.{}",
        std::process::id()
    ));
    let first = OwnedMutex::try_create(&name)?.expect("first mutex creation succeeds");
    assert!(OwnedMutex::try_create(&name)?.is_none());
    drop(first);
    let third = OwnedMutex::try_create(&name)?;
    assert!(third.is_some());
    Ok(())
}

#[test]
fn dpapi_buffer_reads_and_frees_local_alloc() -> windows::core::Result<()> {
    use windows::Win32::System::Memory::{LPTR, LocalAlloc};

    let secret = b"top-secret-bytes";
    // SAFETY: Allocates a zero-initialized LocalAlloc block of `secret.len()` bytes.
    let mem = unsafe { LocalAlloc(LPTR, secret.len()) }?;
    let ptr = mem.0.cast::<u8>();
    assert!(!ptr.is_null());
    // SAFETY: `ptr` points to `secret.len()` writable bytes uniquely owned here.
    unsafe { std::ptr::copy_nonoverlapping(secret.as_ptr(), ptr, secret.len()) };

    let blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(secret.len()).expect("fits u32"),
        pbData: ptr,
    };
    // SAFETY: `blob.pbData` was allocated by LocalAlloc with `blob.cbData` bytes and transferred here.
    let guard = unsafe { DpapiBuffer::from_blob(blob) };
    assert_eq!(guard.as_slice(), secret);
    drop(guard);

    // SAFETY: Null pointer with zero length is explicitly allowed by DpapiBuffer.
    let empty = unsafe { DpapiBuffer::from_blob(CRYPT_INTEGER_BLOB::default()) };
    assert_eq!(empty.as_slice(), &[] as &[u8]);
    drop(empty);
    Ok(())
}

#[test]
fn test_global_lock_guard_binds_lifetime_to_clipboard_guard() {
    fn assert_bound(
        handle: HGLOBAL,
        clipboard: &ClipboardGuard,
    ) -> windows::core::Result<GlobalLockGuard<'_>> {
        // SAFETY: Compile-time lifetime check only; this helper is not invoked at runtime.
        unsafe { GlobalLockGuard::lock(handle, clipboard) }
    }

    let check: fn(HGLOBAL, &ClipboardGuard) -> windows::core::Result<GlobalLockGuard<'_>> =
        assert_bound;
    let _ = check;
    assert!(std::mem::needs_drop::<GlobalLockGuard<'_>>());
}

#[test]
fn owned_com_sta_acquires_nested_and_handles_mta_mode() {
    use windows::Win32::{
        Foundation::{S_FALSE, S_OK},
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    };

    // Fresh thread starts without COM initialized: first acquire returns S_OK, nested acquire
    // returns S_FALSE, and both pair cleanly with CoUninitialize on drop.
    std::thread::spawn(|| {
        let first = OwnedComSta::acquire().expect("first STA acquire succeeds");
        assert!(first.will_uninitialize());
        let second = OwnedComSta::acquire().expect("nested STA acquire succeeds with S_FALSE");
        assert!(second.will_uninitialize());
        drop(second);
        drop(first);
    })
    .join()
    .expect("STA thread finishes without panic");

    // Fresh thread initialized as MTA causes STA acquire to observe RPC_E_CHANGED_MODE and
    // succeed without taking ownership of CoUninitialize.
    std::thread::spawn(|| {
        struct MtaGuard;
        impl Drop for MtaGuard {
            fn drop(&mut self) {
                // SAFETY: Paired with `CoInitializeEx(None, COINIT_MULTITHREADED)` on this thread.
                unsafe { CoUninitialize() };
            }
        }

        // SAFETY: Initializing COM as MTA on a fresh thread with `pvReserved = None`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        assert!(hr == S_OK || hr == S_FALSE, "MTA init failed: {hr:?}");
        let _mta = MtaGuard;

        let sta = OwnedComSta::acquire().expect("RPC_E_CHANGED_MODE succeeds gracefully");
        assert!(!sta.will_uninitialize());
        drop(sta);
    })
    .join()
    .expect("MTA thread finishes without panic");
}

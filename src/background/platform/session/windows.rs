use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::Arc,
    time::Duration,
};

use windows::Win32::{
    Foundation::HANDLE,
    System::{
        Power::{
            PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
        },
        RemoteDesktop::{
            ProcessIdToSessionId, WTS_CONNECTSTATE_CLASS, WTS_CURRENT_SERVER_HANDLE, WTSActive,
            WTSConnectState, WTSFreeMemory, WTSINFOW, WTSQuerySessionInformationW, WTSSessionInfo,
        },
        SystemServices::POWER_REQUEST_CONTEXT_VERSION,
        Threading::{
            GetCurrentProcessId, POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT,
            REASON_CONTEXT_0,
        },
    },
};
use windows_core::PWSTR;

use crate::{
    error::{Result, ResultLogExt},
    get_tokio_handle,
    utils::lock_free::TracedMutex,
    windows_api::WindowsApi,
};

const LOCK_CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(10);
static KEEP_AWAKE_LOCK: TracedMutex<Option<KeepAwakeLock>> = TracedMutex::new(None);

struct KeepAwakeLock {
    request: Arc<SystemPowerRequest>,
    confirmed: bool,
}

struct SystemPowerRequest(OwnedHandle);

impl SystemPowerRequest {
    fn acquire() -> Result<Self> {
        let mut reason: Vec<u16> = "MacDock-Win: keep the system awake while locked"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let context = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(reason.as_mut_ptr()),
            },
        };
        // Own the handle immediately so a failed PowerSetRequest also closes it.
        let handle = unsafe { PowerCreateRequest(&context)? };
        let owned = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        unsafe { PowerSetRequest(handle, PowerRequestSystemRequired)? };
        Ok(Self(owned))
    }
}

impl Drop for SystemPowerRequest {
    fn drop(&mut self) {
        unsafe { PowerClearRequest(HANDLE(self.0.as_raw_handle()), PowerRequestSystemRequired) }
            .log_error();
    }
}

pub fn lock_and_keep_awake() -> Result<()> {
    let pending_request = {
        let mut state = KEEP_AWAKE_LOCK.lock();
        if state.is_some() {
            return Ok(());
        }
        if !super::is_interactive() || super::is_locked() {
            return Err("The session is not available to lock".into());
        }

        let request = Arc::new(SystemPowerRequest::acquire()?);
        WindowsApi::lock_machine()?;
        let pending_request = Arc::downgrade(&request);
        *state = Some(KeepAwakeLock {
            request,
            confirmed: false,
        });
        pending_request
    };

    // LockWorkStation returns as soon as Windows accepts the call. If no lock notification
    // arrives, release this request without disturbing a subsequent lock attempt.
    get_tokio_handle().spawn(async move {
        tokio::time::sleep(LOCK_CONFIRMATION_TIMEOUT).await;
        let mut state = KEEP_AWAKE_LOCK.lock();
        if state.as_ref().is_some_and(|current| {
            !current.confirmed && Arc::as_ptr(&current.request) == pending_request.as_ptr()
        }) {
            state.take();
            log::warn!("Windows did not confirm lock; the keep-awake request was cleared");
        }
    });
    Ok(())
}

pub fn on_lock_changed(locked: bool) {
    let mut state = KEEP_AWAKE_LOCK.lock();
    if locked {
        if let Some(current) = state.as_mut() {
            current.confirmed = true;
            log::info!("Session locked with automatic sleep deferred");
        }
    } else if state.take().is_some() {
        log::info!("Session unlocked, keep-awake request released");
    }
}

pub fn is_connected(session_id: u32) -> Result<bool> {
    unsafe {
        let mut buffer = PWSTR::null();
        let mut bytes = 0;
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session_id,
            WTSConnectState,
            &mut buffer,
            &mut bytes,
        )?;
        if buffer.is_null() {
            return Err("Missing WTSConnectState buffer".into());
        }
        let state = ((bytes as usize) >= size_of::<WTS_CONNECTSTATE_CLASS>())
            .then(|| buffer.0.cast::<WTS_CONNECTSTATE_CLASS>().read_unaligned());
        WTSFreeMemory(buffer.0.cast());
        Ok(state.ok_or("Invalid WTSConnectState buffer")? == WTSActive)
    }
}

/// `{session_id}_{logon_time}` (hex): the session id alone is reused by Windows after a reboot or
/// a log off, the logon time makes it unique per logon.
pub fn logon_key() -> Result<String> {
    unsafe {
        let mut session_id = 0;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id)?;

        let mut buffer = PWSTR::null();
        let mut bytes = 0;
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session_id,
            WTSSessionInfo,
            &mut buffer,
            &mut bytes,
        )?;

        let logon_time = if buffer.is_null() || (bytes as usize) < size_of::<WTSINFOW>() {
            None
        } else {
            Some((*buffer.0.cast::<WTSINFOW>()).LogonTime)
        };
        if !buffer.is_null() {
            WTSFreeMemory(buffer.0.cast());
        }

        let logon_time = logon_time.ok_or("Invalid WTSSessionInfo buffer")?;
        Ok(format!("{session_id:x}_{logon_time:x}"))
    }
}

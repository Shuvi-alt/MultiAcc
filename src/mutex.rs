use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INVALID_HANDLE, GetLastError, HANDLE,
};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex};
use windows::core::{PCWSTR, w};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SingletonStatus {
    Active,
    AlreadyRunning,
    Error(String),
}

pub struct SingletonGuard {
    singleton_mutex: Option<HANDLE>,
    singleton_event_mutex: Option<HANDLE>,
    status: SingletonStatus,
}

impl SingletonGuard {
    pub fn acquire() -> Self {
        let mut guard = Self {
            singleton_mutex: None,
            singleton_event_mutex: None,
            status: SingletonStatus::Error(String::new()),
        };
        guard.retry();
        guard
    }

    pub fn status(&self) -> &SingletonStatus {
        &self.status
    }

    pub fn retry(&mut self) {
        self.release();

        let first = match try_create_owned_mutex(w!("ROBLOX_singletonMutex")) {
            Ok(Some(handle)) => handle,
            Ok(None) => {
                self.status = SingletonStatus::AlreadyRunning;
                return;
            }
            Err(err) => {
                self.status = SingletonStatus::Error(err.to_string());
                return;
            }
        };

        match try_create_owned_mutex(w!("ROBLOX_singletonEvent")) {
            Ok(Some(second)) => {
                self.singleton_mutex = Some(first);
                self.singleton_event_mutex = Some(second);
                self.status = SingletonStatus::Active;
            }
            Ok(None) => {
                release_and_close(first);
                self.status = SingletonStatus::AlreadyRunning;
            }
            Err(err) => {
                release_and_close(first);
                self.status = SingletonStatus::Error(err.to_string());
            }
        }
    }

    fn release(&mut self) {
        if let Some(handle) = self.singleton_event_mutex.take() {
            release_and_close(handle);
        }
        if let Some(handle) = self.singleton_mutex.take() {
            release_and_close(handle);
        }
    }
}

impl Drop for SingletonGuard {
    fn drop(&mut self) {
        self.release();
    }
}

fn release_and_close(handle: HANDLE) {
    // SAFETY: `handle` is a valid mutex handle owned by this thread via `CreateMutexW(..., true, ...)`.
    unsafe {
        let _ = ReleaseMutex(handle);
        let _ = CloseHandle(handle);
    }
}

fn try_create_owned_mutex(name: PCWSTR) -> windows::core::Result<Option<HANDLE>> {
    // SAFETY: `name` is a valid null-terminated UTF-16 string and no custom security descriptor
    // is passed. `GetLastError` is read immediately to detect `ERROR_ALREADY_EXISTS`.
    let result = unsafe { CreateMutexW(None, true, name) };

    match result {
        Ok(handle) => {
            // SAFETY: Reads the thread-local error code set by `CreateMutexW` on the line above.
            let last_error = unsafe { GetLastError() };
            if last_error == ERROR_ALREADY_EXISTS {
                // SAFETY: `handle` was just returned by `CreateMutexW` (not owned by us) and is not shared.
                unsafe { CloseHandle(handle)? };
                return Ok(None);
            }
            Ok(Some(handle))
        }
        Err(err) if err.code() == ERROR_INVALID_HANDLE.to_hresult() => Ok(None),
        Err(err) => Err(err),
    }
}

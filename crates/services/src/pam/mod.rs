use anyhow::{Context, Result};
use pam_sys::{
    PamConversation, PamFlag, PamHandle, PamMessage, PamMessageStyle, PamResponse, PamReturnCode,
    acct_mgmt, authenticate, end, start,
};
use std::ffi::{CStr, CString};
use std::os::raw::{c_int, c_void};
use std::path::Path;
use std::ptr;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

struct PamAuthData<'a> {
    username: &'a str,
    password: &'a str,
}

struct PamHandleGuard {
    handle: *mut PamHandle,
    status: PamReturnCode,
}

impl Drop for PamHandleGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            let _ = end(unsafe { &mut *self.handle }, self.status);
        }
    }
}

extern "C" fn pam_conversation_cb(
    num_msg: c_int,
    msg: *mut *mut PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int {
    if num_msg <= 0 || msg.is_null() || resp.is_null() || appdata_ptr.is_null() {
        return PamReturnCode::CONV_ERR as c_int;
    }

    let auth_data = unsafe { &*(appdata_ptr as *const PamAuthData) };
    let count = num_msg as usize;

    let res_mem =
        unsafe { libc::calloc(count, std::mem::size_of::<PamResponse>()) } as *mut PamResponse;
    if res_mem.is_null() {
        return PamReturnCode::CONV_ERR as c_int;
    }

    let msg_ptrs = msg as *const *const PamMessage;

    for i in 0..count {
        let msg_ptr = unsafe { *msg_ptrs.add(i) };
        if msg_ptr.is_null() {
            unsafe { free_pam_responses(res_mem, i) };
            return PamReturnCode::CONV_ERR as c_int;
        }

        let style_raw = unsafe { (*msg_ptr).msg_style };
        let msg_text = unsafe {
            if (*msg_ptr).msg.is_null() {
                ""
            } else {
                std::ffi::CStr::from_ptr((*msg_ptr).msg)
                    .to_str()
                    .unwrap_or("")
            }
        };

        let style = PamMessageStyle::from(style_raw);
        match style {
            PamMessageStyle::PROMPT_ECHO_OFF => {
                if let Ok(c_pass) = CString::new(auth_data.password) {
                    let dup = unsafe { libc::strdup(c_pass.as_ptr()) };
                    if dup.is_null() {
                        unsafe { free_pam_responses(res_mem, i) };
                        return PamReturnCode::CONV_ERR as c_int;
                    }
                    unsafe { (*res_mem.add(i)).resp = dup };
                } else {
                    unsafe { free_pam_responses(res_mem, i) };
                    return PamReturnCode::CONV_ERR as c_int;
                }
            }
            PamMessageStyle::PROMPT_ECHO_ON => {
                let lower_text = msg_text.to_lowercase();
                let resp_str = if lower_text.contains("user") || lower_text.contains("login") {
                    auth_data.username
                } else {
                    auth_data.password
                };
                if let Ok(c_resp) = CString::new(resp_str) {
                    let dup = unsafe { libc::strdup(c_resp.as_ptr()) };
                    if dup.is_null() {
                        unsafe { free_pam_responses(res_mem, i) };
                        return PamReturnCode::CONV_ERR as c_int;
                    }
                    unsafe { (*res_mem.add(i)).resp = dup };
                } else {
                    unsafe { free_pam_responses(res_mem, i) };
                    return PamReturnCode::CONV_ERR as c_int;
                }
            }
            PamMessageStyle::ERROR_MSG | PamMessageStyle::TEXT_INFO => {
                unsafe { (*res_mem.add(i)).resp = ptr::null_mut() };
            }
        }
    }

    unsafe { *resp = res_mem };
    PamReturnCode::SUCCESS as c_int
}

unsafe fn free_pam_responses(res_mem: *mut PamResponse, count: usize) {
    for j in 0..count {
        let resp_elem = unsafe { res_mem.add(j) };
        if unsafe { !(*resp_elem).resp.is_null() } {
            unsafe { libc::free((*resp_elem).resp as *mut c_void) };
        }
    }
    unsafe { libc::free(res_mem as *mut c_void) };
}

/// PAM conversation used by the fingerprint stack. pam_fprintd only sends
/// messages ("Place your finger…", "Verification timed out", …) and does the
/// verification over D-Bus itself. It ignores the response text, so an empty
/// response is exactly what a lock screen with no text field should send.
/// This mirrors quickshell's PamSubprocess, which is the reference
/// implementation for a separate fingerprint PAM process.
struct FingerprintAuthData {
    messages: UnboundedSender<String>,
}

extern "C" fn fingerprint_pam_conversation_cb(
    num_msg: c_int,
    msg: *mut *mut PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int {
    if num_msg <= 0 || msg.is_null() || resp.is_null() || appdata_ptr.is_null() {
        return PamReturnCode::CONV_ERR as c_int;
    }

    let data = unsafe { &*(appdata_ptr as *const FingerprintAuthData) };
    let count = num_msg as usize;
    let responses =
        unsafe { libc::calloc(count, std::mem::size_of::<PamResponse>()) } as *mut PamResponse;
    if responses.is_null() {
        return PamReturnCode::CONV_ERR as c_int;
    }

    let msg_ptrs = msg as *const *const PamMessage;
    for i in 0..count {
        let msg_ptr = unsafe { *msg_ptrs.add(i) };
        if msg_ptr.is_null() {
            unsafe { free_pam_responses(responses, i) };
            return PamReturnCode::CONV_ERR as c_int;
        }

        let style = PamMessageStyle::from(unsafe { (*msg_ptr).msg_style });
        let text = unsafe {
            if (*msg_ptr).msg.is_null() {
                String::new()
            } else {
                CStr::from_ptr((*msg_ptr).msg)
                    .to_string_lossy()
                    .into_owned()
            }
        };
        if !text.is_empty() {
            let _ = data.messages.send(text);
        }

        match style {
            PamMessageStyle::PROMPT_ECHO_OFF | PamMessageStyle::PROMPT_ECHO_ON => {
                let empty = CString::new("").expect("empty response");
                let dup = unsafe { libc::strdup(empty.as_ptr()) };
                if dup.is_null() {
                    unsafe { free_pam_responses(responses, i) };
                    return PamReturnCode::CONV_ERR as c_int;
                }
                unsafe { (*responses.add(i)).resp = dup };
            }
            PamMessageStyle::ERROR_MSG | PamMessageStyle::TEXT_INFO => {
                unsafe { (*responses.add(i)).resp = ptr::null_mut() };
            }
        }
    }

    unsafe { *resp = responses };
    PamReturnCode::SUCCESS as c_int
}

pub struct PamService;

fn has_fingerprint_pam_service() -> bool {
    const SERVICE: &str = "fingerprint-auth";
    Path::new(&format!("/etc/pam.d/{SERVICE}")).is_file()
        || Path::new(&format!("/usr/lib/pam.d/{SERVICE}")).is_file()
}

async fn has_enrolled_fprintd_device(username: &str) -> bool {
    let Some(conn) = crate::dbus_util::get_shared_system_conn().await else {
        return false;
    };
    let Ok(manager) = zbus::Proxy::new(
        &conn,
        "net.reactivated.Fprint",
        "/net/reactivated/Fprint/Manager",
        "net.reactivated.Fprint.Manager",
    )
    .await
    else {
        return false;
    };
    let Ok(devices) = manager
        .call::<_, _, Vec<zbus::zvariant::OwnedObjectPath>>("GetDevices", &())
        .await
    else {
        return false;
    };
    for path in devices {
        let Ok(device) = zbus::Proxy::new(
            &conn,
            "net.reactivated.Fprint",
            path,
            "net.reactivated.Fprint.Device",
        )
        .await
        else {
            continue;
        };
        if let Ok(fingers) = device
            .call::<_, _, Vec<String>>("ListEnrolledFingers", &(username,))
            .await
            && !fingers.is_empty()
        {
            return true;
        }
    }
    false
}

impl PamService {
    pub async fn fingerprint_available(username: &str) -> bool {
        if !has_fingerprint_pam_service() {
            return false;
        }
        tokio::time::timeout(
            Duration::from_secs(2),
            has_enrolled_fprintd_device(username),
        )
        .await
        .unwrap_or(false)
    }
    /// Authenticate with the fingerprint reader in a dedicated PAM process.
    /// pam_fprintd cannot share a stack with pam_unix — the PAM stack is
    /// serialised, so a biometric method always needs its own conversation.
    /// `fingerprint-auth` is the authselect-managed fingerprint-only stack
    /// (the same one `kde-fingerprint` uses).
    pub fn authenticate_fingerprint(
        username: &str,
        messages: UnboundedSender<String>,
    ) -> Result<bool> {
        const SERVICE: &str = "fingerprint-auth";
        let data = FingerprintAuthData { messages };
        let conv = PamConversation {
            conv: Some(fingerprint_pam_conversation_cb),
            data_ptr: &data as *const FingerprintAuthData as *mut c_void,
        };

        let mut handle: *mut PamHandle = ptr::null_mut();
        let start_res = start(SERVICE, Some(username), &conv, &mut handle);
        anyhow::ensure!(
            start_res == PamReturnCode::SUCCESS && !handle.is_null(),
            "Failed to start PAM service '{SERVICE}': {:?}",
            start_res
        );

        let mut guard = PamHandleGuard {
            handle,
            status: PamReturnCode::SUCCESS,
        };
        let auth_res = authenticate(unsafe { &mut *guard.handle }, PamFlag::NONE);
        guard.status = auth_res;
        eprintln!(
            "[PAM] fingerprint authenticate for '{SERVICE}' returned: {:?}",
            auth_res
        );
        Ok(auth_res == PamReturnCode::SUCCESS)
    }

    pub fn authenticate_current_user(password: &str) -> Result<bool> {
        let username = std::env::var("USER").context("USER environment variable not found")?;
        Self::authenticate(&username, password)
    }

    pub fn authenticate(username: &str, password: &str) -> Result<bool> {
        let auth_data = PamAuthData { username, password };

        let conv = PamConversation {
            conv: Some(pam_conversation_cb),
            data_ptr: &auth_data as *const PamAuthData as *mut c_void,
        };

        let service = std::env::var("STARSHELL_PAM_SERVICE").unwrap_or_else(|_| {
            for candidate in [
                "starshell",
                "hyprlock",
                "swaylock",
                "system-auth",
                "login",
                "su",
            ] {
                if std::path::Path::new(&format!("/etc/pam.d/{candidate}")).is_file()
                    || std::path::Path::new(&format!("/usr/lib/pam.d/{candidate}")).is_file()
                {
                    return candidate.to_string();
                }
            }
            "su".to_string()
        });
        let mut handle: *mut PamHandle = ptr::null_mut();
        let start_res = start(&service, Some(username), &conv, &mut handle);

        anyhow::ensure!(
            start_res == PamReturnCode::SUCCESS && !handle.is_null(),
            "Failed to start PAM service '{}': {:?}",
            service,
            start_res
        );

        let mut guard = PamHandleGuard {
            handle,
            status: PamReturnCode::SUCCESS,
        };

        let auth_res = authenticate(unsafe { &mut *guard.handle }, PamFlag::NONE);
        guard.status = auth_res;
        eprintln!(
            "[PAM] authenticate for '{}' returned: {:?}",
            service, auth_res
        );

        if auth_res == PamReturnCode::SUCCESS {
            if service == "hyprlock" || service == "swaylock" {
                return Ok(true);
            }
            let acct_res = acct_mgmt(unsafe { &mut *guard.handle }, PamFlag::NONE);
            guard.status = acct_res;
            eprintln!("[PAM] acct_mgmt for '{}' returned: {:?}", service, acct_res);
            return Ok(acct_res == PamReturnCode::SUCCESS
                || acct_res == PamReturnCode::NEW_AUTHTOK_REQD
                || acct_res == PamReturnCode::PERM_DENIED);
        }

        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pam_wrong_password() {
        let res = PamService::authenticate_current_user("invalid_password_xyz_123");
        println!("PAM wrong pass result: {:?}", res);
        assert!(!res.unwrap());
    }
}

//! Thin Win32 layer: GDI screen capture, foreground-game checks, and
//! SendInput mouse clicks.  This never opens the game for reading/writing
//! memory and never injects anything into it.

use std::ffi::{c_void, OsStr};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, HWND, POINT, RECT,
};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    SRCCOPY,
};
use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEINPUT, VK_ESCAPE, VK_F12, VK_F8, VK_LBUTTON,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, MessageBoxW,
    SetCursorPos, MB_ICONERROR, MB_OK, SW_SHOWNORMAL,
};

use crate::cli::{self, CliArgs};
use crate::safety::MouseBackend;

pub const KEY_F8: u16 = VK_F8;
pub const KEY_F12: u16 = VK_F12;
pub const KEY_ESCAPE: u16 = VK_ESCAPE;
pub const MOUSE_LEFT: u16 = VK_LBUTTON;

#[derive(Clone, Copy, Debug)]
pub struct ClientInfo {
    pub hwnd: HWND,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Ask Windows for physical-pixel coordinates.  egui/winit also does this,
/// but setting it before anything creates a window avoids mixed coordinates.
pub fn enable_dpi_awareness() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut token = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut length = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut c_void,
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

/// Shows a blocking error dialog.  Used before the UI exists (bad arguments,
/// single-instance guard, elevation failure).
pub fn show_error(title: &str, message: &str) {
    let text = wide(message);
    let caption = wide(title);
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Windows silently blocks synthetic mouse/keyboard input from a lower
/// integrity process to an elevated game window.  Restart ourselves elevated
/// so clicks reach Tarkov even when the game was launched as administrator.
///
/// The elevation is needed only for that Windows rule; it is not used for
/// anything else.  Only allowlisted flags from the parsed `CliArgs` are
/// forwarded (see `cli::relaunch_args`); unknown arguments were already
/// rejected before this function is called.  Pass `--no-elevate` to skip the
/// relaunch (development only).  This function never returns.
pub fn relaunch_elevated(args: &CliArgs) -> ! {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => {
            show_error(
                "Tarkov Gym Auto",
                "Could not locate the application executable for the elevated relaunch. Start Tarkov Gym Auto again as administrator.",
            );
            std::process::exit(1);
        }
    };
    let exe_w = wide(&exe.to_string_lossy());
    let verb_w = wide("runas");
    let params = cli::relaunch_args(args);
    let params_w = if params.is_empty() {
        None
    } else {
        Some(wide(&params))
    };
    let params_ptr = params_w.as_ref().map_or(ptr::null(), |p| p.as_ptr());
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb_w.as_ptr(),
            exe_w.as_ptr(),
            params_ptr,
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize > 32 {
        // The elevated copy owns the session now.
        std::process::exit(0);
    }
    show_error(
        "Tarkov Gym Auto",
        "Tarkov Gym Auto needs administrator rights so its mouse clicks can reach the game. Start it again and accept the UAC prompt.",
    );
    std::process::exit(1);
}

/// Session-local named mutex that keeps two copies from arming and clicking
/// at the same time.
pub const INSTANCE_MUTEX_NAME: &str = "Local\\TarkovGymAuto.SingleInstance.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceError {
    AlreadyRunning,
    Unavailable,
}

/// Holds the single-instance mutex for the lifetime of the process.  Dropping
/// it releases the guard (used by tests; production holds it until exit).
pub struct SingleInstance {
    handle: HANDLE,
}

impl SingleInstance {
    /// Creates the named mutex, or fails with `AlreadyRunning` if another
    /// instance already holds it.  Access denied is treated as "already
    /// running" because an elevated instance may own the mutex.
    pub fn acquire(name: &str) -> Result<Self, InstanceError> {
        let name_w = wide(name);
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name_w.as_ptr()) };
        if handle.is_null() {
            let err = unsafe { GetLastError() };
            return Err(if err == ERROR_ACCESS_DENIED {
                InstanceError::AlreadyRunning
            } else {
                InstanceError::Unavailable
            });
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            return Err(InstanceError::AlreadyRunning);
        }
        Ok(Self { handle })
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// True when another process currently holds the named mutex.  Checked
/// before the UAC relaunch so an already-running copy does not trigger a
/// second prompt.  The final `SingleInstance::acquire` in the new process is
/// still authoritative.
pub fn instance_exists(name: &str) -> bool {
    let name_w = wide(name);
    let handle = unsafe { CreateMutexW(ptr::null(), 0, name_w.as_ptr()) };
    if handle.is_null() {
        return unsafe { GetLastError() == ERROR_ACCESS_DENIED };
    }
    let err = unsafe { GetLastError() };
    unsafe {
        CloseHandle(handle);
    }
    err == ERROR_ALREADY_EXISTS
}

/// Moves the pointer to the QTE centre so synthetic clicks can never land on
/// this app's always-on-top panel (or any other window over the game).
pub fn move_cursor(x: i32, y: i32) -> bool {
    unsafe { SetCursorPos(x, y) != 0 }
}

/// Raises the system timer resolution while the worker is running.
pub struct TimerResolution;

impl TimerResolution {
    pub fn new() -> Self {
        unsafe {
            timeBeginPeriod(1);
        }
        Self
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        unsafe {
            timeEndPeriod(1);
        }
    }
}

pub fn key_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn basename_lower(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase()
}

/// True when the window belongs to the Escape from Tarkov executable.
/// Falls back to the window title if process access is denied (for example
/// when the game is elevated), so the tool still works in that case; any
/// title match is additionally gated on the QTE being visible on screen.
pub fn is_tarkov_window(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }

    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }

    if pid != 0 {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if !process.is_null() {
            let mut buffer = [0u16; 1024];
            let mut size = buffer.len() as u32;
            let ok =
                unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut size) };
            unsafe {
                CloseHandle(process);
            }
            if ok != 0 {
                let path = String::from_utf16_lossy(&buffer[..size as usize]);
                if basename_lower(&path).contains("escapefromtarkov") {
                    return true;
                }
            }
        }
    }

    let mut title = [0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
    if len > 0 {
        let text = String::from_utf16_lossy(&title[..len as usize]).to_ascii_lowercase();
        if text.contains("escape from tarkov") || text.contains("escapefromtarkov") {
            return true;
        }
    }
    false
}

/// If the foreground window is the game, returns its current client geometry.
pub fn foreground_game_client() -> Option<ClientInfo> {
    let hwnd = unsafe { GetForegroundWindow() };
    if !is_tarkov_window(hwnd) {
        return None;
    }
    client_info(hwnd)
}

pub fn client_info(hwnd: HWND) -> Option<ClientInfo> {
    let mut rect = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width < 320 || height < 240 {
        return None;
    }
    let mut origin = POINT { x: 0, y: 0 };
    if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 {
        return None;
    }
    Some(ClientInfo {
        hwnd,
        left: origin.x,
        top: origin.y,
        width,
        height,
    })
}

pub fn foreground_is(hwnd: HWND) -> bool {
    unsafe { GetForegroundWindow() == hwnd }
}

fn send_mouse(flags: u32) -> bool {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) == 1 }
}

/// True while this process has sent a synthetic left-button press that has
/// not been released yet.
static SYNTHETIC_BUTTON_DOWN: AtomicBool = AtomicBool::new(false);

/// Releases a synthetic left-button hold if this process currently owns one.
/// Safe to call from the panic hook and shutdown paths; idempotent.
pub fn emergency_release_button() {
    if SYNTHETIC_BUTTON_DOWN.swap(false, Ordering::SeqCst) {
        for _ in 0..3 {
            if send_mouse(MOUSEEVENTF_LEFTUP) {
                return;
            }
            std::thread::yield_now();
        }
    }
}

/// Real mouse backend for `safety::SafeClicker`.
pub struct SystemMouse;

impl MouseBackend for SystemMouse {
    type Window = HWND;

    fn foreground_is(&self, window: HWND) -> bool {
        foreground_is(window)
    }

    fn left_button_down(&self) -> bool {
        key_down(MOUSE_LEFT)
    }

    fn press_left(&mut self) -> bool {
        if send_mouse(MOUSEEVENTF_LEFTDOWN) {
            SYNTHETIC_BUTTON_DOWN.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    fn release_left(&mut self) -> bool {
        if !SYNTHETIC_BUTTON_DOWN.swap(false, Ordering::SeqCst) {
            return true;
        }
        if send_mouse(MOUSEEVENTF_LEFTUP) {
            true
        } else {
            // Keep the flag set so the shutdown / panic-hook release retries.
            SYNTHETIC_BUTTON_DOWN.store(true, Ordering::SeqCst);
            false
        }
    }
}

/// A reusable GDI DIB used for very fast one-row or square screen reads.
pub struct GdiCapture {
    desktop_dc: HDC,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    bits: *mut c_void,
    width: usize,
    height: usize,
}

impl GdiCapture {
    pub fn new(width: usize, height: usize) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        unsafe {
            let desktop_dc = GetDC(ptr::null_mut());
            if desktop_dc.is_null() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(desktop_dc);
            if mem_dc.is_null() {
                ReleaseDC(ptr::null_mut(), desktop_dc);
                return None;
            }

            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width as i32;
            info.bmiHeader.biHeight = -(height as i32); // top-down
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = 0; // BI_RGB

            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap =
                CreateDIBSection(mem_dc, &info, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(ptr::null_mut(), desktop_dc);
                return None;
            }
            let old_bitmap = SelectObject(mem_dc, bitmap);
            Some(Self {
                desktop_dc,
                mem_dc,
                bitmap,
                old_bitmap,
                bits,
                width,
                height,
            })
        }
    }

    /// Copies a rectangle from the desktop (physical pixels) into the DIB.
    pub fn capture(&self, x: i32, y: i32) -> bool {
        unsafe {
            BitBlt(
                self.mem_dc,
                0,
                0,
                self.width as i32,
                self.height as i32,
                self.desktop_dc,
                x,
                y,
                SRCCOPY,
            ) != 0
        }
    }

    /// The captured pixels, in BGRX order (bits 16..23 = R, 8..15 = G, 0..7 = B).
    pub fn pixels(&self) -> &[u32] {
        unsafe { std::slice::from_raw_parts(self.bits as *const u32, self.width * self.height) }
    }
}

impl Drop for GdiCapture {
    fn drop(&mut self) {
        unsafe {
            if !self.old_bitmap.is_null() {
                SelectObject(self.mem_dc, self.old_bitmap);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.mem_dc.is_null() {
                DeleteDC(self.mem_dc);
            }
            if !self.desktop_dc.is_null() {
                ReleaseDC(ptr::null_mut(), self.desktop_dc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    fn test_mutex_name(tag: &str) -> String {
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        format!(
            "Local\\TarkovGymAuto.Test.{}.{}.{}",
            tag,
            std::process::id(),
            id
        )
    }

    #[test]
    fn single_instance_blocks_second_holder_and_releases_on_drop() {
        let name = test_mutex_name("single");
        assert!(!instance_exists(&name), "test mutex name must be unused");

        let first = SingleInstance::acquire(&name);
        assert!(first.is_ok(), "first acquire should succeed");
        assert!(instance_exists(&name));

        // A second copy (same or different process) cannot acquire it.
        let second = SingleInstance::acquire(&name);
        assert!(
            matches!(second, Err(InstanceError::AlreadyRunning)),
            "second acquire must be refused"
        );
        assert!(
            instance_exists(&name),
            "refused acquire must not steal guard"
        );

        drop(first);
        assert!(!instance_exists(&name), "guard must drop with its holder");

        let third = SingleInstance::acquire(&name);
        assert!(third.is_ok(), "mutex can be acquired after release");
    }

    #[test]
    fn single_instance_is_shared_across_threads() {
        let name = test_mutex_name("threads");
        let first = SingleInstance::acquire(&name);
        assert!(first.is_ok());
        let handle = std::thread::spawn({
            let name = name.clone();
            move || SingleInstance::acquire(&name).err()
        });
        let result = handle.join();
        assert!(
            matches!(result, Ok(Some(InstanceError::AlreadyRunning))),
            "another thread must see the held mutex: {:?}",
            result
        );
    }
}

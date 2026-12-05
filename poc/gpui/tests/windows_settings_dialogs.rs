#![cfg(windows)]
//! Real Windows file-dialog acceptance for the settings actions.
//!
//! The product wrappers are exercised with a hidden, controllable owner HWND.
//! Selection cases use the same IFileOpenDialog / IFileSaveDialog shell API
//! directly so the fixture folder and file name can be set before Show; that
//! avoids global mouse input and avoids typing into a user-visible dialog.
//!
//! No real config, registry, personal file, or running AstraDock instance is
//! touched. Fixtures live in a temporary directory built by this test.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use astradock_gpui_prototype::services::product_win32::{
    pick_file_with_owner, pick_folder_with_owner, save_file_with_owner, FileFilter, PickOutcome,
    FILTER_ICON, FILTER_JSON, FILTER_SHORTCUT_TARGET,
};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{FALSE, HWND, LPARAM, TRUE, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileDialog, IShellItem, SHCreateItemFromParsingName,
    FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR,
    FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, EnumWindows, GetClassNameW,
    GetWindowThreadProcessId, IsWindowVisible, PeekMessageW, PostMessageW, TranslateMessage, MSG,
    PM_REMOVE, WINDOW_EX_STYLE, WM_CLOSE, WM_COMMAND, WM_KEYDOWN, WM_KEYUP, WS_OVERLAPPED,
};

const IDOK_COMMAND: usize = 1;
const IDCANCEL_COMMAND: usize = 2;
const HRESULT_CANCELLED: i32 = 0x8007_04C7u32 as i32;
const DIALOG_WAIT: Duration = Duration::from_secs(8);
const OUTCOME_WAIT: Duration = Duration::from_secs(12);

static DIALOG_LOCK: Mutex<()> = Mutex::new(());

fn dialog_guard() -> MutexGuard<'static, ()> {
    DIALOG_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectKind {
    OpenFile,
    OpenFolder,
    SaveFile,
}

#[derive(Debug, PartialEq, Eq)]
enum DirectOutcome {
    Picked(PathBuf),
    Cancelled,
    Failed(String),
}

struct OwnerWindow(HWND);

impl OwnerWindow {
    fn create() -> Result<Self, String> {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("AstraDock dialog test owner"),
                WS_OVERLAPPED,
                0,
                0,
                240,
                120,
                None,
                None,
                None,
                None,
            )
            .map(Self)
            .map_err(|error| error.to_string())
        }
    }
}

impl Drop for OwnerWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct FindDialog {
    thread_id: u32,
    found: Option<HWND>,
}

unsafe extern "system" fn find_dialog_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let data = &mut *(lparam.0 as *mut FindDialog);
    let mut process_id = 0u32;
    let thread_id = GetWindowThreadProcessId(hwnd, Some(&mut process_id));
    if thread_id == data.thread_id
        && class_name(hwnd) == "#32770"
        && IsWindowVisible(hwnd).as_bool()
    {
        data.found = Some(hwnd);
        return FALSE;
    }
    TRUE
}

fn class_name(hwnd: HWND) -> String {
    let mut buffer = [0u16; 128];
    let length = unsafe { GetClassNameW(hwnd, &mut buffer) };
    if length <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..length as usize])
}

fn pump_messages() {
    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn find_dialog(thread_id: u32) -> Option<HWND> {
    let mut data = FindDialog {
        thread_id,
        found: None,
    };
    unsafe {
        let _ = EnumWindows(
            Some(find_dialog_window),
            LPARAM(&mut data as *mut FindDialog as isize),
        );
    }
    data.found
}

fn wait_for_dialog(thread_id: u32, timeout: Duration) -> Result<HWND, String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        pump_messages();
        if let Some(dialog) = find_dialog(thread_id) {
            return Ok(dialog);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("the native file dialog did not appear within the timeout".to_string())
}

fn post_command(dialog: HWND, command: usize) -> Result<(), String> {
    unsafe { PostMessageW(Some(dialog), WM_COMMAND, WPARAM(command), LPARAM(0)) }
        .map_err(|error| error.to_string())
}

fn post_close(dialog: HWND) {
    unsafe {
        let _ = PostMessageW(Some(dialog), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

fn press_enter(dialog: HWND) {
    unsafe {
        let _ = PostMessageW(
            Some(dialog),
            WM_KEYDOWN,
            WPARAM(VK_RETURN.0 as usize),
            LPARAM(0),
        );
        let _ = PostMessageW(
            Some(dialog),
            WM_KEYUP,
            WPARAM(VK_RETURN.0 as usize),
            LPARAM(0),
        );
    }
}

fn close_thread_windows(thread_id: u32) {
    struct CloseData {
        thread_id: u32,
    }
    unsafe extern "system" fn close_one(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let data = &*(lparam.0 as *const CloseData);
        let mut process_id = 0u32;
        if GetWindowThreadProcessId(hwnd, Some(&mut process_id)) == data.thread_id {
            post_close(hwnd);
        }
        TRUE
    }
    let mut data = CloseData { thread_id };
    unsafe {
        let _ = EnumWindows(
            Some(close_one),
            LPARAM(&mut data as *mut CloseData as isize),
        );
    }
}

fn wait_outcome<T>(
    receiver: &Receiver<T>,
    dialog: HWND,
    accept: bool,
    timeout: Duration,
) -> Result<T, String> {
    let deadline = Instant::now() + timeout;
    let mut fallback_sent = false;
    while Instant::now() < deadline {
        pump_messages();
        match receiver.try_recv() {
            Ok(value) => return Ok(value),
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err("dialog thread ended without an outcome".to_string())
            }
        }
        if !fallback_sent && Instant::now() + Duration::from_millis(900) >= deadline {
            // The shell normally closes on WM_COMMAND; Enter is a harmless
            // fallback if the themed dialog did not route the command.
            if accept {
                press_enter(dialog);
            } else {
                post_close(dialog);
            }
            fallback_sent = true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("the native file dialog did not finish within the timeout".to_string())
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn show_direct(
    kind: DirectKind,
    folder: Option<&Path>,
    file_name: Option<&str>,
    default_extension: Option<&str>,
    filters: &[(String, String)],
    owner_raw: isize,
) -> DirectOutcome {
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let clsid = match kind {
        DirectKind::SaveFile => FileSaveDialog,
        _ => FileOpenDialog,
    };
    let dialog: IFileDialog = match CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER) {
        Ok(dialog) => dialog,
        Err(error) => return DirectOutcome::Failed(format!("CoCreateInstance: {error}")),
    };
    let mut options = match dialog.GetOptions() {
        Ok(options) => options,
        Err(error) => return DirectOutcome::Failed(format!("GetOptions: {error}")),
    };
    options |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_DONTADDTORECENT | FOS_NOCHANGEDIR;
    match kind {
        DirectKind::OpenFile => options |= FOS_FILEMUSTEXIST,
        DirectKind::OpenFolder => options |= FOS_PICKFOLDERS,
        DirectKind::SaveFile => options |= FOS_OVERWRITEPROMPT,
    }
    if let Err(error) = dialog.SetOptions(options) {
        return DirectOutcome::Failed(format!("SetOptions: {error}"));
    }

    if !filters.is_empty() {
        let wide_filters: Vec<(Vec<u16>, Vec<u16>)> = filters
            .iter()
            .map(|(label, pattern)| (wide(label), wide(pattern)))
            .collect();
        let specs: Vec<COMDLG_FILTERSPEC> = wide_filters
            .iter()
            .map(|(label, pattern)| COMDLG_FILTERSPEC {
                pszName: PCWSTR(label.as_ptr()),
                pszSpec: PCWSTR(pattern.as_ptr()),
            })
            .collect();
        if let Err(error) = dialog.SetFileTypes(&specs) {
            return DirectOutcome::Failed(format!("SetFileTypes: {error}"));
        }
    }

    if let Some(extension) = default_extension {
        let extension = wide(extension);
        if let Err(error) = dialog.SetDefaultExtension(PCWSTR(extension.as_ptr())) {
            return DirectOutcome::Failed(format!("SetDefaultExtension: {error}"));
        }
    }

    if let Some(folder) = folder {
        let folder = wide(&folder.to_string_lossy());
        let item: IShellItem = match SHCreateItemFromParsingName(PCWSTR(folder.as_ptr()), None) {
            Ok(item) => item,
            Err(error) => {
                return DirectOutcome::Failed(format!("SHCreateItemFromParsingName: {error}"))
            }
        };
        if let Err(error) = dialog.SetFolder(&item) {
            return DirectOutcome::Failed(format!("SetFolder: {error}"));
        }
    }

    if let Some(name) = file_name {
        let name = wide(name);
        if let Err(error) = dialog.SetFileName(PCWSTR(name.as_ptr())) {
            return DirectOutcome::Failed(format!("SetFileName: {error}"));
        }
    }

    let title = wide(match kind {
        DirectKind::SaveFile => "保存文件",
        DirectKind::OpenFolder => "选择文件夹",
        DirectKind::OpenFile => "选择文件",
    });
    let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));

    match dialog.Show(Some(HWND(owner_raw as *mut core::ffi::c_void))) {
        Ok(()) => {
            let item = match dialog.GetResult() {
                Ok(item) => item,
                Err(error) => return DirectOutcome::Failed(format!("GetResult: {error}")),
            };
            let raw = match item.GetDisplayName(SIGDN_FILESYSPATH) {
                Ok(raw) => raw,
                Err(error) => return DirectOutcome::Failed(format!("GetDisplayName: {error}")),
            };
            let text = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
            match text.filter(|text| !text.is_empty()) {
                Some(text) => DirectOutcome::Picked(PathBuf::from(text)),
                None => DirectOutcome::Failed("empty display name".to_string()),
            }
        }
        Err(error) if error.code().0 == HRESULT_CANCELLED => DirectOutcome::Cancelled,
        Err(error) => DirectOutcome::Failed(format!("Show: {error}")),
    }
}

fn run_direct(
    owner: HWND,
    kind: DirectKind,
    folder: Option<&Path>,
    file_name: Option<&str>,
    default_extension: Option<&str>,
    filters: &[(String, String)],
    accept: bool,
) -> Result<DirectOutcome, String> {
    let folder = folder.map(Path::to_path_buf);
    let file_name = file_name.map(str::to_owned);
    let default_extension = default_extension.map(str::to_owned);
    let filters = filters.to_vec();
    let owner_raw = owner.0 as isize;
    let (ready_tx, ready_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = ready_tx.send(unsafe { GetCurrentThreadId() });
        let outcome = unsafe {
            show_direct(
                kind,
                folder.as_deref(),
                file_name.as_deref(),
                default_extension.as_deref(),
                &filters,
                owner_raw,
            )
        };
        let _ = result_tx.send(outcome);
        unsafe {
            CoUninitialize();
        }
    });
    let thread_id = ready_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|error| format!("dialog worker did not start: {error}"))?;
    let dialog = match wait_for_dialog(thread_id, DIALOG_WAIT) {
        Ok(dialog) => dialog,
        Err(error) => {
            close_thread_windows(thread_id);
            let _ = result_rx.recv_timeout(Duration::from_secs(2));
            let _ = worker.join();
            return Err(error);
        }
    };
    if accept {
        post_command(dialog, IDOK_COMMAND)?;
    } else {
        post_command(dialog, IDCANCEL_COMMAND)?;
    }
    let outcome = wait_outcome(&result_rx, dialog, accept, OUTCOME_WAIT)?;
    let _ = worker.join();
    Ok(outcome)
}

#[derive(Clone, Copy, Debug)]
enum ProductAction {
    ShortcutTarget,
    Folder,
    Icon,
    ImportJson,
    ExportJson,
}

fn run_product_cancel(owner: HWND, action: ProductAction) -> Result<PickOutcome, String> {
    let owner_raw = owner.0 as isize;
    let (ready_tx, ready_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = ready_tx.send(unsafe { GetCurrentThreadId() });
        let outcome = match action {
            ProductAction::ShortcutTarget => {
                pick_file_with_owner(&[&FILTER_SHORTCUT_TARGET], Some(owner_raw))
            }
            ProductAction::Folder => pick_folder_with_owner(Some(owner_raw)),
            ProductAction::Icon => pick_file_with_owner(&[&FILTER_ICON], Some(owner_raw)),
            ProductAction::ImportJson => pick_file_with_owner(&[&FILTER_JSON], Some(owner_raw)),
            ProductAction::ExportJson => save_file_with_owner(
                "astradock-dialog-fixture.json",
                "json",
                &[&FILTER_JSON],
                Some(owner_raw),
            ),
        };
        let _ = result_tx.send(outcome);
    });
    let thread_id = ready_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|error| format!("dialog worker did not start: {error}"))?;
    let dialog = match wait_for_dialog(thread_id, DIALOG_WAIT) {
        Ok(dialog) => dialog,
        Err(error) => {
            close_thread_windows(thread_id);
            let _ = result_rx.recv_timeout(Duration::from_secs(2));
            let _ = worker.join();
            return Err(error);
        }
    };
    post_command(dialog, IDCANCEL_COMMAND)?;
    let outcome = wait_outcome(&result_rx, dialog, false, OUTCOME_WAIT)?;
    let _ = worker.join();
    Ok(outcome)
}

struct Fixture {
    _temp: tempfile::TempDir,
    dir: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self, String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let dir = temp.path().to_path_buf();
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/windows_settings_dialogs");
        std::fs::copy(source.join("import.json"), dir.join("import.json"))
            .map_err(|error| format!("import.json fixture: {error}"))?;
        std::fs::copy(source.join("program.url"), dir.join("program.url"))
            .map_err(|error| format!("program.url fixture: {error}"))?;
        let windows_dir = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        std::fs::copy(
            windows_dir.join("System32/where.exe"),
            dir.join("program.exe"),
        )
        .map_err(|error| format!("program.exe fixture: {error}"))?;
        std::fs::write(dir.join("sample.png"), PNG_1X1).map_err(|error| error.to_string())?;
        std::fs::write(dir.join("sample.jpg"), JPEG_1X1).map_err(|error| error.to_string())?;
        std::fs::write(dir.join("sample.jpeg"), JPEG_1X1).map_err(|error| error.to_string())?;
        std::fs::write(dir.join("sample.ico"), ICO_1X1).map_err(|error| error.to_string())?;
        std::fs::create_dir(dir.join("folder_target")).map_err(|error| error.to_string())?;
        Ok(Self { _temp: temp, dir })
    }
}

// 1x1 transparent PNG.
const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

// 1x1 JPEG (minimal valid baseline image).
const JPEG_1X1: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
    0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08,
    0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0A, 0x0C, 0x14, 0x0D, 0x0C, 0x0B, 0x0B, 0x0C, 0x19, 0x12,
    0x13, 0x0F, 0x14, 0x1D, 0x1A, 0x1F, 0x1E, 0x1D, 0x1A, 0x1C, 0x1C, 0x20, 0x24, 0x2E, 0x27, 0x20,
    0x22, 0x2C, 0x23, 0x1C, 0x1C, 0x28, 0x37, 0x29, 0x2C, 0x30, 0x31, 0x34, 0x34, 0x34, 0x1F, 0x27,
    0x39, 0x3D, 0x38, 0x32, 0x3C, 0x2E, 0x33, 0x34, 0x32, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01,
    0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00, 0x1F, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04,
    0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x10, 0x00, 0x02, 0x01, 0x03,
    0x03, 0x02, 0x04, 0x03, 0x05, 0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7D, 0x01, 0x02, 0x03, 0x00,
    0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32,
    0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72,
    0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35,
    0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55,
    0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75,
    0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94,
    0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2,
    0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9,
    0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6,
    0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFF, 0xDA,
    0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xFB, 0xD5, 0xFF, 0xD9,
];

// 1x1 ICO containing a 1x1 BMP payload.
const ICO_1X1: &[u8] = &[
    0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x20, 0x00, 0x30, 0x00,
    0x00, 0x00, 0x16, 0x00, 0x00, 0x00, 0x28, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00,
    0x00, 0x00, 0x01, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

fn filter_pairs(filters: &[&FileFilter]) -> Vec<(String, String)> {
    filters
        .iter()
        .filter_map(|filter| {
            filter
                .pattern()
                .map(|pattern| (filter.label.to_string(), pattern))
        })
        .collect()
}

#[test]
#[ignore = "opens real Windows file dialogs; run explicitly with --ignored"]
fn real_settings_dialogs_cancel_through_the_product_wrapper() {
    let _guard = dialog_guard();
    let owner = OwnerWindow::create().expect("create hidden owner window");
    for action in [
        ProductAction::ShortcutTarget,
        ProductAction::Folder,
        ProductAction::Icon,
        ProductAction::ImportJson,
        ProductAction::ExportJson,
    ] {
        let outcome = run_product_cancel(owner.0, action).expect("run product dialog");
        assert_eq!(
            outcome,
            PickOutcome::Cancelled,
            "{action:?} must classify a real cancel as Cancelled, not a failure"
        );
    }
}

#[test]
#[ignore = "opens real Windows file dialogs; run explicitly with --ignored"]
fn real_settings_dialogs_select_the_expected_fixture_paths() {
    let _guard = dialog_guard();
    let fixture = Fixture::new().expect("build temporary fixture directory");
    let owner = OwnerWindow::create().expect("create hidden owner window");
    let folder = fixture.dir.as_path();

    let shortcut = run_direct(
        owner.0,
        DirectKind::OpenFile,
        Some(folder),
        Some("program.exe"),
        None,
        &filter_pairs(&[&FILTER_SHORTCUT_TARGET]),
        true,
    )
    .expect("shortcut-target dialog");
    assert_eq!(
        shortcut,
        DirectOutcome::Picked(folder.join("program.exe")),
        "program/shortcut filter must accept an .exe"
    );

    let shortcut_url = run_direct(
        owner.0,
        DirectKind::OpenFile,
        Some(folder),
        Some("program.url"),
        None,
        &filter_pairs(&[&FILTER_SHORTCUT_TARGET]),
        true,
    )
    .expect("shortcut-target .url dialog");
    assert_eq!(
        shortcut_url,
        DirectOutcome::Picked(folder.join("program.url")),
        "program/shortcut filter must accept a .url"
    );

    for name in ["sample.png", "sample.jpg", "sample.jpeg", "sample.ico"] {
        let picked = run_direct(
            owner.0,
            DirectKind::OpenFile,
            Some(folder),
            Some(name),
            None,
            &filter_pairs(&[&FILTER_ICON]),
            true,
        )
        .unwrap_or_else(|error| panic!("{name} dialog: {error}"));
        assert_eq!(
            picked,
            DirectOutcome::Picked(folder.join(name)),
            "icon filter must accept {name}"
        );
    }

    let import = run_direct(
        owner.0,
        DirectKind::OpenFile,
        Some(folder),
        Some("import.json"),
        None,
        &filter_pairs(&[&FILTER_JSON]),
        true,
    )
    .expect("import JSON dialog");
    assert_eq!(import, DirectOutcome::Picked(folder.join("import.json")));

    let export = run_direct(
        owner.0,
        DirectKind::SaveFile,
        Some(folder),
        Some("export.json"),
        Some("json"),
        &filter_pairs(&[&FILTER_JSON]),
        true,
    )
    .expect("export JSON save dialog");
    assert_eq!(
        export,
        DirectOutcome::Picked(folder.join("export.json")),
        "save-as must return the fixture path without writing it"
    );
    assert!(
        !folder.join("export.json").exists(),
        "the save dialog itself must not create the chosen file"
    );

    let folder_pick = run_direct(
        owner.0,
        DirectKind::OpenFolder,
        Some(&folder.join("folder_target")),
        None,
        None,
        &[],
        true,
    )
    .expect("folder dialog");
    assert_eq!(
        folder_pick,
        DirectOutcome::Picked(folder.join("folder_target")),
        "folder picker must return the fixture directory"
    );
}

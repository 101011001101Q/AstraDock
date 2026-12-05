//! F26 的 Win32 进程快照后端（只读、只取候选的完整镜像路径）。
//!
//! # 一次快照做什么
//!
//! 1. `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` 取全表 PID + 映像名（一次遍历）；
//! 2. 只对**命中候选 basename** 的进程用 `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`
//!    + `QueryFullProcessImageNameW` 读完整路径。
//!
//! 不读取命令行、不读环境变量、不记录任何路径日志、不终止进程、不返回未命中的
//! 进程——候选之外的进程信息根本不出这个函数。
//!
//! # 读不到路径不是失败
//!
//! 受保护进程 / 已退出的进程 / 拒绝访问都会让 `QueryFullProcessImageNameW` 失败。
//! 那条记录以 `image_path = None` 返回，由纯逻辑判成"无法确认"。把它当成整次
//! 快照失败会让一个受保护进程把整屏的运行提示全部熄灭——那正是 F26 明令禁止的
//! "无法确认冒充未运行"。
//!
//! # 句柄
//!
//! 快照句柄与每个进程句柄都用 RAII 守卫，提前返回不会泄漏内核句柄。

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
    TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::process_snapshot::{
    normalize_image_path, ProcessSnapshot, ProcessSnapshotBackend, SnapshotEntry, SnapshotFailure,
    SnapshotFailureCode, SnapshotResult,
};

/// 单次查询的路径缓冲上限（Windows 路径理论上限远小于此）。
const MAX_PATH_UNITS: usize = 32_768;

/// 快照句柄守卫：任何提前返回都不会泄漏内核句柄。
struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // 关闭失败无从补救，也不值得打断采样。
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// 真实的 Windows 进程采样后端。
#[derive(Debug, Default)]
pub struct Win32ProcessBackend;

impl Win32ProcessBackend {
    /// 构造。
    pub fn new() -> Self {
        Self
    }
}

impl ProcessSnapshotBackend for Win32ProcessBackend {
    fn snapshot(&mut self, wanted: &[String]) -> SnapshotResult {
        if wanted.is_empty() {
            return SnapshotResult::Ok(ProcessSnapshot::default());
        }
        match collect_entries(wanted) {
            Ok(entries) => SnapshotResult::Ok(ProcessSnapshot { entries }),
            Err(code) => SnapshotResult::Failed(SnapshotFailure { code }),
        }
    }
}

fn collect_entries(wanted: &[String]) -> Result<Vec<SnapshotEntry>, SnapshotFailureCode> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .map_err(|_| SnapshotFailureCode::Snapshot)?;
    let _guard = HandleGuard(snapshot);

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    // 第一项：空表属正常情况（不是错误）。
    let mut has_entry = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();

    let mut out: Vec<SnapshotEntry> = Vec::new();
    while has_entry {
        let basename = wide_to_string(&entry.szExeFile).to_lowercase();
        let pid = entry.th32ProcessID;

        if !basename.is_empty()
            && pid != 0
            && wanted
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(&basename))
        {
            out.push(SnapshotEntry {
                pid,
                basename,
                image_path: read_image_path(pid),
            });
        }

        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        has_entry = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }

    Ok(out)
}

/// 读某 PID 的完整镜像路径。失败返回 None（受保护 / 已退出 / 拒绝访问）。
fn read_image_path(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let _guard = HandleGuard(process);

    let mut buffer = vec![0u16; MAX_PATH_UNITS];
    let mut size = MAX_PATH_UNITS as u32;
    unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut size)
    }
    .ok()?;

    let used = (size as usize).min(buffer.len());
    let path = wide_to_string(&buffer[..used]);
    if path.is_empty() {
        None
    } else {
        Some(normalize_image_path(&path))
    }
}

/// 定长 UTF-16 缓冲 → String，遇到 NUL 截断。
fn wide_to_string(units: &[u16]) -> String {
    let len = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..len])
}

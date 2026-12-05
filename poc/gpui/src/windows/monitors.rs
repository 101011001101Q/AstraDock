//! 显示器枚举与目标选择。
//!
//! 纯逻辑部分（`select_targets`）可单测：给定一组显示器与选择模式，
//! 返回要建窗口的下标。Win32 部分只读取，不改任何显示器设置。

use crate::windows::desktop_layer::MonitorRect;

/// 一块已连接的显示器（全部为物理像素，虚拟桌面坐标）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorTarget {
    /// `\\?\DISPLAY1` 这类设备名，用作实例标识。
    pub device: String,
    pub rect: MonitorRect,
    pub work: MonitorRect,
    pub dpi: u32,
    pub primary: bool,
}

impl MonitorTarget {
    /// 该显示器的缩放系数。
    pub fn scale(&self) -> f32 {
        if self.dpi == 0 {
            1.0
        } else {
            self.dpi as f32 / 96.0
        }
    }

    /// 实例标识：设备名 + 矩形。同一设备换分辨率会换标识，
    /// 避免把旧几何当成新屏的。
    pub fn instance_id(&self) -> String {
        format!(
            "{}@{}x{}@{},{}",
            self.device.rsplit('\\').next().unwrap_or(&self.device),
            self.rect.width(),
            self.rect.height(),
            self.rect.left,
            self.rect.top
        )
    }
}

/// 建窗目标选择。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenSelection {
    /// 只在主屏建一个。
    Primary,
    /// 每个已连接屏各建一个。
    All,
}

impl ScreenSelection {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" | "every" | "multi" => Self::All,
            _ => Self::Primary,
        }
    }
}

/// 指针/坐标 (x, y) 落在哪块显示器内。
///
/// 显式 `--x/--y` 定位时必须以此为准：窗口可能在别的 DPI 屏上创建，
/// 目标屏只能由坐标本身决定，不能沿用"主屏"或"创建时所在屏"。
pub fn monitor_at_point(x: i32, y: i32, monitors: &[MonitorTarget]) -> Option<usize> {
    monitors.iter().position(|m| {
        x >= m.rect.left && x < m.rect.right && y >= m.rect.top && y < m.rect.bottom
    })
}

/// 从枚举结果里选出建窗目标的下标。顺序稳定：主屏优先，其余按 x 再按 y。
pub fn select_targets(monitors: &[MonitorTarget], selection: ScreenSelection) -> Vec<usize> {
    if monitors.is_empty() {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..monitors.len()).collect();
    order.sort_by_key(|&i| {
        let m = &monitors[i];
        (!m.primary, m.rect.left, m.rect.top, m.device.clone())
    });
    match selection {
        ScreenSelection::Primary => order.into_iter().take(1).collect(),
        ScreenSelection::All => order,
    }
}

#[cfg(windows)]
pub mod win32 {
    //! 只读枚举。任何失败都返回空表而不是 panic。

    use super::MonitorTarget;
    use crate::windows::desktop_layer::MonitorRect;
    use windows::core::BOOL;
    use windows::Win32::Foundation::{LPARAM, RECT, TRUE};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO,
        MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    struct Ctx {
        out: Vec<MonitorTarget>,
    }

    unsafe extern "system" fn enum_proc(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let ctx = &mut *(data.0 as *mut Ctx);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !unsafe {
            GetMonitorInfoW(
                monitor,
                &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
            )
        }
        .as_bool()
        {
            return TRUE;
        }
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        let name_len = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let device = String::from_utf16_lossy(&info.szDevice[..name_len]);
        let m = info.monitorInfo;
        ctx.out.push(MonitorTarget {
            device,
            rect: MonitorRect {
                left: m.rcMonitor.left,
                top: m.rcMonitor.top,
                right: m.rcMonitor.right,
                bottom: m.rcMonitor.bottom,
            },
            work: MonitorRect {
                left: m.rcWork.left,
                top: m.rcWork.top,
                right: m.rcWork.right,
                bottom: m.rcWork.bottom,
            },
            dpi: dpi_x,
            primary: m.dwFlags & 1 != 0,
        });
        TRUE
    }

    /// 枚举所有已连接显示器。失败返回空表。
    pub fn enumerate() -> Vec<MonitorTarget> {
        let mut ctx = Ctx { out: Vec::new() };
        unsafe {
            let ok = EnumDisplayMonitors(
                None,
                None,
                Some(enum_proc),
                LPARAM(&mut ctx as *mut Ctx as isize),
            );
            if !ok.as_bool() {
                return Vec::new();
            }
        }
        ctx.out
    }

    /// 主屏 DPI（诊断对照用）。
    pub fn primary_dpi() -> Option<u32> {
        unsafe {
            let monitor = MonitorFromPoint(
                windows::Win32::Foundation::POINT { x: 0, y: 0 },
                MONITOR_DEFAULTTOPRIMARY,
            );
            let mut x = 0u32;
            let mut y = 0u32;
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_ok() {
                return Some(x);
            }
        }
        None
    }
}

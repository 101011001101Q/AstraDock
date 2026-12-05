//! 窗口区域的唯一提交入口。
//!
//! 规则（全部可单测）：
//! 1. 只接受与当前帧同代次的几何快照；
//! 2. 空区域一律拒绝（SetWindowRgn 传空区域会让窗口整体不可点）；
//! 3. 同一代次只提交一次，其余帧直接跳过；
//! 4. 成功后 HRGN 所有权移交系统，本进程不得再 DeleteObject；
//!    失败时必须由本进程释放，并如实返回错误。

use crate::geometry::{FrameGeometry, GeometryError};

/// 单次合并的矩形上限，防止异常几何把 GDI 区域做大。
pub const MAX_REGION_RECTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundedRectPx {
    pub left: i32,
    pub top: i32,
    /// 右开边界。
    pub right: i32,
    /// 下开边界。
    pub bottom: i32,
    pub radius: i32,
}

impl RoundedRectPx {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionError {
    /// 窗口句柄此刻无效。
    InvalidWindow,
    /// 没有任何可提交的矩形。
    EmptyRegion,
    /// 帧代次已过期。
    StaleGeneration { expected: u64, found: u64 },
    /// 矩形数量超出上限。
    TooManyRects { count: usize },
    /// Win32 调用失败（仅真实提交路径）。
    Win32 { code: u32, step: &'static str },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Submission {
    FirstSubmit,
    Resubmit,
    SkipUnchanged,
}

/// 区域提交状态：记录"已生效代次"与"已被拒绝的代次"。
///
/// 两个字段合起来表达两条硬约束：
/// 1. 首次提交的代次必须带入，否则首帧会重复写一次同样的区域；
/// 2. 被拒绝的代次不得逐帧重试（窗口尺寸没变就一直在失败）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegionState {
    applied: Option<u64>,
    refused: Option<u64>,
}

impl RegionState {
    /// 显示前已经提交过一帧：首帧不再重复写。
    pub fn already_applied(generation: u64) -> Self {
        Self {
            applied: Some(generation),
            refused: None,
        }
    }

    pub fn applied(&self) -> Option<u64> {
        self.applied
    }

    pub fn refused(&self) -> Option<u64> {
        self.refused
    }

    /// 该代次是否值得再尝试一次。
    pub fn needs_attempt(&self, generation: u64) -> bool {
        self.applied != Some(generation) && self.refused != Some(generation)
    }

    /// 提交成功后调用：记录生效代次，并清掉拒绝标记。
    pub fn adopt(&mut self, generation: u64) {
        self.applied = Some(generation);
        self.refused = None;
    }

    /// 提交失败后调用：同一代次不再重试，直到窗口几何产生新代次。
    pub fn refuse(&mut self, generation: u64) {
        self.refused = Some(generation);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionPlan {
    pub rects: Vec<RoundedRectPx>,
    pub action: Submission,
}

/// 同一份帧快照生成物理像素圆角矩形。绘制用的是同一份 tiles。
pub fn rounded_rects(geom: &FrameGeometry) -> Vec<RoundedRectPx> {
    rounded_rects_offset(geom, (0, 0))
}

/// 客户区坐标 -> 窗口坐标的平移版本。
///
/// SetWindowRgn 的坐标是窗口坐标，而绘制与命中都在客户区坐标。
/// 无边框窗口两者重合（offset 为 0）；有边框时 offset 非零，必须补上，
/// 否则区域会整体错位，出现"看得见点不到"。
pub fn rounded_rects_offset(geom: &FrameGeometry, offset: (i32, i32)) -> Vec<RoundedRectPx> {
    let (ox, oy) = offset;
    geom.tiles
        .iter()
        .map(|tile| RoundedRectPx {
            left: tile.rect.x.round() as i32 + ox,
            top: tile.rect.y.round() as i32 + oy,
            right: tile.rect.right().round() as i32 + ox,
            bottom: tile.rect.bottom().round() as i32 + oy,
            radius: tile.radius.round().max(1.0) as i32,
        })
        .filter(|rect| rect.width() > 0 && rect.height() > 0)
        .collect()
}

/// 纯判定：是否应该提交、提交什么。不触碰 Win32。
pub fn plan_submission(
    geom: &FrameGeometry,
    expected_generation: u64,
    hwnd_valid: bool,
    last_submitted: Option<u64>,
) -> Result<RegionPlan, RegionError> {
    plan_submission_with_offset(
        geom,
        expected_generation,
        hwnd_valid,
        last_submitted,
        (0, 0),
    )
}

/// 与 plan_submission 相同，但把矩形平移到窗口坐标（客户区原点偏移）。
pub fn plan_submission_with_offset(
    geom: &FrameGeometry,
    expected_generation: u64,
    hwnd_valid: bool,
    last_submitted: Option<u64>,
    offset: (i32, i32),
) -> Result<RegionPlan, RegionError> {
    if !hwnd_valid {
        return Err(RegionError::InvalidWindow);
    }
    geom.ensure_generation(expected_generation)
        .map_err(|err| match err {
            GeometryError::StaleGeneration { expected, found } => {
                RegionError::StaleGeneration { expected, found }
            }
            _ => RegionError::InvalidWindow,
        })?;

    let rects = rounded_rects_offset(geom, offset);
    if rects.is_empty() {
        return Err(RegionError::EmptyRegion);
    }
    if rects.len() > MAX_REGION_RECTS {
        return Err(RegionError::TooManyRects {
            count: rects.len(),
        });
    }

    let action = match last_submitted {
        Some(generation) if generation == geom.generation => Submission::SkipUnchanged,
        Some(_) => Submission::Resubmit,
        None => Submission::FirstSubmit,
    };
    Ok(RegionPlan { rects, action })
}

#[cfg(windows)]
pub mod win32 {
    //! Win32 侧：把计划落成 SetWindowRgn。所有权语义见模块文档。

    use super::{plan_submission_with_offset, RegionError, RegionPlan, Submission};
    use crate::geometry::FrameGeometry;
    use windows::Win32::Foundation::{GetLastError, HWND};
    use windows::Win32::Graphics::Gdi::{
        CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, SetWindowRgn, HGDIOBJ, RGN_OR,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RegionReceipt {
        pub action: Submission,
        pub rects: usize,
        pub hwnd: isize,
    }

    pub fn hwnd_from_raw(raw: isize) -> HWND {
        HWND(raw as *mut core::ffi::c_void)
    }

    pub fn hwnd_is_window(raw: isize) -> bool {
        if raw == 0 {
            return false;
        }
        unsafe { IsWindow(Some(hwnd_from_raw(raw))).as_bool() }
    }

    /// 提交窗口区域。返回 Ok(None) 表示同代次已提交、本帧跳过。
    pub fn submit(
        geom: &FrameGeometry,
        hwnd_raw: isize,
        expected_generation: u64,
        last_submitted: Option<u64>,
    ) -> Result<Option<RegionReceipt>, RegionError> {
        let offset = client_origin_offset(hwnd_raw);
        let plan = plan_submission_with_offset(
            geom,
            expected_generation,
            hwnd_is_window(hwnd_raw),
            last_submitted,
            offset,
        )?;
        if plan.action == Submission::SkipUnchanged {
            return Ok(None);
        }
        let hwnd = hwnd_from_raw(hwnd_raw);
        unsafe { apply(hwnd, &plan) }?;
        Ok(Some(RegionReceipt {
            action: plan.action,
            rects: plan.rects.len(),
            hwnd: hwnd_raw,
        }))
    }

    /// 成功后区域归系统所有；失败路径在这里释放自己建的区域。
    unsafe fn apply(hwnd: HWND, plan: &RegionPlan) -> Result<(), RegionError> {
        let combined = CreateRectRgn(0, 0, 0, 0);
        if combined.0.is_null() {
            return Err(RegionError::Win32 {
                code: last_error(),
                step: "CreateRectRgn",
            });
        }

        for rect in &plan.rects {
            let diameter = (rect.radius.saturating_mul(2)).max(1);
            let part = CreateRoundRectRgn(
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                diameter,
                diameter,
            );
            if part.0.is_null() {
                let code = last_error();
                let _ = DeleteObject(HGDIOBJ(combined.0));
                return Err(RegionError::Win32 {
                    code,
                    step: "CreateRoundRectRgn",
                });
            }
            let combined_ok = CombineRgn(Some(combined), Some(combined), Some(part), RGN_OR);
            let _ = DeleteObject(HGDIOBJ(part.0));
            if combined_ok.0 == 0 {
                let code = last_error();
                let _ = DeleteObject(HGDIOBJ(combined.0));
                return Err(RegionError::Win32 {
                    code,
                    step: "CombineRgn",
                });
            }
        }

        let applied = SetWindowRgn(hwnd, Some(combined), true);
        if applied == 0 {
            let code = last_error();
            // 失败：系统没有接手，必须自己释放。
            let _ = DeleteObject(HGDIOBJ(combined.0));
            return Err(RegionError::Win32 {
                code,
                step: "SetWindowRgn",
            });
        }
        // 成功：所有权已移交，禁止再 DeleteObject。
        Ok(())
    }

    /// 客户区原点相对窗口原点的偏移（物理像素）。无边框窗口为 (0, 0)。
    pub fn client_origin_offset(hwnd_raw: isize) -> (i32, i32) {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::ClientToScreen;
        if hwnd_raw == 0 {
            return (0, 0);
        }
        let handle = hwnd_from_raw(hwnd_raw);
        unsafe {
            let mut origin = POINT { x: 0, y: 0 };
            let mut rect = windows::Win32::Foundation::RECT::default();
            if ClientToScreen(handle, &mut origin).as_bool()
                && GetWindowRect(handle, &mut rect).is_ok()
            {
                return (origin.x - rect.left, origin.y - rect.top);
            }
        }
        (0, 0)
    }

    fn last_error() -> u32 {
        unsafe { GetLastError().0 }
    }
}

// ─────────────────────────── Dock 产品路径 ───────────────────────────

/// 诊断日志钩子：主程序启动时安装，把 Win32 路径的细节写进同一份日志。
///
/// 用函数指针而不是直接依赖 main：库层不引入日志实现（spec §4 分层）。
pub static DOCK_DIAG: std::sync::Mutex<Option<fn(&str)>> = std::sync::Mutex::new(None);

/// 安装诊断钩子（只允许设置一次，重复设置覆盖）。
pub fn install_dock_diag(f: fn(&str)) {
    if let Ok(mut slot) = DOCK_DIAG.lock() {
        *slot = Some(f);
    }
}

fn diag(message: &str) {
    if let Ok(slot) = DOCK_DIAG.lock() {
        if let Some(f) = *slot {
            f(message);
        }
    }
}

/// Dock 帧的一块输入矩形（物理像素，窗口坐标）。
///
/// 与 [`RoundedRectPx`] 的区别：这个类型由 `dock::frame` 直接产出，
/// 不经过诊断原型的四块几何；半径由样式契约给出（标准样式 = 半边长 → 圆）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DockRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub radius: i32,
}

/// Dock 区域计划。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockRegionPlan {
    pub rects: Vec<DockRect>,
    pub action: Submission,
    /// 本帧是否为空（空 = 裁到窗口外 1×1，让点击穿透，而不是拒绝提交）。
    pub empty: bool,
}

/// 空终态的落位矩形：裁到窗口外，`SetWindowRgn` 生效后整窗不可点。
///
/// 与现版 1.12.2 一致（`CreateRectRgn(-10,-10,-9,-9)`）：语义是「当前没有可点图标」，
/// **不是**「不设裁剪」（那会让看不见的窗口挡住桌面）。
pub const EMPTY_REGION_RECT: DockRect = DockRect { left: -10, top: -10, right: -9, bottom: -9, radius: 0 };

/// 纯判定：Dock 帧的矩形 → 是否提交、提交什么。不触碰 Win32。
pub fn plan_dock_submission(
    rects: &[DockRect],
    generation: u64,
    hwnd_valid: bool,
    last_submitted: Option<u64>,
) -> Result<DockRegionPlan, RegionError> {
    if !hwnd_valid {
        return Err(RegionError::InvalidWindow);
    }
    let action = match last_submitted {
        Some(g) if g == generation => Submission::SkipUnchanged,
        Some(_) => Submission::Resubmit,
        None => Submission::FirstSubmit,
    };
    if rects.is_empty() {
        return Ok(DockRegionPlan { rects: vec![EMPTY_REGION_RECT], action, empty: true });
    }
    if rects.len() > MAX_REGION_RECTS {
        return Err(RegionError::TooManyRects { count: rects.len() });
    }
    for r in rects {
        if r.right <= r.left || r.bottom <= r.top {
            return Err(RegionError::Win32 { code: 0, step: "degenerate-rect" });
        }
    }
    Ok(DockRegionPlan { rects: rects.to_vec(), action, empty: false })
}

#[cfg(windows)]
pub mod dock_win32 {
    //! Dock 路径的 SetWindowRgn 提交。空区域在这里**不是**错误。

    use super::{plan_dock_submission, DockRect, DockRegionPlan, RegionError, Submission};
    use windows::Win32::Foundation::{GetLastError, HWND};
    use windows::Win32::Graphics::Gdi::{
        CombineRgn, CreateRoundRectRgn, DeleteObject, HRGN, SetWindowRgn, HGDIOBJ, RGN_OR,
    };
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct DockReceipt {
        pub action: Submission,
        pub rects: usize,
        pub empty: bool,
        pub hwnd: isize,
    }

    fn handle(raw: isize) -> HWND {
        HWND(raw as *mut core::ffi::c_void)
    }

    pub fn hwnd_is_window(raw: isize) -> bool {
        if raw == 0 {
            return false;
        }
        unsafe { IsWindow(Some(handle(raw))).as_bool() }
    }

    fn last_error() -> u32 {
        unsafe { GetLastError().0 }
    }

    /// 提交一帧的 Dock 区域。返回 Ok(None) 表示同代次已提交、本帧跳过。
    pub fn submit(
        rects: &[DockRect],
        hwnd_raw: isize,
        generation: u64,
        last_submitted: Option<u64>,
        offset: (i32, i32),
    ) -> Result<Option<DockReceipt>, RegionError> {
        let plan = plan_dock_submission(rects, generation, hwnd_is_window(hwnd_raw), last_submitted)?;
        if plan.action == Submission::SkipUnchanged {
            return Ok(None);
        }
        unsafe { apply(handle(hwnd_raw), &plan, offset) }?;
        Ok(Some(DockReceipt {
            action: plan.action,
            rects: plan.rects.len(),
            empty: plan.empty,
            hwnd: hwnd_raw,
        }))
    }

    /// 建一块圆角矩形区域。GDI 的椭圆参数是**宽高**（不是半径）。
    fn make_rect(rect: &DockRect, offset: (i32, i32)) -> HRGN {
        let (ew, eh) = if rect.radius > 0 {
            let d = rect.radius.saturating_mul(2).max(1);
            (d, d)
        } else {
            (1, 1)
        };
        unsafe {
            CreateRoundRectRgn(
                rect.left + offset.0,
                rect.top + offset.1,
                rect.right + offset.0,
                rect.bottom + offset.1,
                ew,
                eh,
            )
        }
    }

    unsafe fn apply(hwnd: HWND, plan: &DockRegionPlan, offset: (i32, i32)) -> Result<(), RegionError> {
        // 用**第一块**直接做种，再逐块 RGN_OR 合并。
        //
        // 早期实现从 `CreateRectRgn(0,0,0,0)` 的空区域起步，实测首屏
        // `CombineRgn` 返回 ERROR(0) —— 空目标区与源区做 OR 未按预期返回
        // 简单区域，于是首帧区域被拒、窗口保持隐藏（fail-closed）。
        // 用第一块做种既少一次合并，也绕开这条未文档化路径。
        let mut iter = plan.rects.iter();
        let Some(first) = iter.next() else {
            return Err(RegionError::EmptyRegion);
        };
        let combined = make_rect(first, offset);
        if combined.0.is_null() {
            return Err(RegionError::Win32 { code: last_error(), step: "CreateRoundRectRgn(first)" });
        }
        super::diag(&format!(
            "dock region: {} rects, first=({},{},{},{}) r={} offset={:?}",
            plan.rects.len(), first.left, first.top, first.right, first.bottom, first.radius, offset
        ));
        for rect in iter {
            let part = make_rect(rect, offset);
            if part.0.is_null() {
                let code = last_error();
                let _ = DeleteObject(HGDIOBJ(combined.0));
                return Err(RegionError::Win32 { code, step: "CreateRoundRectRgn" });
            }
            // RGN_OR 需要**两个**源区域；只给一个（另一个 NULL）在 Win32 里是未定义行为，
            // 实测返回 ERROR_INVALID_HANDLE(6) 且区域始终为空，窗口因此永不显示。
            // 用「目标同时作为源 1」的合法形式逐块合并。
            let ok = CombineRgn(Some(combined), Some(combined), Some(part), RGN_OR);
            let code_now = last_error();
            let _ = DeleteObject(HGDIOBJ(part.0));
            if ok.0 == 0 {
                super::diag(&format!("dock region: CombineRgn failed ok={} err={code_now} part=0x{:X} rect=({},{},{},{})", ok.0, part.0 as isize, rect.left, rect.top, rect.right, rect.bottom));
                let code = code_now;
                let _ = DeleteObject(HGDIOBJ(combined.0));
                return Err(RegionError::Win32 { code, step: "CombineRgn" });
            }
        }
        // SetWindowRgn 成功后区域归系统所有；失败时我们仍持有它，必须释放。
        if SetWindowRgn(hwnd, Some(combined), true) == 0 {
            let code = last_error();
            let _ = DeleteObject(HGDIOBJ(combined.0));
            return Err(RegionError::Win32 { code, step: "SetWindowRgn" });
        }
        Ok(())
    }
}
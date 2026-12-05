//! 标准样式 Dock 的**非交互装饰层**（底座）。
//!
//! # 为什么需要独立一层
//!
//! 窗口区域（`SetWindowRgn`）是「可见」与「可点」的同一个边界：区域外的像素一律不绘制，
//! 区域内的像素一律接收点击。把底座并进 Dock 的交互区域，就会让它覆盖的空白也拦住桌面点击；
//! 把底座排除在区域外，它又根本画不出来。**这两件事不能靠调参数调和**，只能分层。
//!
//! F06 / F24 要求「底座可见」且「透明空隙继续放行桌面点击」「装饰不扩大点击范围」，
//! 因此底座必须画在一个**永不接收输入**的独立窗口上：
//!
//! - `WS_EX_TRANSPARENT`：命中测试直接穿过（配合 `WM_NCHITTEST -> HTTRANSPARENT` 双保险）；
//! - `WS_EX_NOACTIVATE`：点击/唤起都不抢焦点；
//! - `WS_EX_LAYERED` + `UpdateLayeredWindow`：按像素 alpha 混合，
//!   底座圆角之外的像素 alpha = 0，桌面透过来，**不做色键**（色键会把同色像素一起挖掉）。
//!
//! 正常模式下将装饰窗挂到 Progman。快捷唤出时用独立置顶装饰窗，
//! 紧随 Dock 窗口的层序。隐藏或退出时销毁。
//!
//! # 与 Dock 交互区域的关系
//!
//! **完全独立**。图标与拖拽条仍然走 Dock 自己的交互区域（可点、可拖）；
//! 底座这一层只负责「看得见」，不参与任何命中、不参与任何手势。
//!
//! # 坐标
//!
//! 全部是**屏幕物理像素**（与 `MonitorRect`/`PxRect` 同域）；内部再换算成
//! Progman 客户区坐标给桌面子窗口定位。临时置顶装饰窗直接使用屏幕坐标。

use windows::{
    core::{w, Error, Result},
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, POINT},
        Graphics::Gdi::{
            BeginPaint, ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC,
            DeleteObject, EndPaint, GetDC, ReleaseDC, SelectObject, BITMAPINFO, BI_RGB,
            DIB_RGB_COLORS, HBITMAP, HGDIOBJ, PAINTSTRUCT,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{
            HiDpi::{
                SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, GetParent,
                GetWindowLongPtrW, GetWindowThreadProcessId, RegisterClassW,
                SetParent, SetWindowLongPtrW, SetWindowPos, GWL_STYLE, HTTRANSPARENT, HWND_TOPMOST,
                MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, WM_ERASEBKGND,
                WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS,
                WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
                WS_POPUP,
            },
        },
    },
};

const CLASS: windows::core::PCWSTR = w!("AstraDock.Gpui.DecorOverlay");

/// 一块底座色块的描述（屏幕物理像素）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecorStrip {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    /// 圆角比例（0..=0.5，相对短边）。0.5 = 两端半圆的胶囊。
    pub corner_ratio: f64,
    /// 不透明度 0..=1（已含 Dock 整体展开进度）。
    pub opacity: f64,
    /// 内侧描边的物理像素宽度，来自 Dock 客户区 DPI。
    pub stroke_px: f64,
}

impl DecorStrip {
    fn width(&self) -> i32 {
        self.right - self.left
    }
    fn height(&self) -> i32 {
        self.bottom - self.top
    }
    fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0 || !(self.opacity > 0.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Placement {
    Desktop { parent: HWND, dock: Option<HWND> },
    Raised(HWND),
}

/// 装饰层，随 Dock 挂在桌面或临时放到置顶 Dock 后方。
#[derive(Default)]
pub struct DecorOverlay {
    placement: Option<Placement>,
    child: HWND,
    /// 上次提交的条带与原点；一致就不重绘（避免每帧 UpdateLayeredWindow）。
    cache: Option<(Vec<DecorStrip>, (i32, i32), u32)>,
}

impl DecorOverlay {
    /// 提交一批底面色块（屏幕物理像素）。空批次等价于 `clear`。
    ///
    /// `color` 是 0x00RRGGBB 形式的不透明基色；透明度来自每条 `DecorStrip::opacity`。
    pub fn update(&mut self, desktop_parent: HWND, strips: &[DecorStrip], color: u32) -> Result<()> {
        self.update_placement(Placement::Desktop { parent: desktop_parent, dock: None }, strips, color)
    }

    pub fn update_behind_dock(
        &mut self, desktop_parent: HWND, dock: HWND, strips: &[DecorStrip], color: u32,
    ) -> Result<()> {
        self.update_placement(Placement::Desktop { parent: desktop_parent, dock: Some(dock) }, strips, color)
    }

    pub fn update_raised(&mut self, dock: HWND, strips: &[DecorStrip], color: u32) -> Result<()> {
        self.update_placement(Placement::Raised(dock), strips, color)
    }

    fn update_placement(&mut self, placement: Placement, strips: &[DecorStrip], color: u32) -> Result<()> {
        let result = (|| {
            let visible: Vec<DecorStrip> =
                strips.iter().copied().filter(|s| !s.is_empty()).collect();
            if visible.is_empty() {
                self.clear();
                return Ok(());
            }
            match placement {
                Placement::Desktop { parent, .. } if !is_progman(parent) => {
                    return Err(Error::new(E_INVALIDARG, "decor overlay parent is not Progman"));
                }
                Placement::Desktop { parent, dock: Some(dock) }
                    if !is_owned_by_current_thread(dock) || unsafe { GetParent(dock) }.ok() != Some(parent) =>
                {
                    return Err(Error::new(E_INVALIDARG, "decor overlay requires its own desktop Dock"));
                }
                Placement::Raised(dock) if !is_owned_by_current_thread(dock)
                    || !crate::windows::summon::win32::topmost(dock.0 as isize) =>
                {
                    return Err(Error::new(E_INVALIDARG, "decor overlay requires its own raised Dock"));
                }
                _ => {}
            }
            self.apply(placement, &visible, color)
        })();
        if result.is_err() {
            self.clear();
        }
        result
    }

    /// 关闭装饰层。幂等；退出、切屏、隐藏样式都走这里。
    pub fn clear(&mut self) {
        if !self.child.0.is_null() && is_owned_by_current_thread(self.child) {
            let _ = unsafe { DestroyWindow(self.child) };
        }
        self.child = HWND::default();
        self.placement = None;
        self.cache = None;
    }

    /// 当前是否持有一个存活子窗口（供自检/日志）。
    pub fn is_active(&self) -> bool {
        !self.child.0.is_null() && is_owned_by_current_thread(self.child)
    }

    /// 当前子窗口句柄（供集成测试核对父链/样式/可见性）。未创建时为 null。
    pub fn window(&self) -> Option<HWND> {
        (!self.child.0.is_null()).then_some(self.child)
    }

    fn apply(&mut self, placement: Placement, strips: &[DecorStrip], color: u32) -> Result<()> {
        let _dpi = PhysicalCoordinates::enter()?;
        let mut origin = POINT::default();
        let (parent, insert_after, z_order) = match placement {
            Placement::Desktop { parent, dock } => {
                if !unsafe { ClientToScreen(parent, &mut origin) }.as_bool() {
                    return Err(Error::new(E_FAIL, "decor overlay cannot measure desktop origin"));
                }
                if let Some(dock) = dock {
                    (Some(parent), dock, Default::default())
                } else {
                    (Some(parent), HWND_TOPMOST, SWP_NOZORDER)
                }
            }
            Placement::Raised(dock) => (None, dock, Default::default()),
        };

        // 子窗口只要盖住这些条带的并集：整屏 DIB 在大屏上（5120x1600）每帧几十 MB，
        // 而底座通常只有几百像素宽。
        let bbox = union_of(strips)?;
        let width = bbox.2;
        let height = bbox.3;
        if width <= 0 || height <= 0 {
            self.clear();
            return Ok(());
        }
        let child_x = bbox.0.checked_sub(origin.x).ok_or_else(overflow)?;
        let child_y = bbox.1.checked_sub(origin.y).ok_or_else(overflow)?;

        if self.placement != Some(placement) || !self.is_active() {
            self.clear();
            self.child = create_overlay(parent)?;
            self.placement = Some(placement);
        }
        if self.cache.as_ref().is_some_and(|(cached, cached_origin, cached_color)| {
            cached == strips && *cached_origin == (child_x, child_y) && *cached_color == color
        }) {
            return Ok(());
        }

        // 定位与尺寸（父客户区坐标；Progman 客户区左上即虚拟桌面左上，但一律用回读值）。
        // SWP_SHOWWINDOW 不能省：CreateWindowExW 没带 WS_VISIBLE，缺了它窗口只是
        // "摆好但永远不可见"——区域正确、句柄有效，屏幕上却什么都没有。
        unsafe {
            SetWindowPos(
                self.child,
                Some(insert_after),
                child_x,
                child_y,
                width,
                height,
                SWP_NOACTIVATE | z_order | SWP_SHOWWINDOW,
            )?;
        }

        paint(self.child, strips, bbox, POINT { x: child_x, y: child_y }, color)?;
        self.cache = Some((strips.to_vec(), (child_x, child_y), color));
        Ok(())
    }
}

impl Drop for DecorOverlay {
    fn drop(&mut self) {
        self.clear();
    }
}

fn create_overlay(parent: Option<HWND>) -> Result<HWND> {
    let instance = register_class()?;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
                | if parent.is_none() { WS_EX_TOPMOST } else { Default::default() },
            CLASS,
            w!(""),
            WS_POPUP | WS_CLIPSIBLINGS,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )?
    };
    let Some(parent) = parent else { return Ok(hwnd); };
    unsafe {
        let before = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let child = (before & !(WS_POPUP.0 as isize)) | WS_CHILD.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, child);
        if GetWindowLongPtrW(hwnd, GWL_STYLE) != child {
            let _ = DestroyWindow(hwnd);
            return Err(Error::new(E_FAIL, "decor overlay child style did not take effect"));
        }
        // 先隐藏创建、再挂父；空的前父是正常的，以父链回读为准。
        let attached = SetParent(hwnd, Some(parent));
        if GetParent(hwnd).ok() != Some(parent) {
            let _ = DestroyWindow(hwnd);
            return Err(attached.err().unwrap_or_else(|| {
                Error::new(E_FAIL, "decor overlay parent did not take effect")
            }));
        }
        // **绝不在这里调用 SetLayeredWindowAttributes。**
        // MSDN（UpdateLayeredWindow / SetLayeredWindowAttributes）：一旦对某窗口调用过
        // SetLayeredWindowAttributes，该窗口就进入 LWA_ALPHA / LWA_COLORKEY 模式，
        // 之后 UpdateLayeredWindow 必然失败并返回 ERROR_INVALID_PARAMETER（0x80070057）。
        // 本模块曾因这句"兜底"导致整层完全画不出来 —— 这两个 API 互斥，只能用其一。
    }
    Ok(hwnd)
}


/// 把条带画进一个 32 位 DIB 并按像素 alpha 混合到屏幕。
fn paint(
    child: HWND,
    strips: &[DecorStrip],
    bounds: (i32, i32, i32, i32),
    destination: POINT,
    color: u32,
) -> Result<()> {
    use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION};
    use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

    let (screen_x, screen_y, width, height) = bounds;
    let pixels = render_argb(strips, screen_x, screen_y, width, height, color);

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.0.is_null() {
            return Err(Error::new(E_FAIL, "decor overlay cannot get screen DC"));
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.0.is_null() {
            let _ = ReleaseDC(None, screen_dc);
            return Err(Error::new(E_FAIL, "decor overlay cannot get memory DC"));
        }

        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height; // top-down
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let bitmap: HBITMAP = CreateDIBSection(
            Some(mem_dc),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .map_err(|e| {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            e
        })?;

        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return Err(Error::new(E_FAIL, "decor overlay DIB has no pixels"));
        }
        core::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());

        let previous = SelectObject(mem_dc, HGDIOBJ(bitmap.0));
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let size = windows::Win32::Foundation::SIZE { cx: width, cy: height };
        let source = POINT { x: 0, y: 0 };
        let updated = UpdateLayeredWindow(
            child,
            Some(screen_dc),
            Some(&destination),
            Some(&size),
            Some(mem_dc),
            Some(&source),
            windows::Win32::Foundation::COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        let _ = SelectObject(mem_dc, previous);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        updated.map(|_| ()).map_err(|e| {
            Error::new(e.code(), "decor overlay UpdateLayeredWindow failed")
        })
    }
}

/// 生成预乘 BGRA 像素。4×4 超采样抗锯齿，圆角外 alpha = 0。
fn render_argb(
    strips: &[DecorStrip],
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
    color: u32,
) -> Vec<u8> {
    const SAMPLES: i32 = 4;
    let mut out = vec![0u8; (width as usize) * (height as usize) * 4];
    let r = ((color >> 16) & 0xFF) as f64;
    let g = ((color >> 8) & 0xFF) as f64;
    let b = (color & 0xFF) as f64;
    let total = f64::from(SAMPLES * SAMPLES);

    for strip in strips.iter().copied().filter(|s| !s.is_empty()) {
        let l = strip.left - origin_x;
        let t = strip.top - origin_y;
        let w = strip.width();
        let h = strip.height();
        let (wf, hf) = (f64::from(w), f64::from(h));
        let radius = wf.min(hf) * strip.corner_ratio.clamp(0.0, 0.5);
        let inset = strip.stroke_px.max(0.0).min(wf.min(hf) / 2.0);
        let inner_radius = (radius - inset).max(0.0);
        let (inner_w, inner_h) = (wf - 2.0 * inset, hf - 2.0 * inset);
        let x0 = l.max(0);
        let y0 = t.max(0);
        let x1 = (l + w).min(width);
        let y1 = (t + h).min(height);
        for y in y0..y1 {
            for x in x0..x1 {
                let mut hits = 0;
                let mut stroke_hits = 0;
                for sy in 0..SAMPLES {
                    for sx in 0..SAMPLES {
                        let px = f64::from(x - l) + (f64::from(sx) + 0.5) / f64::from(SAMPLES);
                        let py = f64::from(y - t) + (f64::from(sy) + 0.5) / f64::from(SAMPLES);
                        if inside_rounded(px, py, wf, hf, radius) {
                            hits += 1;
                            if inset > 0.0 && !inside_rounded(
                                px - inset, py - inset, inner_w, inner_h, inner_radius,
                            ) {
                                stroke_hits += 1;
                            }
                        }
                    }
                }
                if hits == 0 {
                    continue;
                }
                let coverage = f64::from(hits) / total;
                let alpha = (coverage * strip.opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
                if alpha == 0 {
                    continue;
                }
                let index = ((y as usize) * (width as usize) + (x as usize)) * 4;
                let a = alpha as f64 / 255.0;
                // First composite the inset white stroke on the solid fill and
                // then apply surface opacity once (AC_SRC_ALPHA uses premultiplied BGRA).
                let stroke = 0.2 * f64::from(stroke_hits) / f64::from(hits);
                let channel = |color: f64| ((color * (1.0 - stroke) + 255.0 * stroke) * a).round() as u8;
                out[index] = channel(b);
                out[index + 1] = channel(g);
                out[index + 2] = channel(r);
                out[index + 3] = alpha as u8;
            }
        }
    }
    out
}

fn inside_rounded(px: f64, py: f64, w: f64, h: f64, radius: f64) -> bool {
    if px < 0.0 || py < 0.0 || px > w || py > h {
        return false;
    }
    let limit = radius.min(w / 2.0).min(h / 2.0);
    if limit <= 0.0 {
        return true;
    }
    let inner_x = limit;
    let inner_y = limit;
    let cx = px.clamp(inner_x, w - inner_x);
    let cy = py.clamp(inner_y, h - inner_y);
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy <= limit * limit
}

#[cfg(test)]
mod raster_tests {
    use super::*;

    #[test]
    fn inset_stroke_uses_physical_dpi_without_increasing_surface_alpha() {
        let mut strip = DecorStrip {
            left: 0, top: 0, right: 20, bottom: 10,
            corner_ratio: 0.5, opacity: 0.5, stroke_px: 1.0,
        };
        let pixel = |image: &[u8], x: usize, y: usize| -> [u8; 4] {
            let index = (y * 20 + x) * 4;
            image[index..index + 4].try_into().unwrap()
        };
        let normal = render_argb(&[strip], 0, 0, 20, 10, 0x001C_1F28);
        assert_eq!(pixel(&normal, 10, 0), [42, 38, 37, 128]);
        assert_eq!(pixel(&normal, 10, 1), [20, 16, 14, 128]);
        assert_eq!(pixel(&normal, 0, 0), [0; 4]);

        strip.stroke_px = 1.5;
        let scaled = render_argb(&[strip], 0, 0, 20, 10, 0x001C_1F28);
        assert_eq!(pixel(&scaled, 10, 0), pixel(&normal, 10, 0));
        assert_eq!(pixel(&scaled, 10, 1), [31, 27, 25, 128]);
        assert_eq!(pixel(&scaled, 10, 2), pixel(&normal, 10, 1));
    }
}

fn union_of(strips: &[DecorStrip]) -> Result<(i32, i32, i32, i32)> {
    let mut left = i32::MAX;
    let mut top = i32::MAX;
    let mut right = i32::MIN;
    let mut bottom = i32::MIN;
    for strip in strips {
        left = left.min(strip.left);
        top = top.min(strip.top);
        right = right.max(strip.right);
        bottom = bottom.max(strip.bottom);
    }
    if right <= left || bottom <= top {
        return Ok((0, 0, 0, 0));
    }
    let width = right.checked_sub(left).ok_or_else(overflow)?;
    let height = bottom.checked_sub(top).ok_or_else(overflow)?;
    if width <= 0 || height <= 0 {
        return Ok((0, 0, 0, 0));
    }
    Ok((left, top, width, height))
}

fn overflow() -> Error {
    Error::new(E_INVALIDARG, "decor overlay rectangle exceeds the Win32 range")
}

fn is_progman(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut name = [0u16; 16];
    let len = unsafe { GetClassNameW(hwnd, &mut name) };
    len > 0 && name[..len as usize].iter().copied().eq("Progman".encode_utf16())
}

fn is_owned_by_current_thread(hwnd: HWND) -> bool {
    unsafe { GetWindowThreadProcessId(hwnd, None) == GetCurrentThreadId() }
}

struct PhysicalCoordinates(DPI_AWARENESS_CONTEXT);

impl PhysicalCoordinates {
    fn enter() -> Result<Self> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.0.is_null() {
            Err(Error::from_win32())
        } else {
            Ok(Self(previous))
        }
    }
}

impl Drop for PhysicalCoordinates {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

fn register_class() -> Result<HINSTANCE> {
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        lpszClassName: CLASS,
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        let error = Error::from_win32();
        if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(error);
        }
    }
    Ok(instance)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wp: windows::Win32::Foundation::WPARAM,
    lp: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    match message {
        // 双保险：即使 WS_EX_TRANSPARENT 因某些合成路径失效，命中测试也直接穿过。
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // 内容由 UpdateLayeredWindow 提供；这里只把 paint 消息吃掉，
            // 让 BeginPaint/EndPaint 成对、不留下未验证区域。
            let mut paint = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut paint);
            if !hdc.0.is_null() {
                let _ = EndPaint(hwnd, &paint);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

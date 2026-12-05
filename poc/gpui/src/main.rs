//! AstraDock GPUI 桌面窗口原型（任务 1-3）。
//!
//! 启动分两段，因为 GPUI 0.2.2 的 Windows 后端在 WM_SIZE / WM_MOVE 里
//! 通过 AsyncApp::update_window 回写平台尺寸；若在 open_window 的 build_root
//! 闭包里同步 SetWindowPos，那条消息会在 App 已被借用、窗口尚未插入时触发，
//! 更新被吞掉。
//!
//! 1. build_root 只创建隐藏实例并捕获 HWND；
//! 2. open_window 返回后，定位 / 样式 / 区域 / 桌面层挂载 / 显示全部排进
//!    foreground executor 任务，此时 App 未被借用。
//!
//! 任务 3 追加：`--mode aboveIcons|none` 与 `--screens primary|all`。
//! 每个选中显示器一个窗口，各自按该屏 DPI / 负原点规划几何；挂载后**重读**
//! 窗口几何与 GPUI 缓存，不一致即安全失败并清理，绝不以普通顶层或置顶兜底。
//!
//! 合法模式只有两种：`aboveIcons`（挂到桌面层，图标之上、普通应用之下）与
//! `none`（默认，不挂载的纯顶层诊断基线）。旧的 `belowIcons` 已按开发者验收
//! 移除：显式传入会以 exit 2 报错退出，绝不悄悄降级成普通顶层；将来读取配置
//! 里的历史值时按 aboveIcons 运行并记录兼容。
//!
//! 任务 4 追加：`--hotkey` 登记固定的 Ctrl+Alt+F10 诊断热键，把指针所在**整块
//! 屏**的 Dock 无激活地临时置顶，并在再次按键 / 10 秒 / 点自身图块 / 外点 /
//! 切屏 / 失效 / 退出时恢复。外点只观察（WindowFromPoint 判据），不吞截。
//!
//! 不接真实配置。

#![windows_subsystem = "windows"]

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use astradock_gpui_prototype::geometry::{
    dock_layout, generation_for, viewport_matches, FrameGeometry, PointF, RectF, EXIT_TILE_ID,
};
use astradock_gpui_prototype::windows::desktop_layer::{self, DesktopLayerMode, ModeArg};
use astradock_gpui_prototype::windows::input_region;
use astradock_gpui_prototype::windows::monitors::{
    monitor_at_point, select_targets, MonitorTarget, ScreenSelection,
};
use astradock_gpui_prototype::windows::summon::{self, SummonEvent, SummonState};
use gpui::{
    canvas, div, point, prelude::*, px, quad, rgb, size, transparent_black, App, Application,
    AsyncApp, BorderStyle, Bounds, Context, Corners, Edges, MouseButton, MouseDownEvent,
    PathBuilder, TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions,
};
use raw_window_handle::HasWindowHandle;

mod dock_app;
mod product_app;

const TILE_COLORS: [u32; 4] = [0x4DA3FF, 0x55C28A, 0xE0A94F, 0xE05A5A];

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

/// 非零退出码：0=正常，1=启动/召出失败，2=无效参数。
static EXIT_CODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

fn set_exit_code(code: i32) {
    EXIT_CODE.store(code, std::sync::atomic::Ordering::SeqCst);
}

/// 点到自己图块时置位，由召出循环消费（用来触发恢复）。
static OWN_TILE_PRESSED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 临时唤出（抬升 / 恢复）期间置位：几何与裁剪一律冻结。
///
/// 实测（DISPLAY2，250%）：窗口摘下桌面层并转成 popup 后，Windows 会在若干帧里
/// 把**窗口矩形与客户区一起**放大成 1917×500 / 1885×481，随后回落到
/// 1150×300 / 1128×281。GPUI 的 bounds 也跟着跳。那不是可用布局——提交它
/// 就会画出越界的帧与区域。所以整个迁移期间保持原帧和原区域不动。
static SUMMON_HOLD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn init_log() {
    let path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("gpui-prototype.log")))
        .unwrap_or_else(|| PathBuf::from("gpui-prototype.log"));
    open_log(&path);
}

fn open_log(path: &std::path::Path) {
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        if let Ok(mut guard) = LOG.lock() {
            *guard = Some(file);
        }
    }
    log_line(&format!("log file: {}", path.display()));
}

fn log_directory() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("local.we-dock.poc").join("logs"))
        .unwrap_or_else(std::env::temp_dir)
}

pub(crate) fn log_line(message: &str) {
    eprintln!("[gpui-prototype] {message}");
    if let Ok(mut guard) = LOG.lock() {
        if let Some(file) = guard.as_mut() {
            let _ = writeln!(file, "[gpui-prototype] {message}");
            let _ = file.flush();
        }
    }
}

#[derive(Debug)]
struct StartupFailure {
    stage: String,
    detail: String,
}

impl StartupFailure {
    fn new(stage: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            stage: stage.into(),
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewState {
    Pending,
    Active,
    Aborted,
}

struct RegionTracker {
    state: input_region::RegionState,
    submissions: u32,
    /// 上次提交区域时用的客户区原点偏移。
    ///
    /// 转 popup / 挂回桌面层会改变非客户区宽度，客户区原点随之平移。区域
    /// 是按"客户区坐标 + 偏移"建的，偏移变了就必须重投，否则四块的裁剪会
    /// 和视觉错开几个像素。
    offset: Option<(i32, i32)>,
}

struct PrototypeView {
    hwnd: isize,
    instance: String,
    state: ViewState,
    frame: Option<FrameGeometry>,
    pre_show_frame: Option<FrameGeometry>,
    pre_show_generation: Option<u64>,
    clicks: [u32; 4],
    region: RegionTracker,
    first_render_logged: bool,
    geometry_changes: u32,
    mounted: bool,
    /// 迁移期间被拒绝的候选代次（仅日志/诊断）。
    frozen_generations: u32,
}

impl PrototypeView {
    fn pending(hwnd: isize, instance: String) -> Self {
        Self {
            hwnd,
            instance,
            state: ViewState::Pending,
            frame: None,
            pre_show_frame: None,
            pre_show_generation: None,
            clicks: [0; 4],
            region: RegionTracker {
                state: input_region::RegionState::default(),
                submissions: 0,
                offset: None,
            },
            first_render_logged: false,
            geometry_changes: 0,
            mounted: false,
            frozen_generations: 0,
        }
    }

    fn install(&mut self, frame: &FrameGeometry) {
        self.state = ViewState::Active;
        self.frame = Some(frame.clone());
        self.pre_show_frame = Some(frame.clone());
        self.pre_show_generation = Some(frame.generation);
        self.region.state = input_region::RegionState::already_applied(frame.generation);
        self.region.submissions = 1;
        self.region.offset = Some(input_region::win32::client_origin_offset(self.hwnd));
    }

    fn abort(&mut self) {
        self.state = ViewState::Aborted;
        self.frame = None;
    }

    /// 从当前窗口布局重建帧几何。
    ///
    /// 先提交区域、成功后才切换绘制与命中：失败时保留上一代，
    /// 绘制 / 命中 / 裁剪三者保持一致。
    fn sync_geometry(&mut self, window: &mut Window) {
        if self.state != ViewState::Active {
            return;
        }
        let logical = window.bounds();
        let scale = window.scale_factor();
        let logical_w: f32 = logical.size.width.into();
        let logical_h: f32 = logical.size.height.into();
        let physical_w = logical_w * scale;
        let physical_h = logical_h * scale;
        if physical_w < 1.0 || physical_h < 1.0 {
            return;
        }
        // 抬升/恢复期间尺寸冻结，但客户区原点会随非客户区宽度改变。区域是
        // 按"客户区坐标 + 原点偏移"建的，偏移变了必须重贴一次，否则四块的
        // 裁剪会与视觉错开几个像素。这里只改偏移，不动尺寸与代次。
        if SUMMON_HOLD.load(std::sync::atomic::Ordering::SeqCst) {
            if let Some(frame) = self.frame.clone() {
                let current = input_region::win32::client_origin_offset(self.hwnd);
                let previous = self.region.offset;
                if previous != Some(current) {
                    match self.submit_region_forced(&frame) {
                        Ok(()) => log_line(&format!(
                            "[{}] region re-clipped for client-origin change {:?} -> {:?} during summon migration",
                            self.instance, previous, current
                        )),
                        Err(err) => log_line(&format!(
                            "[{}] region re-clip failed during summon migration: {err:?}",
                            self.instance
                        )),
                    }
                }
            }
        }

        let generation = generation_for(physical_w, physical_h, scale);
        if self.frame.as_ref().map(|frame| frame.generation) == Some(generation) {
            // 尺寸没变但客户区原点变了（摘挂改变了非客户区宽度）：区域必须
            // 按新偏移重投一次，否则裁剪与视觉错位。
            let current_offset = input_region::win32::client_origin_offset(self.hwnd);
            if SUMMON_HOLD.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let previous_offset = self.region.offset;
            if previous_offset != Some(current_offset) {
                if let Some(frame) = self.frame.clone() {
                    // 同代次必须强制重投：普通 submit 会判 SkipUnchanged。
                    match self.submit_region_forced(&frame) {
                        Ok(()) => log_line(&format!(
                            "[{}] region re-clipped for client-origin change {:?} -> {:?} (generation unchanged {generation})",
                            self.instance, previous_offset, current_offset
                        )),
                        Err(err) => log_line(&format!(
                            "[{}] region re-submit failed after client-origin change: {err:?}",
                            self.instance
                        )),
                    }
                }
            }
            return;
        }

        // 提交闸门：迁移冻结 + 客户区不得大于窗口。两条都由纯逻辑判定，
        // 便于单测。实测 250% 屏会在摘下桌面层的过渡帧里"虚胖"到
        // 1917x500 / 1885x481（稳定值 1150x300 / 1128x287）。
        let summon_holding = SUMMON_HOLD.load(std::sync::atomic::Ordering::SeqCst);
        let Some(rect) = hk_window_rect(self.hwnd) else {
            log_line(&format!(
                "[{}] geometry skipped: window rect unreadable (window may be gone)",
                self.instance
            ));
            return;
        };
        if !astradock_gpui_prototype::geometry::should_commit_geometry(
            summon_holding,
            physical_w,
            physical_h,
            rect,
        ) {
            self.frozen_generations += 1;
            log_line(&format!(
                "[{}] geometry frozen: implied client {physical_w:.1}x{physical_h:.1}@{scale:.3} window_rect={rect:?} summon_hold={summon_holding} (kept gen={:?})",
                self.instance,
                self.frame.as_ref().map(|f| f.generation)
            ));
            return;
        }

        if !self.region.state.needs_attempt(generation) {
            return;
        }

        let layout = match dock_layout(RectF::new(0.0, 0.0, logical_w, logical_h)) {
            Ok(layout) => layout,
            Err(err) => {
                log_line(&format!("[{}] layout rejected: {err:?}", self.instance));
                return;
            }
        };
        let (origin_x, origin_y) = window_origin(self.hwnd);
        let candidate = match FrameGeometry::build(
            generation,
            scale,
            (origin_x, origin_y),
            &layout,
            RectF::new(0.0, 0.0, physical_w, physical_h),
        ) {
            Ok(frame) => frame,
            Err(err) => {
                log_line(&format!("[{}] frame rejected: {err:?}", self.instance));
                return;
            }
        };

        match self.submit_region(&candidate) {
            Ok(()) => {
                let previous = self.frame.as_ref().map(|f| f.generation);
                self.frame = Some(candidate);
                if let Some(previous) = previous {
                    self.geometry_changes += 1;
                    log_line(&format!(
                        "[{}] geometry generation changed {previous} -> {generation} (scale={scale}, physical={physical_w:.1}x{physical_h:.1})",
                        self.instance
                    ));
                }
            }
            Err(err) => {
                self.region.state.refuse(generation);
                log_line(&format!(
                    "[{}] window region refused for generation {generation} ({err:?}); keeping previous frame",
                    self.instance
                ));
            }
        }
    }

    /// 强制重投区域（同代次也要重投），用于客户区原点偏移变化。
    fn submit_region_forced(
        &mut self,
        frame: &FrameGeometry,
    ) -> Result<(), input_region::RegionError> {
        match input_region::win32::submit(frame, self.hwnd, frame.generation, None) {
            Ok(Some(receipt)) => {
                self.region.state.adopt(frame.generation);
                self.region.submissions += 1;
                self.region.offset = Some(input_region::win32::client_origin_offset(self.hwnd));
                log_line(&format!(
                    "[{}] region forced: generation={} rects={} action={:?}",
                    self.instance, frame.generation, receipt.rects, receipt.action
                ));
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn submit_region(&mut self, frame: &FrameGeometry) -> Result<(), input_region::RegionError> {
        match input_region::win32::submit(
            frame,
            self.hwnd,
            frame.generation,
            self.region.state.applied(),
        ) {
            Ok(Some(receipt)) => {
                self.region.state.adopt(frame.generation);
                self.region.submissions += 1;
                self.region.offset = Some(input_region::win32::client_origin_offset(self.hwnd));
                log_line(&format!(
                    "[{}] region submitted: generation={} rects={} action={:?}",
                    self.instance, frame.generation, receipt.rects, receipt.action
                ));
                Ok(())
            }
            Ok(None) => {
                self.region.state.adopt(frame.generation);
                self.region.offset = Some(input_region::win32::client_origin_offset(self.hwnd));
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn handle_click(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if self.state != ViewState::Active {
            return;
        }
        let Some(frame) = self.frame.clone() else {
            return;
        };
        let local_x: f32 = event.position.x.into();
        let local_y: f32 = event.position.y.into();
        let physical = PointF::new(
            local_x * event_scale(frame.scale),
            local_y * event_scale(frame.scale),
        );
        match frame.hit_test(physical) {
            Some(id) => {
                OWN_TILE_PRESSED.store(true, std::sync::atomic::Ordering::SeqCst);
                let index = id.saturating_sub(1) as usize;
                if index < self.clicks.len() {
                    self.clicks[index] += 1;
                }
                log_line(&format!(
                    "[{}] tile {id} clicked at ({:.1},{:.1}) count={}",
                    self.instance,
                    physical.x,
                    physical.y,
                    self.clicks.get(index).copied().unwrap_or(0)
                ));
                if id == EXIT_TILE_ID {
                    log_line(&format!("[{}] exit tile clicked, quitting", self.instance));
                    cx.quit();
                } else {
                    cx.notify();
                }
            }
            None => log_line(&format!(
                "[{}] click inside window but outside tiles at ({:.1},{:.1})",
                self.instance, physical.x, physical.y
            )),
        }
    }
}

/// 读窗口矩形；读不到即视为窗口已失效，调用方安全放弃本次几何更新。
fn hk_window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
        if hwnd == 0 || !desktop_layer::win32::alive(hwnd) {
            return None;
        }
        let mut rect = RECT::default();
        if GetWindowRect(input_region::win32::hwnd_from_raw(hwnd), &mut rect).is_ok() {
            return Some((rect.left, rect.top, rect.right, rect.bottom));
        }
    }
    None
}

fn event_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn actual_client_size(hwnd: isize) -> Option<(f32, f32)> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
        if hwnd == 0 {
            return None;
        }
        let handle = input_region::win32::hwnd_from_raw(hwnd);
        let mut rect = RECT::default();
        if GetClientRect(handle, &mut rect).is_ok() {
            return Some((
                (rect.right - rect.left) as f32,
                (rect.bottom - rect.top) as f32,
            ));
        }
    }
    None
}

fn window_origin(hwnd: isize) -> (i32, i32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
        if hwnd == 0 {
            return (0, 0);
        }
        let handle = input_region::win32::hwnd_from_raw(hwnd);
        let mut rect = RECT::default();
        if GetWindowRect(handle, &mut rect).is_ok() {
            return (rect.left, rect.top);
        }
    }
    (0, 0)
}

impl Render for PrototypeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_geometry(window);
        if !self.first_render_logged && self.state == ViewState::Active {
            self.first_render_logged = true;
            let identical = match (&self.pre_show_frame, &self.frame) {
                (Some(pre), Some(now)) => pre.generation == now.generation,
                _ => false,
            };
            log_line(&format!(
                "[{}] first render after install: pre_show={:?} render={:?} identical={identical} (scene build only; present is user-verified)",
                self.instance,
                self.pre_show_generation,
                self.frame.as_ref().map(|f| f.generation)
            ));
        }

        let frame = self.frame.clone();
        let clicks = self.clicks;

        div()
            .size_full()
            .bg(transparent_black())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    this.handle_click(event, cx);
                }),
            )
            .child(canvas(
                move |_bounds, _window, _cx| (),
                move |_bounds, _prepaint, window, _cx| {
                    let Some(frame) = frame.as_ref() else {
                        return;
                    };
                    let scale = event_scale(frame.scale);
                    for tile in &frame.tiles {
                        let index = tile.id.saturating_sub(1) as usize;
                        let base = TILE_COLORS.get(index).copied().unwrap_or(0x777777);
                        let hit_count = clicks.get(index).copied().unwrap_or(0);
                        let color = lighten(base, (hit_count as f32 * 0.12).min(0.55));
                        let bounds = Bounds::new(
                            point(px(tile.rect.x / scale), px(tile.rect.y / scale)),
                            size(px(tile.rect.w / scale), px(tile.rect.h / scale)),
                        );
                        window.paint_quad(quad(
                            bounds,
                            Corners::all(px(tile.radius / scale)),
                            rgb(color),
                            Edges::all(px(0.)),
                            transparent_black(),
                            BorderStyle::default(),
                        ));
                        if tile.id == EXIT_TILE_ID {
                            let inset = 6.0;
                            let left = tile.rect.x / scale;
                            let top = tile.rect.y / scale;
                            let side = tile.rect.w / scale;
                            let inner = Bounds::new(
                                point(px(left + inset), px(top + inset)),
                                size(
                                    px((side - inset * 2.0).max(1.0)),
                                    px((side - inset * 2.0).max(1.0)),
                                ),
                            );
                            window.paint_quad(quad(
                                inner,
                                Corners::all(px((tile.radius / scale - inset).max(2.0))),
                                transparent_black(),
                                Edges::all(px(2.)),
                                rgb(0xFFFFFF),
                                BorderStyle::default(),
                            ));
                            let pad = side * 0.32;
                            let mut mark = PathBuilder::stroke(px(2.5));
                            mark.move_to(point(px(left + pad), px(top + pad)));
                            mark.line_to(point(px(left + side - pad), px(top + side - pad)));
                            mark.move_to(point(px(left + side - pad), px(top + pad)));
                            mark.line_to(point(px(left + pad), px(top + side - pad)));
                            if let Ok(path) = mark.build() {
                                window.paint_path(path, rgb(0xFFFFFF));
                            }
                        }
                    }
                },
            ))
    }
}

fn lighten(color: u32, amount: f32) -> u32 {
    let r = ((color >> 16) & 0xFF) as f32;
    let g = ((color >> 8) & 0xFF) as f32;
    let b = (color & 0xFF) as f32;
    let mix = |c: f32| (c + (255.0 - c) * amount).round().clamp(0.0, 255.0) as u32;
    (mix(r) << 16) | (mix(g) << 8) | mix(b)
}

#[derive(Clone, Debug)]
struct StartupArgs {
    width: f32,
    height: f32,
    x: Option<i32>,
    y: Option<i32>,
    auto_exit_ms: Option<u64>,
    mode: Option<DesktopLayerMode>,
    /// 显式传入但不受支持的 --mode 值；非空时必须报错退出。
    invalid_mode: Option<String>,
    screens: ScreenSelection,
    /// 仅当显式给出 --hotkey 才登记临时唤出热键。
    hotkey: bool,
    /// --summon-selftest：不注入输入，直接验证一次 raise/restore。
    summon_selftest: bool,
    /// --summon-timeout-demo：抬升后交给真实 ticker，等 10 秒超时自动恢复。
    summon_timeout_demo: bool,
    /// --tiles：切回四图块诊断原型（默认是产品 Dock）。
    tiles: bool,
    /// --dock-nomount：产品 Dock 不挂桌面层（仅截图取证用）。
    dock_nomount: bool,
}

fn parse_args() -> StartupArgs {
    let mut args = StartupArgs {
        width: 460.0,
        height: 120.0,
        x: None,
        y: None,
        auto_exit_ms: None,
        mode: None,
        invalid_mode: None,
        screens: ScreenSelection::Primary,
        hotkey: false,
        summon_selftest: false,
        summon_timeout_demo: false,
        tiles: false,
        dock_nomount: false,
    };
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut index = 0;
    while index < raw.len() {
        let key = raw[index].clone();
        let value = raw.get(index + 1).cloned();
        match (key.as_str(), value) {
            ("--width", Some(v)) => {
                if let Ok(parsed) = v.parse::<f32>() {
                    args.width = parsed;
                }
                index += 2;
            }
            ("--height", Some(v)) => {
                if let Ok(parsed) = v.parse::<f32>() {
                    args.height = parsed;
                }
                index += 2;
            }
            ("--x", Some(v)) => {
                if let Ok(parsed) = v.parse::<i32>() {
                    args.x = Some(parsed);
                }
                index += 2;
            }
            ("--y", Some(v)) => {
                if let Ok(parsed) = v.parse::<i32>() {
                    args.y = Some(parsed);
                }
                index += 2;
            }
            ("--auto-exit-ms", Some(v)) => {
                if let Ok(parsed) = v.parse::<u64>() {
                    args.auto_exit_ms = Some(parsed);
                }
                index += 2;
            }
            ("--mode", Some(v)) => {
                match DesktopLayerMode::parse_cli(&v) {
                    ModeArg::Mount(mode) => args.mode = Some(mode),
                    ModeArg::NoMount => args.mode = None,
                    ModeArg::Invalid(raw) => args.invalid_mode = Some(raw),
                }
                index += 2;
            }
            ("--hotkey", _) => {
                // 只登记并等待真实按键；不自检、不注入。
                args.hotkey = true;
                index += 1;
            }
            ("--summon-selftest", _) => {
                args.summon_selftest = true;
                args.hotkey = true;
                index += 1;
            }
            ("--summon-timeout-demo", _) => {
                args.summon_timeout_demo = true;
                args.hotkey = true;
                index += 1;
            }
            ("--tiles", _) => {
                args.tiles = true;
                index += 1;
            }
            ("--dock-nomount", _) => {
                args.dock_nomount = true;
                index += 1;
            }
            ("--screens", Some(v)) => {
                args.screens = ScreenSelection::parse(&v);
                index += 2;
            }
            _ => index += 1,
        }
    }
    args
}

fn main() {
    let args = parse_args();
    let product = !args.tiles && !args.dock_nomount && args.invalid_mode.is_none();
    if product {
        let folder = log_directory();
        if std::fs::create_dir_all(&folder).is_ok() {
            open_log(&folder.join("astradock-gpui.log"));
        }
    } else {
        init_log();
    }
    // 库层的 Win32 诊断（区域合并细节）也写进同一份日志。
    input_region::install_dock_diag(|message| log_line(message));
    log_line(&format!(
        "startup args: width={} height={} x={:?} y={:?} auto_exit_ms={:?} mode={:?} screens={:?} hotkey={}",
        args.width, args.height, args.x, args.y, args.auto_exit_ms,
        args.mode.map(|m| m.as_str()).unwrap_or("none"),
        args.screens,
        args.hotkey
    ));

    // 显式传入的旧/未知模式必须报错退出：绝不悄悄降级成普通顶层窗口，
    // 也不当作 none 静默忽略（那样会看起来"启动了但层级不对"）。
    if let Some(raw) = args.invalid_mode.clone() {
        log_line(&format!(
            "invalid mode: '{raw}' (supported: --mode aboveIcons | --mode none; belowIcons was removed and will not fall back to a plain top-level window)"
        ));
        log_line("startup refused at stage 'args': nothing was created or shown");
        std::process::exit(2);
    }

    if product {
        if let Err(error) = product_app::run(false, args.auto_exit_ms) {
            product_app::startup_error(&error);
            std::process::exit(1);
        }
        return;
    }
    if !args.tiles {
        dock_app::run(dock_app::DockArgs {
            auto_exit_ms: args.auto_exit_ms,
            screens: args.screens,
            mount_desktop: !args.dock_nomount,
        });
        return;
    }

    let monitors = monitors_snapshot();
    // 显式 --x/--y：目标屏由**坐标本身**决定，不能沿用主屏。窗口可能在
    // 另一块 DPI 的屏上创建，只有坐标所在屏才是这次定位的真正目标。
    let targets = match (args.x, args.y) {
        (Some(ax), Some(ay)) => {
            match monitor_at_point(ax, ay, &monitors) {
                Some(index) => {
                    log_line(&format!(
                        "explicit position ({ax},{ay}) selects display {index} ({}); --screens ignored for targeting",
                        monitors[index].instance_id()
                    ));
                    vec![index]
                }
                None => {
                    log_line(&format!(
                        "startup aborted at stage 'monitors': explicit position ({ax},{ay}) is not on any connected display"
                    ));
                    return;
                }
            }
        }
        _ => select_targets(&monitors, args.screens),
    };
    if targets.is_empty() {
        log_line("startup aborted at stage 'monitors': no connected display found");
        return;
    }
    for &i in &targets {
        let m = &monitors[i];
        log_line(&format!(
            "target display {} instance={} rect=({},{})-({},{}) work=({},{})-({},{}) dpi={} scale={:.2} primary={}",
            i,
            m.instance_id(),
            m.rect.left, m.rect.top, m.rect.right, m.rect.bottom,
            m.work.left, m.work.top, m.work.right, m.work.bottom,
            m.dpi, m.scale(), m.primary
        ));
    }

    Application::new().run(move |cx: &mut App| {
        let mut opened: Vec<(gpui::AnyWindowHandle, MonitorTarget)> = Vec::new();
        for &i in &targets {
            let target = monitors[i].clone();
            let instance = target.instance_id();
            let args_for_window = args.clone();
            let target_for_view = target.clone();
            let instance_for_view = instance.clone();

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(args.width), px(args.height)),
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some("AstraDock GPUI Prototype".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: true,
                is_minimizable: false,
                display_id: None,
                window_background: WindowBackgroundAppearance::Transparent,
                app_id: None,
                window_min_size: None,
                window_decorations: None,
                tabbing_identifier: None,
            };

            let _ = args_for_window;
            let handle = cx.open_window(options, move |window, cx| {
                let hwnd = raw_hwnd(window).unwrap_or(0);
                log_line(&format!(
                    "[{instance_for_view}] build_root: hidden window hwnd=0x{hwnd:X} (no native calls here)"
                ));
                let _ = &target_for_view;
                let inst = instance_for_view.clone();
                cx.new(move |_| PrototypeView::pending(hwnd, inst))
            });

            match handle {
                Ok(h) => {
                    log_line(&format!("[{instance}] window opened: {:?}", h.window_id()));
                    opened.push((*h, target));
                }
                Err(err) => {
                    log_line(&format!(
                        "startup aborted at stage 'open_window' for {instance}: {err}"
                    ));
                    cx.quit();
                    return;
                }
            }
        }

        let exit_after = args.auto_exit_ms;
        let hotkey_wanted = args.hotkey;
        let selftest_wanted = args.summon_selftest;
        let timeout_demo = args.summon_timeout_demo;
        let mounted_mode = args.mode;
        let opened_handles: Vec<(gpui::AnyWindowHandle, MonitorTarget)> = opened.clone();
        cx.spawn(async move |cx: &mut AsyncApp| {
            match run_startup(cx, opened, args).await {
                Ok(refs) => {
                    if hotkey_wanted {
                        match run_summon(cx, refs, mounted_mode, exit_after, selftest_wanted, timeout_demo).await {
                            Ok(()) => {}
                            Err(failure) => {
                                log_line(&format!(
                                    "summon aborted at stage '{}': {}",
                                    failure.stage, failure.detail
                                ));
                                set_exit_code(1);
                                let _ = cx.update(|cx| cx.quit());
                                return;
                            }
                        }
                    }
                    if hotkey_wanted {
                        // 热键循环自己管 deadline 并在退出前恢复窗口，这里不再等第二次。
                        log_line("summon loop finished; quitting after restore");
                        let _ = cx.update(|cx| cx.quit());
                    } else if let Some(ms) = exit_after {
                        log_line(&format!("auto exit scheduled in {ms} ms"));
                        gpui::Timer::after(std::time::Duration::from_millis(ms)).await;
                        let _ = cx.update(|cx| cx.quit());
                    }
                }
                Err(failure) => {
                    log_line(&format!(
                        "startup aborted at stage '{}': {}",
                        failure.stage, failure.detail
                    ));
                    // 把所有窗口标成 Aborted：即便有残留重绘，也不画块、不命中、不提交区域。
                    for (handle, _) in &opened_handles {
                        if let Some(view_handle) = handle.downcast::<PrototypeView>() {
                            let _ = view_handle.update(cx, |view, _w, _cx| view.abort());
                        }
                    }
                    log_line("all prototype windows left hidden; no fallback to plain top-level or topmost; process exits");
                    set_exit_code(1);
                    let _ = cx.update(|cx| cx.quit());
                }
            }
        })
        .detach();
    });

    let code = EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst);
    if code != 0 {
        log_line(&format!("exiting with code {code}"));
    }
    std::process::exit(code);
}

struct Prepared {
    hwnd: isize,
    instance: String,
    frame: FrameGeometry,
    scale: f32,
    /// 该实例所用显示器的物理边界（用于 F27 的"指针在哪块屏"判断）。
    screen: (i32, i32, i32, i32),
}

/// 启动完成后交给召出状态机的实例句柄（不含 Win32 借用）。
#[derive(Clone, Debug)]
struct PreparedRef {
    hwnd: isize,
    instance: String,
    mounted: bool,
    frame: FrameGeometry,
    /// 该实例所用显示器的物理边界，不是窗口矩形。
    screen: (i32, i32, i32, i32),
}

async fn run_startup(
    cx: &mut AsyncApp,
    opened: Vec<(gpui::AnyWindowHandle, MonitorTarget)>,
    args: StartupArgs,
) -> Result<Vec<PreparedRef>, StartupFailure> {
    let mut prepared_all: Vec<(Prepared, gpui::AnyWindowHandle)> = Vec::new();

    // 阶段 A：逐窗口 native 定位 + 区域（全部隐藏）。
    for (handle, target) in &opened {
        let view_handle = handle
            .downcast::<PrototypeView>()
            .ok_or_else(|| StartupFailure::new("window", "handle downcast failed"))?;
        let (hwnd, instance) = view_handle
            .update(cx, |view, _w, _cx| (view.hwnd, view.instance.clone()))
            .map_err(|e| StartupFailure::new("hwnd", format!("window.update failed: {e}")))?;
        if hwnd == 0 {
            return Err(StartupFailure::new(
                "hwnd",
                format!("[{instance}] GPUI window exposed no Win32 HWND"),
            ));
        }
        let prepared = native_prepare(hwnd, &instance, target, &args)?;
        prepared_all.push((prepared, *handle));
    }

    // 阶段 B：桌面层挂载（全部隐藏，先不显示）。
    if let Some(mode) = args.mode {
        for (prepared, _) in &prepared_all {
            let report = desktop_layer::win32::attach(prepared.hwnd, mode, false);
            for line in &report.log {
                log_line(&format!("[{}] attach: {line}", prepared.instance));
            }
            if !report.ok {
                let failure = report.failure.unwrap_or(desktop_layer::MountFailure::WrongParent);
                let detail = format!(
                    "[{}] mount failed {failure:?} (cleaned={}); refusing to show, no topmost fallback",
                    prepared.instance, report.cleaned
                );
                // 其余已挂载的窗口也要摘出来，避免半挂载状态。
                for (other, _) in &prepared_all {
                    if other.hwnd != prepared.hwnd {
                        let _ = desktop_layer::win32::detach_to_hidden(other.hwnd);
                    }
                }
                return Err(StartupFailure::new(
                    format!("mount:{}", mode.as_str()),
                    detail,
                ));
            }
        }

        // 挂载后**重读**几何：父链改变可能影响窗口矩形与 DPI。
        for (prepared, handle) in prepared_all.iter_mut() {
            let view_handle = handle
                .downcast::<PrototypeView>()
                .ok_or_else(|| StartupFailure::new("window", "handle downcast failed"))?;
            reread_after_mount(cx, view_handle, prepared, mode)?;
        }
    }

    // 阶段 C：GPUI 缓存校验 + 安装。
    for (prepared, handle) in &prepared_all {
        let view_handle = handle
            .downcast::<PrototypeView>()
            .ok_or_else(|| StartupFailure::new("window", "handle downcast failed"))?;
        let (gpui_w, gpui_h, gpui_scale) = view_handle
            .update(cx, |_v, window, _cx| {
                let s: f32 = window.viewport_size().width.into();
                let t: f32 = window.viewport_size().height.into();
                (s, t, window.scale_factor())
            })
            .map_err(|e| StartupFailure::new("viewport", format!("window.update failed: {e}")))?;
        let client = actual_client_size(prepared.hwnd)
            .ok_or_else(|| StartupFailure::new("viewport", "GetClientRect failed"))?;
        let scale_ok = (gpui_scale - prepared.scale).abs() <= 0.01;
        let size_ok = viewport_matches(gpui_w, gpui_h, gpui_scale, client.0, client.1);
        log_line(&format!(
            "[{}] viewport check: gpui={gpui_w:.1}x{gpui_h:.1}@{gpui_scale:.3} actual_client={}x{}@{:.3} size_ok={size_ok} scale_ok={scale_ok}",
            prepared.instance, client.0, client.1, prepared.scale
        ));
        if !scale_ok || !size_ok {
            return Err(StartupFailure::new(
                "viewport",
                format!(
                    "[{}] GPUI cache stale after mount: {gpui_w:.1}x{gpui_h:.1}@{gpui_scale:.3} vs {}x{}@{:.3}",
                    prepared.instance, client.0, client.1, prepared.scale
                ),
            ));
        }
        let frame = prepared.frame.clone();
        view_handle
            .update(cx, move |view, window, cx| {
                view.install(&frame);
                view.mounted = args.mode.is_some();
                window.refresh();
                cx.notify();
            })
            .map_err(|e| StartupFailure::new("install", format!("window.update failed: {e}")))?;
    }

    // 阶段 D：显示。全部准备成功后才让窗口可见。
    for (prepared, _) in &prepared_all {
        show_and_verify(prepared)?;
    }

    let refs = prepared_all
        .iter()
        .map(|(p, _)| PreparedRef {
            hwnd: p.hwnd,
            instance: p.instance.clone(),
            mounted: args.mode.is_some(),
            frame: p.frame.clone(),
            screen: p.screen,
        })
        .collect::<Vec<_>>();

    for (prepared, _) in &prepared_all {
        log_line(&format!(
            "[{}] startup prepared: hwnd=0x{:X} generation={} scale={:.3} mode={} visible=true",
            prepared.instance,
            prepared.hwnd,
            prepared.frame.generation,
            prepared.scale,
            args.mode.map(|m| m.as_str()).unwrap_or("none")
        ));
    }
    Ok(refs)
}

/// 挂载后重读窗口矩形 / 客户区 / DPI，并据此重建几何与区域。
fn reread_after_mount(
    cx: &mut AsyncApp,
    handle: gpui::WindowHandle<PrototypeView>,
    prepared: &mut Prepared,
    mode: DesktopLayerMode,
) -> Result<(), StartupFailure> {
    // 挂到 Progman 之后窗口变成子窗口，DPI 感知上下文**继承父窗口**：
    // 250% 屏上的窗口会读回 144（Progman 所在的 150% 屏），而 GPUI 仍按创建时的
    // 2.5 渲染。两者自洽（逻辑尺寸 x GPUI 比例 == 物理客户区），所以渲染与命中
    // 必须以 GPUI 的比例为准；窗口声明 DPI 只作诊断记录。
    let (gpui_logical_w, gpui_logical_h, gpui_scale) = handle
        .update(cx, |_v, window, _cx| {
            let w: f32 = window.viewport_size().width.into();
            let h: f32 = window.viewport_size().height.into();
            (w, h, window.scale_factor())
        })
        .map_err(|e| StartupFailure::new("reread", format!("window.update failed: {e}")))?;
    let (rect, client, declared_dpi) = read_window_metrics(prepared.hwnd)
        .ok_or_else(|| StartupFailure::new("reread", "post-mount metric read failed"))?;
    let (scale, inherited) = desktop_layer::scale_after_mount(gpui_scale, declared_dpi)
        .map_err(|msg| {
            StartupFailure::new(
                "reread",
                format!(
                    "[{}] post-mount scale unusable: {msg} (gpui={gpui_scale}, declared_dpi={declared_dpi})",
                    prepared.instance
                ),
            )
        })?;
    let declared_scale = if declared_dpi == 0 { 1.0 } else { declared_dpi as f32 / 96.0 };
    let client_w = client.0;
    let client_h = client.1;
    log_line(&format!(
        "[{}] post-mount dpi: gpui_scale={gpui_scale:.3} declared_window_dpi={declared_dpi} declared_scale={declared_scale:.3} inherited={inherited}",
        prepared.instance
    ));
    if inherited {
        log_line(&format!(
            "[{}] note: child-window DPI context inherited from Progman; rendering follows GPUI scale {gpui_scale:.3}, not declared {declared_scale:.3}",
            prepared.instance
        ));
    }
    if !viewport_matches(gpui_logical_w, gpui_logical_h, scale, client_w as f32, client_h as f32) {
        return Err(StartupFailure::new(
            "reread",
            format!(
                "[{}] post-mount GPUI viewport {gpui_logical_w:.1}x{gpui_logical_h:.1}@{scale:.3} inconsistent with physical client {client_w}x{client_h}",
                prepared.instance
            ),
        ));
    }
    if client_w <= 0 || client_h <= 0 {
        return Err(StartupFailure::new(
            "reread",
            format!("[{}] post-mount client {client_w}x{client_h} invalid", prepared.instance),
        ));
    }
    let layout = dock_layout(RectF::new(0.0, 0.0, gpui_logical_w, gpui_logical_h)).map_err(|err| {
        StartupFailure::new(
            "reread",
            format!("[{}] post-mount layout rejected: {err:?}", prepared.instance),
        )
    })?;
    let generation = generation_for(client_w as f32, client_h as f32, scale);
    let frame = FrameGeometry::build(
        generation,
        scale,
        (rect.0, rect.1),
        &layout,
        RectF::new(0.0, 0.0, client_w as f32, client_h as f32),
    )
    .map_err(|err| {
        StartupFailure::new(
            "reread",
            format!("[{}] post-mount frame rejected: {err:?}", prepared.instance),
        )
    })?;

    if frame.generation != prepared.frame.generation {
        log_line(&format!(
            "[{}] post-mount geometry changed: {:.1}x{:.1}@{:.3} -> {:.1}x{:.1}@{:.3} (mode={})",
            prepared.instance,
            prepared.frame.viewport.w,
            prepared.frame.viewport.h,
            prepared.frame.scale,
            frame.viewport.w,
            frame.viewport.h,
            frame.scale,
            mode.as_str()
        ));
        match input_region::win32::submit(&frame, prepared.hwnd, frame.generation, None) {
            Ok(Some(receipt)) => log_line(&format!(
                "[{}] post-mount region submitted: generation={} rects={}",
                prepared.instance, frame.generation, receipt.rects
            )),
            Ok(None) => {}
            Err(err) => {
                return Err(StartupFailure::new(
                    "reread",
                    format!("[{}] post-mount region refused: {err:?}", prepared.instance),
                ))
            }
        }
    }
    prepared.frame = frame;
    prepared.scale = scale;

    // 回读样式与父链，确认挂载没被后续几何操作打翻。
    let snapshot = desktop_layer::win32::readback(prepared.hwnd, mode);
    log_line(&format!(
        "[{}] post-mount readback: parent=0x{:X} progman=0x{:X} defview=0x{:X} above_icons={} topmost={} style=0x{:X} ex=0x{:X}",
        prepared.instance,
        snapshot.parent,
        snapshot.progman,
        snapshot.defview,
        snapshot.dock_is_above_icons,
        snapshot.topmost,
        snapshot.style,
        snapshot.ex_style
    ));
    if snapshot.parent != snapshot.progman {
        return Err(StartupFailure::new(
            "reread",
            format!("[{}] post-mount parent lost", prepared.instance),
        ));
    }
    if snapshot.topmost {
        return Err(StartupFailure::new(
            "reread",
            format!("[{}] post-mount TOPMOST residual", prepared.instance),
        ));
    }
    if snapshot.dock_is_above_icons != mode.dock_above_icons() {
        return Err(StartupFailure::new(
            "reread",
            format!("[{}] post-mount order unverified", prepared.instance),
        ));
    }
    let _ = handle;
    Ok(())
}

fn read_window_metrics(hwnd: isize) -> Option<((i32, i32), (i32, i32), u32)> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::HiDpi::GetDpiForWindow;
        use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};
        if hwnd == 0 || !desktop_layer::win32::alive(hwnd) {
            return None;
        }
        let handle = input_region::win32::hwnd_from_raw(hwnd);
        let mut wr = RECT::default();
        if GetWindowRect(handle, &mut wr).is_err() {
            return None;
        }
        let mut cr = RECT::default();
        if GetClientRect(handle, &mut cr).is_err() {
            return None;
        }
        let dpi = GetDpiForWindow(handle);
        return Some((
            (wr.left, wr.top),
            (cr.right - cr.left, cr.bottom - cr.top),
            dpi,
        ));
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        None
    }
}

fn show_and_verify(prepared: &Prepared) -> Result<(), StartupFailure> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, IsWindow, IsWindowVisible, ShowWindow, SW_SHOWNOACTIVATE,
        };
        let handle = input_region::win32::hwnd_from_raw(prepared.hwnd);
        unsafe {
            if !IsWindow(Some(handle)).as_bool() {
                return Err(StartupFailure::new(
                    "show",
                    format!("[{}] window gone before show", prepared.instance),
                ));
            }
            let visible_before = IsWindowVisible(handle).as_bool();
            let fg_before = GetForegroundWindow();
            let _ = ShowWindow(handle, SW_SHOWNOACTIVATE);
            let visible_after = IsWindowVisible(handle).as_bool();
            let fg_after = GetForegroundWindow();
            log_line(&format!(
                "[{}] show: visible_before={visible_before} visible_after={visible_after} foreground_before=0x{:X} foreground_after=0x{:X} unchanged={}",
                prepared.instance,
                fg_before.0 as isize,
                fg_after.0 as isize,
                fg_before == fg_after
            ));
            if !visible_after {
                return Err(StartupFailure::new(
                    "show",
                    format!("[{}] still invisible after SW_SHOWNOACTIVATE", prepared.instance),
                ));
            }
        }
    }
    Ok(())
}

fn native_prepare(
    hwnd: isize,
    instance: &str,
    target: &MonitorTarget,
    args: &StartupArgs,
) -> Result<Prepared, StartupFailure> {
    #[cfg(windows)]
    {
        use astradock_gpui_prototype::geometry::{
            effective_scale, needs_replan, placement_plan, plan_scale, size_retry_allowed,
        };
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::HiDpi::GetDpiForWindow;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetClientRect, GetWindowLongPtrW, GetWindowRect, SetWindowLongPtrW, SetWindowPos,
            GWL_EXSTYLE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW,
        };

        let handle = input_region::win32::hwnd_from_raw(hwnd);

        // 1. 样式回读
        unsafe {
            let before = GetWindowLongPtrW(handle, GWL_EXSTYLE);
            let want = (WS_EX_NOACTIVATE.0 as isize) | (WS_EX_TOOLWINDOW.0 as isize);
            let desired = before | want;
            let previous = SetWindowLongPtrW(handle, GWL_EXSTYLE, desired);
            let after = GetWindowLongPtrW(handle, GWL_EXSTYLE);
            log_line(&format!(
                "[{instance}] ex style before=0x{before:X} desired=0x{desired:X} readback=0x{after:X} previous=0x{previous:X}"
            ));
            if after & want != want {
                return Err(StartupFailure::new(
                    "ex-style",
                    format!("[{instance}] readback 0x{after:X} missing NOACTIVATE|TOOLWINDOW"),
                ));
            }
        }

        // 2. 两步定位：先移到目标屏，再按**目标显示器** DPI 定尺寸。
        //
        // 不能用 GetDpiForWindow 当作规划依据：窗口可能在另一块 DPI 的屏上
        // 刚创建（实测 Explorer 双击在 250% 屏创建、目标是 150% 的 DISPLAY1），
        // move-only 之后它仍报 240。用它算会请求 1150x300，系统只给 690x180，
        // 于是把正确的 690x180 判成 drift 并退出——双击无窗口的成因。
        let creation_dpi = unsafe { GetDpiForWindow(handle) };
        let (x, y) = match (args.x, args.y) {
            (Some(ax), Some(ay)) => (ax, ay),
            _ => {
                let scale = target.scale();
                let w = (args.width * scale).round() as i32;
                let h = (args.height * scale).round() as i32;
                target.work.center_in(w, h)
            }
        };

        let moved = unsafe {
            SetWindowPos(
                handle,
                None,
                x,
                y,
                0,
                0,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
            )
        };
        if moved.is_err() {
            return Err(StartupFailure::new(
                "placement",
                format!("[{instance}] move-only to ({x},{y}) failed: {moved:?}"),
            ));
        }

        let destination_dpi = unsafe { GetDpiForWindow(handle) };
        // 规划缩放：**目标显示器 DPI 是权威**，窗口 DPI 仅用于诊断与兜底。
        let scale = plan_scale(target.dpi, destination_dpi).map_err(|err| {
            StartupFailure::new(
                "placement",
                format!(
                    "[{instance}] no usable dpi (monitor={} window_after_move={destination_dpi}): {err:?}",
                    target.dpi
                ),
            )
        })?;
        log_line(&format!(
            "[{instance}] placement dpi: creation={creation_dpi} window_after_move={destination_dpi} target_monitor={} -> plan_scale={scale} (monitor is authoritative)",
            target.dpi
        ));

        // 落位。尺寸与请求不符时有两种纠偏，各最多一次：
        //   a) 计划用的 DPI 过时 -> 用稳定后的 DPI 重算尺寸（needs_replan）；
        //   b) DPI 转换本身把已正确的尺寸又缩了一次 -> 重提**原尺寸**
        //      （size_retry_allowed）。真机 250% -> 150% 走的就是 b。
        // 两条都不成立就按 drift 硬失败——严谨校验不放松。
        let mut plan = placement_plan(args.width, args.height, scale).map_err(|err| {
            StartupFailure::new("placement", format!("[{instance}] placement_plan rejected: {err:?}"))
        })?;
        let mut applied_scale = scale;
        let mut corrected = false;
        let mut size_retried = false;
        // 落位后的真实窗口矩形：几何原点与 F27 的定位检查都用它。
        let mut wr = RECT::default();
        loop {
            // 记录**这次尺寸操作之前**的真实窗口 DPI：判断这次 SetWindowPos
            // 是否就是把窗口搬进目标 DPI 上下文的那一次。
            let dpi_before_size_op = unsafe { GetDpiForWindow(handle) };
            let placed = unsafe {
                SetWindowPos(
                    handle,
                    None,
                    x,
                    y,
                    plan.physical_w,
                    plan.physical_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            if placed.is_err() {
                return Err(StartupFailure::new(
                    "placement",
                    format!(
                        "[{instance}] SetWindowPos({x},{y},{}x{}) failed",
                        plan.physical_w, plan.physical_h
                    ),
                ));
            }

            if unsafe { GetWindowRect(handle, &mut wr) }.is_err() {
                return Err(StartupFailure::new(
                    "placement",
                    format!("[{instance}] GetWindowRect failed"),
                ));
            }
            let got = (wr.right - wr.left, wr.bottom - wr.top);
            let want = (plan.physical_w, plan.physical_h);
            let matches = (wr.left, wr.top) == (x, y)
                && (got.0 - want.0).abs() <= 1
                && (got.1 - want.1).abs() <= 1;
            if matches {
                break;
            }

            // 尺寸不符：先看是不是计划用的 DPI 已经过时。
            let settled_dpi = unsafe { GetDpiForWindow(handle) };
            let settled_scale = settled_dpi as f32 / 96.0;
            if !corrected && needs_replan(applied_scale, settled_scale) {
                log_line(&format!(
                    "[{instance}] placement mismatch with requested {}x{} got {}x{}; one bounded correction from dpi {} -> {settled_dpi} (scale {applied_scale} -> {settled_scale})",
                    want.0, want.1, got.0, got.1, applied_scale * 96.0
                ));
                plan = placement_plan(args.width, args.height, settled_scale).map_err(|err| {
                    StartupFailure::new(
                        "placement",
                        format!("[{instance}] corrected placement_plan rejected: {err:?}"),
                    )
                })?;
                applied_scale = settled_scale;
                corrected = true;
                continue;
            }

            // 计划比例没变，但这次尺寸操作刚把窗口搬进目标 DPI 上下文：
            // 系统会把请求尺寸按新旧 DPI 之比再缩一次（真机 690x180 -> 414x108）。
            // 这属于「同一尺寸被二次缩放」，允许一次基于已稳定 DPI 重提原尺寸。
            if size_retry_allowed(
                want,
                got,
                dpi_before_size_op,
                settled_dpi,
                (scale * 96.0).round() as u32,
                size_retried,
            ) {
                log_line(&format!(
                    "[{instance}] size re-scaled by the {dpi_before_size_op}->{settled_dpi} dpi transition: requested {}x{} got {}x{}; re-applying the same sizes once (planned_scale={scale})",
                    want.0, want.1, got.0, got.1
                ));
                size_retried = true;
                continue;
            }

            return Err(StartupFailure::new(
                "placement",
                format!(
                    "[{instance}] placement drift: wanted ({x},{y}) {}x{} got ({},{}) {}x{} (dpi_before={dpi_before_size_op} dpi_after={settled_dpi} scale={settled_scale} corrected={corrected} size_retried={size_retried})",
                    plan.physical_w, plan.physical_h, wr.left, wr.top, got.0, got.1
                ),
            ));
        }

        let mut cr = RECT::default();
        if unsafe { GetClientRect(handle, &mut cr) }.is_err() {
            return Err(StartupFailure::new("client-size", format!("[{instance}] GetClientRect failed")));
        }
        let client_w = cr.right - cr.left;
        let client_h = cr.bottom - cr.top;
        if client_w <= 0 || client_h <= 0 {
            return Err(StartupFailure::new(
                "client-size",
                format!("[{instance}] non-positive client {client_w}x{client_h}"),
            ));
        }
        // 落位稳定后重读真实窗口 DPI；几何以它为准（不是创建时或规划时的猜测）。
        let final_dpi = unsafe { GetDpiForWindow(handle) };
        let final_scale = effective_scale(target.dpi, final_dpi).map_err(|err| {
            StartupFailure::new("placement", format!("[{instance}] final dpi unusable: {err:?}"))
        })?;
        log_line(&format!(
            "[{instance}] initial size: logical={}x{} planned_scale={} settled_dpi={final_dpi} settled_scale={final_scale} physical={}x{} client={client_w}x{client_h} corrected={corrected}",
            args.width, args.height, applied_scale, plan.physical_w, plan.physical_h
        ));

        // 3. 几何（坐标原点取落位后的真实窗口位置 wr）
        let logical_w = client_w as f32 / final_scale;
        let logical_h = client_h as f32 / final_scale;
        let layout = dock_layout(RectF::new(0.0, 0.0, logical_w, logical_h)).map_err(|err| {
            StartupFailure::new(
                "geometry",
                format!("[{instance}] client {client_w}x{client_h} cannot host four tiles: {err:?}"),
            )
        })?;
        let generation = generation_for(client_w as f32, client_h as f32, final_scale);
        let frame = FrameGeometry::build(
            generation,
            final_scale,
            (wr.left, wr.top),
            &layout,
            RectF::new(0.0, 0.0, client_w as f32, client_h as f32),
        )
        .map_err(|err| {
            StartupFailure::new("geometry", format!("[{instance}] FrameGeometry::build failed: {err:?}"))
        })?;

        // 4. 首次区域提交
        match input_region::win32::submit(&frame, hwnd, generation, None) {
            Ok(Some(receipt)) => log_line(&format!(
                "[{instance}] pre-show region submitted: generation={generation} rects={} action={:?}",
                receipt.rects, receipt.action
            )),
            Ok(None) => {
                return Err(StartupFailure::new(
                    "region",
                    format!("[{instance}] first submission reported SkipUnchanged"),
                ))
            }
            Err(err) => {
                return Err(StartupFailure::new(
                    "region",
                    format!("[{instance}] SetWindowRgn refused: {err:?}"),
                ))
            }
        }

        Ok(Prepared {
            hwnd,
            instance: instance.to_string(),
            frame,
            scale: final_scale,
            screen: (target.rect.left, target.rect.top, target.rect.right, target.rect.bottom),
        })
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, instance, target, args);
        Err(StartupFailure::new("platform", "prototype only supports Windows"))
    }
}

/// 诊断热键主循环：登记 → 轮询 → 状态机 → 注销。
///
/// 只在显式给出 `--hotkey` 时进入；未登记成功即报错退出，不静默降级。
async fn run_summon(
    cx: &mut AsyncApp,
    refs: Vec<PreparedRef>,
    mode: Option<DesktopLayerMode>,
    auto_exit_ms: Option<u64>,
    selftest: bool,
    timeout_demo: bool,
) -> Result<(), StartupFailure> {
    use astradock_gpui_prototype::windows::summon::win32 as hk;

    let mounted: Vec<PreparedRef> = refs.into_iter().filter(|r| r.mounted).collect();
    if mounted.is_empty() || mode.is_none() {
        log_line("summon skipped: --hotkey needs --mode aboveIcons (no mounted window to raise)");
        return Ok(());
    }
    let mode = mode.expect("checked");

    if let Err(code) = hk::register_hotkey() {
        log_line(&format!(
            "hotkey registration failed: code={code} ({})",
            if code == 1409 { "already registered by another process" } else { "unknown" }
        ));
        log_line(&format!(
            "summon refused: {} is occupied; nothing was raised and no hook was installed",
            summon::HOTKEY_LABEL
        ));
        return Err(StartupFailure::new(
            "hotkey",
            format!("RegisterHotKey({}) failed with {code}", summon::HOTKEY_LABEL),
        ));
    }
    log_line(&format!(
        "hotkey registered: {} (id=0x{:X}, mods=0x{:X}, vk=0x{:X})",
        summon::HOTKEY_LABEL, summon::HOTKEY_ID, summon::HOTKEY_MODS, summon::HOTKEY_VK
    ));
    for r in &mounted {
        // 关键：选屏依据是 screen（整块屏），window rect 只用于定位与裁剪检查。
        log_line(&format!(
            "[{}] summon candidate: hwnd=0x{:X} generation={} screen={:?} window_rect={:?} (targeting uses screen bounds, not window_rect)",
            r.instance,
            r.hwnd,
            r.frame.generation,
            r.screen,
            hk::window_rect(r.hwnd)
        ));
    }

    // 只读探针：把"当前指针会选中哪块屏"算出来并记日志。不移动鼠标、不注入。
    if let Some((px, py)) = hk::cursor_position() {
        let bounds = screen_bounds(&mounted);
        let chosen = summon::pointer_target(px, py, &bounds);
        let hit_root = hk::window_from_point_root(px, py);
        let inside_any_window = mounted
            .iter()
            .any(|r| hk::window_rect(r.hwnd).map(|rc| px >= rc.0 && px < rc.2 && py >= rc.1 && py < rc.3).unwrap_or(false));
        log_line(&format!(
            "pointer probe: at=({px},{py}) screen_target={chosen:?} inside_any_dock_rect={inside_any_window} window_from_point_root=0x{hit_root:X} screens={:?}",
            bounds.iter().map(|b| (&b.instance, b.rect)).collect::<Vec<_>>()
        ));
    }

    // 明确诊断入口：不注入任何输入，直接对**本实例**做一次真实的
    // 抬升 -> 回读 -> 恢复 -> 回读，验证 Win32 路径而不是模拟。
    if selftest {
        let result = summon_selftest(&mounted, mode);
        hk::unregister_hotkey();
        log_line("hotkey unregistered after selftest");
        return result;
    }

    let started = std::time::Instant::now();
    let mut state = SummonState::default();
    let mut ticker = gpui::Timer::after(std::time::Duration::from_millis(40));
    let mut shutdown = false;
    let deadline = auto_exit_ms.map(|ms| started.elapsed() + std::time::Duration::from_millis(ms));

    // 明确诊断入口：不注入输入，直接让状态机抬升，然后把**真实 ticker**
    // 跑满 10 秒，观察超时是否自己恢复。这条路径验证的是真实 Win32
    // raise/restore 与真实定时，不是人工按键。
    if timeout_demo {
        let target = mounted[0].clone();
        let outcome = state.handle(SummonEvent::Hotkey {
            now_ms: 0,
            target: Some(target.instance.clone()),
        });
        log_line(&format!(
            "summon-timeout-demo: raising {} without any key/pointer injection",
            target.instance
        ));
        apply_outcome(outcome, &mounted, mode, &mut shutdown)?;
        log_line(&format!(
            "summon-timeout-demo: deadline_ms={} waiting for the real ticker",
            state.deadline_ms()
        ));
    }

    loop {
        if let Some(d) = deadline {
            if std::time::Instant::now() >= started + d {
                log_line("summon: auto exit deadline reached; restoring before quit");
                let outcome = state.handle(SummonEvent::Shutdown);
                apply_outcome(outcome, &mounted, mode, &mut shutdown)?;
                hk::unregister_hotkey();
                log_line("hotkey unregistered on shutdown");
                return Ok(());
            }
        }
        ticker.await;
        ticker = gpui::Timer::after(std::time::Duration::from_millis(40));
        let now_ms = started.elapsed().as_millis() as u64;

        if hk::take_hotkey_press() {
            let pointer = hk::cursor_position();
            // F27：以**整块屏**的物理边界选目标，不是 Dock 的窗口矩形。
            let target = pointer.and_then(|(x, y)| {
                summon::pointer_target(x, y, &screen_bounds(&mounted))
            });
            let outcome = state.handle(SummonEvent::Hotkey { now_ms, target: target.clone() });
            apply_outcome(outcome, &mounted, mode, &mut shutdown)?;
            log_line(&format!(
                "summon: hotkey at pointer={:?} target={:?} raised={:?}",
                pointer,
                target,
                state.raised_instance()
            ));
        }

        // 点到自己图块：由 GPUI 的命中路径置位，交给状态机恢复。
        if OWN_TILE_PRESSED.swap(false, std::sync::atomic::Ordering::SeqCst) {
            log_line("summon: own tile clicked while raised");
            let outcome = state.handle(SummonEvent::OwnTile);
            apply_outcome(outcome, &mounted, mode, &mut shutdown)?;
        }

        // 外点只观察：读到按下沿时，判断是否在抬升窗口之外。
        // timeout-demo 是纯粹的定时器诊断，不受机器上真实鼠标活动干扰。
        let outside_press = if state.is_raised() && !timeout_demo {
            let edge = hk::left_button_pressed_edge();
            let raised = state
                .raised_instance()
                .and_then(|inst| mounted.iter().find(|r| r.instance == inst));
            match (edge, raised) {
                (false, _) => false,
                (true, None) => true,
                (true, Some(target)) => {
                    // 用命中的实际窗口判断：图块之间的透明空隙会被裁掉、
                    // 点击穿透到桌面，这种点击必须恢复。不能用整窗矩形。
                    match hk::cursor_position() {
                        Some((x, y)) => summon::click_is_outside(
                            Some(hk::window_from_point_root(x, y)),
                            target.hwnd,
                        ),
                        None => false,
                    }
                }
            }
        } else {
            let _ = hk::left_button_pressed_edge();
            false
        };
        if outside_press {
            log_line(&format!("summon: outside click observed at {now_ms} ms"));
            let outcome = state.handle(SummonEvent::OutsideClick);
            apply_outcome(outcome, &mounted, mode, &mut shutdown)?;
        }

        // 切屏 / 失效：抬升期间指针离开该屏，或窗口已经不在，都立即恢复。
        if let (true, Some(inst)) = (state.is_raised(), state.raised_instance().map(|s| s.to_string())) {
            let left_screen = hk::cursor_position()
                .map(|(x, y)| summon::pointer_left_screen(x, y, &inst, &screen_bounds(&mounted)))
                .unwrap_or(false);
            let gone = mounted
                .iter()
                .find(|r| r.instance == inst)
                .map(|r| !desktop_layer::win32::alive(r.hwnd))
                .unwrap_or(true);
            if gone {
                log_line(&format!("summon: instance {inst} window invalid; restoring"));
                let outcome = state.handle(SummonEvent::WindowInvalid);
                apply_outcome(outcome, &mounted, mode, &mut shutdown)?;
            } else if left_screen {
                log_line(&format!("summon: pointer left screen {inst}; restoring"));
                let outcome = state.handle(SummonEvent::ScreenChanged);
                apply_outcome(outcome, &mounted, mode, &mut shutdown)?;
            }
        }

        if state.is_raised() {
            let outcome = state.handle(SummonEvent::Tick { now_ms });
            if !matches!(outcome.action, summon::SummonAction::None) {
                log_line(&format!("summon: tick fired restore at {now_ms} ms"));
                apply_outcome(outcome, &mounted, mode, &mut shutdown)?;
            }
        }

        if shutdown {
            break;
        }
        let _ = cx;
    }

    // 退出前必须注销，并把所有窗口恢复回桌面层。
    hk::unregister_hotkey();
    log_line("hotkey unregistered on shutdown");
    let final_outcome = state.handle(SummonEvent::Shutdown);
    let _ = apply_outcome(final_outcome, &mounted, mode, &mut shutdown);
    Ok(())
}

/// 把已挂载实例映射成"屏边界"，供 F27 的指针选屏使用。
fn screen_bounds(mounted: &[PreparedRef]) -> Vec<summon::ScreenBounds> {
    mounted
        .iter()
        .map(|r| summon::ScreenBounds { instance: r.instance.clone(), rect: r.screen })
        .collect()
}

/// 诊断自检：对**本实例**执行一次真实的 raise -> readback -> restore -> readback。
///
/// 不注入任何键鼠、不模拟 Win32 返回，也不代表人工验收通过。
fn summon_selftest(mounted: &[PreparedRef], mode: DesktopLayerMode) -> Result<(), StartupFailure> {
    use astradock_gpui_prototype::windows::desktop_layer::win32 as dl;
    use astradock_gpui_prototype::windows::summon::win32 as hk;

    let mut failures = 0usize;
    for target in mounted {
        let before = dl::readback(target.hwnd, mode);
        let rect_before = hk::window_rect(target.hwnd);
        log_line(&format!(
            "[{}] selftest: baseline parent=0x{:X} above_icons={} topmost={} rect={rect_before:?} foreground=0x{:X}",
            target.instance,
            before.parent,
            before.dock_is_above_icons,
            before.topmost,
            hk::foreground()
        ));

        // 自检走同一段 Win32 路径，因此也必须冻结几何：摘下父链的那几帧
        // Windows 会把窗口矩形与客户区一起放大。
        SUMMON_HOLD.store(true, std::sync::atomic::Ordering::SeqCst);
        let raised = hk::raise(target.hwnd);
        let after_raise = dl::readback(target.hwnd, mode);
        let rect_raised = hk::window_rect(target.hwnd);
        log_line(&format!(
            "[{}] selftest: raise=>{:?} parent=0x{:X} topmost={} rect_after={rect_raised:?} rect_unchanged={} foreground=0x{:X}",
            target.instance,
            raised.as_ref().map(|_| "ok").map_err(|e| e.as_str()),
            after_raise.parent,
            after_raise.topmost,
            rect_before == rect_raised,
            hk::foreground()
        ));
        if raised.is_err() || !after_raise.topmost || rect_before != rect_raised {
            failures += 1;
            log_line(&format!(
                "[{}] selftest: raise checks failed; clearing TOPMOST and stopping",
                target.instance
            ));
            hk::force_clear(target.hwnd);
            break;
        }

        let restored = hk::restore(target.hwnd, mode);
        let after_restore = dl::readback(target.hwnd, mode);
        let rect_restored = hk::window_rect(target.hwnd);
        // 解冻后再读真实客户区：恢复后的几何必须仍然落在窗口矩形内。
        SUMMON_HOLD.store(false, std::sync::atomic::Ordering::SeqCst);
        let final_client = actual_client_size(target.hwnd);
        let client_fits = match (final_client, rect_restored) {
            (Some((cw, ch)), Some(rc)) => {
                astradock_gpui_prototype::geometry::fits_window(cw, ch, rc)
            }
            _ => false,
        };
        log_line(&format!(
            "[{}] selftest: post-restore client={final_client:?} window_rect={rect_restored:?} client_fits_window={client_fits} frame_viewport={:?}",
            target.instance, target.frame.viewport
        ));
        log_line(&format!(
            "[{}] selftest: restore=>{:?} parent=0x{:X} progman=0x{:X} same_parent={} topmost={} above_icons={} visible={} rect_restored={rect_restored:?} foreground=0x{:X}",
            target.instance,
            restored.as_ref().map(|_| "ok").map_err(|e| e.as_str()),
            after_restore.parent,
            after_restore.progman,
            after_restore.parent == after_restore.progman,
            after_restore.topmost,
            after_restore.dock_is_above_icons,
            after_restore.visible,
            hk::foreground()
        ));
        if restored.is_err()
            || after_restore.topmost
            || after_restore.parent != after_restore.progman
            || !after_restore.dock_is_above_icons
            || !after_restore.visible
            || !client_fits
        {
            failures += 1;
            log_line(&format!(
                "[{}] selftest: restore checks failed; clearing TOPMOST (prototype topmost must not remain)",
                target.instance
            ));
            hk::force_clear(target.hwnd);
        }
    }

    if failures == 0 {
        log_line("selftest: PASS (raise+restore verified by readback; NOT a manual hotkey/click acceptance)");
        Ok(())
    } else {
        Err(StartupFailure::new(
            "summon-selftest",
            format!("{failures} instance(s) failed raise/restore readback"),
        ))
    }
}

fn apply_outcome(
    outcome: summon::SummonOutcome,
    mounted: &[PreparedRef],
    mode: DesktopLayerMode,
    shutdown: &mut bool,
) -> Result<(), StartupFailure> {
    use astradock_gpui_prototype::windows::summon::win32 as hk;
    match outcome.action {
        summon::SummonAction::None => {}
        summon::SummonAction::Raise { instance } => {
            let Some(target) = mounted.iter().find(|r| r.instance == instance) else {
                log_line(&format!("summon raise skipped: unknown instance {instance}"));
                return Ok(());
            };
            let foreground_before = hk::foreground();
            let rect_before = hk::window_rect(target.hwnd);
            // 抬升全过程冻结几何：过渡帧的客户区会虚胖。
            SUMMON_HOLD.store(true, std::sync::atomic::Ordering::SeqCst);
            match hk::raise(target.hwnd) {
                Ok(rect) => {
                    let foreground_after = hk::foreground();
                    log_line(&format!(
                        "[{instance}] summon raise: rect_before={rect_before:?} rect_after={rect:?} topmost={} foreground_before=0x{foreground_before:X} foreground_after=0x{foreground_after:X} unchanged={}",
                        hk::topmost(target.hwnd),
                        foreground_before == foreground_after
                    ));
                    if rect_before.is_some() && rect_before != Some(rect) {
                        log_line(&format!("[{instance}] summon raise moved the window; restoring"));
                        let _ = hk::restore(target.hwnd, mode);
                        return Err(StartupFailure::new(
                            "summon",
                            format!("[{instance}] raise changed the window rect"),
                        ));
                    }
                }
                Err(err) => {
                    SUMMON_HOLD.store(false, std::sync::atomic::Ordering::SeqCst);
                    log_line(&format!("[{instance}] summon raise failed: {err}"));
                    hk::force_clear(target.hwnd);
                    return Err(StartupFailure::new(
                        "summon",
                        format!("[{instance}] raise failed: {err}"),
                    ));
                }
            }
        }
        summon::SummonAction::Restore { instance, reason } => {
            let Some(target) = mounted.iter().find(|r| r.instance == instance) else {
                log_line(&format!("summon restore skipped: unknown instance {instance}"));
                return Ok(());
            };
            let rect_before = hk::window_rect(target.hwnd);
            let foreground_before = hk::foreground();
            // 恢复期间同样冻结；完成后解冻，让下一帧按真实客户区校验。
            SUMMON_HOLD.store(true, std::sync::atomic::Ordering::SeqCst);
            match hk::restore(target.hwnd, mode) {
                Ok((parent, progman)) => {
                    let snapshot = astradock_gpui_prototype::windows::desktop_layer::win32::readback(
                        target.hwnd, mode,
                    );
                    log_line(&format!(
                        "[{instance}] summon restore ({}): parent=0x{parent:X} progman=0x{progman:X} same_parent={} topmost={} rect_before={rect_before:?} rect_after={:?} foreground_before=0x{foreground_before:X} foreground_after=0x{:X}",
                        reason.as_str(),
                        parent == progman,
                        snapshot.topmost,
                        hk::window_rect(target.hwnd),
                        hk::foreground()
                    ));
                    if snapshot.topmost {
                        SUMMON_HOLD.store(false, std::sync::atomic::Ordering::SeqCst);
                        log_line(&format!("[{instance}] TOPMOST residual after restore"));
                        hk::force_clear(target.hwnd);
                        return Err(StartupFailure::new(
                            "summon",
                            format!("[{instance}] TOPMOST residual after restore"),
                        ));
                    }
                    SUMMON_HOLD.store(false, std::sync::atomic::Ordering::SeqCst);
                    let client = actual_client_size(target.hwnd);
                    let rect_now = hk::window_rect(target.hwnd);
                    let client_fits = match (client, rect_now) {
                        (Some((cw, ch)), Some(rc)) => {
                            astradock_gpui_prototype::geometry::fits_window(cw, ch, rc)
                        }
                        _ => false,
                    };
                    log_line(&format!(
                        "[{instance}] summon restore: geometry unfrozen; post-restore client={client:?} window_rect={rect_now:?} client_fits_window={client_fits}"
                    ));
                    if !client_fits {
                        log_line(&format!("[{instance}] client exceeds window after restore"));
                        hk::force_clear(target.hwnd);
                        return Err(StartupFailure::new(
                            "summon",
                            format!("[{instance}] client exceeds window after restore"),
                        ));
                    }
                }
                Err(err) => {
                    SUMMON_HOLD.store(false, std::sync::atomic::Ordering::SeqCst);
                    log_line(&format!(
                        "[{instance}] summon restore FAILED ({reason:?}): {err}; clearing prototype TOPMOST and hiding"
                    ));
                    hk::force_clear(target.hwnd);
                    *shutdown = true;
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

fn monitors_snapshot() -> Vec<MonitorTarget> {
    #[cfg(windows)]
    {
        return astradock_gpui_prototype::windows::monitors::win32::enumerate();
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

pub(crate) fn raw_hwnd(window: &mut Window) -> Option<isize> {
    raw_hwnd_impl(window)
}

/// 读真实客户区（物理像素）。产品 Dock 的几何以它为准，不假设窗口尺寸。
pub(crate) fn actual_client_px(hwnd: isize) -> Option<(i32, i32)> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
        if hwnd == 0 {
            return None;
        }
        let mut cr = RECT::default();
        if GetClientRect(input_region::win32::hwnd_from_raw(hwnd), &mut cr).is_err() {
            return None;
        }
        let w = cr.right - cr.left;
        let h = cr.bottom - cr.top;
        if w > 0 && h > 0 { Some((w, h)) } else { None }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        None
    }
}

fn raw_hwnd_impl(window: &mut Window) -> Option<isize> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as isize),
        _ => None,
    }
}

//! 标准样式 Dock 的真实产品窗口（配置驱动，按屏一个）。
//!
//! ## 与诊断原型的关系
//!
//! `--tiles` 四图块原型仍在 `main.rs` 里独立保留；本模块只负责标准样式。
//!
//! ## 分层
//!
//! | 层 | 职责 | 位置 |
//! |---|---|---|
//! | 纯逻辑 | 槽位投影、布局、缓动、单帧几何、手势状态机 | `dock::*` |
//! | 窗口 | 绘制、命中、区域提交、桌面层、生命周期 | 本文件 `DockRoot` |
//! | 宿主 | 配置读写、启动程序、解析快捷方式、落盘 | `DockHost`（主控实现） |
//!
//! **DockRoot 不写配置**：任何要落盘的动作只能通过 `DockHost` 提交意图。
//!
//! ## 启动顺序（沿用原型已验证约束）
//!
//! 1. `open_window` 只创建隐藏窗口并抓 HWND；
//! 2. 样式 / 定位 / 回读 / 区域 / 挂载 / 显示 全部在 `open_window` 返回之后；
//! 3. **首次区域提交成功后才显示**，失败一律不显示（fail-closed）。

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Instant;

use astradock_gpui_prototype::config::MonitorProfile;
use astradock_gpui_prototype::dock::anchor::{clamp_anchor_to_work_area, AnchorClamp, LayoutSpan};
use astradock_gpui_prototype::dock::frame::{
    base_surface_opacity, build_frame, drag_bar_surface_opacity, generation_for,
    standard_surface_bounds, DockFrame, PxRect, BAND_PADDING_SCENE, DRAG_BAR_THICKNESS_SCENE,
};
use astradock_gpui_prototype::dock::input::{
    drag_bar_fade_step, drag_bar_target_opacity, edge_drag_offset, move_item, release,
    step as gesture_step, Gesture, PressOrigin, Release,
};
use astradock_gpui_prototype::dock::layout::{
    compute_hidden_offset, effective_layout_mode, normalized_to_scene, DockAnchor,
};
use astradock_gpui_prototype::dock::params::{DockParams, MonitorRect, RawParams, REF_HEIGHT};
use astradock_gpui_prototype::dock::profile_view::{
    display_order, is_empty_slot, slot_cells, SlotVisual,
};
use astradock_gpui_prototype::dock::region_geometry;
use astradock_gpui_prototype::windows::decor_overlay;
use astradock_gpui_prototype::dock::state::{
    initial_state as dock_initial_state, tick as dock_tick, DockState as ProductDockState, TickInput,
};
use astradock_gpui_prototype::windows::desktop_layer::{self, DesktopLayerMode};
use astradock_gpui_prototype::windows::input_region;
use astradock_gpui_prototype::windows::product_drop::DropRegistration;
use astradock_gpui_prototype::windows::monitors::MonitorTarget;
use astradock_gpui_prototype::styles::{self, runtime::{Activation, CenterPlacement, CenterRuntime}, Point};
use astradock_gpui_prototype::product_assets::{load_profile_images, SlotImage};
use gpui::{
    div, point, prelude::*, px, rgba, size, transparent_black, App, AsyncApp, Bounds, Context,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
};

use crate::log_line;

/// 一次动画的最大步长，避免中断后一帧跳变过大。
const MAX_DT: f64 = 0.1;
/// 交互动画帧间隔。
const FRAME_MS: u64 = 16;
/// F26 运行提醒呼吸周期（spec §5 F26：2000ms）。
///
/// 呼吸是**独立持续条件**：它不需要 16ms 帧，也不会因为「还要继续呼吸」而重新进入
/// 交互调度器。帧间隔按时分配给调度器，同一时刻仍然只有一个待执行动画帧。
const BREATH_PERIOD_MS: u64 = 2000;
const BREATH_SAMPLE_MS: u64 = 24;
/// F26 运行提醒呼吸的透明度区间（spec §5 F26：0.25–0.8）。
const RUNNING_BREATH_MIN: f32 = 0.25;
const RUNNING_BREATH_MAX: f32 = 0.8;
/// 底座基色，与绘制层 `PaintKind::DockBase` 的 `#1C1F28` 同一值。
const BASE_COLOR: u32 = 0x001C_1F28;

struct DragBarFade {
    hovered: bool,
    opacity: f64,
}

impl Default for DragBarFade {
    fn default() -> Self {
        Self { hovered: false, opacity: drag_bar_target_opacity(false, None) }
    }
}

impl DragBarFade {
    fn observe_hover(&mut self, over_bar: bool) -> bool {
        std::mem::replace(&mut self.hovered, over_bar) != over_bar
    }

    fn advance(&mut self, gesture: Option<Gesture>, speed: f64, dt: f64) -> bool {
        let target = drag_bar_target_opacity(self.hovered, gesture);
        let (opacity, moving) = drag_bar_fade_step(self.opacity, target, speed, dt);
        self.opacity = opacity;
        moving
    }

    fn paint_opacity(&self, gesture: Option<Gesture>, dock_opacity: f64) -> f64 {
        let opacity = if gesture == Some(Gesture::DockDrag) { 1.0 } else { self.opacity };
        drag_bar_surface_opacity(opacity, dock_opacity)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 动画调度：两个职责的纯决策
// ─────────────────────────────────────────────────────────────────────────────

/// 调度器这一拍该做哪件事。两个职责**各有自己的分支**，互不借道。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PumpDuty {
    /// 交互动画：悬停 / 点击 / 拖拽 / 展开收起 / F27 临时展开。
    Interaction,
    /// 纯呼吸：只推进装饰透明度并重绘，**不重算几何**。
    Breath,
    /// 都不需要：任务收尾退出，不留待执行帧。
    Idle,
}

impl PumpDuty {
    /// 下一拍之前要等多久：交互沿用原帧间隔，呼吸走自己的采样间隔。
    pub(crate) fn delay_ms(self) -> u64 {
        match self {
            PumpDuty::Interaction => FRAME_MS,
            PumpDuty::Breath | PumpDuty::Idle => BREATH_SAMPLE_MS,
        }
    }
}

/// 由当前状态判定职责：交互优先，其次呼吸，都没有就收敛。
///
/// 抽成纯函数，是为了让「有运行提醒但静止时不得步进几何」和
/// 「关闭开关 / 隐藏后不得再有 tick」可以被直接断言（spec §6）。
pub(crate) fn pump_duty(animating: bool, click_pending: bool, breath_active: bool) -> PumpDuty {
    if animating || click_pending {
        PumpDuty::Interaction
    } else if breath_active {
        PumpDuty::Breath
    } else {
        PumpDuty::Idle
    }
}

/// 呼吸的持续条件（纯判定）。
///
/// spec §5 F26：仅「开关开启 + 明确运行 + 展开可见」时播放；
/// 关闭或隐藏后不得再有装饰动画，也不得为装饰保活交互调度器。
pub(crate) fn breath_demand(enabled: bool, expanded: bool, running: usize) -> bool {
    enabled && expanded && running > 0
}

/// 任务启动判定：**同一时刻只允许一个调度任务**。
///
/// 守卫必须是"任务是否在跑"，不能是"交互动画是否还在推进"——
/// 纯呼吸期间交互动画一直是收敛态，用后者判断会让每次悬停都再起一个任务。
pub(crate) fn claim_task(task_active: &mut bool) -> bool {
    if *task_active {
        return false;
    }
    *task_active = true;
    true
}

/// 呼吸透明度的 1/255 量化值：相同就不重复通知同一帧重绘。
pub(crate) fn breath_quantized(phase: f32) -> u8 {
    (breath_opacity(phase) * 255.).round().clamp(0., 255.) as u8
}

/// 动画调度的全部状态与推进规则（与窗口 / 绘制无关，可直接测试）。
///
/// 两条职责的分工是**结构上**的：`advance` 只在交互动画分支调用 `interaction`
/// 回调，纯呼吸分支连几何入口都拿不到，所以"运行提醒保活几何步进"不可能再发生。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AnimationPump {
    /// 交互动画还在推进（悬停 / 点击 / 拖拽 / 展开收起 / F27）。
    pub(crate) animating: bool,
    /// 调度任务是否在跑。**单窗最多一个待执行动画帧**。
    pub(crate) task_active: bool,
    /// 运行提醒呼吸的持续条件当前是否成立。
    pub(crate) breath_active: bool,
    /// 上次已通知的呼吸透明度（1/255 量化），相同就不重复通知同一帧。
    pub(crate) breath_notified: u8,
    /// 调度任务启动次数（回归断言：单窗 0/1）。
    #[cfg(test)]
    starts: u64,
    /// 纯呼吸分支执行的拍数。
    #[cfg(test)]
    breath_ticks: u64,
}

impl AnimationPump {
    /// 这一拍该做什么。
    fn duty(&self, click_pending: bool) -> PumpDuty {
        pump_duty(self.animating, click_pending, self.breath_active)
    }

    /// 申请调度任务；已有任务在跑就返回 false（不得再起第二个）。
    pub(crate) fn claim(&mut self) -> bool {
        if !claim_task(&mut self.task_active) {
            return false;
        }
        #[cfg(test)]
        { self.starts += 1; }
        true
    }

    /// 任务收尾（循环里 PumpDuty::Idle 分支）。
    pub(crate) fn release(&mut self) {
        self.animating = false;
        self.task_active = false;
    }

    /// 推进一拍。
    ///
    /// `interaction` **只**在交互动画分支调用一次；纯呼吸分支只更新装饰相位，
    /// 因此不会重算 Dock 几何、也不会重提原生区域。
    pub(crate) fn advance<F>(
        &mut self,
        click_pending: bool,
        breath_condition: bool,
        phase: f32,
        interaction: F,
    ) -> PumpOutcome
    where
        F: FnOnce() -> bool,
    {
        match self.duty(click_pending) {
            PumpDuty::Interaction => {
                // 回调推进交互状态机与几何，并汇报是否还要继续出帧。
                self.animating = interaction();
                // 顺带刷新装饰持续条件：交互收敛后能立刻判定要不要转呼吸 / 收尾。
                self.breath_active = breath_condition;
                PumpOutcome { more: self.animating || click_pending, repaint: true }
            }
            PumpDuty::Breath => {
                self.breath_active = breath_condition;
                if !breath_condition {
                    // 开关关了 / 收起了 / 没有运行项：这一拍即止，下一拍任务收尾。
                    return PumpOutcome { more: false, repaint: false };
                }
                #[cfg(test)]
                { self.breath_ticks += 1; }
                let quantized = breath_quantized(phase);
                let repaint = quantized != self.breath_notified;
                self.breath_notified = quantized;
                PumpOutcome { more: false, repaint }
            }
            PumpDuty::Idle => PumpOutcome { more: false, repaint: false },
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 宿主接口
// ─────────────────────────────────────────────────────────────────────────────

/// 一次点击的意图。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchRequest {
    /// 本屏实例键（`MonitorTarget::instance_id`）。
    pub instance: String,
    /// 该槽的**稳定身份**（`iN`），不是显示位置。
    pub slot_id: String,
    /// 该槽当前的绑定 id（配置层生成）。
    pub binding_id: String,
}

/// 排序意图：把 `from` 移到 `to`。全部用**稳定身份**，不提交下标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReorderRequest {
    pub instance: String,
    /// 期望的新显示顺序（完整序列）。
    pub order: Vec<String>,
}

/// 改位置意图：新的归一化锚点（左上原点，0..1）。
#[derive(Clone, Debug, PartialEq)]
pub struct AnchorRequest {
    pub instance: String,
    pub norm_x: f64,
    pub norm_y: f64,
}

/// 外部拖入意图：把系统给的一组路径放进指定槽。
///
/// 只在**空槽**上发起；真正解析成绑定由宿主完成，Dock 不猜路径类型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropRequest {
    pub instance: String,
    pub slot_id: String,
    pub paths: Vec<String>,
}

/// 宿主回调失败原因（原样转成日志，不吞）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostError(pub String);

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Dock -> 宿主 的唯一出口。**对象安全**，可用 `Rc<dyn DockHost>` 注入。
///
/// 所有方法都只"提交意图"；Dock 不因宿主失败而崩溃，也不假装成功
/// （失败写日志、界面保持原状）。
pub trait DockHost {
    /// 点击一个已绑定槽：启动该绑定（单/多程序模式由宿主按配置决定）。
    fn launch(&self, request: &LaunchRequest) -> Result<(), HostError>;
    fn empty_click(&self, _instance: &str, _slot_id: &str) {}

    /// 排序落盘（F09）。`order` 是完整的新显示顺序。
    fn reorder(&self, request: &ReorderRequest) -> Result<(), HostError>;

    /// 整体拖动后落盘新锚点（F10）。
    fn move_anchor(&self, request: &AnchorRequest) -> Result<(), HostError>;

    /// 外部文件/快捷方式拖入空槽（F16）。
    fn drop_paths(&self, request: &DropRequest) -> Result<(), HostError>;

    /// 运行状态采样开关（F26）。Dock 在可见性/展开态变化后询问。
    fn set_running_sampling(&self, _instance: &str, _active: bool) {}

}

/// 一个屏的窗口元数据（不含 GPUI 句柄）。
#[derive(Clone, Debug)]
struct MonitorMeta {
    monitor: MonitorRect,
    monitor_origin: (i32, i32),
    work: MonitorRect,
    instance: String,
    mount_desktop: bool,
}

/// 手势进行中的状态。
struct GestureState {
    gesture: Gesture,
    origin: PressOrigin,
    on_bar: bool,
    /// 按下时命中的槽（点击启动与排序起点）。
    slot: Option<usize>,
    /// 按下时的显示顺序快照（排序提交用）。
    order: Vec<String>,
    /// 整体拖动起点（归一化锚点）。
    anchor0: (f64, f64),
    /// 按下点场景坐标。
    scene0: (f64, f64),
    insert_at: Option<usize>,
    cursor: (f64, f64),
    slot_positions: Vec<(f64, f64)>,
    grabbed: Option<(f64, f64)>,
    scroll_offset: f64,
}

struct HubDrag {
    pointer: Point,
    anchor: astradock_gpui_prototype::config::Anchor,
    moved: bool,
}

// ─────────────────────────────────────────────────────────────────────────────
// 打开
// ─────────────────────────────────────────────────────────────────────────────

/// 打开一个屏上的标准 Dock。
///
/// 返回窗口句柄；失败返回可读原因（不 panic、不 exit）。
/// `cx` 必须来自已运行的 GPUI `Application`。
pub fn open_dock(
    cx: &mut App,
    monitor: MonitorTarget,
    profile: MonitorProfile,
    host: Rc<dyn DockHost>,
    mount_desktop: bool,
) -> Result<gpui::WindowHandle<DockRoot>, String> {
    let rect = MonitorRect::new(
        monitor.rect.left,
        monitor.rect.top,
        monitor.rect.right,
        monitor.rect.bottom,
    );
    if rect.width() <= 0 || rect.height() <= 0 {
        return Err(format!(
            "monitor {} has non-positive rect ({},{})-({},{})",
            monitor.instance_id(),
            rect.left,
            rect.top,
            rect.right,
            rect.bottom
        ));
    }

    let meta = MonitorMeta {
        monitor: rect,
        monitor_origin: (monitor.rect.left, monitor.rect.top),
        work: MonitorRect::new(
            monitor.work.left,
            monitor.work.top,
            monitor.work.right,
            monitor.work.bottom,
        ),
        instance: monitor.instance_id(),
        mount_desktop,
    };

    // 创建时用小窗口：先小窗挂载、再放大到整屏（与已验证原型同一顺序）。
    // 直接把整屏尺寸交给挂载前的窗口会被 SetParent 拒绝。
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(460.0), px(120.0)),
        ))),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: None,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: None,
        window_min_size: None,
        window_decorations: None,
        tabbing_identifier: None,
    };

    let host_for_view = host.clone();
    let meta_for_view = meta.clone();
    let profile_for_view = profile.clone();
    let handle = cx.open_window(options, move |window, cx| {
        let hwnd = crate::raw_hwnd(window).unwrap_or(0);
        log_line(&format!(
            "[{}] dock window created (hidden) hwnd=0x{hwnd:X}",
            meta_for_view.instance
        ));
        let root = cx.new(move |cx| {
            DockRoot::new(
                hwnd,
                meta_for_view.clone(),
                profile_for_view.clone(),
                host_for_view.clone(),
                cx,
            )
        });
        let mut context = window.to_async(cx);
        let weak = root.downgrade();
        match DropRegistration::install(
            hwnd,
            move |path, point, commit| {
                context
                    .update(|window, cx| {
                        weak.update(cx, |dock, cx| dock.native_drop(path, point, commit, window, cx))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false)
            },
            move || log_line(&format!("[0x{hwnd:X}] drop rejected: expected one supported file or folder with copy permission")),
        ) {
            Ok(registration) => {
                root.update(cx, |dock, _| dock._drop_registration = Some(registration));
            }
            Err(error) => log_line(&format!("[0x{hwnd:X}] F16 drop registration failed: {error}")),
        }
        root
    });
    let handle = handle.map_err(|e| format!("open_window failed: {e}"))?;

    let host_for_startup = host.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        if let Err(stage) = startup(cx, handle, &*host_for_startup).await {
            log_line(&format!(
                "dock: startup aborted at '{stage}'; window left hidden"
            ));
        }
    })
    .detach();

    Ok(handle)
}

// ─────────────────────────────────────────────────────────────────────────────
// 根视图
// ─────────────────────────────────────────────────────────────────────────────

/// 调度器一拍的推进结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PumpOutcome {
    /// 还有交互动画要继续。
    pub(crate) more: bool,
    /// 需要重绘（呼吸复用上一帧时可以是 false）。
    pub(crate) repaint: bool,
}

/// 一个屏上的标准 Dock 根视图。**不写配置**。
pub struct DockRoot {
    hwnd: isize,
    meta: MonitorMeta,
    profile: MonitorProfile,
    host: Rc<dyn DockHost>,
    _drop_registration: Option<DropRegistration>,
    params: DockParams,
    state: ProductDockState,
    frame: Option<DockFrame>,
    center: CenterRuntime,
    center_region: Option<u64>,
    hub_drag: Option<HubDrag>,
    images: BTreeMap<u32, SlotImage>,
    image_request_started: bool,
    image_generation: u64,
    running_slots: BTreeSet<String>,
    generation: u64,
    region_applied: Option<u64>,
    /// 上次提交的区域签名 + 客户区原点偏移；一致就不重投（避免每帧 SetWindowRgn）。
    region_geometry: Option<(RegionSignature, (i32, i32))>,
    /// 底座装饰层：独立非交互窗口，不进 Dock 交互区域（F06/F24「透明间隙穿透」）。
    decor: decor_overlay::DecorOverlay,
    region_sequence: u64,
    reveal_progress: f64,
    drag_bar: Option<astradock_gpui_prototype::dock::frame::PxRect>,
    bar_fade: DragBarFade,
    hovered: Option<usize>,
    click: Option<(usize, Instant)>,
    gesture: Option<GestureState>,
    last_step: Instant,
    /// 动画调度状态：交互标志、单任务守卫、呼吸持续条件与呼吸相位。
    pump: AnimationPump,
    #[cfg(test)]
    geometry_rebuilds: u64,
    mounted: bool,
    desktop_surface: Option<NativeSurface>,
    requested_surface: Option<MonitorRect>,
    surface_dirty: bool,
    surface_expanded_for_drag: bool,
    /// F27 临时强制展开（主控设置；本模块只按它推进呈现与采样）。
    #[allow(dead_code)]
    summoned: bool,
    /// 当前锚点（整体拖动后即时更新，落盘时机由松手决定）。
    anchor: DockAnchor,
    /// 用户选的位置决定自动排列方向，物理夹取只决定绘制位置。
    placement_anchor: DockAnchor,
    /// F08 触发区缓存：只由窗口几何 + 实际锚点 + 布局模式决定；配置变更在 set_profile 中显式清空。
    reveal_zone_cache: Cell<Option<(RevealZoneKey, Option<astradock_gpui_prototype::dock::frame::PxRect>)>>,
    #[cfg(test)]
    reveal_zone_recomputes: Cell<u64>,
    #[cfg(test)]
    reveal_zone_hits: Cell<u64>,
}

impl DockRoot {
    fn new(
        hwnd: isize,
        meta: MonitorMeta,
        profile: MonitorProfile,
        host: Rc<dyn DockHost>,
        _cx: &mut Context<Self>,
    ) -> Self {
        let params = params_of(&profile, meta.monitor);
        let anchor = anchor_of(&profile);
        let layout_mode = effective_layout_mode(&params, anchor);
        let clamped = clamp_anchor(&profile, &params, anchor, meta.monitor, meta.work, layout_mode);
        let center = normalized_to_scene(clamped.norm_x, clamped.norm_y, meta.monitor);
        let state = dock_initial_state(&params, slot_cells(&profile).len(), center, layout_mode);
        let mut center = CenterRuntime::default();
        center.sync_profile(&profile);
        Self {
            hwnd,
            meta,
            profile,
            host,
            _drop_registration: None,
            params,
            state,
            frame: None,
            center,
            center_region: None,
            hub_drag: None,
            images: BTreeMap::new(),
            image_request_started: false,
            image_generation: 0,
            running_slots: BTreeSet::new(),
            generation: 0,
            region_applied: None,
            region_geometry: None,
            decor: decor_overlay::DecorOverlay::default(),
            region_sequence: 0,
            reveal_progress: 1.0,
            drag_bar: None,
            bar_fade: DragBarFade::default(),
            hovered: None,
            click: None,
            gesture: None,
            last_step: Instant::now(),
            pump: AnimationPump::default(),
            #[cfg(test)]
            geometry_rebuilds: 0,
            mounted: false,
            desktop_surface: None,
            requested_surface: None,
            surface_dirty: false,
            surface_expanded_for_drag: false,
            summoned: false,
            anchor: clamped,
            placement_anchor: anchor,
            reveal_zone_cache: Cell::new(None),
            #[cfg(test)]
            reveal_zone_recomputes: Cell::new(0),
            #[cfg(test)]
            reveal_zone_hits: Cell::new(0),
        }
    }

    // 下面这组只读访问器与取消入口是给主控接线 F26/F27 用的公开接口；
    // 本批次里除了内部使用没有第二个调用方，所以整体允许 dead_code。
    #[allow(dead_code)]
    /// 本实例的 Win32 句柄。
    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    #[cfg(test)]
    pub fn backdrop_hwnd(&self) -> Option<isize> {
        self.decor.window().map(|hwnd| hwnd.0 as isize)
    }

    #[allow(dead_code)]
    /// 本实例键（显示器稳定标识）。
    pub fn instance(&self) -> &str {
        &self.meta.instance
    }

    /// 是否已挂到桌面层。
    #[cfg(test)]
    pub fn has_native_drop_target(&self) -> bool {
        self._drop_registration.is_some()
    }

    pub fn is_mounted(&self) -> bool {
        self.mounted
    }

    /// 当前是否"展开可见"（F26 采样判据 / F27 恢复判据）。
    pub fn is_expanded(&self) -> bool {
        if styles::runtime::CenterStyle::from_profile(&self.profile).is_some() {
            self.center.is_open()
        } else {
            self.summoned || self.state.dock_interactive
        }
    }

    #[cfg(test)]
    pub(crate) fn animation_samples(&self) -> (u64, u64) {
        (self.geometry_rebuilds, self.pump.breath_ticks)
    }

    pub fn visible_slots(&self) -> Vec<u32> {
        use astradock_gpui_prototype::config::slot_index_of_id;
        if !self.is_expanded() {
            return Vec::new();
        }
        if let Some(frame) = self.center.presented() {
            return frame.visible_slots().filter_map(|slot| slot_index_of_id(&slot.id)).collect();
        }
        let Some(frame) = &self.frame else { return Vec::new(); };
        display_order(&self.profile).iter().zip(&frame.glyphs)
            .filter_map(|(id, glyph)| glyph.visible.then(|| slot_index_of_id(id)).flatten()).collect()
    }

    /// 替换本屏配置并**就地重建**（不重建窗口）。F07/F12/F13/F17 保存后调用。
    ///
    /// 保留窗口、句柄、桌面层挂载；重置悬停、点击动画与进行中的手势
    /// （配置变了，旧手势起点已无意义）。
    pub fn set_profile(
        &mut self,
        profile: MonitorProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.profile.shortcuts != profile.shortcuts
            || self.profile.slot_appearance != profile.slot_appearance
            || astradock_gpui_prototype::product_assets::image_feather_key(&self.profile)
                != astradock_gpui_prototype::product_assets::image_feather_key(&profile)
        {
            self.image_generation += 1;
            for image in std::mem::take(&mut self.images).into_values() {
                let _ = window.drop_image(image.image);
            }
            self.image_request_started = false;
        }
        self.running_slots.clear();
        // 配置换了，旧的呼吸条件作废；本次改动只影响装饰。
        self.pump.breath_active = false;
        self.profile = profile;
        self.center.sync_profile(&self.profile);
        self.center_region = None;
        self.params = params_of(&self.profile, self.meta.monitor);
        self.reset_standard_geometry();
        self.hovered = None;
        self.click = None;
        self.gesture = None;
        self.hub_drag = None;
        self.region_applied = None; // 强制重投区域
        self.region_geometry = None;
        self.reveal_zone_cache.set(None); // F08：配置变更后旧触发区失效
        self.surface_dirty = true;
        self.rebuild_frame();
        window.refresh();
        cx.notify();
    }

    fn reset_standard_geometry(&mut self) {
        let anchor = anchor_of(&self.profile);
        let monitor = self.meta.monitor;
        let work = self.client_work_area();
        let mode = effective_layout_mode(&self.params, anchor);
        self.placement_anchor = anchor;
        self.anchor = clamp_anchor(&self.profile, &self.params, anchor, monitor, work, mode);
        let center = normalized_to_scene(self.anchor.norm_x, self.anchor.norm_y, monitor);
        self.state = dock_initial_state(&self.params, slot_cells(&self.profile).len(), center, mode);
    }

    fn client_work_area(&self) -> MonitorRect {
        let work = self.meta.work;
        let Some(full) = self.desktop_surface.or_else(|| native_surface(self.hwnd)) else { return work; };
        let client = full.client;
        let client_work = MonitorRect::new(
            work.left.max(client.left),
            work.top.max(client.top),
            work.right.min(client.right),
            work.bottom.min(client.bottom),
        );
        if client_work.width() > 0 && client_work.height() > 0 { client_work } else { work }
    }

    pub(crate) fn take_surface_request(&mut self) -> Option<SurfaceRequest> {
        use astradock_gpui_prototype::settings::params::{effective_bool, effective_number};
        let full = self.desktop_surface?;
        if !self.surface_dirty || !self.mounted
            || styles::runtime::CenterStyle::from_profile(&self.profile).is_some()
        {
            return None;
        }
        let dragging = self.gesture.as_ref().is_some_and(|gesture| {
            matches!(gesture.gesture, Gesture::DockDrag | Gesture::IconDrag)
        });
        let keep_full = dragging || (self.surface_expanded_for_drag && self.pump.animating);
        self.surface_expanded_for_drag = keep_full;
        // Revisit after the drag animation settles, including a press/release
        // pair completed before the runtime first sees the resize request.
        self.surface_dirty = keep_full && !dragging;
        let target = if keep_full {
            self.meta.monitor
        } else {
            let params = &self.profile.params;
            let bar = effective_bool(params, "enableDockDrag")
                .then(|| effective_number(params, "dragBarOffset"));
            standard_surface_bounds(
                &self.params, self.meta.monitor, self.anchor, self.placement_anchor,
                effective_bool(params, "autoHideDock"), bar,
            )
        };
        if self.requested_surface == Some(target) {
            return None;
        }
        self.requested_surface = Some(target);
        Some(SurfaceRequest { hwnd: self.hwnd, monitor: self.meta.monitor, full, target })
    }

    /// F27 临时展开 / 恢复。
    ///
    /// true = 强制展开；false = 按当前指针与配置回到自然状态。
    /// **Native raise/restore 归主控**：本方法不做任何 Win32 层级操作，也不持久化。
    pub fn set_summoned(&mut self, summoned: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.summoned == summoned {
            return;
        }
        self.summoned = summoned;
        self.center.set_summoned(summoned);
        self.update_pointer_target();
        if !summoned {
            // 恢复：重读指针决定 hover，再按配置收敛。
            self.hovered = pointer_hit(self.hwnd, self.frame.as_ref());
        }
        self.host
            .set_running_sampling(&self.meta.instance, self.is_expanded());
        self.sync_breath();
        self.ensure_animation(cx);
        window.refresh();
        cx.notify();
    }

    pub fn finish_native_summon(
        &mut self,
        raised: bool,
        visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_summoned(raised, window, cx);
        if visible {
            // Reparenting can change the non-client insets even at the same DPI.
            self.requested_surface = None;
            self.surface_dirty = true;
            self.region_geometry = None;
            self.rebuild_frame();
        } else {
            self.mounted = false;
            self.decor.clear();
            // 窗口不可见：装饰呼吸立刻停，不留后台 tick。
            self.sync_breath();
        }
        window.refresh();
        cx.notify();
    }

    /// 运行状态更新（F26）：只影响装饰，不参与命中与布局。
    pub fn set_running(
        &mut self,
        slot_id: &str,
        running: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = if running == Some(true) {
            self.running_slots.insert(slot_id.to_owned())
        } else {
            self.running_slots.remove(slot_id)
        };
        // 呼吸只在「开了开关 + 明确运行 + 展开可见」时存在（spec §5 F26）。
        let breath = self.sync_breath();
        if !changed && !breath {
            return;
        }
        window.refresh();
        cx.notify();
        // 只有装饰需要出帧；有 task_active 守卫，任务已在跑就复用，
        // 不会出现第二个待执行帧，也不会因运行状态变化而重算几何。
        self.pump.breath_notified = 0;
        if self.pump.breath_active {
            self.start_task(cx);
        }
    }
}

/// 区域签名：轮廓点集与裁剪矩形的惰性比较键。
///
/// 用点集而不是"矩形列表"：多边形并集后的形状不能被几个矩形等价表达，
/// 直接用轮廓做比较才能保证"形状没变就不重投"。
type RegionSignature = Vec<(i32, i32)>;

fn region_signature(region: &styles::runtime::CenterRegion) -> RegionSignature {
    let mut out: RegionSignature = Vec::with_capacity(region.contours.iter().map(Vec::len).sum());
    for contour in &region.contours {
        // 用不可达的哨兵点分隔各轮廓，保证 [A][B] 与 [A+B] 不会同签名。
        out.push((i32::MIN, i32::MIN));
        out.extend_from_slice(contour);
    }
    out.push((region.clip.left, region.clip.top));
    out.push((region.clip.right, region.clip.bottom));
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// 帧与区域
// ─────────────────────────────────────────────────────────────────────────────

impl DockRoot {
    /// 由当前状态重算单帧几何并提交区域（同一份快照驱动绘制 / 命中 / 裁剪）。
    fn rebuild_frame(&mut self) -> bool {
        #[cfg(test)]
        { self.geometry_rebuilds += 1; }
        let client = crate::actual_client_px(self.hwnd)
            .unwrap_or((self.meta.monitor.width(), self.meta.monitor.height()));
        if client.0 <= 0 || client.1 <= 0 {
            return false;
        }
        let scale_milli = (self.meta.monitor.height() as f64 / client.1 as f64 * 1000.0) as i64;
        let generation = generation_for(client.0, client.1, scale_milli.max(1));
        if styles::runtime::CenterStyle::from_profile(&self.profile).is_some() {
            let Some(origin) = client_screen_origin(self.hwnd) else { return false; };
            let placement = CenterPlacement {
                monitor: self.meta.monitor, work: self.meta.work,
                client_origin: origin, client_size: client, generation,
            };
            let Some(candidate) = self.center.prepare_frame(placement, 1.0) else { return false; };
            let offset = input_region::win32::client_origin_offset(self.hwnd);
            let mut revision = self.center_region;
            let result = self.center.submit_frame(candidate, |frame| {
                styles::windows_region::submit(&frame.region, self.hwnd, frame.region_revision, revision, offset)
                    .map(|_| { revision = Some(frame.region_revision); })
            });
            if let Err(error) = result {
                log_line(&format!("[{}] center region refused: {error:?}", self.meta.instance));
                return false;
            }
            self.center_region = revision;
            self.clear_decor();
            self.frame = None;
            return true;
        }
        let actual_origin = client_screen_origin(self.hwnd).unwrap_or(self.meta.monitor_origin);
        let mut projected = self.state.clone();
        if let Some(drag) = self.gesture.as_ref().filter(|drag| drag.gesture == Gesture::IconDrag) {
            for (slot, position) in projected.slots.iter_mut().zip(&drag.slot_positions) {
                slot.x = position.0;
                slot.y = position.1;
            }
        }
        let frame = build_frame(
            &projected,
            self.meta.monitor,
            actual_origin,
            Some(self.meta.work),
            client,
            generation,
        );
        let drag_bar = self.compute_drag_bar(&frame, actual_origin);
        // 区域形状由**配置**推导（maskSize / roundedMask / cornerRadius），不再沿用
        // frame.regions 的固定 0.9 名义捕获框：那是契约 v1 的记账量，不是提交给
        // SetWindowRgn 的真实形状。用固定值会让"遮罩调到 0.7 却仍按 0.9 可点"。
        let shape = self.mask_shape();
        let region = region_geometry::standard_region(&frame, shape, drag_bar);
        let signature = region_signature(&region);
        let offset = input_region::win32::client_origin_offset(self.hwnd);
        if self.region_geometry.as_ref().is_some_and(|(current, position)| *current == signature && *position == offset) {
            self.sync_decor(&frame, actual_origin);
            self.frame = Some(frame);
            self.drag_bar = drag_bar;
            return true;
        }
        self.region_sequence = self.region_sequence.wrapping_add(1);
        // 复用既有的 polygon 流程：完整轮廓并集 + 一次 AND 裁剪矩形。
        let mut revision = self.region_applied;
        match styles::windows_region::submit(
            &region,
            self.hwnd,
            self.region_sequence,
            revision,
            offset,
        ) {
            Ok(Some(receipt)) => {
                revision = Some(self.region_sequence);
                self.region_geometry = Some((signature, offset));
                if receipt.action == input_region::Submission::FirstSubmit {
                    log_line(&format!(
                        "[{}] dock region submitted generation={} contours={} empty={} action={:?} mask={:.3} corner={:.3}",
                        self.meta.instance,
                        generation,
                        receipt.contours,
                        receipt.empty,
                        receipt.action,
                        shape.fraction,
                        shape.corner_ratio
                    ));
                }
            }
            Ok(None) => {}
            Err(err) => {
                log_line(&format!(
                    "[{}] dock region refused generation={generation}: {err:?}",
                    self.meta.instance
                ));
                return false;
            }
        }
        self.region_applied = revision;
        self.generation = generation;
        self.sync_decor(&frame, actual_origin);
        self.frame = Some(frame);
        self.drag_bar = drag_bar;
        true
    }

    /// 推进一帧。
    fn step(&mut self, dt: f64) -> bool {
        if styles::runtime::CenterStyle::from_profile(&self.profile).is_some() {
            self.center.set_pointer(screen_pointer());
            self.center.advance(dt);
            self.rebuild_frame();
            return self.center.wants_frame();
        }
        let now = Instant::now();
        let slot_count = self.state.slots.len();

        let mut click_scales: Option<Vec<f64>> = None;
        if let Some((index, since)) = self.click {
            let duration = self.params.click_anim_duration.max(1e-6);
            let progress = (now.duration_since(since).as_secs_f64() / duration).min(1.0);
            let mut scales = vec![1.0_f64; slot_count];
            if index < slot_count {
                scales[index] = astradock_gpui_prototype::dock::easing::click_scale_at(
                    progress,
                    self.params.click_anim_scale,
                );
            }
            if progress >= 1.0 {
                self.click = None;
            }
            click_scales = Some(scales);
        }

        // F27 临时展开时目标进度强制 1。
        let target_progress = if self.summoned || self.gesture.is_some() { 1. } else { self.reveal_progress };

        let input = TickInput {
            dt,
            target_progress,
            hovered: self.hovered.filter(|_| !self.gesture.as_ref().is_some_and(|gesture| gesture.gesture == Gesture::IconDrag)),
            center: normalized_to_scene(self.anchor.norm_x, self.anchor.norm_y, self.meta.monitor),
            layout_mode: effective_layout_mode(&self.params, self.placement_anchor),
            hidden_offset: compute_hidden_offset(&self.params, self.placement_anchor),
            click_scales,
        };
        let out = dock_tick(&self.params, &self.state, &input);
        self.state = out.state;
        let dragging = self.advance_drag(dt);
        let over_bar = self.pointer_over_bar();
        self.bar_fade.observe_hover(over_bar);
        let speed = astradock_gpui_prototype::settings::params::effective_number(
            &self.profile.params,
            "dragBarFadeSpeed",
        );
        let gesture = self.gesture.as_ref().map(|gesture| gesture.gesture);
        let bar_moving = self.bar_fade.advance(gesture, speed, dt);
        self.rebuild_frame();
        !out.settled || dragging || bar_moving
    }

    /// 推进图标拖拽。返回值：本帧是否真的有拖拽推进。
    ///
    /// 以前无条件把动画标志置真：只要在非悬停场景里进过一帧（哪怕并没有拖拽），
    /// 收敛状态就被改回「还在动」，循环会再多跑一轮。
    fn advance_drag(&mut self, dt: f64) -> bool {
        let Some(drag) = self.gesture.as_mut().filter(|drag| drag.gesture == Gesture::IconDrag) else { return false; };
        let (Some(from), Some(grabbed)) = (drag.slot, drag.grabbed) else { return false; };
        let slots = &self.state.slots;
        let Some(first) = slots.first() else { return false; };
        let Some(last) = slots.last() else { return false; };
        let vertical = effective_layout_mode(&self.params, self.placement_anchor) == 2;
        let along = |x: f64, y: f64| if vertical { y } else { x };
        let scene = |x, y| client_to_scene(f64::from(x), f64::from(y), self.meta.monitor, (0, 0));
        let leading = scene(self.meta.work.left, self.meta.work.top);
        let trailing = scene(self.meta.work.right, self.meta.work.bottom);
        let content = (along(first.x, first.y) - first.size / 2., along(last.x, last.y) + last.size / 2.);
        let viewport = if vertical { (trailing.1, leading.1) } else { (leading.0, trailing.0) };
        let pointer = along(drag.cursor.0, drag.cursor.1);
        let hwnd = input_region::win32::hwnd_from_raw(self.hwnd);
        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
        let scene_per_dip = f64::from(dpi.max(96)) * REF_HEIGHT
            / (96. * f64::from(self.meta.monitor.height().max(1)));
        drag.scroll_offset = edge_drag_offset(
            drag.scroll_offset, content, viewport, pointer, scene_per_dip, self.params.base_spacing, dt,
        );
        let to = slots.iter().enumerate().min_by(|(_, left), (_, right)| {
            let distance = |x, y| (along(x, y) + drag.scroll_offset - pointer).abs();
            distance(left.x, left.y).total_cmp(&distance(right.x, right.y))
        }).map_or(from, |(index, _)| index);
        drag.insert_at = Some(to);
        let responsiveness = (dt * 18.).clamp(0., 1.);
        let mut order: Vec<_> = (0..self.state.slots.len()).collect();
        // 索引越界时与旧实现一致：这一帧不推进，也不延续动画标志。
        if from >= order.len() || to >= order.len() { return false; }
        order.remove(from);
        order.insert(to, from);
        for (position, slot) in order.into_iter().enumerate() {
            let natural = &self.state.slots[position];
            let target = if slot == from {
                (grabbed.0 + drag.cursor.0 - drag.scene0.0, grabbed.1 + drag.cursor.1 - drag.scene0.1)
            } else if vertical {
                (natural.x, natural.y + drag.scroll_offset)
            } else {
                (natural.x + drag.scroll_offset, natural.y)
            };
            if slot == from {
                drag.slot_positions[slot] = target;
            } else {
                let current = &mut drag.slot_positions[slot];
                current.0 += (target.0 - current.0) * responsiveness;
                current.1 += (target.1 - current.1) * responsiveness;
            }
        }
        true
    }

    /// 请求一次交互动画（悬停 / 点击 / 拖拽 / 展开收起 / F27）。
    ///
    /// **一个窗口任何时刻只有一个待执行动画帧**：任务已在跑就直接复用。
    /// 守卫看的是 `task_active` 而不是 `animating` —— 纯呼吸期间 `animating` 一直
    /// 是 false，若按它判断，一次悬停就会再起一个任务，两个任务同时等帧。
    fn ensure_animation(&mut self, cx: &mut Context<Self>) {
        // 交互请求必须立刻把调度器切到交互分支，否则纯呼吸期间的悬停会被吞掉。
        self.pump.animating = true;
        self.start_task(cx);
    }

    /// 启动（或复用）本实例唯一的动画调度任务。
    fn start_task(&mut self, cx: &mut Context<Self>) {
        if !self.pump.claim() {
            return;
        }
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                let duty = this.update(cx, |view, _| {
                    let duty = view.pump.duty(view.click.is_some());
                    if duty == PumpDuty::Idle {
                        view.pump.release();
                    }
                    duty
                }).unwrap_or(PumpDuty::Idle);
                if duty == PumpDuty::Idle {
                    return;
                }
                gpui::Timer::after(std::time::Duration::from_millis(duty.delay_ms())).await;
                if this.update(cx, |view, cx| view.pump_once(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// 调度器的一拍：两个职责两条独立分支，互不借道。
    ///
    /// - 交互动画分支：推进交互状态、重算几何、提交区域并重绘（原行为不变）。
    /// - 纯呼吸分支：只让绘制层的呼吸透明度前进并重绘，**不推进交互动画状态、不重算几何**；
    ///   关闭 / 隐藏后条件翻 false，循环下一拍直接退出。
    ///
    fn pump_once(&mut self, cx: &mut Context<Self>) {
        if self.advance_once().repaint {
            cx.notify();
        }
    }

    /// 调度器一拍的**纯推进**部分（不碰绘制、不碰 Context，便于直接断言）。
    ///
    /// 交互分支与旧实现完全一致；呼吸分支只更新装饰相位，
    /// 既不推进交互状态机，也一次都不调 `rebuild_frame`。
    fn advance_once(&mut self) -> PumpOutcome {
        let condition = self.breath_condition();
        let now = Instant::now();
        let phase = breath_phase(now);
        let click_pending = self.click.is_some();
        // 取一份副本推进：交互动画分支要 `&mut self`，不能同时借用调度状态。
        let mut pump = self.pump;
        let out = pump.advance(click_pending, condition, phase, || {
            let dt = now.duration_since(self.last_step).as_secs_f64().min(MAX_DT);
            self.last_step = now;
            self.step(dt) || self.click.is_some()
        });
        self.pump = pump;
        self.sync_breath();
        out
    }

    /// 运行提醒呼吸的持续条件（F26）：开了开关 + 展开可见 + 有明确运行项。
    ///
    /// 这是**装饰**的独立持续条件：只决定装饰要不要继续重绘，不参与交互调度，
    /// 也不保活交互状态机。
    fn breath_condition(&self) -> bool {
        // 标志簇样式（F28/F29）走中心运行时自己的动画，不叠加标准样式呼吸。
        styles::runtime::CenterStyle::from_profile(&self.profile).is_none()
            && breath_demand(
                self.profile.running_indicator_enabled,
                self.is_expanded(),
                self.running_slots.len(),
            )
    }

    /// 同步呼吸条件；返回它是否发生变化。
    fn sync_breath(&mut self) -> bool {
        let next = self.breath_condition();
        let changed = self.pump.breath_active != next;
        self.pump.breath_active = next;
        changed
    }




    /// 收起/隐藏时清掉装饰层：底座不该在一个已经收起的 Dock 上留一块。
    ///
    /// 幂等；`DecorOverlay::clear` 与 `Drop` 都会走到，所以切屏、退出、样式切换都不留残留。
    fn clear_decor(&mut self) {
        self.decor.clear();
    }

    /// 底座装饰条（屏幕物理像素）。空 = 这一帧没有可见底座。
    ///
    /// 与 `standard_layer` 的判定同源：`baseOpacity × dockOpacity > 0` 且 `frame.band` 存在。
    /// 圆角沿胶囊（两端半圆）——底座是个长条，不是圆角方块。
    fn base_strips(
        &self,
        frame: &DockFrame,
        actual_origin: (i32, i32),
    ) -> Vec<decor_overlay::DecorStrip> {
        let opacity = self.base_paint_opacity();
        if opacity <= 0.0 {
            return Vec::new();
        }
        let Some(band) = frame.band else { return Vec::new() };
        let hwnd = input_region::win32::hwnd_from_raw(self.hwnd);
        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
        let stroke_px = if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 };
        vec![decor_overlay::DecorStrip {
            left: actual_origin.0 + band.left,
            top: actual_origin.1 + band.top,
            right: actual_origin.0 + band.right,
            bottom: actual_origin.1 + band.bottom,
            corner_ratio: 0.5,
            opacity,
            stroke_px,
        }]
    }

    /// 提交底座装饰层。失败只记日志：装饰画不出来不应该让 Dock 本身停摆。
    fn sync_decor(&mut self, frame: &DockFrame, actual_origin: (i32, i32)) {
        if !self.mounted {
            self.decor.clear();
            return;
        }
        let strips = self.base_strips(frame, actual_origin);
        if strips.is_empty() {
            self.decor.clear();
            return;
        }
        let raised = self.summoned && astradock_gpui_prototype::windows::summon::win32::topmost(self.hwnd);
        let dock = input_region::win32::hwnd_from_raw(self.hwnd);
        let result = if raised {
            self.decor.update_raised(dock, &strips, BASE_COLOR)
        } else if let Some(parent) = desktop_layer::win32::find_progman() {
            self.decor.update_behind_dock(parent, dock, &strips, BASE_COLOR)
        } else {
            self.decor.clear();
            return;
        };
        if let Err(error) = result {
            log_line(&format!("[{}] decor overlay: {error}", self.meta.instance));
            self.decor.clear();
        }
    }

    /// 本屏生效的形状参数（F24 契约 v1 的 mask / 圆角）。
    ///
    /// 三个值都走 settings::params 的"生效值"入口，与设置页预览同源；
    /// 缺省与设置页默认一致（mask 0.9 / 圆角遮罩开 / cornerRadius 0.5）。
    fn mask_shape(&self) -> region_geometry::MaskShape {
        use astradock_gpui_prototype::settings::params::{effective_bool, effective_number};
        let params = &self.profile.params;
        region_geometry::MaskShape::new(
            effective_number(params, "maskSize"),
            effective_bool(params, "roundedMask"),
            effective_number(params, "cornerRadius"),
        )
    }

    /// 底座的绘制不透明度（0 = 不画）。
    ///
    /// **必须与 standard_layer 用同一个键**（`baseOpacity`）：两处各读一个键，
    /// 就会出现"画面没底座、却有一块底座形状的可点区域"，或反过来底座被区域裁掉。
    fn base_paint_opacity(&self) -> f64 {
        use astradock_gpui_prototype::settings::params::effective_number;
        let base = effective_number(&self.profile.params, "baseOpacity");
        base_surface_opacity(base, self.state.dock_opacity)
    }
    /// 拖拽条是否包含该点（F10 的唯一抓手）。
    fn point_on_bar(&self, x_px: f64, y_px: f64) -> bool {
        self.drag_bar.is_some_and(|bar| bar.contains(x_px as i32, y_px as i32))
    }

    fn pointer_over_bar(&self) -> bool {
        self.drag_bar.is_some()
            && cursor_in_client(self.hwnd).is_some_and(|(x, y)| self.point_on_bar(x, y))
    }

    fn on_move(&mut self, event: &MouseMoveEvent, window: &Window, cx: &mut Context<Self>) {
        if styles::runtime::CenterStyle::from_profile(&self.profile).is_some() {
            if let (Some(drag), Some(pointer)) = (&mut self.hub_drag, screen_pointer()) {
                let dx = pointer.x - drag.pointer.x;
                let dy = pointer.y - drag.pointer.y;
                let k = f64::from(self.meta.monitor.height()) / REF_HEIGHT;
                if drag.moved || dx.hypot(dy) / k > 50. {
                    drag.moved = true;
                    self.center.set_held(true);
                    self.center.set_drag_anchor(astradock_gpui_prototype::config::Anchor {
                        x: drag.anchor.x + dx / f64::from(self.meta.monitor.width()),
                        y: drag.anchor.y + dy / f64::from(self.meta.monitor.height()),
                    });
                    self.rebuild_frame();
                    cx.notify();
                }
            }
            self.poll_pointer(cx);
            return;
        }
        let Some(frame) = self.frame.as_ref() else { return };
        let (px_, py_) = event_client_position(event.position, window);

        // 手势推进优先于 hover：拖拽中不改悬停态（否则图标追着指针闪）。
        if let Some(mut g) = self.gesture.take() {
            let scene = self.scene_from_client(px_, py_);
            g.cursor = scene;
            let previous_gesture = g.gesture;
            if g.on_bar || astradock_gpui_prototype::settings::params::effective_bool(&self.profile.params, "enableDragSwap") {
                g.gesture = gesture_step(
                    g.gesture, g.origin, scene.0, scene.1, g.on_bar, self.dock_drag_enabled(),
                ).gesture;
            }
            if previous_gesture != g.gesture {
                self.surface_dirty = true;
                self.surface_expanded_for_drag |= matches!(g.gesture, Gesture::DockDrag | Gesture::IconDrag);
            }
            if g.gesture == Gesture::DockDrag {
                let dx = scene.0 - g.scene0.0;
                let dy = scene.1 - g.scene0.1;
                let ref_w = REF_HEIGHT
                    * (self.meta.monitor.width() as f64 / self.meta.monitor.height() as f64);
                let anchor = DockAnchor {
                    norm_x: (g.anchor0.0 + dx / ref_w).clamp(0.0, 1.0),
                    norm_y: (g.anchor0.1 - dy / REF_HEIGHT).clamp(0.0, 1.0),
                };
                let mode = effective_layout_mode(&self.params, anchor);
                self.placement_anchor = anchor;
                self.anchor = clamp_anchor(
                    &self.profile, &self.params, anchor, self.meta.monitor, self.client_work_area(), mode,
                );
            }
            self.gesture = Some(g);
            self.ensure_animation(cx);
            self.advance_drag(0.);
            return;
        }

        let hit = frame.hit_index(px_, py_);
        if hit != self.hovered {
            self.hovered = hit;
            self.ensure_animation(cx);
        }
        // The bar has its own hover edge; motion within it does not wake an idle pump.
        let over_bar = self.point_on_bar(px_, py_);
        if self.bar_fade.observe_hover(over_bar) {
            self.ensure_animation(cx);
        }
    }

    fn on_down(&mut self, event: &MouseDownEvent, window: &Window, cx: &mut Context<Self>) {
        if event.button != MouseButton::Left {
            return;
        }
        if styles::runtime::CenterStyle::from_profile(&self.profile).is_some() {
            if let Some(pointer) = screen_pointer() {
                let hub = matches!(self.center.press(pointer), Some(styles::Hit::Hub));
                if hub && self.center.draggable() {
                    self.hub_drag = self.center.anchor().map(|anchor| HubDrag { pointer, anchor, moved: false });
                }
                self.ensure_animation(cx);
            }
            return;
        }
        let Some(frame) = self.frame.as_ref() else { return };
        let (px_, py_) = event_client_position(event.position, window);
        let scene = self.scene_from_client(px_, py_);
        let (hw, hh) = drag_rect_half(self.meta.monitor);
        let slot = frame.hit_index(px_, py_);
        let on_bar = self.point_on_bar(px_, py_);
        let order = display_order(&self.profile);
        let anchor0 = (self.anchor.norm_x, self.anchor.norm_y);

        self.gesture = Some(GestureState {
            gesture: Gesture::Pressed,
            origin: PressOrigin { x: scene.0, y: scene.1, half_w: hw, half_h: hh },
            on_bar,
            slot,
            order,
            anchor0,
            scene0: scene,
            insert_at: slot,
            cursor: scene,
            slot_positions: self.state.slots.iter().map(|slot| (slot.x, slot.y)).collect(),
            grabbed: slot.and_then(|index| self.state.slots.get(index)).map(|slot| (slot.x, slot.y)),
            scroll_offset: 0.,
        });
    }

    fn on_up(&mut self, event: &MouseUpEvent, window: &Window, cx: &mut Context<Self>) {
        if styles::runtime::CenterStyle::from_profile(&self.profile).is_some() {
            if let Some(drag) = self.hub_drag.take().filter(|drag| drag.moved) {
                self.center.release(None, false);
                self.center.set_held(false);
                if let Some(anchor) = self.center.anchor() {
                    if let Err(error) = self.host.move_anchor(&AnchorRequest {
                        instance: self.meta.instance.clone(), norm_x: anchor.x, norm_y: anchor.y,
                    }) {
                        self.center.set_drag_anchor(drag.anchor);
                        log_line(&format!("[{}] center anchor rejected: {error}", self.meta.instance));
                    }
                }
                self.ensure_animation(cx);
                return;
            }
            let activation = self.center.release(screen_pointer(), true);
            if let Some(Activation::Empty { slot_id }) = &activation {
                self.host.empty_click(&self.meta.instance, slot_id);
            }
            if let Some(Activation::Launch(request)) = activation {
                let launch = LaunchRequest {
                    instance: self.meta.instance.clone(),
                    slot_id: request.slot_id.clone(),
                    binding_id: request.binding_id.clone(),
                };
                match self.host.launch(&launch) {
                    Ok(()) => { self.center.launch_accepted(&request); }
                    Err(error) => log_line(&format!("[{}] launch rejected: {error}", self.meta.instance)),
                }
            }
            self.ensure_animation(cx);
            return;
        }
        let Some(g) = self.gesture.take() else { return };
        self.surface_dirty = true;
        let Some(frame) = self.frame.as_ref() else { return };
        let (px_, py_) = event_client_position(event.position, window);
        let scene = self.scene_from_client(px_, py_);
        let hovered = frame.hit_index(px_, py_);

        match release(g.gesture, g.origin, scene.0, scene.1, g.on_bar) {
            Release::Click => {
                if let Some(index) = g.slot {
                    self.click_slot(index, cx);
                }
            }
            Release::Reorder => {
                let to = g.insert_at.or(g.slot).unwrap_or(0);
                if let Some(from) = g.slot {
                    if from != to {
                        let next = move_item(&g.order, from, to);
                        let request = ReorderRequest {
                            instance: self.meta.instance.clone(),
                            order: next,
                        };
                        if let Err(e) = self.host.reorder(&request) {
                            log_line(&format!(
                                "[{}] reorder rejected: {e}",
                                self.meta.instance
                            ));
                        }
                    }
                }
            }
            Release::DockMove => {
                let request = AnchorRequest {
                    instance: self.meta.instance.clone(),
                    norm_x: self.placement_anchor.norm_x,
                    norm_y: self.placement_anchor.norm_y,
                };
                if let Err(e) = self.host.move_anchor(&request) {
                    self.placement_anchor = anchor_of(&self.profile);
                    self.anchor = DockAnchor { norm_x: g.anchor0.0, norm_y: g.anchor0.1 };
                    log_line(&format!("[{}] anchor rejected: {e}", self.meta.instance));
                }
            }
            Release::Cancelled => {
                // 取消：锚点回滚到按下时的值，不留半路状态。
                self.anchor = DockAnchor { norm_x: g.anchor0.0, norm_y: g.anchor0.1 };
                self.placement_anchor = anchor_of(&self.profile);
            }
        }
        self.hovered = hovered;
        self.ensure_animation(cx);
    }

    fn cancel_standard_gesture(&mut self, cx: &mut Context<Self>) {
        if let Some(gesture) = self.gesture.take() {
            self.surface_dirty = true;
            self.anchor = DockAnchor { norm_x: gesture.anchor0.0, norm_y: gesture.anchor0.1 };
            self.placement_anchor = anchor_of(&self.profile);
            self.hovered = None;
            self.ensure_animation(cx);
        }
    }

    fn click_slot(&mut self, index: usize, cx: &mut Context<Self>) {
        let cells = slot_cells(&self.profile);
        let Some(cell) = cells.get(index) else { return };
        let slot_id = cell.slot_id.clone();
        let bound = astradock_gpui_prototype::dock::profile_view::binding_at(&self.profile, &slot_id)
            .filter(|binding| !binding.source.trim().is_empty())
            .map(|binding| (binding.id.clone(), binding.name.clone()));
        let Some((binding_id, name)) = bound else {
            self.host.empty_click(&self.meta.instance, &slot_id);
            self.click = Some((index, Instant::now()));
            self.ensure_animation(cx);
            return;
        };
        let request = LaunchRequest {
            instance: self.meta.instance.clone(),
            slot_id: slot_id.clone(),
            binding_id,
        };
        match self.host.launch(&request) {
            Ok(()) => {
                self.click = Some((index, Instant::now()));
                log_line(&format!("[{}] launch {name} ({slot_id})", self.meta.instance));
                self.ensure_animation(cx);
            }
            Err(e) => log_line(&format!(
                "[{}] launch failed for {slot_id}: {e}",
                self.meta.instance
            )),
        }
    }

    fn native_drop(
        &mut self,
        path: &str,
        point: windows::Win32::Foundation::POINTL,
        commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let slot = screen_to_client(self.hwnd, point.x, point.y)
            .and_then(|(x, y)| {
                if let Some(frame) = self.center.presented() {
                    match frame.hit_client(Point::new(x, y)) {
                        Some(styles::Hit::Slot { display_index, .. }) => Some(display_index),
                        _ => None,
                    }
                } else {
                    self.frame.as_ref().and_then(|frame| frame.hit_index(x, y))
                }
            })
            .and_then(|index| slot_cells(&self.profile).into_iter().nth(index));
        let Some(slot) = slot.filter(|slot| {
            astradock_gpui_prototype::settings::params::normalize_enable_shortcut_drop(self.profile.params.get("enableShortcutDrop"))
                && self.profile.enabled
                && is_empty_slot(&self.profile, &slot.slot_id)
        }) else {
            if commit {
                log_line(&format!("[{}] drop rejected: no enabled empty slot at cursor", self.meta.instance));
            }
            return false;
        };
        if !commit {
            return true;
        }
        let request = DropRequest {
            instance: self.meta.instance.clone(),
            slot_id: slot.slot_id,
            paths: vec![path.to_owned()],
        };
        match self.host.drop_paths(&request) {
            Ok(()) => {
                log_line(&format!("[{}] drop saved to {}", self.meta.instance, request.slot_id));
                window.refresh();
                cx.notify();
                true
            }
            Err(error) => {
                log_line(&format!("[{}] drop rejected for {}: {error}", self.meta.instance, request.slot_id));
                false
            }
        }
    }

    fn dock_drag_enabled(&self) -> bool {
        flag(&self.profile, "enableDockDrag", true)
    }

    fn request_images(&mut self, cx: &mut Context<Self>) {
        if self.image_request_started { return; }
        self.image_request_started = true;
        let profile = self.profile.clone();
        if profile.shortcuts.is_empty() { return; }
        let generation = self.image_generation;
        let job = cx.background_executor().spawn(async move { load_profile_images(&profile) });
        cx.spawn(async move |weak, cx| {
            let images = job.await;
            if let Some(view) = weak.upgrade() {
                let _ = view.update(cx, |view, cx| {
                    if generation == view.image_generation {
                        view.images = images;
                        cx.notify();
                    }
                });
            }
        }).detach();
    }
    #[cfg(test)]
    pub(crate) fn test_hover_clears_without_a_mouse_move(&mut self, cx: &mut Context<Self>) -> bool {
        self.hovered = Some(0);
        self.poll_pointer(cx);
        self.hovered.is_none()
    }

    pub fn poll_pointer(&mut self, cx: &mut Context<Self>) {
        if styles::runtime::CenterStyle::from_profile(&self.profile).is_none() {
            if self.gesture.is_some() && !has_mouse_capture(self.hwnd) {
                self.cancel_standard_gesture(cx);
            }
            let previous = self.reveal_progress;
            self.update_pointer_target();
            // The shaped window stops receiving mouse moves as soon as the
            // cursor crosses its native region into the desktop or taskbar.
            let left_dock = self.hovered.is_some()
                && self.gesture.is_none()
                && pointer_hit(self.hwnd, self.frame.as_ref()).is_none();
            if left_dock {
                self.hovered = None;
            }
            let bar_hover_changed = if self.gesture.is_none() {
                let over_bar = self.pointer_over_bar();
                self.bar_fade.observe_hover(over_bar)
            } else {
                false
            };
            if left_dock || bar_hover_changed || previous != self.reveal_progress {
                self.ensure_animation(cx);
            }
            return;
        }
        self.center.set_pointer(screen_pointer());
        if self.center.wants_frame() {
            self.ensure_animation(cx);
        }
    }

    fn update_pointer_target(&mut self) {
        if !astradock_gpui_prototype::settings::params::effective_bool(&self.profile.params, "autoHideDock") {
            self.reveal_progress = 1.;
        } else if let Some(pointer) = screen_pointer() {
            self.reveal_progress = u8::from(self.reveal_zone().is_some_and(|zone| {
                zone.contains(pointer.x as i32, pointer.y as i32)
            })) as f64;
        }
    }

    fn scene_from_client(&self, x: f64, y: f64) -> (f64, f64) {
        client_to_scene(x, y, self.meta.monitor, client_screen_origin(self.hwnd).unwrap_or(self.meta.monitor_origin))
    }

    fn compute_drag_bar(
        &self, frame: &DockFrame, origin: (i32, i32),
    ) -> Option<astradock_gpui_prototype::dock::frame::PxRect> {
        use astradock_gpui_prototype::dock::frame::PxRect;
        use astradock_gpui_prototype::settings::params::{effective_bool, effective_number};
        let params = &self.profile.params;
        if !effective_bool(params, "enableDockDrag") { return None; }
        let band = frame.band?;
        let work = frame.glyphs.first()?.bounds;
        let vertical = effective_layout_mode(&self.params, self.placement_anchor) == 2;
        let k = self.meta.monitor.height() as f64 / REF_HEIGHT;
        let centered = band.center();
        let length = ((if vertical { band.height() } else { band.width() }) as f64 * 0.45)
            .clamp(140. * k, 420. * k);
        let mask = effective_number(params, "maskSize");
        let mut edge_min = f64::INFINITY;
        let mut edge_max = f64::NEG_INFINITY;
        for glyph in frame.glyphs.iter().filter(|glyph| glyph.visible && glyph.capture.intersects(&work)) {
            let (x, y) = glyph.visual.center();
            let position = if vertical { x } else { y };
            let half = glyph.visual.w * mask / 2.;
            edge_min = edge_min.min(position - half);
            edge_max = edge_max.max(position + half);
        }
        if !edge_min.is_finite() { return None; }
        let thickness = (DRAG_BAR_THICKNESS_SCENE * k).max(1.);
        let offset = effective_number(params, "dragBarOffset") * k;
        let near = edge_min - offset - thickness;
        let far = edge_max + offset;
        let (low, high, middle, prefer_far) = if vertical {
            (work.left, work.right, centered.1,
                centered.0 + f64::from(origin.0) < f64::from(self.meta.monitor.left) + f64::from(self.meta.monitor.width()) / 2.)
        } else {
            (work.top, work.bottom, centered.0,
                (centered.1 + f64::from(origin.1 - self.meta.monitor.top)) * 100. / f64::from(self.meta.monitor.height())
                    >= self.params.horizontal_split_line)
        };
        let perpendicular = if (prefer_far && far + thickness <= high as f64) || near < low as f64 { far } else { near };
        let along = middle - length / 2.;
        let (x, y, w, h) = if vertical { (perpendicular, along, thickness, length) }
            else { (along, perpendicular, length, thickness) };
        let bar = PxRect::new(
            (x.floor() as i32).max(work.left), (y.floor() as i32).max(work.top),
            ((x+w).ceil() as i32).min(work.right), ((y+h).ceil() as i32).min(work.bottom),
        );
        (!bar.is_empty()).then_some(bar)
    }

    #[cfg(test)]
    pub(crate) fn reveal_zone_counts(&self) -> (u64, u64) {
        (self.reveal_zone_recomputes.get(), self.reveal_zone_hits.get())
    }

    pub fn reveal_zone(&self) -> Option<astradock_gpui_prototype::dock::frame::PxRect> {
        if styles::runtime::CenterStyle::from_profile(&self.profile).is_some() { return None; }
        let surface = self.desktop_surface.or_else(|| native_surface(self.hwnd))?;
        let origin = (surface.client.left, surface.client.top);
        let client = (surface.client.width(), surface.client.height());
        let hwnd = input_region::win32::hwnd_from_raw(self.hwnd);
        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
        if client.0 <= 0 || client.1 <= 0 || dpi == 0 {
            self.reveal_zone_cache.set(None);
            return None;
        }
        let scale = f64::from(dpi.max(96)) / 96.;
        let key = RevealZoneKey::new(
            self.meta.monitor, self.meta.work, origin, client, dpi as i32,
            generation_for(client.0, client.1, (self.meta.monitor.height() as f64 / client.1 as f64 * 1000.0) as i64),
            effective_layout_mode(&self.params, self.placement_anchor),
            self.anchor,
        );
        if let Some((cached_key, zone)) = self.reveal_zone_cache.get() {
            if cached_key == key {
                #[cfg(test)]
                self.reveal_zone_hits.set(self.reveal_zone_hits.get() + 1);
                return zone;
            }
        }
        #[cfg(test)]
        self.reveal_zone_recomputes.set(self.reveal_zone_recomputes.get() + 1);
        let zone = self.reveal_zone_from_geometry(client, origin, scale);
        self.reveal_zone_cache.set(Some((key, zone)));
        zone
    }

    fn reveal_zone_from_geometry(&self, client: (i32, i32), origin: (i32, i32), scale: f64) -> Option<astradock_gpui_prototype::dock::frame::PxRect> {
        use astradock_gpui_prototype::dock::frame::PxRect;
        use astradock_gpui_prototype::settings::params::effective_number;
        let expanded = dock_initial_state(
            &self.params, self.state.slots.len(),
            normalized_to_scene(self.anchor.norm_x, self.anchor.norm_y, self.meta.monitor),
            effective_layout_mode(&self.params, self.placement_anchor),
        );
        let frame = build_frame(&expanded, self.meta.monitor, origin, Some(self.meta.work), client, 0);
        let mut rects = frame.glyphs.iter().filter(|glyph| glyph.visible && glyph.capture.intersects(&glyph.bounds))
            .map(|glyph| {
                let (x, y) = glyph.visual.center();
                let radius = glyph.visual.w * effective_number(&self.profile.params, "maskSize") / 2.;
                PxRect::new((x-radius).floor() as i32, (y-radius).floor() as i32,
                    (x+radius).ceil() as i32, (y+radius).ceil() as i32)
            });
        let mut bounds = rects.next()?;
        for rect in rects {
            bounds = PxRect::new(bounds.left.min(rect.left), bounds.top.min(rect.top),
                bounds.right.max(rect.right), bounds.bottom.max(rect.bottom));
        }
        if let Some(bar) = self.compute_drag_bar(&frame, origin) {
            bounds = PxRect::new(bounds.left.min(bar.left), bounds.top.min(bar.top),
                bounds.right.max(bar.right), bounds.bottom.max(bar.bottom));
        }
        let pad = |key, legacy, dimension| {
            if !self.profile.params.contains_key(key) {
                if let Some(value) = self.profile.params.get(legacy).and_then(serde_json::Value::as_f64) {
                    return (value * f64::from(dimension) / (100. * scale)).round().clamp(0., 200.) * scale;
                }
            }
            effective_number(&self.profile.params, key) * scale
        };
        let dx = pad("triggerPaddingX", "horizontalExpand", self.meta.monitor.width()).ceil() as i32;
        let dy = pad("triggerPaddingY", "verticalExpand", self.meta.monitor.height()).ceil() as i32;
        let work = self.meta.work;
        let zone = PxRect::new(
            (origin.0 + bounds.left - dx).max(work.left), (origin.1 + bounds.top - dy).max(work.top),
            (origin.0 + bounds.right + dx).min(work.right), (origin.1 + bounds.bottom + dy).min(work.bottom),
        );
        (!zone.is_empty()).then_some(zone)
    }
}

/// 常量大小的 F08 触发区缓存键：无字符串、无分配；配置变更由 set_profile 显式失效。
#[derive(Clone, Copy, Debug, PartialEq)]
struct RevealZoneKey {
    monitor: MonitorRect,
    work: MonitorRect,
    origin: (i32, i32),
    client: (i32, i32),
    dpi: i32,
    generation: u64,
    layout_mode: i32,
    anchor_x_bits: u64,
    anchor_y_bits: u64,
}

impl RevealZoneKey {
    fn new(monitor: MonitorRect, work: MonitorRect, origin: (i32, i32), client: (i32, i32), dpi: i32, generation: u64, layout_mode: i32, anchor: DockAnchor) -> Self {
        Self {
            monitor, work, origin, client, dpi, generation, layout_mode,
            anchor_x_bits: anchor.norm_x.to_bits(),
            anchor_y_bits: anchor.norm_y.to_bits(),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 绘制
// ─────────────────────────────────────────────────────────────────────────────

impl Render for DockRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        self.request_images(cx);
        let layer = if let Some(frame) = self.center.presented() {
            Some(center_layer(frame, self, window))
        } else {
            self.frame.as_ref().map(|frame| standard_layer(frame, self, window))
        };

        let standard = styles::runtime::CenterStyle::from_profile(&self.profile).is_none();
        let view = cx.entity().downgrade();
        let captured_moves = standard.then(move || {
            gpui::canvas(|_, _, _| (), move |_, _, window, _| {
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Capture
                        || event.pressed_button != Some(MouseButton::Left)
                    {
                        return;
                    }
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |this, cx| {
                            if this.gesture.is_some() && has_mouse_capture(this.hwnd) {
                                this.on_move(event, window, cx);
                            }
                        });
                    }
                });
            }).absolute().size_full()
        });

        div()
            .size_full()
            .bg(transparent_black())
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                if this.gesture.is_none() {
                    this.on_move(e, window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| this.on_down(e, window, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, window, cx| this.on_up(e, window, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, window, cx| {
                    if this.gesture.is_some() {
                        this.on_up(e, window, cx);
                    }
                }),
            )
            .children(layer)
            .children(captured_moves)
    }
}

fn center_layer(
    frame: &styles::runtime::CenterFrame,
    dock: &DockRoot,
    window: &Window,
) -> gpui::Div {
    use styles::preview::{DockPreviewFrame, PaintItem, PaintKind};
    let profile = &dock.profile;
    let scale = f64::from(window.scale_factor()).max(f64::EPSILON);
    let bounds = window.viewport_size();
    let mut items = Vec::new();
    let make_item = |glyph: styles::runtime::PhysicalGlyph, opacity: f64, slot, kind| {
        let (radius, rotation) = match glyph.shape {
            styles::Shape::Circle => (0.5, 0.0),
            styles::Shape::RoundedSquare { corner_ratio, screen_rotation } => (corner_ratio, screen_rotation),
        };
        let side = glyph.side / scale;
        PaintItem {
            x: (glyph.center.x / scale - side / 2.) as f32,
            y: (glyph.center.y / scale - side / 2.) as f32,
            w: side as f32, h: side as f32, radius: (radius * side) as f32,
            opacity: opacity as f32, rotation: rotation as f32, selected: false, slot, kind,
        }
    };
    for cell in frame.visible_slots() {
        let kind = if let Some(appearance) = profile.slot_appearance.get(&cell.id) {
            PaintKind::Text { appearance: appearance.clone() }
        } else if let Some(binding) = astradock_gpui_prototype::dock::profile_view::binding_at(profile, &cell.id) {
            PaintKind::Application { binding_id: binding.id.clone(), fallback: binding.name.clone() }
        } else {
            PaintKind::Empty { number: cell.display_index + 1 }
        };
        items.push(make_item(cell.visual, cell.opacity, astradock_gpui_prototype::config::slot_index_of_id(&cell.id), kind));
    }
    if frame.hub.is_visible() {
        items.push(make_item(frame.hub.visual, frame.hub.opacity, None,
            PaintKind::Hub { logo_ratio: frame.hub.logo_ratio as f32 }));
    }
    draw_layer(DockPreviewFrame {
        width: f32::from(bounds.width), height: f32::from(bounds.height), items,
    }, frame.style == styles::runtime::CenterStyle::EightWay, dock, 0.0)
}

fn standard_layer(frame: &DockFrame, dock: &DockRoot, window: &Window) -> gpui::Div {
    use styles::preview::{DockPreviewFrame, PaintItem, PaintKind};
    use astradock_gpui_prototype::settings::params::{effective_bool, effective_number};
    let scale = f64::from(window.scale_factor()).max(f64::EPSILON);
    let bounds = window.viewport_size();
    let mut items = Vec::new();
    let params = &dock.profile.params;
    let base_opacity = effective_number(params, "baseOpacity");
    // The desktop decoration already paints the complete non-interactive base.
    // Keep this clipped fallback for isolated windows and failed native submissions.
    if let Some(band) = frame.band.filter(|_| base_opacity > 0. && !dock.decor.is_active()) {
        let height = f64::from(band.height()) / scale;
        let width = f64::from(band.width()) / scale;
        items.push(PaintItem {
            x: (f64::from(band.left) / scale) as f32, y: (f64::from(band.top) / scale) as f32,
            w: width as f32, h: height as f32,
            radius: (width.min(height) / 2.) as f32,
            opacity: base_surface_opacity(base_opacity, dock.state.dock_opacity) as f32,
            rotation: 0., slot: None, selected: false, kind: PaintKind::DockBase,
        });
    }
    let mask = effective_number(params, "maskSize");
    let rounded = effective_bool(params, "roundedMask");
    let corner = effective_number(params, "cornerRadius");
    for (cell, glyph) in slot_cells(&dock.profile).into_iter().zip(&frame.glyphs) {
        if !glyph.visible { continue; }
        let kind = match cell.visual {
            SlotVisual::Text { .. } => {
                let Some(appearance) = dock.profile.slot_appearance.get(&cell.slot_id) else { continue; };
                PaintKind::Text { appearance: appearance.clone() }
            }
            SlotVisual::Bound { binding_id, name, .. } => PaintKind::Application { binding_id, fallback: name },
            SlotVisual::Empty { number } => PaintKind::Empty { number: number as usize },
        };
        let empty = matches!(kind, PaintKind::Empty { .. });
        let fraction = if empty { 328. / 360. } else { mask };
        let w = glyph.visual.w * fraction / scale;
        let h = glyph.visual.h * fraction / scale;
        let (x, y) = glyph.visual.center();
        let radius = if empty { 0.5 } else if rounded { corner.clamp(0., 0.5) } else { 0. };
        items.push(PaintItem {
            x: (x / scale - w / 2.) as f32, y: (y / scale - h / 2.) as f32,
            w: w as f32, h: h as f32, radius: (w.min(h) * radius) as f32,
            opacity: glyph.alpha as f32, rotation: 0., selected: false,
            slot: astradock_gpui_prototype::config::slot_index_of_id(&cell.slot_id), kind,
        });
    }
    let layer = draw_layer(DockPreviewFrame {
        width: f32::from(bounds.width), height: f32::from(bounds.height), items,
    }, false, dock, astradock_gpui_prototype::product_assets::image_feather(&dock.profile));
    layer.children(dock.drag_bar.map(|bar| {
        let gesture = dock.gesture.as_ref().map(|gesture| gesture.gesture);
        let alpha = dock.bar_fade.paint_opacity(gesture, dock.state.dock_opacity) as f32;
        div().absolute().left(px((bar.left as f64 / scale) as f32))
            .top(px((bar.top as f64 / scale) as f32))
            .w(px((bar.width() as f64 / scale) as f32))
            .h(px((bar.height() as f64 / scale) as f32)).rounded_full()
            .bg(rgba(pack_rgba(0xEBEFF7, alpha)))
    }))
}

fn draw_layer(
    frame: styles::preview::DockPreviewFrame,
    eightway: bool,
    dock: &DockRoot,
    edge_softness: f32,
) -> gpui::Div {
    styles::preview_paint::render_with_outline_and_softness(
        frame, eightway, astradock_gpui_prototype::settings::theme::DARK,
        |slot, _| dock.images.get(&slot).map(|image| image.image.clone()),
        |slot| dock.running_outline(slot),
        edge_softness,
    ).absolute()
}

impl DockRoot {
    fn running_outline(&self, slot: u32) -> Option<gpui::Rgba> {
        let id = format!("i{}", slot + 1);
        if !self.breath_condition() || !self.running_slots.contains(&id) { return None; }
        let rgb = self.profile.slot_appearance.get(&id)
            .and_then(|appearance| parse_rgba_str(&appearance.background).filter(|color| color & 0xff != 0)
                .or_else(|| parse_rgba_str(&appearance.foreground)))
            .map(|rgba| rgba >> 8)
            .or_else(|| self.images.get(&slot).map(|art| {
                let [r, g, b] = art.dominant;
                (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
            })).unwrap_or(0x4DA3FF);
        Some(rgba(pack_rgba(rgb, breath_opacity(breath_phase(Instant::now())))))
    }
}

/// 呼吸相位（0..1）。只读当前时刻、不累计：窗口线程被别的活占着也不会漂移。
fn breath_phase(now: Instant) -> f32 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    let cycle_nanos = u128::from(BREATH_PERIOD_MS) * 1_000_000;
    let elapsed_nanos = now.saturating_duration_since(*START).as_nanos();
    (elapsed_nanos % cycle_nanos) as f32 / cycle_nanos as f32
}

/// 呼吸透明度：0.25–0.8，与 spec §5 F26 一致（余弦往返，不做亮度替换）。
fn breath_opacity(phase: f32) -> f32 {
    let phase = phase.rem_euclid(1.);
    RUNNING_BREATH_MIN
        + (RUNNING_BREATH_MAX - RUNNING_BREATH_MIN) * (1. - (phase * std::f32::consts::TAU).cos()) / 2.
}

fn client_screen_origin(hwnd: isize) -> Option<(i32, i32)> {
    use windows::Win32::{Foundation::POINT, Graphics::Gdi::ClientToScreen};
    let mut point = POINT::default();
    unsafe { ClientToScreen(input_region::win32::hwnd_from_raw(hwnd), &mut point) }
        .as_bool().then_some((point.x, point.y))
}

fn screen_pointer() -> Option<Point> {
    astradock_gpui_prototype::windows::summon::win32::cursor_position()
        .map(|(x, y)| Point::new(f64::from(x), f64::from(y)))
}

fn pack_rgba(hex: u32, alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0) as u32;
    ((hex >> 16) & 0xFF) << 24 | ((hex >> 8) & 0xFF) << 16 | (hex & 0xFF) << 8 | a
}


// ─────────────────────────────────────────────────────────────────────────────
// 标准黄金诊断入口（--tiles 之外的默认路径）
// ─────────────────────────────────────────────────────────────────────────────

/// 旧 CLI 参数（保持 main.rs 的调用点不变）。
#[derive(Clone, Debug)]
pub struct DockArgs {
    pub auto_exit_ms: Option<u64>,
    /// 建窗目标选择（由 main.rs 的 --screens 解析得到）。
    pub screens: astradock_gpui_prototype::windows::monitors::ScreenSelection,
    pub mount_desktop: bool,
}

/// 诊断宿主：**不启动任何程序、不写配置**，只记录意图。
///
/// 黄金诊断必须有这个"什么也不做"的宿主：否则一次误点就会真的拉起用户的程序。
struct DiagnosticHost;

impl DockHost for DiagnosticHost {
    fn launch(&self, request: &LaunchRequest) -> Result<(), HostError> {
        log_line(&format!(
            "[{}] diag host: launch slot={} binding={} (not executed)",
            request.instance, request.slot_id, request.binding_id
        ));
        Ok(())
    }
    fn reorder(&self, request: &ReorderRequest) -> Result<(), HostError> {
        log_line(&format!(
            "[{}] diag host: reorder -> {} (not persisted)",
            request.instance,
            request.order.join(",")
        ));
        Ok(())
    }
    fn move_anchor(&self, request: &AnchorRequest) -> Result<(), HostError> {
        log_line(&format!(
            "[{}] diag host: anchor -> ({:.4},{:.4}) (not persisted)",
            request.instance, request.norm_x, request.norm_y
        ));
        Ok(())
    }
    fn drop_paths(&self, request: &DropRequest) -> Result<(), HostError> {
        log_line(&format!(
            "[{}] diag host: drop {} path(s) on {} (not bound)",
            request.instance,
            request.paths.len(),
            request.slot_id
        ));
        Ok(())
    }
}

/// 夹具配置：12 槽、**全部空槽**，但每槽带 F21 文字外观。
///
/// 用文字外观而不是真实绑定：诊断路径绝不能因为夹具而尝试启动进程。
/// 颜色取自 dock::fixture，尺寸/间距取 L3，因此布局与黄金值一致。
fn fixture_profile() -> MonitorProfile {
    let mut profile = MonitorProfile {
        slot_count: astradock_gpui_prototype::dock::fixture::FIXTURE_SLOTS as u32,
        enabled: true,
        ..Default::default()
    };
    for (index, color) in astradock_gpui_prototype::dock::fixture::FIXTURE_COLORS
        .iter()
        .enumerate()
    {
        profile.slot_appearance.insert(
            format!("i{}", index + 1),
            astradock_gpui_prototype::config::SlotAppearance {
                kind: "text".to_string(),
                text: format!("{}", index + 1),
                foreground: "#FFFFFFFF".to_string(),
                background: format!("#{color:08X}"),
                unknown: Default::default(),
            },
        );
    }
    let (x, y) = astradock_gpui_prototype::dock::fixture::fixture_anchor();
    profile.layout.anchor = astradock_gpui_prototype::config::Anchor { x, y };
    profile
}

/// 标准样式 Dock 的诊断入口：按 --screens 在每块目标屏上开一个真实窗口。
///
/// 与产品入口的区别只有两处：配置来自夹具、宿主是只记录不执行的 DiagnosticHost。
/// 窗口创建、区域、桌面层、输入路径全部是产品代码。
pub fn run(args: DockArgs) {
    use astradock_gpui_prototype::windows::monitors::select_targets;

    let auto_exit = args.auto_exit_ms;
    let selection = args.screens;
    let mount = args.mount_desktop;

    gpui::Application::new().run(move |cx: &mut App| {
        let monitors = crate::monitors_snapshot();
        if monitors.is_empty() {
            log_line("dock: no monitors enumerated; nothing shown");
            cx.quit();
            return;
        }
        let targets = select_targets(&monitors, selection);
        if targets.is_empty() {
            log_line("dock: no monitor selected; nothing shown");
            cx.quit();
            return;
        }

        let host: Rc<dyn DockHost> = Rc::new(DiagnosticHost);
        let mut opened = 0usize;
        for index in &targets {
            let monitor = monitors[*index].clone();
            let instance = monitor.instance_id();
            match open_dock(cx, monitor, fixture_profile(), host.clone(), mount) {
                Ok(_) => {
                    opened += 1;
                    log_line(&format!("dock: standard window opened on {instance}"));
                }
                Err(reason) => {
                    log_line(&format!("dock: open_dock failed on {instance}: {reason}"));
                }
            }
        }
        if opened == 0 {
            log_line("dock: every monitor failed; quitting");
            cx.quit();
            return;
        }

        if let Some(ms) = auto_exit {
            log_line(&format!("dock: auto exit in {ms} ms (self-test only)"));
            cx.spawn(async move |cx: &mut AsyncApp| {
                gpui::Timer::after(std::time::Duration::from_millis(ms)).await;
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });
}
/// #RRGGBBAA 或 #RRGGBB -> rgba hex。
fn parse_rgba_str(raw: &str) -> Option<u32> {
    let s = raw.trim().trim_start_matches('#');
    let v = u32::from_str_radix(s, 16).ok()?;
    match s.len() {
        6 => Some((v << 8) | 0xFF),
        8 => Some(v),
        _ => None,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 纯函数式小工具
// ─────────────────────────────────────────────────────────────────────────────

/// 配置 -> 运行时参数。参数覆盖层是稀疏项，缺失取 L3 缺省；**只读**。
fn params_of(profile: &MonitorProfile, monitor: MonitorRect) -> DockParams {
    let raw = RawParams {
        base_size: num(profile, "baseSize", RawParams::L3.base_size),
        hover_size: num(profile, "hoverSize", RawParams::L3.hover_size),
        base_spacing: num(profile, "baseSpacing", RawParams::L3.base_spacing),
        hover_push_amount: num(profile, "hoverPushAmount", RawParams::L3.hover_push_amount),
        base_alpha: num(profile, "basealpha", RawParams::L3.base_alpha),
        hover_alpha: num(profile, "hoveralpha", RawParams::L3.hover_alpha),
        alpha_effect_falloff: num(
            profile,
            "alphaEffectFalloff",
            RawParams::L3.alpha_effect_falloff,
        ),
        anim_speed: num(profile, "animSpeed", RawParams::L3.anim_speed),
        dock_opacity_speed: num(profile, "dockOpacitySpeed", RawParams::L3.dock_opacity_speed),
        overall_scale: num(profile, "overallScale", RawParams::L3.overall_scale),
        click_anim_scale: num(profile, "clickAnimScale", RawParams::L3.click_anim_scale),
        click_anim_duration: num(
            profile,
            "clickAnimDuration",
            RawParams::L3.click_anim_duration,
        ),
        auto_layout: flag(profile, "autoLayout", RawParams::L3.auto_layout),
        layout_mode: num(profile, "layoutMode", RawParams::L3.layout_mode as f64) as i32,
        vertical_zone_width: num(
            profile,
            "verticalZoneWidth",
            RawParams::L3.vertical_zone_width,
        ),
        horizontal_split_line: num(
            profile,
            "horizontalSplitLine",
            RawParams::L3.horizontal_split_line,
        ),
        reveal_distance: num(profile, "revealDistance", RawParams::L3.reveal_distance),
        vertical_expand: num(profile, "verticalExpand", RawParams::L3.vertical_expand),
        horizontal_expand: num(profile, "horizontalExpand", RawParams::L3.horizontal_expand),
        hover_smoothness: num(profile, "hoverSmoothness", RawParams::L3.hover_smoothness),
    };
    DockParams::from_raw(raw, monitor)
}

fn num(profile: &MonitorProfile, key: &str, fallback: f64) -> f64 {
    profile
        .params
        .get(key)
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite())
        .unwrap_or(fallback)
}

fn flag(profile: &MonitorProfile, key: &str, fallback: bool) -> bool {
    profile
        .params
        .get(key)
        .and_then(|v| v.as_bool())
        .unwrap_or(fallback)
}

/// 配置锚点 -> 归一化锚点（左上原点、0..1；y=1 贴底）。
///
/// 只夹取、不翻转。原版百分比（从下往上量）的换算在配置层完成；
/// 两处各翻一次会让"选顶部"把 Dock 送到屏幕最下方。
fn anchor_of(profile: &MonitorProfile) -> DockAnchor {
    let clamp01 = |v: f64, dflt: f64| if v.is_finite() { v.clamp(0.0, 1.0) } else { dflt };
    DockAnchor {
        norm_x: clamp01(profile.layout.anchor.x, 0.5),
        norm_y: clamp01(profile.layout.anchor.y, 1.0),
    }
}

fn clamp_anchor(
    profile: &MonitorProfile,
    params: &DockParams,
    anchor: DockAnchor,
    monitor: MonitorRect,
    work: MonitorRect,
    layout_mode: i32,
) -> DockAnchor {
    let k = monitor.height() as f64 / REF_HEIGHT;
    let icon_max = 180.0 * params.base_size.max(params.hover_size) * params.click_anim_scale * k;
    let spacing_px = params.base_spacing * k;
    let span = LayoutSpan {
        layout_mode,
        icon_count: slot_cells(profile).len().max(1),
        spacing: spacing_px,
        anchor_padding: BAND_PADDING_SCENE * k + 2.0,
    };
    let c = clamp_anchor_to_work_area(
        AnchorClamp { x: anchor.norm_x, y: anchor.norm_y },
        span,
        icon_max,
        monitor,
        work,
    );
    DockAnchor { norm_x: c.x, norm_y: c.y }
}

/// Resolve hover against the drawn frame and the native window under the cursor.
fn pointer_hit(hwnd: isize, frame: Option<&DockFrame>) -> Option<usize> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, WindowFromPoint};

    let frame = frame?;
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.ok()?;
    let (x, y) = screen_to_client(hwnd, point.x, point.y)?;
    let hit = frame.hit_index(x, y)?;
    let window = input_region::win32::hwnd_from_raw(hwnd);
    (unsafe { WindowFromPoint(point) } == window).then_some(hit)
}

fn screen_to_client(hwnd: isize, x: i32, y: i32) -> Option<(f64, f64)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ScreenToClient;

    let mut point = POINT { x, y };
    unsafe { ScreenToClient(input_region::win32::hwnd_from_raw(hwnd), &mut point) }
        .as_bool()
        .then_some((f64::from(point.x), f64::from(point.y)))
}

fn event_client_position(position: gpui::Point<gpui::Pixels>, window: &Window) -> (f64, f64) {
    let scale = window.scale_factor();
    (
        f64::from((f32::from(position.x) * scale).round()),
        f64::from((f32::from(position.y) * scale).round()),
    )
}

fn has_mouse_capture(hwnd: isize) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;

    hwnd != 0 && unsafe { GetCapture() } == input_region::win32::hwnd_from_raw(hwnd)
}

fn cursor_in_client(hwnd: isize) -> Option<(f64, f64)> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::ScreenToClient;
        use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
        if hwnd == 0 {
            return None;
        }
        let mut p = POINT::default();
        if GetCursorPos(&mut p).is_err() {
            return None;
        }
        if !ScreenToClient(input_region::win32::hwnd_from_raw(hwnd), &mut p).as_bool() {
            return None;
        }
        Some((p.x as f64, p.y as f64))
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        None
    }
}

/// 拖拽矩形半宽/半高（场景单位）：由 SM_CXDRAG/SM_CYDRAG 换算，**不写死 4px**。
fn drag_rect_half(monitor: MonitorRect) -> (f64, f64) {
    let (cx, cy) = system_drag_px();
    let k = monitor.height() as f64 / REF_HEIGHT;
    let safe_k = if k > 0.0 { k } else { 1.0 };
    ((cx as f64 / safe_k).max(1.0), (cy as f64 / safe_k).max(1.0))
}

fn system_drag_px() -> (i32, i32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG};
        let cx = GetSystemMetrics(SM_CXDRAG);
        let cy = GetSystemMetrics(SM_CYDRAG);
        // 系统指标为 0（远程会话/极少数主题）时退回 Windows 缺省 4px，
        // 否则"任何微动都算拖拽"，图标一按就跳。
        (if cx > 0 { cx } else { 4 }, if cy > 0 { cy } else { 4 })
    }
    #[cfg(not(windows))]
    {
        (4, 4)
    }
}

/// 窗口内物理像素 -> 场景坐标（Y 向上为正）。
fn client_to_scene(
    x_px: f64,
    y_px: f64,
    monitor: MonitorRect,
    window_origin: (i32, i32),
) -> (f64, f64) {
    let k = monitor.height() as f64 / REF_HEIGHT;
    let safe_k = if k > 0.0 { k } else { 1.0 };
    let desk_x = x_px + window_origin.0 as f64;
    let desk_y = y_px + window_origin.1 as f64;
    let cx = monitor.left as f64 + monitor.width() as f64 / 2.0;
    let cy = monitor.top as f64 + monitor.height() as f64 / 2.0;
    ((desk_x - cx) / safe_k, (cy - desk_y) / safe_k)
}

// ─────────────────────────────────────────────────────────────────────────────
// 启动后段：样式 / 定位 / 区域 / 挂载 / 显示
// ─────────────────────────────────────────────────────────────────────────────


#[derive(Clone, Copy)]
struct NativeSurface {
    outer: MonitorRect,
    client: MonitorRect,
}

#[derive(Clone, Copy)]
pub(crate) struct SurfaceRequest {
    hwnd: isize,
    monitor: MonitorRect,
    full: NativeSurface,
    target: MonitorRect,
}

fn native_surface(hwnd: isize) -> Option<NativeSurface> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let mut outer = RECT::default();
    unsafe { GetWindowRect(input_region::win32::hwnd_from_raw(hwnd), &mut outer) }.ok()?;
    let (width, height) = crate::actual_client_px(hwnd)?;
    let (x, y) = client_screen_origin(hwnd)?;
    Some(NativeSurface {
        outer: MonitorRect::new(outer.left, outer.top, outer.right, outer.bottom),
        client: MonitorRect::new(x, y, x + width, y + height),
    })
}

impl SurfaceRequest {
    fn outer_bounds(self, current: NativeSurface) -> MonitorRect {
        let full = self.full.outer;
        let limit = self.full.client;
        let target = self.target;
        let outer = current.outer;
        let client = current.client;
        if target.height() < self.monitor.height() {
            MonitorRect::new(
                full.left,
                target.top.max(limit.top) - (client.top - outer.top),
                full.right,
                target.bottom.min(limit.bottom) + (outer.bottom - client.bottom),
            )
        } else if target.width() < self.monitor.width() {
            MonitorRect::new(
                target.left.max(limit.left) - (client.left - outer.left),
                full.top,
                target.right.min(limit.right) + (outer.right - client.right),
                full.bottom,
            )
        } else {
            full
        }
    }
}

fn place_surface(hwnd: isize, bounds: MonitorRect) -> Result<(), String> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetParent, GetWindowLongPtrW, SetWindowPos, GWL_STYLE, SWP_NOACTIVATE, SWP_NOZORDER, WS_CHILD,
    };

    let window = input_region::win32::hwnd_from_raw(hwnd);
    let mut position = POINT { x: bounds.left, y: bounds.top };
    unsafe {
        if GetWindowLongPtrW(window, GWL_STYLE) & WS_CHILD.0 as isize != 0 {
            let parent = GetParent(window).map_err(|error| error.to_string())?;
            if !ScreenToClient(parent, &mut position).as_bool() {
                return Err("could not translate the Dock bounds into its desktop parent".into());
            }
        }
        SetWindowPos(
            window, None, position.x, position.y, bounds.width(), bounds.height(),
            SWP_NOACTIVATE | SWP_NOZORDER,
        ).map_err(|error| error.to_string())?;
    }
    let readback = native_surface(hwnd).ok_or("Dock bounds were not readable after resize")?;
    if readback.outer != bounds || readback.client.width() <= 0 || readback.client.height() <= 0 {
        return Err("Dock bounds did not match the requested resize".into());
    }
    Ok(())
}

/// SetWindowPos synchronously dispatches GPUI resize callbacks. Temporarily
/// empty the native region and do the resize outside all App borrows.
pub(crate) fn apply_surface_request(
    handle: gpui::WindowHandle<DockRoot>,
    request: SurfaceRequest,
    cx: &mut AsyncApp,
) -> bool {
    let Some(before) = native_surface(request.hwnd) else { return false; };
    let mut outer = request.outer_bounds(before);
    if outer.width() <= 0 || outer.height() <= 0 {
        outer = request.full.outer;
    }
    if outer == before.outer {
        return true;
    }
    let ready = handle.update(cx, |view, _, _| {
        if view.hwnd != request.hwnd || view.requested_surface != Some(request.target) || !view.mounted {
            return false;
        }
        view.region_sequence = view.region_sequence.wrapping_add(1);
        let empty = styles::runtime::CenterRegion {
            clip: PxRect::new(0, 0, 0, 0),
            contours: Vec::new(),
        };
        if let Err(error) = styles::windows_region::submit(
            &empty, view.hwnd, view.region_sequence, None, (0, 0),
        ) {
            log_line(&format!("[{}] could not suspend Dock input for resize: {error:?}", view.meta.instance));
            return false;
        }
        view.region_applied = None;
        view.region_geometry = None;
        view.clear_decor();
        true
    }).unwrap_or(false);
    if !ready {
        return false;
    }

    let publish = |cx: &mut AsyncApp| {
        handle.update(cx, |view, window, context| {
            let ok = view.rebuild_frame();
            window.refresh();
            context.notify();
            ok
        }).unwrap_or(false)
    };
    if let Err(error) = place_surface(request.hwnd, outer) {
        log_line(&format!("dock surface resize: {error}"));
    } else if publish(cx) {
        return true;
    }
    if let Err(error) = place_surface(request.hwnd, request.full.outer) {
        log_line(&format!("dock full-size surface fallback: {error}"));
    }
    if publish(cx) {
        return true;
    }
    let _ = handle.update(cx, |view, window, _| {
        view.mounted = false;
        window.remove_window();
    });
    false
}

async fn startup(
    cx: &mut AsyncApp,
    handle: gpui::WindowHandle<DockRoot>,
    host: &dyn DockHost,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::HiDpi::GetDpiForWindow;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        };
        let (hwnd, meta) = handle
            .update(cx, |view, _w, _cx| (view.hwnd, view.meta.clone()))
            .map_err(|e| format!("window: {e}"))?;
        if hwnd == 0 {
            return Err("hwnd: GPUI window exposed no Win32 HWND".into());
        }
        let w = input_region::win32::hwnd_from_raw(hwnd);
        unsafe {
            let before = GetWindowLongPtrW(w, GWL_EXSTYLE);
            let want = (WS_EX_NOACTIVATE.0 as isize) | (WS_EX_TOOLWINDOW.0 as isize);
            let _ = SetWindowLongPtrW(w, GWL_EXSTYLE, before | want);
            if GetWindowLongPtrW(w, GWL_EXSTYLE) & want != want {
                return Err("ex-style: readback missing NOACTIVATE|TOOLWINDOW".into());
            }
        }

        // 先挂桌面层、再定尺寸（与已验证原型同一顺序）。
        if meta.mount_desktop {
            let report = desktop_layer::win32::attach(hwnd, DesktopLayerMode::AboveIcons, false);
            for line in &report.log {
                log_line(&format!("[{}] attach: {line}", meta.instance));
            }
            if !report.ok {
                let _ = desktop_layer::win32::detach_to_hidden(hwnd);
                return Err(format!("mount: {:?}", report.failure));
            }
            let _ = handle
                .update(cx, |view, _w, _cx| {
                    view.mounted = true;
                })
                .map_err(|e| format!("mount: {e}"))?;
        }

        let dpi_before = unsafe { GetDpiForWindow(w) };
        if let Err(error) = place_surface(hwnd, meta.monitor) {
            if unsafe { GetDpiForWindow(w) } == dpi_before {
                return Err(format!("placement: {error}"));
            }
            // The first move across DPI boundaries can apply Windows' proposed
            // rectangle. Set the intended physical bounds again after it settles.
            place_surface(hwnd, meta.monitor).map_err(|retry| format!("placement after DPI change: {retry}"))?;
        }
        let desktop_surface = native_surface(hwnd).ok_or("client: unreadable desktop surface")?;
        let client = desktop_surface.client;
        log_line(&format!(
            "[{}] placed rect=({}, {}, {}, {}) client={}x{}",
            meta.instance, meta.monitor.left, meta.monitor.top, meta.monitor.right,
            meta.monitor.bottom, client.width(), client.height(),
        ));

        let (ready, request) = handle
            .update(cx, |view, window, cx| {
                view.desktop_surface = Some(desktop_surface);
                view.reset_standard_geometry();
                view.surface_dirty = true;
                let ready = view.rebuild_frame();
                window.refresh();
                cx.notify();
                (ready, view.take_surface_request())
            })
            .map_err(|e| format!("frame: {e}"))?;
        if !ready {
            return Err("region: first submission refused".into());
        }
        #[cfg(test)]
        let request = request.filter(|_| std::env::var_os("ASTRADOCK_PROBE_FULL_SURFACE").is_none());
        if let Some(request) = request {
            // Initial startup is still hidden. The transaction can use the
            // full-size placement if the narrower surface is rejected.
            apply_surface_request(handle, request, cx);
        }

        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                IsWindowVisible, ShowWindow, SW_SHOWNOACTIVATE,
            };
            let _ = ShowWindow(w, SW_SHOWNOACTIVATE);
            if !IsWindowVisible(w).as_bool() {
                return Err("show: window still invisible".into());
            }
        }
        host.set_running_sampling(&meta.instance, true);
        log_line(&format!("[{}] dock shown (SW_SHOWNOACTIVATE)", meta.instance));
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (cx, handle, host);
        Err("platform: only Windows".into())
    }
}
#[cfg(test)]
mod reveal_zone_key_tests {
    use super::*;

    #[test]
    fn key_is_constant_size_and_changes_only_on_real_inputs() {
        let monitor = MonitorRect::new(0, 0, 1920, 1080);
        let anchor = DockAnchor { norm_x: 0.5, norm_y: 0.88 };
        let base = RevealZoneKey::new(monitor, monitor, (0, 0), (1920, 1080), 96, 42, 1, anchor);
        assert_eq!(base, RevealZoneKey::new(monitor, monitor, (0, 0), (1920, 1080), 96, 42, 1, anchor));
        assert_ne!(base, RevealZoneKey::new(monitor, monitor, (10, 0), (1920, 1080), 96, 42, 1, anchor));
        assert_ne!(base, RevealZoneKey::new(monitor, monitor, (0, 0), (1280, 720), 96, 43, 1, anchor));
        assert_ne!(base, RevealZoneKey::new(monitor, monitor, (0, 0), (1920, 1080), 144, 42, 1, anchor));
        assert_ne!(base, RevealZoneKey::new(monitor, monitor, (0, 0), (1920, 1080), 96, 42, 2, anchor));
        assert_ne!(base, RevealZoneKey::new(monitor, monitor, (0, 0), (1920, 1080), 96, 42, 1,
            DockAnchor { norm_x: 0.51, norm_y: 0.88 }));
    }
}


#[cfg(test)]
mod animation_schedule_tests {
    use super::*;

    #[test]
    fn drag_bar_leaving_native_region_wakes_once_and_fades_to_idle() {
        let mut bar = DragBarFade::default();
        assert!(bar.observe_hover(true));
        assert!(!bar.observe_hover(true));
        assert!(!bar.advance(None, 20., 1.));
        assert_eq!(bar.paint_opacity(None, 1.), 1.);

        // A pointer poll is enough to report departure; there is no window event.
        assert!(bar.observe_hover(false));
        assert!(!bar.observe_hover(false));
        assert!(bar.advance(None, 20., 0.016));
        assert!(bar.paint_opacity(None, 1.) < 1.);
        assert!(!bar.advance(None, 20., 1.));
        assert_eq!(bar.paint_opacity(None, 1.), 0.12);
        assert!(!bar.observe_hover(false));
    }

    #[test]
    fn drag_bar_whole_dock_drag_is_fully_lit_before_the_next_fade_step() {
        let bar = DragBarFade::default();
        assert_eq!(bar.paint_opacity(Some(Gesture::DockDrag), 0.5), 0.5);
        assert_eq!(bar.paint_opacity(Some(Gesture::IconDrag), 0.5), 0.06);
    }

    /// 有运行提醒、但已经没有交互动画时：调度器必须走**纯呼吸**分支。
    ///
    /// 这条直接盯住原缺陷：旧实现让 `running_slots` 非空本身维持循环，
    /// 于是每 16ms 重新 `dock_tick` + `rebuild_frame`（几何与原生区域都被重算）。
    #[test]
    fn settled_running_dock_only_breathes() {
        let duty = pump_duty(false, false, true);
        assert_eq!(duty, PumpDuty::Breath);
        assert_ne!(duty, PumpDuty::Interaction, "纯呼吸不得走几何分支");
    }

    /// 交互优先：悬停、点击、拖拽、展开收起仍然走原来那条交互动画分支。
    #[test]
    fn interaction_still_owns_the_geometry_branch() {
        let hovered = pump_duty(true, false, true);
        let clicking = pump_duty(false, true, true);
        assert_eq!(hovered, PumpDuty::Interaction);
        assert_eq!(clicking, PumpDuty::Interaction);
        // 交互节奏仍是原帧间隔，观感不变。
        assert_eq!(PumpDuty::Interaction.delay_ms(), FRAME_MS);
        // 呼吸节奏独立，且明显慢于交互帧。
        assert_eq!(PumpDuty::Breath.delay_ms(), BREATH_SAMPLE_MS);
        assert!(PumpDuty::Breath.delay_ms() > PumpDuty::Interaction.delay_ms());
    }

    /// 没有交互动画、也没有运行提醒：必须收敛为空，不能继续有动画帧。
    #[test]
    fn idle_dock_has_no_animation_frame() {
        assert_eq!(pump_duty(false, false, false), PumpDuty::Idle);
    }

    /// spec §5 F26：只有「开关开启 + 明确运行 + 展开可见」才播呼吸。
    #[test]
    fn breath_requires_enabled_expanded_and_running() {
        assert!(breath_demand(true, true, 1));
        assert!(!breath_demand(false, true, 3), "开关关闭后不得有装饰动画");
        assert!(!breath_demand(true, false, 3), "收起 / 隐藏时不得有装饰动画");
        assert!(!breath_demand(true, true, 0), "没有明确运行项不得呼吸");
        assert!(!breath_demand(false, false, 0));
    }

    /// **单窗最多一个待执行动画帧**：任务在跑时任何输入都不得再起一个任务。
    ///
    /// 原缺陷正是这里：守卫看的是交互动画标志，而纯呼吸期间它恒为 false，
    /// 每来一次悬停 / 运行更新就会再 spawn 一个循环，最终多个任务同时等帧。
    #[test]
    fn only_one_scheduler_task_per_window() {
        let mut pump = AnimationPump::default();
        assert!(pump.claim(), "首次应当启动调度任务");
        // 纯呼吸期间反复有输入（悬停 / 运行更新 / 采样），都只能复用同一任务。
        pump.breath_active = true;
        for _ in 0..64 {
            assert!(!pump.claim(), "任务在跑时不得再起第二个");
        }
        assert_eq!(pump.starts, 1, "单窗累计启动次数必须为 1");
    }

    /// 静止但有运行提醒：每拍只走呼吸分支，交互推进与几何重建都不发生。
    ///
    /// 这条直接盯住原缺陷：旧实现让运行集合本身维持循环，于是每 16ms 都会
    /// `dock_tick` + `rebuild_frame`（Dock 几何与原生区域被反复重算）。
    #[test]
    fn settled_running_dock_repaints_without_geometry_steps() {
        let mut pump = AnimationPump { breath_active: true, ..Default::default() };
        let mut interactions = 0_u32;
        let mut repaints = 0_u32;
        for step in 0..40 {
            let phase = step as f32 / 64.;
            let out = pump.advance(false, true, phase, || {
                interactions += 1;
                false
            });
            assert!(!out.more, "静止状态不应报告交互动画");
            if out.repaint {
                repaints += 1;
            }
        }
        assert_eq!(interactions, 0, "纯呼吸不得推进交互动画（也就不会重算几何）");
        assert_eq!(pump.breath_ticks, 40);
        assert!(repaints > 0 && repaints < 40, "只在该重绘的拍上通知，实际 {repaints}");
    }

    /// 隐藏 / 关开关 / 收起：持续条件翻假，下一拍即收敛，不再有动画帧。
    #[test]
    fn hidden_dock_leaves_no_running_breathe_tick() {
        let mut pump = AnimationPump { breath_active: true, ..Default::default() };
        let mut interactions = 0_u32;
        pump.advance(false, true, 0.1, || {
            interactions += 1;
            false
        });

        // 收起 / 隐藏 / 关闭开关后条件为假。
        let out = pump.advance(false, false, 0.2, || {
            interactions += 1;
            false
        });
        assert!(!out.more && !out.repaint, "条件消失的这一拍不再重绘");
        assert!(!pump.breath_active, "持续条件必须同步翻假");
        assert_eq!(pump.duty(false), PumpDuty::Idle, "之后必须收敛为空，不留待执行帧");
        assert_eq!(interactions, 0);
    }

    /// 交互动画期间呼吸不抢分支：仍然只走一条交互动画路径。
    #[test]
    fn interaction_branch_is_not_replaced_by_breath() {
        let mut pump = AnimationPump { animating: true, breath_active: true, ..Default::default() };
        let mut interactions = 0_u32;
        let out = pump.advance(true, true, 0.3, || {
            interactions += 1;
            true
        });
        assert_eq!(interactions, 1, "交互分支必须照常推进");
        assert!(out.more, "点击未结束时还要继续出帧");
        assert_eq!(pump.breath_ticks, 0, "交互期间不走呼吸分支");
    }

    /// 纯呼吸期间来了真实输入（悬停 / 点击 / F27）：同一任务必须切到交互分支，
    /// 不能因为"已经在跑"就把这次交互吞掉。
    #[test]
    fn interaction_request_takes_over_a_running_breath_task() {
        let mut pump = AnimationPump { breath_active: true, ..Default::default() };
        assert!(pump.claim(), "呼吸先起一个任务");
        assert_eq!(pump.duty(false), PumpDuty::Breath);

        // ensure_animation 的语义：置交互标志 + 复用同一任务。
        pump.animating = true;
        assert!(!pump.claim(), "任务已在跑，不得再起第二个");
        assert_eq!(pump.duty(false), PumpDuty::Interaction, "必须切到交互分支");

        let mut interactions = 0_u32;
        let out = pump.advance(false, true, 0.5, || {
            interactions += 1;
            false
        });
        assert_eq!(interactions, 1, "交互必须被真实推进");
        assert!(out.repaint);
    }

    /// 退出 / 销毁后任务收尾：标志清空，没有任何待执行帧。
    #[test]
    fn released_task_has_no_pending_frame() {
        let mut pump = AnimationPump { animating: true, task_active: true, ..Default::default() };
        pump.release();
        assert!(!pump.task_active && !pump.animating);
        assert_eq!(pump.duty(false), PumpDuty::Idle);
        assert!(pump.claim(), "收尾后可以重新启动调度任务");
    }

    /// 呼吸周期仍是 2000ms（spec §5 F26），相位只由时刻决定、不累计。
    #[test]
    fn breath_keeps_the_two_second_period() {
        assert_eq!(BREATH_PERIOD_MS, 2000);
        let start = Instant::now();
        let quarter = start + std::time::Duration::from_millis(BREATH_PERIOD_MS / 4);
        let half = start + std::time::Duration::from_millis(BREATH_PERIOD_MS / 2);
        let phase = |now: Instant| ((now - start).as_secs_f32() * 1000. / BREATH_PERIOD_MS as f32) % 1.;
        assert!((phase(quarter) - 0.25).abs() < 1e-3);
        assert!((phase(half) - 0.5).abs() < 1e-3);
    }

    /// 呼吸透明度区间仍是 0.25–0.8，且往复（不是亮度替换）。
    #[test]
    fn breath_opacity_stays_within_the_spec_range() {
        let mut low = f32::MAX;
        let mut high = f32::MIN;
        for step in 0..200 {
            let alpha = breath_opacity(step as f32 / 200.);
            low = low.min(alpha);
            high = high.max(alpha);
        }
        assert!((low - RUNNING_BREATH_MIN).abs() < 1e-3, "最低透明度应回到 0.25，实际 {low}");
        assert!((high - RUNNING_BREATH_MAX).abs() < 1e-3, "最高透明度应到 0.8，实际 {high}");
        // 周期首尾相接，不做跳变。
        assert!((breath_opacity(0.) - breath_opacity(1.)).abs() < 1e-6);
    }

    /// 同一帧不重复通知：量化值相同就不重绘。
    #[test]
    fn identical_breath_frame_is_not_notified_twice() {
        let a = breath_quantized(0.4);
        assert_eq!(a, breath_quantized(0.4), "相同相位必须得到相同的通知判定");
        let differs = (0..64).any(|step| breath_quantized(step as f32 / 64.) != a);
        assert!(differs, "不同相位应当产生新的重绘");
    }
}

#[cfg(test)]
mod native_drag_tests {
    use super::*;
    use std::{cell::RefCell, time::Duration};
    use windows::Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::{
            Input::KeyboardAndMouse::{GetCapture, ReleaseCapture},
            WindowsAndMessaging::{SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE},
        },
    };

    #[derive(Default)]
    struct DragHost {
        anchors: RefCell<Vec<AnchorRequest>>,
        orders: RefCell<Vec<ReorderRequest>>,
    }

    impl DockHost for DragHost {
        fn launch(&self, _: &LaunchRequest) -> Result<(), HostError> {
            panic!("drag must not launch an application")
        }

        fn reorder(&self, request: &ReorderRequest) -> Result<(), HostError> {
            self.orders.borrow_mut().push(request.clone());
            Ok(())
        }

        fn move_anchor(&self, request: &AnchorRequest) -> Result<(), HostError> {
            self.anchors.borrow_mut().push(request.clone());
            Ok(())
        }

        fn drop_paths(&self, _: &DropRequest) -> Result<(), HostError> {
            panic!("dragging the bar must not bind a shortcut")
        }
    }

    fn mouse(hwnd: HWND, message: u32, x: i32, y: i32, down: bool) {
        let x = i16::try_from(x).unwrap() as u16;
        let y = i16::try_from(y).unwrap() as u16;
        let coords = u32::from(x) | (u32::from(y) << 16);
        unsafe {
            SendMessageW(hwnd, message, Some(WPARAM(usize::from(down))), Some(LPARAM(coords as isize)));
        }
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop and an isolated native Dock"]
    fn windows_drag_capture_releases_outside_and_cancels_on_loss() {
        gpui::Application::new().run(|app| {
            let monitor = crate::monitors_snapshot().into_iter().next().expect("a monitor");
            let mut profile = fixture_profile();
            profile.layout.anchor = astradock_gpui_prototype::config::Anchor { x: 0.5, y: 0.5 };
            profile.params.insert("autoHideDock".into(), false.into());
            profile.params.insert("enableDockDrag".into(), true.into());
            let host = Rc::new(DragHost::default());
            let dock = open_dock(app, monitor, profile, host.clone(), true).expect("open isolated Dock");
            app.spawn(async move |cx| {
                gpui::Timer::after(Duration::from_millis(350)).await;
                let snapshot = |cx: &mut AsyncApp| {
                    dock.update(cx, |view, _, _| {
                        let (x, y) = view.drag_bar.expect("rendered drag bar").center();
                        (
                            input_region::win32::hwnd_from_raw(view.hwnd),
                            x as i32,
                            y as i32,
                            (80. * f64::from(view.meta.monitor.height()) / REF_HEIGHT).ceil() as i32,
                            view.anchor,
                            view.gesture.as_ref().map(|g| g.gesture),
                        )
                    }).expect("isolated Dock exists")
                };
                let (hwnd, x, y, delta, initial, _) = snapshot(cx);
                let compact_size = crate::actual_client_px(hwnd.0 as isize).unwrap();
                assert!(compact_size.1 < 500, "a stable Dock starts compact");
                assert_ne!(unsafe { GetCapture() }, hwnd);
                mouse(hwnd, WM_LBUTTONDOWN, x, y, true);
                assert_eq!(unsafe { GetCapture() }, hwnd, "button down establishes native capture");
                mouse(hwnd, WM_MOUSEMOVE, x + delta, y, true);
                assert_eq!(snapshot(cx).5, Some(Gesture::DockDrag), "move advances the pressed bar");
                let expanded = dock.update(cx, |view, _, _| view.take_surface_request()).unwrap().unwrap();
                assert!(apply_surface_request(dock, expanded, cx));
                assert_eq!(unsafe { GetCapture() }, hwnd, "expansion preserves native capture");
                assert!(crate::actual_client_px(hwnd.0 as isize).unwrap().1 > compact_size.1 * 2);
                mouse(hwnd, WM_MOUSEMOVE, x + delta, -8, true);
                assert!(snapshot(cx).4.norm_y < initial.norm_y, "outside movement still advances the captured bar");
                mouse(hwnd, WM_LBUTTONUP, x + delta, -8, false);
                assert_ne!(unsafe { GetCapture() }, hwnd);
                assert!(snapshot(cx).5.is_none(), "outside release ends the gesture");
                let saved = host.anchors.borrow().clone();
                assert_eq!(saved.len(), 1);
                assert!(saved[0].norm_x > initial.norm_x, "drag commits a changed anchor");
                mouse(hwnd, WM_LBUTTONUP, -8, y, false);
                assert_eq!(*host.anchors.borrow(), saved, "duplicate release does not save again");

                let mut compact_again = false;
                for _ in 0..60 {
                    gpui::Timer::after(Duration::from_millis(30)).await;
                    if let Some(request) = dock.update(cx, |view, _, _| view.take_surface_request()).unwrap() {
                        assert!(apply_surface_request(dock, request, cx));
                        compact_again = true;
                        break;
                    }
                }
                assert!(compact_again, "release requests a compact surface once geometry settles");
                assert!(crate::actual_client_px(hwnd.0 as isize).unwrap().1 < compact_size.1 * 2);
                let (_, x, y, delta, before_loss, _) = snapshot(cx);
                mouse(hwnd, WM_LBUTTONDOWN, x, y, true);
                assert_eq!(unsafe { GetCapture() }, hwnd);
                mouse(hwnd, WM_MOUSEMOVE, x - delta, y, true);
                assert_eq!(snapshot(cx).5, Some(Gesture::DockDrag));
                unsafe { ReleaseCapture() }.expect("release our own capture");
                dock.update(cx, |view, _, cx| view.poll_pointer(cx)).unwrap();
                let (_, _, _, _, rolled_back, gesture) = snapshot(cx);
                assert!(gesture.is_none());
                assert_eq!(rolled_back.norm_x, before_loss.norm_x);
                assert_eq!(rolled_back.norm_y, before_loss.norm_y);
                mouse(hwnd, WM_LBUTTONUP, -8, y, false);
                assert_eq!(*host.anchors.borrow(), saved, "lost capture rolls back and never saves");
                assert!(host.orders.borrow().is_empty(), "the bar never reorders icons");
                cx.update(|app| app.quit()).unwrap();
            }).detach();
        });
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop and repositions an isolated native Dock"]
    fn windows_compact_surface_keeps_frame_region_and_reveal_zone_aligned() {
        use windows::Win32::{
            Foundation::RECT,
            Graphics::Gdi::{GetWindowRgnBox, SIMPLEREGION, COMPLEXREGION},
            UI::WindowsAndMessaging::GetWindowRect,
        };
        gpui::Application::new().run(|app| {
            let monitor = crate::monitors_snapshot().into_iter().next().expect("a monitor");
            let mut profile = fixture_profile();
            profile.layout.anchor = astradock_gpui_prototype::config::Anchor { x: 0.5, y: 0.68 };
            profile.params.insert("autoHideDock".into(), false.into());
            profile.params.insert("enableDockDrag".into(), true.into());
            profile.params.insert("triggerPaddingY".into(), 200.into());
            let host = Rc::new(DragHost::default());
            let handle = open_dock(app, monitor, profile, host, true).expect("open mounted Dock");
            app.spawn(async move |cx| {
                gpui::Timer::after(Duration::from_millis(350)).await;
                let snapshot = |cx: &mut AsyncApp| {
                    handle.update(cx, |view, _, _| {
                        let hwnd = input_region::win32::hwnd_from_raw(view.hwnd);
                        let frame = view.frame.as_ref().expect("frame");
                        let (ox, oy) = client_screen_origin(view.hwnd).expect("native client origin");
                        let visual: Vec<_> = frame.glyphs.iter().map(|glyph| {
                            let (x, y) = glyph.visual.center();
                            ((x + f64::from(ox)).round() as i32, (y + f64::from(oy)).round() as i32)
                        }).collect();
                        let bar = view.drag_bar.map(|r| {
                            PxRect::new(r.left + ox, r.top + oy, r.right + ox, r.bottom + oy)
                        });
                        let mut outer = RECT::default();
                        let mut region = RECT::default();
                        unsafe { GetWindowRect(hwnd, &mut outer) }.expect("outer rectangle");
                        let kind = unsafe { GetWindowRgnBox(hwnd, &mut region) };
                        assert!(kind == SIMPLEREGION || kind == COMPLEXREGION);
                        let native = PxRect::new(
                            outer.left + region.left, outer.top + region.top,
                            outer.left + region.right, outer.top + region.bottom,
                        );
                        (hwnd, outer, (ox, oy), frame.client, visual, bar, native, view.reveal_zone())
                    }).unwrap()
                };
                let (_, _, (_, compact_top), compact, compact_visual, compact_bar, compact_native, compact_zone) =
                    snapshot(cx);
                let full_request = handle.update(cx, |view, _, _| {
                    let full = view.desktop_surface.expect("startup snapshotted the desktop surface");
                    view.requested_surface = Some(view.meta.monitor);
                    SurfaceRequest { hwnd: view.hwnd, monitor: view.meta.monitor, full, target: view.meta.monitor }
                }).unwrap();
                assert!(compact.1 * 2 < full_request.full.client.height());
                assert!(apply_surface_request(handle, full_request, cx), "production transaction can expand again");
                let (_, _, _, full, visual, bar, native, zone) = snapshot(cx);
                assert_eq!(full, (full_request.full.client.width(), full_request.full.client.height()));
                assert_eq!(compact.0, full.0);
                assert_eq!(compact_visual, visual, "glyphs retain their screen coordinates");
                assert_eq!(compact_bar, bar, "the drag bar retains its screen coordinates");
                assert_eq!(compact_native, native, "native region retains its screen bounds");
                assert_eq!(compact_zone, zone, "preview and live trigger retain physical bounds");
                assert!(zone.is_some_and(|zone| zone.top < compact_top), "the trigger extends outside the smaller window");
                let request = handle.update(cx, |view, _, _| {
                    view.surface_dirty = true;
                    view.take_surface_request().expect("request restoration to compact")
                }).unwrap();
                assert!(apply_surface_request(handle, request, cx), "production transaction can shrink again");
                assert_eq!(snapshot(cx).3, compact);
                println!("native Dock client: {}x{} -> {}x{}", full.0, full.1, compact.0, compact.1);
                let request = handle.update(cx, |view, window, context| {
                    let mut profile = view.profile.clone();
                    profile.layout.anchor = astradock_gpui_prototype::config::Anchor { x: 0.17, y: 0.55 };
                    profile.params.insert("autoLayout".into(), false.into());
                    profile.params.insert("layoutMode".into(), 2.into());
                    view.set_profile(profile, window, context);
                    view.take_surface_request().expect("layout change requests a new surface")
                }).unwrap();
                assert!(apply_surface_request(handle, request, cx), "orientation change adjusts the surface");
                let (_, _, (origin_x, _), vertical, _, _, _, _) = snapshot(cx);
                assert!(vertical.0 < full.0 / 2);
                assert_eq!(vertical.1, full.1);
                assert!(origin_x > full_request.full.client.left);
                cx.update(|app| app.quit()).unwrap();
            }).detach();
        });
    }


    #[test]
    #[ignore = "requires an interactive Windows desktop and resizes only its own Dock"]
    fn windows_overflow_drag_scrolls_and_reorders_once_on_release() {
        gpui::Application::new().run(|app| {
            let monitor = crate::monitors_snapshot().into_iter().next().expect("a monitor");
            let mut profile = fixture_profile();
            profile.slot_count = 20;
            profile.layout.anchor = astradock_gpui_prototype::config::Anchor { x: 0.5, y: 0.5 };
            profile.params.extend([
                ("autoHideDock".into(), false.into()),
                ("enableDockDrag".into(), false.into()),
                ("enableDragSwap".into(), true.into()),
                ("baseSpacing".into(), 300.into()),
            ]);
            let host = Rc::new(DragHost::default());
            let dock = open_dock(app, monitor, profile, host.clone(), true).expect("open isolated Dock");
            app.spawn(async move |cx| {
                gpui::Timer::after(Duration::from_millis(350)).await;
                let (hwnd, first, x, y, screen_y, right, all_slots) = dock.update(cx, |view, _, _| {
                    let frame = view.frame.as_ref().expect("produced frame");
                    let (ox, oy) = client_screen_origin(view.hwnd).unwrap();
                    let (index, x, y) = frame.glyphs.iter().enumerate().find_map(|(i, glyph)| {
                        let (x, y) = glyph.visual.center();
                        (frame.hit_index(x, y) == Some(i)
                            && glyph.bounds.contains(x as i32, y as i32)
                            && x > 40.0 && x < f64::from(frame.client.0) / 2.0)
                            .then_some((i, x.round() as i32, y.round() as i32))
                    }).expect("visible starting icon left of center");
                    assert!(x + ox < view.meta.work.right - 40);
                    (input_region::win32::hwnd_from_raw(view.hwnd), index, x, y, y + oy,
                        view.meta.work.right, display_order(&view.profile))
                }).unwrap();
                mouse(hwnd, WM_LBUTTONDOWN, x, y, true);
                assert_eq!(unsafe { GetCapture() }, hwnd);
                mouse(hwnd, WM_MOUSEMOVE, x + 30, y, true);
                let request = dock.update(cx, |view, _, _| view.take_surface_request()).unwrap().unwrap();
                assert!(apply_surface_request(dock, request, cx));
                assert_eq!(unsafe { GetCapture() }, hwnd);
                let (ox, oy) = client_screen_origin(hwnd.0 as isize).unwrap();
                let x = right - 2 - ox;
                let y = screen_y - oy;
                mouse(hwnd, WM_MOUSEMOVE, x, y, true);
                gpui::Timer::after(Duration::from_millis(200)).await;
                let destination = dock.update(cx, |view, _, _| {
                    let drag = view.gesture.as_ref().expect("active icon drag");
                    assert_eq!(drag.gesture, Gesture::IconDrag);
                    assert_eq!(drag.slot, Some(first));
                    assert!(drag.scroll_offset < 0.0, "hovering the right edge scrolls toward later slots");
                    let (grab_x, grab_y) = drag.grabbed.unwrap();
                    assert_eq!(drag.slot_positions[first], (
                        grab_x + drag.cursor.0 - drag.scene0.0,
                        grab_y + drag.cursor.1 - drag.scene0.1,
                    ));
                    drag.insert_at.unwrap()
                }).unwrap();
                assert_ne!(destination, first);
                mouse(hwnd, WM_LBUTTONUP, x, y, false);
                mouse(hwnd, WM_LBUTTONUP, x, y, false);
                let orders = host.orders.borrow();
                assert_eq!(orders.len(), 1);
                assert_eq!(orders[0].order, move_item(&all_slots, first, destination));
                assert!(host.anchors.borrow().is_empty());
                assert!(dock.update(cx, |view, _, _| view.gesture.is_none()).unwrap());
                cx.update(|app| app.quit()).unwrap();
            }).detach();
        });
    }


    #[test]
    fn placement_uses_screen_coordinates_with_an_offset_native_parent() {
        use windows::core::w;
        use windows::Win32::{
            Foundation::HINSTANCE,
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_CHILD, WS_EX_NOACTIVATE, WS_POPUP},
        };

        struct OwnedWindow(HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        let instance = unsafe { GetModuleHandleW(None) }.unwrap();
        let parent = OwnedWindow(unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE, w!("STATIC"), w!(""), WS_POPUP,
                -500, -350, 400, 200, None, None, Some(HINSTANCE(instance.0)), None,
            )
        }.unwrap());
        let child = OwnedWindow(unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE, w!("STATIC"), w!(""), WS_CHILD,
                0, 0, 80, 40, Some(parent.0), None, Some(HINSTANCE(instance.0)), None,
            )
        }.unwrap());
        let parent_pos = native_surface(parent.0.0 as isize).unwrap().client;
        assert_ne!((parent_pos.left, parent_pos.top), (0, 0));
        let target = MonitorRect::new(
            parent_pos.left + 30, parent_pos.top + 20,
            parent_pos.left + 160, parent_pos.top + 100,
        );
        place_surface(child.0.0 as isize, target).unwrap();
        assert_eq!(native_surface(child.0.0 as isize).unwrap().outer, target);
    }

}

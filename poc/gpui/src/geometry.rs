//! 纯几何：一帧的不可变几何快照。
//!
//! 绘制、命中与 Win32 窗口区域必须全部来自同一份 FrameGeometry。
//! 任何一方自行推导坐标都会造成“看得见的地方点不到、点得到的地方看不见”。
//!
//! 坐标约定：
//! - 布局（LayoutSpec）使用场景单位（逻辑像素，窗口坐标）；
//! - 帧快照（FrameGeometry）使用物理像素（窗口坐标）；
//! - 屏幕坐标只在 screen_to_window 一处做换算。

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointF {
    pub x: f32,
    pub y: f32,
}

impl PointF {
    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }

    /// 半开区间判定：右/下边界不计入，相邻图块不会因浮点误差同时命中。
    pub fn contains(&self, p: PointF) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeometryError {
    /// 缩放系数必须为正的有限值。
    InvalidScale,
    /// 视口放不下最小图块。
    ViewportTooSmall,
    /// 没有任何图块。
    EmptyGeometry,
    /// 几何代次不匹配（窗口重建 / 旧帧）。
    StaleGeneration { expected: u64, found: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileSpec {
    pub id: u8,
    /// 场景单位。
    pub rect: RectF,
    /// 场景单位。
    pub radius: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutSpec {
    pub tiles: Vec<TileSpec>,
}

pub const TILE_COUNT: usize = 4;
/// 第 4 块是原型自带的退出入口。
pub const EXIT_TILE_ID: u8 = 4;

pub const MIN_TILE: f32 = 40.0;
pub const MAX_TILE: f32 = 72.0;
pub const TILE_GAP: f32 = 12.0;
pub const VIEWPORT_MARGIN: f32 = 16.0;
pub const TILE_RADIUS_RATIO: f32 = 0.28;

/// 由视口尺寸推导固定四块的水平布局（场景单位）。
pub fn dock_layout(viewport: RectF) -> Result<LayoutSpec, GeometryError> {
    if viewport.is_empty() {
        return Err(GeometryError::ViewportTooSmall);
    }
    let gaps = TILE_GAP * (TILE_COUNT as f32 - 1.0);
    let available = viewport.w - VIEWPORT_MARGIN * 2.0 - gaps;
    let raw = available / TILE_COUNT as f32;
    if raw < MIN_TILE {
        return Err(GeometryError::ViewportTooSmall);
    }
    let size = raw.min(MAX_TILE);
    let total = size * TILE_COUNT as f32 + gaps;
    let start_x = viewport.x + (viewport.w - total) / 2.0;
    let y = viewport.y + (viewport.h - size) / 2.0;

    let mut tiles = Vec::with_capacity(TILE_COUNT);
    for index in 0..TILE_COUNT {
        let x = start_x + index as f32 * (size + TILE_GAP);
        tiles.push(TileSpec {
            id: index as u8 + 1,
            rect: RectF::new(x, y, size, size),
            radius: size * TILE_RADIUS_RATIO,
        });
    }
    Ok(LayoutSpec { tiles })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileGeom {
    pub id: u8,
    /// 物理像素，窗口坐标。
    pub rect: RectF,
    /// 物理像素。
    pub radius: f32,
}

impl TileGeom {
    /// 圆角矩形命中：先判外接矩形，再按四角圆心的距离判定。
    pub fn contains(&self, p: PointF) -> bool {
        if !self.rect.contains(p) {
            return false;
        }
        let radius = self
            .radius
            .min(self.rect.w * 0.5)
            .min(self.rect.h * 0.5);
        if radius <= f32::EPSILON {
            return true;
        }
        // 把点夹到"内十字"区域；到夹取点的距离超过半径即落在圆角之外。
        // 内十字 = [x+r, right-r] x [y+r, bottom-r]，夹取后距离即到最近圆心的距离。
        let nearest_x = p.x.clamp(self.rect.x + radius, self.rect.right() - radius);
        let nearest_y = p.y.clamp(self.rect.y + radius, self.rect.bottom() - radius);
        let dx = p.x - nearest_x;
        let dy = p.y - nearest_y;
        dx * dx + dy * dy <= radius * radius
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameGeometry {
    /// 窗口代次 / 尺寸代次；任何几何变化都必须产生新代次。
    pub generation: u64,
    /// 逻辑像素 -> 物理像素。
    pub scale: f32,
    /// 窗口客户区（物理像素，窗口坐标）。
    pub viewport: RectF,
    /// 窗口左上角在虚拟桌面中的物理坐标（可为负）。
    pub origin: (i32, i32),
    pub tiles: Vec<TileGeom>,
}

impl FrameGeometry {
    pub fn build(
        generation: u64,
        scale: f32,
        origin: (i32, i32),
        layout: &LayoutSpec,
        viewport: RectF,
    ) -> Result<Self, GeometryError> {
        if !(scale.is_finite() && scale > 0.0) {
            return Err(GeometryError::InvalidScale);
        }
        if layout.tiles.is_empty() {
            return Err(GeometryError::EmptyGeometry);
        }
        let tiles = layout
            .tiles
            .iter()
            .map(|tile| TileGeom {
                id: tile.id,
                rect: RectF::new(
                    tile.rect.x * scale,
                    tile.rect.y * scale,
                    tile.rect.w * scale,
                    tile.rect.h * scale,
                ),
                radius: tile.radius * scale,
            })
            .collect();
        Ok(Self {
            generation,
            scale,
            viewport,
            origin,
            tiles,
        })
    }

    /// 命中优先级：后绘制的图块在上层，重叠时优先返回它。
    pub fn hit_test(&self, p: PointF) -> Option<u8> {
        self.tiles
            .iter()
            .rev()
            .find(|tile| tile.contains(p))
            .map(|tile| tile.id)
    }

    pub fn tile(&self, id: u8) -> Option<&TileGeom> {
        self.tiles.iter().find(|tile| tile.id == id)
    }

    /// 屏幕（虚拟桌面物理）坐标 -> 窗口坐标。非零/负原点在这里被消除。
    pub fn screen_to_window(&self, screen: PointF) -> PointF {
        PointF::new(screen.x - self.origin.0 as f32, screen.y - self.origin.1 as f32)
    }

    /// 旧代次必须被拒收，而不是静默套用到新窗口上。
    pub fn ensure_generation(&self, expected: u64) -> Result<(), GeometryError> {
        if self.generation == expected {
            Ok(())
        } else {
            Err(GeometryError::StaleGeneration {
                expected,
                found: self.generation,
            })
        }
    }
}

/// GPUI 缓存的逻辑视口与真实客户区之间的允许误差（物理像素）。
/// 两者应当只是取整差异，超过这个值说明 GPUI 的尺寸缓存是陈旧的。
pub const VIEWPORT_TOLERANCE_PX: f32 = 1.5;

/// 校验 GPUI 的 viewport_size / scale_factor 是否与真实客户区、DPI 一致。
///
/// 这是首次显示前的门禁：如果 GPUI 的平台尺寸更新丢了（例如在 App 借用
/// 期间同步触发 WM_SIZE），这里的比较会失败，调用方就不显示窗口。
pub fn viewport_matches(
    logical_w: f32,
    logical_h: f32,
    scale: f32,
    client_w: f32,
    client_h: f32,
) -> bool {
    if !(scale.is_finite() && scale > 0.0) {
        return false;
    }
    if !(logical_w.is_finite() && logical_h.is_finite()) {
        return false;
    }
    if !(client_w.is_finite() && client_h.is_finite()) {
        return false;
    }
    if logical_w <= 0.0 || logical_h <= 0.0 || client_w <= 0.0 || client_h <= 0.0 {
        return false;
    }
    let implied_w = logical_w * scale;
    let implied_h = logical_h * scale;
    (implied_w - client_w).abs() <= VIEWPORT_TOLERANCE_PX
        && (implied_h - client_h).abs() <= VIEWPORT_TOLERANCE_PX
}

/// 物理客户区是否可能属于这个窗口矩形（客户区不会大于窗口）。
///
/// 摘出桌面层、转样式或跨 DPI 迁移时，Windows 会在若干帧里把**窗口矩形与
/// 客户区一起**放大再回落（实测 250% 屏出现过 1917×500 / 1885×481，正常是
/// 1150×300 / 1128×287）。那不是可用布局；这条不变式是提交前的最后一道闸。
pub fn fits_window(client_w: f32, client_h: f32, window: (i32, i32, i32, i32)) -> bool {
    let win_w = (window.2 - window.0) as f32;
    let win_h = (window.3 - window.1) as f32;
    if !(client_w.is_finite() && client_h.is_finite()) || client_w <= 0.0 || client_h <= 0.0 {
        return false;
    }
    client_w <= win_w + VIEWPORT_TOLERANCE_PX && client_h <= win_h + VIEWPORT_TOLERANCE_PX
}

/// 是否允许把一帧候选几何提交为新的绘制/命中/裁剪依据。
///
/// 三道闸门，缺一不可：
/// 1. 迁移期间（抬升 / 恢复）一律冻结——过渡帧的客户区是中间态；
/// 2. 客户区不能大于窗口矩形（含容差）；
/// 3. 尺寸必须可用（有限正数）。
///
/// 实测缺陷：250% 屏在摘出桌面层的那几帧里，窗口与客户区一起放大成
/// 1917×500 / 1885×481（稳定值 1150×300 / 1128×287）。第 1 条拦住它，
/// 第 2 条是标记来晚时的兜底。
pub fn should_commit_geometry(
    migrating: bool,
    implied_client_w: f32,
    implied_client_h: f32,
    window_rect: (i32, i32, i32, i32),
) -> bool {
    if migrating {
        return false;
    }
    fits_window(implied_client_w, implied_client_h, window_rect)
}

/// 跨屏定位后应当采用的缩放系数。
///
/// 关键点：窗口可能被创建在 DPI 与目标位置不同的显示器上。定位前的
/// `GetDpiForWindow` 反映的是**原来那块屏**，挪过去之后必须改用目的屏的
/// DPI，否则请求的物理尺寸会按错误的缩放放大/缩小（实测：250% 屏创建、
/// 落到 150% 屏，会请求 1150x300，Windows 只会给 690x180）。
pub fn effective_scale(pre_placement_dpi: u32, post_placement_dpi: u32) -> Result<f32, GeometryError> {
    // 有意保留 pre_placement_dpi 参数：调用点必须显式传两份，避免
    // 不小心又把定位前的值当结果用。
    let _ = pre_placement_dpi;
    if post_placement_dpi == 0 {
        return Err(GeometryError::InvalidScale);
    }
    let scale = post_placement_dpi as f32 / 96.0;
    if !(scale.is_finite() && scale > 0.0) {
        return Err(GeometryError::InvalidScale);
    }
    Ok(scale)
}

/// 尺寸不符时是否允许**一次**重提原尺寸（不复用 needs_replan 的缩放判据）。
///
/// 真机缺陷（release/gpui-desktop-prototype-1dd48b4/gpui-prototype.log）：
/// 计划已按目标 144 DPI 正确算出 690x180，但第一次 `SetWindowPos` 才真正
/// 触发 240 -> 144 的 `WM_DPICHANGED`，系统把这一尺寸**又**乘了 0.6，
/// 落成 414x108。落位后 settled=planned=144，`needs_replan` 自然为 false，
/// 于是明明只是被二次缩放，却被当成定位漂移直接退出。
///
/// 允许重提的条件（全部满足，且全局只允许一次）：
/// 1. 尺寸确实偏移（超过取整容差）；
/// 2. 这次尺寸操作前后真实窗口 DPI **发生了转换**；
/// 3. 转换后的 DPI 已经稳定，且等于计划所用的缩放；
/// 4. 尚未用过这条纠偏。
///
/// 不满足就是真的定不了位，照旧硬失败——不拿重试掩盖。
pub fn size_retry_allowed(
    want: (i32, i32),
    got: (i32, i32),
    dpi_before: u32,
    dpi_after: u32,
    planned_dpi: u32,
    already_retried: bool,
) -> bool {
    if already_retried {
        return false;
    }
    if dpi_before == 0 || dpi_after == 0 || planned_dpi == 0 {
        return false;
    }
    // 2. 必须真的发生了 DPI 转换。
    if dpi_before == dpi_after {
        return false;
    }
    // 3. 转换后的 DPI 必须已经和计划一致（稳定下来）。
    if dpi_after != planned_dpi {
        return false;
    }
    // 1. 尺寸必须确实偏移。
    let dw = (got.0 - want.0).abs();
    let dh = (got.1 - want.1).abs();
    dw > 1 || dh > 1
}
/// 规划初始窗口尺寸时应当采用的缩放系数。
///
/// **目标显示器 DPI 是权威**：窗口可能刚在另一块 DPI 不同的屏上创建
/// （实测：Explorer 双击在 250% 屏创建窗口，目标 DISPLAY1 是 150%，
/// GetDpiForWindow 在 move-only 之后仍报 240）。若拿这个陈旧值算外窗，
/// 会请求 1150x300，而 Windows 落位后只给 690x180，接着把**正确**的
/// 690x180 判成 drift 退出——这正是双击无窗口的成因。
///
/// 只有显示器 DPI 未知（0）时才退回窗口 DPI；两者都没有则拒绝规划。
pub fn plan_scale(monitor_dpi: u32, window_dpi: u32) -> Result<f32, GeometryError> {
    let dpi = if monitor_dpi != 0 { monitor_dpi } else { window_dpi };
    if dpi == 0 {
        return Err(GeometryError::InvalidScale);
    }
    let scale = dpi as f32 / 96.0;
    if !(scale.is_finite() && scale > 0.0) {
        return Err(GeometryError::InvalidScale);
    }
    Ok(scale)
}

/// 落位后的实际 DPI 与规划时用的 DPI 是否已经不同到需要**一次**纠偏。
///
/// 只允许一次、且必须基于刚刚读回的新 DPI 重算，避免反复试探。
pub fn needs_replan(planned_scale: f32, final_scale: f32) -> bool {
    if !(planned_scale.is_finite() && final_scale.is_finite()) {
        return false;
    }
    if planned_scale <= 0.0 || final_scale <= 0.0 {
        return false;
    }
    (planned_scale - final_scale).abs() > 0.01
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacementPlan {
    pub physical_w: i32,
    pub physical_h: i32,
}

/// 由逻辑尺寸与**目的屏**缩放系数推导请求的物理尺寸。
pub fn placement_plan(
    logical_w: f32,
    logical_h: f32,
    scale: f32,
) -> Result<PlacementPlan, GeometryError> {
    if !(scale.is_finite() && scale > 0.0) {
        return Err(GeometryError::InvalidScale);
    }
    if !(logical_w.is_finite() && logical_h.is_finite()) || logical_w <= 0.0 || logical_h <= 0.0 {
        return Err(GeometryError::ViewportTooSmall);
    }
    Ok(PlacementPlan {
        physical_w: (logical_w * scale).round().max(1.0) as i32,
        physical_h: (logical_h * scale).round().max(1.0) as i32,
    })
}

/// 由物理视口尺寸与缩放系数生成稳定代次：尺寸或 DPI 变化必然换新代次。
pub fn generation_for(physical_w: f32, physical_h: f32, scale: f32) -> u64 {
    let w = physical_w.max(0.0).round() as u64;
    let h = physical_h.max(0.0).round() as u64;
    let milli = (scale * 1000.0).max(0.0).round() as u64;
    (w << 40) ^ (h << 16) ^ milli
}

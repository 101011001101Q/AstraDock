//! 「恢复当前屏默认」确认框的定位（纯几何，可在无窗口单测里覆盖）。
//!
//! 需求：确认框贴住右下「恢复当前屏默认」按钮——右边缘与该按钮右边缘对齐
//! （允许几个逻辑像素的常规间距），下边缘在该按钮上方留一个小间距，向上展开。
//! 宽度参考 360 逻辑像素，窄窗/矮窗时收窄、限高并夹在视口内，正文可滚动、
//! 底部操作始终可见。
//!
//! gpui-component 0.5.1 的 Dialog 只暴露 `margin_top`（纵向）和宽度，横向固定
//! 居中，无法右对齐；已安装依赖不允许修改，因此这里只计算位置，由设置视图用
//! 一个锚定覆盖层绘制同一个确认框。其它确认框仍走 Dialog。

use gpui::{px, Bounds, Pixels, Size};

/// 参考宽度（逻辑像素）。
pub const CONFIRM_WIDTH: Pixels = px(360.);
/// 与锚点按钮之间的常规小间距。
pub const CONFIRM_GAP: Pixels = px(8.);
/// 与视口边缘的最小间距。
pub const CONFIRM_MARGIN: Pixels = px(12.);
/// 低于这个可用高度就翻到按钮下方（或选择更宽的一侧）。
pub const CONFIRM_MIN_HEIGHT: Pixels = px(140.);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmSide {
    /// 底边贴住锚点上方，向上展开。
    Above,
    /// 放不下时翻到按钮下方，向下展开。
    Below,
}

/// 计算出的位置。`offset` 在 `Above` 时是距视口底边的距离（卡片 bottom），
/// 在 `Below` 时是距视口顶边的距离（卡片 top）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConfirmPlacement {
    pub left: Pixels,
    pub width: Pixels,
    pub side: ConfirmSide,
    pub offset: Pixels,
    pub max_height: Pixels,
}

fn clamp(value: f32, min: f32, max: f32) -> f32 {
    value.max(min).min(max.max(min))
}

/// 按视口与锚点按钮的真实包围框计算卡片位置。
///
/// 规则：
/// 1. 宽度取 `CONFIRM_WIDTH`，但不超过视口宽度减去两侧最小间距；
/// 2. 右边缘优先与锚点右边缘对齐，越界时夹回视口；
/// 3. 上方可用高度足够就在按钮上方（底边距按钮 `CONFIRM_GAP`），否则翻到下方；
/// 4. `max_height` 限制卡片高度，正文滚动、底部操作保持可见。
pub fn place(viewport: Size<Pixels>, anchor: Bounds<Pixels>) -> ConfirmPlacement {
    let view_w = f32::from(viewport.width);
    let view_h = f32::from(viewport.height);
    let margin = f32::from(CONFIRM_MARGIN);
    let gap = f32::from(CONFIRM_GAP);
    let width = f32::from(CONFIRM_WIDTH).min((view_w - margin * 2.).max(1.));
    let anchor_right = f32::from(anchor.origin.x) + f32::from(anchor.size.width);
    let anchor_top = f32::from(anchor.origin.y);
    let anchor_bottom = anchor_top + f32::from(anchor.size.height);
    let left = clamp(
        anchor_right - width,
        margin,
        (view_w - margin - width).max(margin),
    );
    let space_above = anchor_top - gap - margin;
    let space_below = view_h - anchor_bottom - gap - margin;
    let min_height = f32::from(CONFIRM_MIN_HEIGHT);
    let (side, offset, available) = if space_above >= min_height || space_above >= space_below {
        (ConfirmSide::Above, view_h - (anchor_top - gap), space_above)
    } else {
        (ConfirmSide::Below, anchor_bottom + gap, space_below)
    };
    ConfirmPlacement {
        left: px(left),
        width: px(width),
        side,
        offset: px(offset.max(0.)),
        max_height: px(available.max(0.).min(view_h)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    fn anchor(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(w), px(h)),
        }
    }

    #[test]
    fn aligns_right_edge_and_sits_above_the_button() {
        let placement = place(size(px(1100.), px(760.)), anchor(900., 700., 100., 32.));
        assert_eq!(placement.side, ConfirmSide::Above);
        assert_eq!(f32::from(placement.width), 360.);
        assert_eq!(f32::from(placement.left) + 360., 1000.);
        assert_eq!(f32::from(placement.offset), 68.); // 760 - (700 - 8)
        assert_eq!(f32::from(placement.max_height), 680.); // 700 - 8 - 12
    }

    #[test]
    fn clamps_into_a_narrow_viewport() {
        let placement = place(size(px(400.), px(300.)), anchor(380., 240., 40., 30.));
        assert_eq!(f32::from(placement.width), 360.);
        assert_eq!(f32::from(placement.left), 28.); // 400 - 12 - 360
        assert!(f32::from(placement.left) + f32::from(placement.width) <= 400. - 12.);
    }

    #[test]
    fn flips_below_when_there_is_no_room_above() {
        let placement = place(size(px(800.), px(300.)), anchor(600., 90., 80., 32.));
        assert_eq!(placement.side, ConfirmSide::Below);
        assert_eq!(f32::from(placement.offset), 130.); // 90 + 32 + 8
        assert_eq!(f32::from(placement.max_height), 158.); // 300 - 122 - 8 - 12
    }

    #[test]
    fn prefers_the_larger_side_when_both_are_short() {
        let placement = place(size(px(800.), px(240.)), anchor(600., 100., 80., 32.));
        assert_eq!(placement.side, ConfirmSide::Below);
        assert_eq!(f32::from(placement.offset), 140.); // 100 + 32 + 8
        assert_eq!(f32::from(placement.max_height), 88.); // 240 - 132 - 8 - 12
    }

    #[test]
    fn keeps_a_minimum_width_in_tiny_viewports() {
        let placement = place(size(px(20.), px(20.)), anchor(10., 10., 10., 10.));
        assert_eq!(f32::from(placement.width), 1.);
        assert_eq!(f32::from(placement.left), 12.);
        assert!(f32::from(placement.max_height) >= 0.);
    }
}

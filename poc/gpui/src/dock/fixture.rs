//! 12 槽标准样式夹具：稳定身份 + L3 参数 + 已纳管图标资源索引。
//!
//! 不读真实用户配置、不启动真实程序、不写盘（spec §8 隔离要求）。
//! 图标是项目内已纳管的 AstraDock.ico，用彩色圆替代真实应用图标，
//! 仅用于验证布局、动画与命中链路。

use super::params::{DockParams, MonitorRect, RawParams};

/// 夹具槽位数（spec 默认 12）。
pub const FIXTURE_SLOTS: usize = 12;

/// 夹具槽位身份：显示序与稳定身份解耦，这里直接用 i1..i12。
pub const FIXTURE_IDS: [&str; FIXTURE_SLOTS] = [
    "i1", "i2", "i3", "i4", "i5", "i6", "i7", "i8", "i9", "i10", "i11", "i12",
];

/// 夹具颜色（AstraDock 品牌青 + 相邻色相，仅作可辨识的假数据）。
pub const FIXTURE_COLORS: [u32; FIXTURE_SLOTS] = [
    0x63918A, 0x7AA7A0, 0x8FBDB5, 0x4E7A74, 0x63918A, 0x7AA7A0,
    0x8FBDB5, 0x4E7A74, 0x63918A, 0x7AA7A0, 0x8FBDB5, 0x4E7A74,
];

/// 夹具运行时参数（L3，按目标显示器做分辨率换算）。
pub fn fixture_params(monitor: MonitorRect) -> DockParams {
    DockParams::from_raw(RawParams::L3, monitor)
}

/// 默认锚点：L3 的 defaultPositionX=50 / defaultPositionY=12。
///
/// 原版 getDefaultPositionY 翻转 Y：(100-12)/100 = 0.88。
pub fn fixture_anchor() -> (f64, f64) {
    (0.50, 0.88)
}

//! Win32 平台适配层（原型阶段只包含窗口区域）。

#[cfg(windows)]
pub mod decor_overlay;
pub mod desktop_layer;
pub mod input_region;
pub mod monitor_identity;
pub mod monitors;
#[cfg(windows)]
pub mod product_drop;
#[cfg(windows)]
pub mod product_hotkey;
#[cfg(windows)]
pub mod reveal_overlay;
pub mod summon;

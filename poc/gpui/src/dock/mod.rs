//! 标准样式 Dock 的产品逻辑（批次 1）。
//!
//! 分层（spec §4）：
//! - 纯逻辑：参数、缓动、布局、锚点夹取、状态推进、单帧几何。全部不依赖窗口、GPU、时钟、文件。
//! - 呈现与平台：main.rs 的 DockView 与 windows 层。
//!
//! 数值来源：poc/src/core/presets/user-current.json（L3）与 poc/src/core/* 的既有公式。
//! 测试基准是 poc/tests/_artifacts/ts-trace.json 抽样帧（旧黄金导出，见 tests/dock_golden.rs）。

pub mod anchor;
pub mod easing;
pub mod fixture;
pub mod frame;
pub mod input;
pub mod layout;
pub mod params;
pub mod profile_view;
pub mod region_geometry;
pub mod state;

//! 标准样式黄金对拍：Rust Dock core vs 旧 TS 导出（poc/tests/_artifacts/ts-trace.json）。
//!
//! 口径与 poc/tests/golden.spec.ts 一致：
//! - 场景：L3 参数、4K 屏（3840×2160）、中心 (0, -547.2)、12 槽；
//! - hoverSmoothness 钉 50（原版曲线参照点），**不是**产品缺省 30；
//! - 位置容差 0.01、尺寸容差 0.001、alpha 容差 0.001、标量 1e-12。
//!
//! 输入是全部 420 帧（逐帧推进，跳帧会破坏状态演化），期望只保留抽样帧。
//! 数据文件 dock_golden_data.rs 由 TS 侧同一份 trace 生成，不手改。

use astradock_gpui_prototype::dock::layout::{compute_hidden_offset, normalized_to_scene, DockAnchor};
use astradock_gpui_prototype::dock::params::{DockParams, MonitorRect, RawParams};
use astradock_gpui_prototype::dock::state::{initial_state, tick, DockState, SlotState, TickInput};

#[path = "dock_golden_data.rs"]
mod data;

const TOL_POS: f64 = 0.01;
const TOL_SIZE: f64 = 0.001;
const TOL_ALPHA: f64 = 0.001;
const TOL_SCALAR: f64 = 1e-12;

fn uhd() -> MonitorRect {
    MonitorRect::new(0, 0, 3840, 2160)
}

/// 黄金口径参数：L3 + hoverSmoothness 钉 50。
fn golden_params() -> DockParams {
    let raw = RawParams { hover_smoothness: 50.0, ..RawParams::L3 };
    DockParams::from_raw(raw, uhd())
}

/// 黄金口径的初始状态：直接等于 TS createInitialState 的输出。
fn golden_initial() -> DockState {
    DockState {
        slots: data::INITIAL_EXPECTED
            .iter()
            .map(|s| SlotState {
                x: s[0],
                y: s[1],
                size: s[2],
                alpha: s[3],
                click_scale: 1.0,
                visible: s[4] > 0.5,
            })
            .collect(),
        anim_progress: 1.0,
        dock_opacity: 1.0,
        hovered: None,
        dock_interactive: true,
    }
}

#[test]
fn rust_core_matches_the_exported_typescript_trace() {
    let params = golden_params();
    let mut state = golden_initial();
    let mut sample = 0usize;

    for frame in 0..data::FRAMES {
        let (dt, target_progress, hovered_raw, cx, cy) = data::INPUTS[frame];
        let hovered = if hovered_raw < 0 { None } else { Some(hovered_raw as usize) };
        let input = TickInput {
            dt,
            target_progress,
            hovered,
            center: (cx, cy),
            layout_mode: 1,
            hidden_offset: (0.0, 0.0),
            click_scales: None,
        };
        let out = tick(&params, &state, &input);
        state = out.state;

        let is_sample = sample < data::SAMPLES && data::SAMPLE_INDEX[sample] == frame;
        if !is_sample {
            continue;
        }

        for (slot, want) in state.slots.iter().zip(data::EXPECTED[sample].iter()) {
            assert!(
                (slot.x - want[0]).abs() <= TOL_POS,
                "sample {sample} (frame {frame}) x: got {} want {}",
                slot.x,
                want[0]
            );
            assert!(
                (slot.y - want[1]).abs() <= TOL_POS,
                "sample {sample} (frame {frame}) y: got {} want {}",
                slot.y,
                want[1]
            );
            assert!(
                (slot.size - want[2]).abs() <= TOL_SIZE,
                "sample {sample} (frame {frame}) size: got {} want {}",
                slot.size,
                want[2]
            );
            assert!(
                (slot.alpha - want[3]).abs() <= TOL_ALPHA,
                "sample {sample} (frame {frame}) alpha: got {} want {}",
                slot.alpha,
                want[3]
            );
            assert_eq!(
                slot.visible,
                want[4] > 0.5,
                "sample {sample} (frame {frame}) visible mismatch"
            );
        }

        assert!(
            (state.anim_progress - data::EXPECTED_ANIM_PROGRESS[sample]).abs() <= TOL_SCALAR,
            "sample {sample} (frame {frame}) anim_progress"
        );
        assert!(
            (state.dock_opacity - data::EXPECTED_DOCK_OPACITY[sample]).abs() <= TOL_SCALAR,
            "sample {sample} (frame {frame}) dock_opacity"
        );
        let want_hovered = data::EXPECTED_HOVERED[sample];
        let got_hovered = state.hovered.map(|h| h as i32).unwrap_or(-1);
        assert_eq!(got_hovered, want_hovered, "sample {sample} (frame {frame}) hovered");
        sample += 1;
    }

    assert_eq!(sample, data::SAMPLES, "抽样帧没有全部走到");
}

#[test]
fn initial_state_matches_the_trace_and_starts_settled() {
    let params = golden_params();
    let center = data::INITIAL_CENTER;
    let state = initial_state(&params, 12, center, 1);
    for (slot, want) in state.slots.iter().zip(data::INITIAL_EXPECTED.iter()) {
        assert!((slot.x - want[0]).abs() <= TOL_POS);
        assert!((slot.y - want[1]).abs() <= TOL_POS);
        assert!((slot.size - want[2]).abs() <= TOL_SIZE);
        assert!((slot.alpha - want[3]).abs() <= TOL_ALPHA);
    }
    // 首帧就是目标值：再推一帧且输入不变时必须立即收敛。
    let out = tick(
        &params,
        &state,
        &TickInput {
            dt: 1.0 / 60.0,
            target_progress: 1.0,
            hovered: None,
            center,
            layout_mode: 1,
            hidden_offset: (0.0, 0.0),
            click_scales: None,
        },
    );
    assert!(out.settled, "静止输入下必须立即收敛（否则 rAF 停不下来）");
    assert_eq!(out.state.slots, state.slots);
}

#[test]
fn normalized_anchor_maps_to_the_trace_center() {
    let scene = normalized_to_scene(0.5, 0.88, uhd());
    assert!((scene.0 - data::INITIAL_CENTER.0).abs() <= TOL_POS);
    assert!((scene.1 - data::INITIAL_CENTER.1).abs() <= TOL_POS, "got {}", scene.1);
}

#[test]
fn product_default_hover_smoothness_is_30_not_the_golden_reference_50() {
    let product = DockParams::from_raw(RawParams::L3, uhd());
    assert_eq!(product.hover_smoothness, 30.0);
    let golden = golden_params();
    assert_eq!(golden.hover_smoothness, 50.0);

    // 曲线原点恒为 50；30 的时间常数是 50 的 50/30 倍。
    // 因此同一 dt 下 **30 的跟随系数更小**（更慢、更柔和），50 更快。
    let t30 = astradock_gpui_prototype::dock::easing::hover_follow_t(12.0, 30.0, 1.0 / 60.0);
    let t50 = astradock_gpui_prototype::dock::easing::hover_follow_t(12.0, 50.0, 1.0 / 60.0);
    let rate30 = 12.0 * 50.0 / 30.0;
    let rate50 = 12.0;
    assert!(rate30 > rate50, "30 的 rate 更大 → 时间常数更小 → 更快到目标");
    assert!(t30 > t50, "t30={t30} 应大于 t50={t50}（rate 越大，1-exp 越大）");
    // 0 = 直接到达；100 = 两倍时间常数。
    assert_eq!(
        astradock_gpui_prototype::dock::easing::hover_follow_t(12.0, 0.0, 1.0 / 60.0),
        1.0
    );
    let t100 = astradock_gpui_prototype::dock::easing::hover_follow_t(12.0, 100.0, 1.0 / 60.0);
    assert!(t100 < t50);
}

#[test]
fn hidden_offset_is_reported_in_scene_units_for_the_l3_anchor() {
    let params = golden_params();
    let anchor = DockAnchor { norm_x: 0.5, norm_y: 0.88 };
    // 下半屏、横排 → 向下藏：dy = -revealDistance（场景单位，已乘分辨率系数）。
    assert_eq!(compute_hidden_offset(&params, anchor), (0.0, -params.reveal_distance));
}

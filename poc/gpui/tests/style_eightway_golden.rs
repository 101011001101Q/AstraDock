use astradock_gpui_prototype::styles;

use serde_json::Value;
use styles::eightway::State;

const DIRECTIONS: [&str; 8] = ["左", "左上", "上", "右上", "右", "右下", "下", "左下"];

#[test]
fn frame_samples_match_the_original_eightway_script() {
    let golden: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/f29-original/golden.json"
    ))
    .unwrap();
    let dt = golden["dt"].as_f64().unwrap();
    let settle_frames = golden["settleFrames"].as_u64().unwrap();
    let sample_frames = golden["sampleFrames"].as_u64().unwrap() as usize;
    assert_eq!(sample_frames, 48);

    for (mode, starts_open) in [("expand", false), ("collapse", true)] {
        let mut state = State::default();
        if starts_open {
            state.toggle();
        }
        for _ in 0..settle_frames {
            state.advance(dt, &[], None);
        }
        state.toggle();

        let expected = DIRECTIONS.map(|direction| {
            let frames = golden[mode][direction].as_array().unwrap();
            assert_eq!(frames.len(), sample_frames);
            frames
        });
        for frame in 0..sample_frames {
            state.advance(dt, &[], None);
            for (index, frames) in expected.iter().enumerate() {
                let sample = state.sample(index).unwrap();
                let actual = [sample.origin.x, sample.origin.y, sample.angle.to_degrees()];
                for (axis, (value, want)) in actual
                    .iter()
                    .zip((1..=3).map(|i| frames[frame][i].as_f64().unwrap()))
                    .enumerate()
                {
                    assert!(
                        (value - want).abs() <= 1e-9,
                        "{mode} frame {frame} direction {} axis {axis}: {value} != {want}",
                        DIRECTIONS[index]
                    );
                }
            }
        }
    }
}

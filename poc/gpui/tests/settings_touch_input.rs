use astradock_gpui_prototype::settings::touch_input::TouchPan;

#[test]
fn jitter_stays_eligible_for_long_press() {
    let mut pan = TouchPan::new((31., 72.));
    assert_eq!(pan.advance((33., 76.), false), None);
    assert_eq!(pan.advance((28., 71.), false), None);
    assert!(!pan.scrolling());
}

#[test]
fn fast_swipe_pans_with_the_finger_in_both_directions() {
    let mut pan = TouchPan::new((40., 50.));
    assert_eq!(pan.advance((41., 48.), false), None);
    assert_eq!(pan.advance((42., 30.), false), Some(-20.));
    assert_eq!(pan.advance((41., 14.), false), Some(-16.));
    assert_eq!(pan.advance((41., 30.), false), Some(16.));
    assert!(pan.scrolling());
}

#[test]
fn contact_that_is_reordering_does_not_pan() {
    let mut pan = TouchPan::new((31., 72.));
    assert_eq!(pan.advance((31., 4.), true), None);
    assert!(!pan.scrolling());
}

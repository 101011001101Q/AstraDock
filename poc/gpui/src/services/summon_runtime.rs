//! The product's F27 lifecycle. Native transitions apply to a single Dock HWND.

use std::time::Instant;

use crate::windows::{
    desktop_layer::{self, DesktopLayerMode},
    summon::{self, win32, ScreenBounds, SummonAction, SummonEvent, SummonState},
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
};

pub struct SummonTarget {
    pub screen: ScreenBounds,
    pub hwnd: isize,
}

pub struct SummonRuntime {
    state: SummonState,
    started: Instant,
    pressed_buttons: u8,
}

impl Default for SummonRuntime {
    fn default() -> Self {
        Self {
            state: SummonState::default(),
            started: Instant::now(),
            pressed_buttons: 0,
        }
    }
}

impl SummonRuntime {
    pub fn raised_instance(&self) -> Option<&str> {
        self.state.raised_instance()
    }

    pub fn poll(&mut self, hotkey_pressed: bool, targets: &[SummonTarget]) -> SummonAction {
        let cursor = win32::cursor_position();
        let buttons = pointer_buttons();
        let new_press = buttons & !self.pressed_buttons != 0;
        self.pressed_buttons = buttons;
        let now_ms = self.started.elapsed().as_millis() as u64;

        let event = if let Some(raised) = self.state.raised_instance() {
            let target = targets
                .iter()
                .find(|target| target.screen.instance == raised);
            match (target, cursor) {
                (None, _) => SummonEvent::WindowInvalid,
                (Some(target), _) if !desktop_layer::win32::alive(target.hwnd) => {
                    SummonEvent::WindowInvalid
                }
                (Some(_), _) if hotkey_pressed => SummonEvent::Hotkey {
                    now_ms,
                    target: Some(raised.to_owned()),
                },
                (Some(target), Some((x, y))) if !target.screen.contains(x, y) => {
                    SummonEvent::ScreenChanged
                }
                (Some(target), Some((x, y)))
                    if new_press
                        && summon::click_is_outside(
                            Some(win32::window_from_point_root(x, y)),
                            target.hwnd,
                        ) =>
                {
                    SummonEvent::OutsideClick
                }
                _ => SummonEvent::Tick { now_ms },
            }
        } else if hotkey_pressed {
            let target = cursor.and_then(|(x, y)| {
                let mut candidates = targets.iter().filter(|target| target.screen.contains(x, y));
                let first = candidates.next()?;
                // Mirrored or ambiguous physical bounds do not identify one Dock.
                candidates
                    .next()
                    .is_none()
                    .then(|| first.screen.instance.clone())
            });
            SummonEvent::Hotkey { now_ms, target }
        } else {
            return SummonAction::None;
        };
        self.state.handle(event).action
    }

    pub fn own_slot_clicked(&mut self, instance: &str) -> SummonAction {
        if self.raised_instance() == Some(instance) {
            self.state.handle(SummonEvent::OwnTile).action
        } else {
            SummonAction::None
        }
    }

    pub fn cancel(&mut self) -> SummonAction {
        self.state.handle(SummonEvent::Shutdown).action
    }

    /// Invoke after the Dock has submitted its expanded shape.
    pub fn raise(hwnd: isize) -> Result<(), String> {
        if let Err(error) = win32::raise(hwnd) {
            let _ = Self::restore(hwnd);
            return Err(error);
        }
        Ok(())
    }

    /// Restore without activation and clear/hide on a failed restoration.
    pub fn restore(hwnd: isize) -> Result<(), String> {
        win32::restore(hwnd, DesktopLayerMode::AboveIcons)
            .map(|_| ())
            .map_err(|error| {
                win32::force_clear(hwnd);
                error
            })
    }
}

fn pointer_buttons() -> u8 {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        .enumerate()
        .fold(0, |buttons, (index, button)| {
            let held = unsafe { GetAsyncKeyState(button.0 as i32) } < 0;
            buttons | (u8::from(held) << index)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_on_another_dock_does_not_disarm_the_raised_instance() {
        let mut runtime = SummonRuntime::default();
        runtime.state.handle(SummonEvent::Hotkey {
            now_ms: 1,
            target: Some("left".into()),
        });
        assert_eq!(runtime.own_slot_clicked("right"), SummonAction::None);
        assert_eq!(runtime.raised_instance(), Some("left"));
        assert!(matches!(
            runtime.own_slot_clicked("left"),
            SummonAction::Restore { .. }
        ));
        assert_eq!(runtime.raised_instance(), None);
    }
}

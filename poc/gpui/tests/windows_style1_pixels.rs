#![cfg(windows)]

use std::{
    sync::{mpsc, Arc},
    time::Duration,
};

use astradock_gpui_prototype::styles::{
    preview::{DockPreviewFrame, PaintItem, PaintKind},
    preview_paint,
};
use gpui::{
    div, prelude::*, px, rgb, size, Application, Context, Render, RenderImage, Timer, Window,
    WindowBounds, WindowKind, WindowOptions,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::{COLORREF, HWND, POINT},
    Graphics::Gdi::{
        BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
        GetDC, GetPixel, ReleaseDC, SelectObject, HGDIOBJ, SRCCOPY,
    },
    UI::WindowsAndMessaging::{SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE},
};

const BACKGROUND: u32 = 0x208060;
const ICON: u32 = 0x2349E3;

struct Style1Pixels {
    image: Arc<RenderImage>,
}

impl Render for Style1Pixels {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let slot = |x, radius, slot, kind| PaintItem {
            x,
            y: 16.,
            w: 96.,
            h: 96.,
            radius,
            opacity: 1.,
            rotation: 0.,
            slot: Some(slot),
            selected: false,
            kind,
        };
        let application = || PaintKind::Application {
            binding_id: "fixture".into(),
            fallback: "Fixture".into(),
        };
        let frame = DockPreviewFrame {
            width: 360.,
            height: 128.,
            items: vec![
                slot(12., 48., 0, PaintKind::Empty { number: 1 }),
                slot(132., 0., 1, application()),
                slot(252., 48., 2, application()),
            ],
        };
        div()
            .size_full()
            .bg(rgb(BACKGROUND))
            .child(preview_paint::render(
                frame,
                false,
                astradock_gpui_prototype::settings::theme::DARK,
                |_, _| Some(self.image.clone()),
            ))
    }
}

fn sample_pixels(hwnd: HWND, scale: f32, points: &[(f32, f32)]) -> Vec<u32> {
    unsafe {
        let mut origin = POINT::default();
        assert!(ClientToScreen(hwnd, &mut origin).as_bool());
        let screen = GetDC(None);
        assert!(!screen.is_invalid());
        let memory = CreateCompatibleDC(Some(screen));
        assert!(!memory.is_invalid());
        let bitmap = CreateCompatibleBitmap(screen, 1, 1);
        assert!(!bitmap.is_invalid());
        let previous = SelectObject(memory, HGDIOBJ(bitmap.0));
        let actual = points
            .iter()
            .map(|&(x, y)| {
                let x = origin.x + (x * scale).round() as i32;
                let y = origin.y + (y * scale).round() as i32;
                BitBlt(memory, 0, 0, 1, 1, Some(screen), x, y, SRCCOPY).unwrap();
                let COLORREF(color) = GetPixel(memory, 0, 0);
                assert_ne!(color, u32::MAX, "reading copied screen pixel");
                ((color & 0xff) << 16) | (color & 0xff00) | ((color >> 16) & 0xff)
            })
            .collect();
        SelectObject(memory, previous);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        actual
    }
}

#[test]
#[ignore = "needs an interactive Windows desktop for compositor pixel readback"]
fn numbered_slot_is_transparent_and_application_sprite_has_real_rounded_corners() {
    let (tx, rx) = mpsc::channel();
    Application::new().run(move |cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(360.), px(128.)), cx)),
            titlebar: None,
            kind: WindowKind::PopUp,
            focus: false,
            is_resizable: false,
            ..Default::default()
        };
        let handle = cx
            .open_window(options, |_, cx| {
                let pixels =
                    image::RgbaImage::from_pixel(64, 64, image::Rgba([0xe3, 0x49, 0x23, 0xff]));
                let image = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
                cx.new(|_| Style1Pixels { image })
            })
            .unwrap();
        let (hwnd, scale) = handle
            .update(cx, |_, window, _| {
                let RawWindowHandle::Win32(raw) = window.window_handle().unwrap().as_raw() else {
                    unreachable!("Windows fixture uses a native HWND");
                };
                (HWND(raw.hwnd.get() as *mut _), window.scale_factor())
            })
            .unwrap();
        unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            )
            .unwrap();
        }
        cx.spawn(async move |cx| {
            Timer::after(Duration::from_millis(600)).await;
            let mut points = vec![(4., 4.), (20., 24.), (140., 24.), (260., 24.), (300., 64.)];
            points.extend((13..26).map(|y| (60., y as f32)));
            let samples = sample_pixels(hwnd, scale, &points);
            tx.send(samples).unwrap();
            cx.update(|app| app.quit()).unwrap();
        })
        .detach();
    });
    let samples = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        samples[0], BACKGROUND,
        "the native pixel probe sees its own window"
    );
    assert_eq!(samples[2], ICON, "square image corner");
    assert_eq!(samples[4], ICON, "rounded image center");
    assert_eq!(
        (samples[1], samples[3]),
        (BACKGROUND, BACKGROUND),
        "the legacy placeholder and rounded image corners both show the background",
    );
    assert!(
        samples[5..]
            .iter()
            .any(|pixel| ((pixel >> 16) & 0xff) > (BACKGROUND >> 16) + 15),
        "the white number-ring artwork is visible"
    );
}

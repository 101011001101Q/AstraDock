//! GPUI window lifecycle for the real Settings UI.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    div, prelude::*, px, size, App, Context, Render, TitlebarOptions, Window, WindowBounds,
    WindowHandle, WindowKind, WindowOptions,
};
use gpui_component::Root;

use crate::services::product_startup::SETTINGS_TITLE;
use crate::settings::{
    view::SettingsView, ConfigSource, PreviewRenderer, SettingsHost, SettingsSession,
};

pub fn open_settings(
    cx: &mut App,
    source: Rc<dyn ConfigSource>,
    host: Rc<RefCell<dyn SettingsHost>>,
    preview: Rc<dyn PreviewRenderer>,
    connected_ids: &[String],
    primary_id: Option<&str>,
) -> Result<WindowHandle<Root>, String> {
    let mut session = SettingsSession::open(source.as_ref(), connected_ids, primary_id, None);
    let config_dir = std::path::PathBuf::from(source.location());
    let window_theme = crate::config::read_window_theme(&config_dir);
    session.set_window_theme(window_theme);
    {
        let mut host = host.borrow_mut();
        session.report_editor_monitor(&mut *host);
        session.refresh_host_state(&mut *host);
    }

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(size(px(1100.), px(760.)), cx)),
        window_min_size: Some(size(px(720.), px(480.))),
        titlebar: Some(TitlebarOptions {
            title: Some(SETTINGS_TITLE.into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let handle = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| SettingsView::new(session, host, source, preview, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    }).map_err(|error| error.to_string())?;
    #[cfg(windows)]
    handle.update(cx, |root, window, cx| {
        if let Ok(view) = root.view().clone().downcast::<SettingsView>() {
            view.update(cx, |view, cx| {
                view.attach_native_touch(window, cx);
                view.attach_native_drop(window, cx);
            });
        }
    }).map_err(|error| error.to_string())?;
    Ok(handle)
}

pub struct TrayLifetime;

impl Render for TrayLifetime {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// GPUI 0.2.2 Windows quits its message pump when its last window is destroyed.
/// Keep a hidden, unfocusable popup alive so that disabling all screens and
/// closing Settings still leaves the tray process running.
pub fn keep_tray_alive(cx: &mut App) -> Result<WindowHandle<TrayLifetime>, String> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(size(px(1.), px(1.)), cx)),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: false,
        show: false,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    cx.open_window(options, |_, cx| cx.new(|_| TrayLifetime))
        .map_err(|error| error.to_string())
}

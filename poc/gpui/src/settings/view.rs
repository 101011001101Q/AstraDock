//! 设置窗口的 GPUI 视图。
//!
//! ## 组件来源（开发者要求「开源组件优先」）
//!
//! | 界面元素 | 组件 | 来源 |
//! |---|---|---|
//! | 主导航 | gpui_component::tab::{TabBar, Tab} | gpui-component 0.5.1 |
//! | 开关 | gpui_component::switch::Switch | 同上 |
//! | 数值滑杆 | gpui_component::slider::Slider | 同上 |
//! | 文本输入 | gpui_component::input::Input | 同上 |
//! | 枚举下拉 | gpui_component::select::Select | 同上 |
//! | 槽位列表 | gpui_component::list::{List, ListDelegate} | 同上 |
//! | 确认对话框 | gpui_component::dialog::Dialog | 同上 |
//! | 按钮 | gpui_component::button::Button | 同上 |
//! | 颜色编辑 | 色块 + 颜色代码输入（ColorPicker 缺口见文末） | 缺口 |
//!
//! ## 与主控的接线
//!
//! 1. Application::new() 之后先调用 gpui_component::init(cx)（或本模块 init）。
//! 2. 用 SettingsView::new(session, host, source, preview, window, cx) 建视图，
//!    交给 cx.open_window 的 build_root。
//! 3. host 与 source 由主控注入。**两者缺一都不会退化到读写真实配置。**
//!
//! ## 缺口：ColorPicker
//!
//! gpui-component 0.5.1 的 ColorPickerState 自管打开状态与锚点，颜色写回它
//! 自己的 InputState；放进「每槽草稿」流程需要再加一层同步。本批次先做
//! **真实可编辑**的色块 + 颜色代码输入 + 统一归一与校验（保存语义完整、
//! 有定向测试），调色盘按钮留接口位。

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use gpui::{
    div, prelude::FluentBuilder as _, px, rgb, App, AppContext as _, ClickEvent, Context, Entity,
    Focusable as _, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render,
    Rgba, SharedString, StatefulInteractiveElement as _, Styled, Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState},
    input::{Input, InputEvent, InputState},
    list::{List, ListDelegate, ListItem, ListState},
    menu::PopupMenuItem,
    scroll::ScrollableElement as _,
    select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    slider::{SliderEvent, SliderState, SliderValue},
    switch::Switch,
    tab::{Tab, TabBar},
    ActiveTheme as _, Disableable as _, IndexPath, StyledExt as _, WindowExt as _,
};

use super::model::{AutostartState, ConfigSource, GroupIconChoice, HotkeyState, IconScope, PickReceiver, SettingsFeedback, SettingsHost, SettingsSession, SlotIconDraft, SlotIconMode};
use super::drop_target::{DropReject, DropSide, DropState, DropZone, DropZoneKind};
use super::footer_status::{self, FooterInput, FooterStatus, FooterTone};
use super::params::{self, BehaviorGroup, Page, ParamKind, ParamValue};
use super::preview::PreviewRenderer;
use super::slider_paint::render_slider;
use super::reorder::{PointerKind, ReorderGesture};
#[cfg(windows)]
use super::touch_native::{HitRow, SettingsTouchSubclass, TouchEvent, TouchRows};
#[cfg(windows)]
use super::touch_input::TouchPan;
use super::theme::{self, SurfaceColors};
use crate::config::{MonitorProfile, SlotAppearance};
use crate::config::cap_resolve::{CapApplyRequest, CapInspect};
use crate::product_assets::{load_icon_choices, load_profile_images, SlotImage};

/// 初始化设置窗口需要的 gpui-component 全局状态。
pub fn init(cx: &mut App) {
    gpui_component::init(cx);
}

fn color(hex: &str) -> Rgba {
    rgb(u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0))
}

fn icon_color(raw: &str) -> Option<u32> {
    let hex = super::colors::parse_color_input(raw).ok()?;
    u32::from_str_radix(hex.trim_start_matches('#'), 16).ok()
}

struct SlotIconEditor {
    draft: SlotIconDraft,
    valid_appearance: Option<SlotAppearance>,
    chosen_image: Option<SlotImage>,
}

struct HotkeyCapture {
    previous_draft: String,
    candidate: Option<Result<(), String>>,
}

impl HotkeyCapture {
    fn has_candidate(&self) -> bool {
        matches!(self.candidate, Some(Ok(())))
    }
}

#[derive(PartialEq, Eq)]
enum FeedbackTarget {
    Sound,
    Launch(String),
    Reveal(String),
}

fn is_light(window: &Window) -> bool {
    matches!(
        window.appearance(),
        gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight
    )
}

fn monitor_label(id: &str) -> String {
    if id.is_empty() {
        "目标未知（保留项）".to_string()
    } else {
        id.to_string()
    }
}

fn format_param_value(key: &str, value: f64) -> String {
    let integer = params::spec(key)
        .map(|s| matches!(s.kind, ParamKind::Number { integer: true, .. }))
        .unwrap_or(false);
    if integer {
        format!("{value:.0}")
    } else {
        let text = format!("{value:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// 显示器下拉项。
#[derive(Clone)]
pub struct MonitorChoice {
    pub id: String,
    pub label: String,
}

impl SelectItem for MonitorChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone().into()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

/// 槽位列表的一行（只读快照）。
#[derive(Clone)]
pub struct SlotRow {
    pub slot: u32,
    pub label: String,
    pub detail: String,
}

fn build_slot_rows(session: &SettingsSession) -> Vec<SlotRow> {
    let profile = session.profile();
    session.display_order().into_iter().enumerate()
        .map(|(position, slot)| {
            let binding = profile.shortcuts.iter().find(|b| b.slot == slot);
            let empty = binding.map(|b| b.source.trim().is_empty()).unwrap_or(true);
            let label = binding
                .map(|b| {
                    if b.name.trim().is_empty() {
                        format!("{} · 空槽", position + 1)
                    } else {
                        format!("{} · {}", position + 1, b.name)
                    }
                })
                .unwrap_or_else(|| format!("{} · 空槽", position + 1));
            let detail = if empty {
                "未绑定".to_string()
            } else {
                let count = binding
                    .map(|b| b.programs.as_ref().map(|p| p.len()).unwrap_or(1))
                    .unwrap_or(1);
                if count > 1 {
                    format!("{count} 个程序")
                } else {
                    "已绑定".to_string()
                }
            };
            SlotRow {
                slot,
                label,
                detail,
            }
        })
        .collect()
}

/// 主导航委托（左侧竖向列表）。
///
/// 用 gpui-component 的 List 而不是横向 TabBar：设置页有 5 个分区且每个
/// 分区都有副标题，横向页签在 200px 侧栏里会把「快捷方式/高级与关于」截断
/// （实机截图复现）。竖向列表还能显示副标题，并保留键盘上下选择。
pub struct NavDelegate {
    selected: Rc<std::cell::Cell<Page>>,
    on_select: Option<Rc<dyn Fn(Page, &mut Window, &mut App)>>,
}

impl ListDelegate for NavDelegate {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        Page::ALL.len()
    }

    fn set_selected_index(
        &mut self,
        _ix: Option<IndexPath>,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) {
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let page = *Page::ALL.get(ix.row)?;
        let selected = self.selected.get() == page;
        // 单行固定高度：副标题在 200px 侧栏里会换行并压住下一项
        // （实机截图复现），标题单独一行更稳。详细说明放在页面正文里。
        let mut item = ListItem::new(("nav", ix.row)).selected(selected).child(
            div()
                .flex()
                .items_center()
                .h(px(30.))
                .w_full()
                .child(div().text_sm().child(page.title())),
        );
        if let Some(callback) = self.on_select.clone() {
            item = item.on_click(
                move |_event: &ClickEvent, window: &mut Window, cx: &mut App| {
                    callback(page, window, cx);
                },
            );
        }
        Some(item)
    }
}

/// 右下锚定的「恢复当前屏幕默认」确认框状态。
///
/// 只保存打开时的文案、焦点与归还目标；确认/取消动作仍走原来的重置事务。
struct ResetConfirm {
    title: &'static str,
    body: String,
    focus: gpui::FocusHandle,
    /// 打开前的焦点（关闭后归还，语义与 Dialog 的 focus_back 一致）。
    return_focus: Option<gpui::FocusHandle>,
}

/// 设置窗口根视图。
pub struct SettingsView {
    session: SettingsSession,
    host: Rc<RefCell<dyn SettingsHost>>,
    source: Rc<dyn ConfigSource>,
    preview: Rc<dyn PreviewRenderer>,
    images: BTreeMap<u32, SlotImage>,
    requested_images: Option<MonitorProfile>,
    image_generation: u64,
    requested_icon_choices: Option<(String, crate::config::SlotBinding)>,
    icon_choices: Vec<(IconScope, SlotImage)>,
    reveal_preview: bool,
    capacity: Option<CapacityDraft>,
    save_generation: u64,
    /// 文件选择在途时阻止重复弹框；任务结束时复位。
    pick_in_flight: bool,
    /// 编辑对象代次：重载/切屏时递增，异步选择回来必须匹配原代次。
    edit_epoch: u64,
    sliders: HashMap<String, Entity<SliderState>>,
    inputs: HashMap<String, Entity<InputState>>,
    hotkey_focus: gpui::FocusHandle,
    hotkey_capture: Option<HotkeyCapture>,
    color_pickers: HashMap<String, Entity<ColorPickerState>>,
    icon_editors: HashMap<u32, SlotIconEditor>,
    slot_detail: usize,
    feedback_generation: u64,
    feedback: Option<(String, FeedbackTarget, Result<String, String>)>,
    ui_error: Option<String>,
    /// 成功回执（导入/导出）。与 ui_error 互斥显示。
    ui_notice: Option<String>,
    /// F13c 重置图标菜单的真实可见状态（受控 Popover + PopupMenu）。
    reset_menu_open: bool,
    /// F13c 触发按钮的真实焦点句柄（由触发元素渲染时写入，关闭后还焦点）。
    reset_menu_focus: gpui::FocusHandle,
    reset_menu_dismiss: Option<gpui::Subscription>,
    /// F13c 两项菜单实体：只创建一次，避免每次 render 新建丢失焦点与选中态。
    reset_menu: Option<Entity<gpui_component::menu::PopupMenu>>,
    /// F13c 触发按钮的实际包围框（测试用真实鼠标事件定位，发布构建不消费）。
    #[cfg(test)]
    reset_trigger_bounds: Rc<RefCell<Option<gpui::Bounds<gpui::Pixels>>>>,
    /// F13c 菜单的实际包围框（测试用真实鼠标事件定位，发布构建不消费）。
    #[cfg(test)]
    reset_menu_bounds: Rc<RefCell<Option<gpui::Bounds<gpui::Pixels>>>>,
    /// F07 概览启停按钮的包围框与焦点句柄（按屏幕 id，测试用真实键盘事件定位）。
    #[cfg(any(test, feature = "test-hooks"))]
    overview_toggle_bounds: Rc<RefCell<BTreeMap<String, gpui::Bounds<gpui::Pixels>>>>,
    #[cfg(test)]
    test_button_bounds: Rc<RefCell<BTreeMap<String, gpui::Bounds<gpui::Pixels>>>>,
    /// 右下「恢复当前屏默认」按钮的真实包围框：锚定确认框用，发布构建也记录。
    reset_button_bounds: Rc<RefCell<Option<gpui::Bounds<gpui::Pixels>>>>,
    /// 右下锚定的「恢复当前屏幕默认」确认框（仅此确认框不用 Dialog，见 confirm_layout）。
    reset_confirm: Option<ResetConfirm>,
    /// 左栏整列与右栏整列的真实包围框（拖入落点，发布构建也记录）。
    left_column_bounds: Rc<RefCell<Option<gpui::Bounds<gpui::Pixels>>>>,
    right_column_bounds: Rc<RefCell<Option<gpui::Bounds<gpui::Pixels>>>>,
    /// 拖入悬停提示：松手前说明左右语义与本次将发生什么。
    drop_hint: Option<String>,


    /// 当前悬停的拖入语义（左/右栏高亮，松手前可见）。
    drop_side: Option<DropSide>,

    monitor_select: Entity<SelectState<SearchableVec<MonitorChoice>>>,
    monitor_scales: BTreeMap<String, f32>,
    nav: Entity<ListState<NavDelegate>>,
    #[cfg(windows)]
    drop_zones: Rc<RefCell<Vec<DropZone>>>,
    #[cfg(windows)]
    drop_blockers: Rc<RefCell<Vec<gpui::Bounds<gpui::Pixels>>>>,
    #[cfg(windows)]
    drop_registration: Option<crate::windows::product_drop::DropRegistration>,
    #[cfg(windows)]
    hwnd: Option<isize>,
    /// 当前槽位拖动/长按手势（F17b）。时间与指针由事件注入，状态机不读时钟。
    gesture: ReorderGesture,
    #[cfg(windows)]
    touch_rows: TouchRows,
    #[cfg(windows)]
    touch_contact: Option<(u32, TouchPan)>,
    #[cfg(windows)]
    touch_subclass: Option<SettingsTouchSubclass>,
    page_scroll: gpui::ScrollHandle,
    /// 一次手势已经起拖：抑制随后的行点击（选中），避免手势顺带改选中项。
    suppress_click: bool,
    /// 取消上一次按下的计时回调。
    press_generation: u64,
    /// 拖动插入位置。
    drop_indicator: Option<usize>,
    /// 当前页游标：导航列表与页面共用，切页时不需要重建列表。
    page_cursor: Rc<std::cell::Cell<Page>>,
    subscriptions: Vec<Subscription>,
}

struct CapacityDraft {
    inspection: CapInspect,
    screen: usize,
    keep: BTreeSet<usize>,
}

impl CapacityDraft {
    fn screen(&self) -> Option<&crate::config::cap_resolve::CapScreen> {
        self.inspection.screens.iter().find(|screen| screen.index == self.screen)
    }

    fn dropped(&self) -> Vec<(String, String)> {
        self.screen().into_iter().flat_map(|screen| &screen.slots)
            .filter(|slot| !self.keep.contains(&slot.index))
            .filter_map(|slot| slot.binding.as_ref().map(|binding| (binding.id.clone(), binding.name.clone())))
            .collect()
    }
}

/// F13c：「重置图标」的触发元素。用外层 div 的 track_focus 持有真实焦点
/// 句柄（在 `SettingsView::new` 中创建），Enter/空格在 KeyDown 时打开菜单；
/// 这样 `reset_menu_focus` 指向触发元素，Esc/外点关闭后可以精确还焦点。
struct ResetIconTrigger {
    button: Button,
    focus: gpui::FocusHandle,
    #[cfg(test)]
    bounds_sink: Rc<RefCell<Option<gpui::Bounds<gpui::Pixels>>>>,
    /// 键盘（Enter/空格）打开菜单的回调；按键在触发元素上 KeyDown 时冒泡到这里。
    open: Rc<dyn Fn(&mut gpui::Window, &mut gpui::App)>,
    selected: bool,
}

impl gpui_component::Selectable for ResetIconTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self.button = gpui_component::Selectable::selected(self.button, selected);
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl gpui::IntoElement for ResetIconTrigger {
    type Element = gpui::Component<Self>;

    fn into_element(self) -> Self::Element {
        gpui::Component::new(self)
    }
}

impl gpui::RenderOnce for ResetIconTrigger {
    fn render(self, _window: &mut gpui::Window, _cx: &mut gpui::App) -> impl gpui::IntoElement {
        let open = self.open;
        let body = div()
            .id("reset-icons-trigger")
            .relative()
            .flex()
            .track_focus(&self.focus)
            .on_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && !event.keystroke.modifiers.modified()
                {
                    open(window, cx);
                    cx.stop_propagation();
                }
            })
            .child(self.button);
        #[cfg(test)]
        {
            let bounds_sink = self.bounds_sink.clone();
            body.child(
                gpui::canvas(
                    move |bounds, _, _| {
                        *bounds_sink.borrow_mut() = Some(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
        }
        #[cfg(not(test))]
        {
            body
        }
    }
}

impl SettingsView {
    /// 构造设置窗口根视图。
    pub fn new(
        session: SettingsSession,
        host: Rc<RefCell<dyn SettingsHost>>,
        source: Rc<dyn ConfigSource>,
        preview: Rc<dyn PreviewRenderer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let choices: Vec<MonitorChoice> = session
            .all_monitors()
            .iter()
            .map(|m| MonitorChoice {
                id: m.id.clone(),
                label: format!("{} · {} 槽", monitor_label(&m.id), m.slot_count),
            })
            .collect();
        let index = choices
            .iter()
            .position(|c| c.id == session.monitor_id())
            .map(IndexPath::new);
        let monitor_select =
            cx.new(|cx| SelectState::new(SearchableVec::new(choices), index, window, cx));
        let page_cursor = Rc::new(std::cell::Cell::new(session.navigation().page));
        let nav = {
            let cursor = page_cursor.clone();
            let view = cx.entity().downgrade();
            cx.new(|cx| {
                ListState::new(
                    NavDelegate {
                        selected: cursor,
                        on_select: Some(Rc::new(move |page, _window, cx: &mut App| {
                            if let Some(view) = view.upgrade() {
                                view.update(cx, |this, cx| {
                                    this.navigate_page(page);
                                    this.page_cursor.set(page);
                                    cx.notify();
                                });
                            }
                        })),
                    },
                    window,
                    cx,
                )
            })
        };
        let mut this = Self {
            session,
            host,
            source,
            preview,
            images: BTreeMap::new(),
            requested_images: None,
            image_generation: 0,
            requested_icon_choices: None,
            icon_choices: Vec::new(),
            reveal_preview: false,
            capacity: None,
            save_generation: 0,
            pick_in_flight: false,
            edit_epoch: 0,
            sliders: HashMap::new(),
            inputs: HashMap::new(),
            hotkey_focus: cx.focus_handle().tab_stop(true),
            hotkey_capture: None,
            color_pickers: HashMap::new(),
            icon_editors: HashMap::new(),
            slot_detail: 0,
            feedback_generation: 0,
            feedback: None,
            ui_error: None,
            ui_notice: None,
            reset_menu_open: false,
            reset_menu_focus: cx.focus_handle().tab_stop(true),
            reset_menu_dismiss: None,
            reset_menu: None,
            #[cfg(test)]
            reset_trigger_bounds: Rc::new(RefCell::new(None)),
            #[cfg(test)]
            reset_menu_bounds: Rc::new(RefCell::new(None)),
            #[cfg(any(test, feature = "test-hooks"))]
            overview_toggle_bounds: Rc::new(RefCell::new(BTreeMap::new())),
            #[cfg(test)]
            test_button_bounds: Rc::new(RefCell::new(BTreeMap::new())),
            reset_button_bounds: Rc::new(RefCell::new(None)),
            reset_confirm: None,
            left_column_bounds: Rc::new(RefCell::new(None)),
            right_column_bounds: Rc::new(RefCell::new(None)),
            drop_hint: None,
            drop_side: None,
            monitor_select,
            monitor_scales: BTreeMap::new(),
            nav,
            #[cfg(windows)]
            drop_zones: Rc::default(),
            #[cfg(windows)]
            drop_blockers: Rc::default(),
            #[cfg(windows)]
            drop_registration: None,
            #[cfg(windows)]
            hwnd: None,
            gesture: ReorderGesture::new(),
            #[cfg(windows)]
            touch_rows: Rc::default(),
            #[cfg(windows)]
            touch_contact: None,
            #[cfg(windows)]
            touch_subclass: None,
            page_scroll: gpui::ScrollHandle::new(),
            suppress_click: false,
            press_generation: 0,
            drop_indicator: None,
            page_cursor,
            subscriptions: Vec::new(),
        };
        this.subscriptions.push(cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.cancel_slot_drag(window, cx);
                view.finish_hotkey_capture(cx);
            }
        }));
        this.subscriptions.push(cx.on_blur(&this.hotkey_focus, window, |view, _, cx| {
            view.finish_hotkey_capture(cx);
        }));
        this.ensure_sliders(window, cx);
        this.subscribe_monitor_select(window, cx);
        this
    }

    /// 会话（只读）。
    pub fn session(&self) -> &SettingsSession {
        &self.session
    }

    /// 切换设置页（供宿主与集成测试驱动与导航栏相同的入口）。
    pub fn navigate_page(&mut self, page: params::Page) {
        if page != self.session.navigation().page {
            self.hotkey_capture = None;
        }
        self.session.navigate(page);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn test_select_monitor(
        &mut self,
        monitor_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_monitor_selection(monitor_id, window, cx);
    }

    pub fn refresh_configuration(
        &mut self,
        monitors: &BTreeMap<String, (String, f32)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hotkey_draft = self.edited_hotkey_text();
        let changed = self.session.refresh_external_settings(self.source.load());
        {
            let mut host = self.host.borrow_mut();
            if &host.hotkey_state() != self.session.hotkey_state() {
                self.session.refresh_host_state(&mut *host);
            }
        }
        self.sync_hotkey_draft(hotkey_draft);
        self.monitor_scales = monitors.iter().map(|(id, (_, scale))| (id.clone(), *scale)).collect();
        let choices = self.session.all_monitors().iter().map(|profile| {
            let label = monitors.get(&profile.id).map(|(label, _)| label.clone())
                .unwrap_or_else(|| format!("{} · 未连接", monitor_label(&profile.id)));
            MonitorChoice { id: profile.id.clone(), label }
        }).collect::<Vec<_>>();
        let selected = choices.iter().position(|choice| choice.id == self.session.monitor_id()).map(IndexPath::new);
        self.monitor_select.update(cx, |picker, cx| {
            picker.set_items(SearchableVec::new(choices), window, cx);
            picker.set_selected_index(selected, window, cx);
        });
        if changed {
            self.edit_epoch = self.edit_epoch.wrapping_add(1);
            self.cancel_slot_drag(window, cx);
            self.inputs.clear();
            self.color_pickers.clear();
            self.icon_editors.retain(|_, editor| {
                let mut draft = editor.draft.clone();
                draft.mode = SlotIconMode::Image;
                self.session.preview_slot_icon_draft(&draft).is_ok()
            });
            self.ensure_sliders(window, cx);
        }
        cx.notify();
    }

    /// 顶栏 Select 与概览列表共用的切屏入口：只切换编辑对象，不写盘。
    /// 失败时把 Select 复位到模型当前屏，保证两处显示始终一致。
    fn apply_monitor_selection(
        &mut self,
        monitor_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_slot_drag(window, cx);
        self.finish_hotkey_capture(cx);
        match self.session.select_monitor(monitor_id) {
            Ok(()) => {
                self.edit_epoch = self.edit_epoch.wrapping_add(1);
                self.session.report_editor_monitor(&mut *self.host.borrow_mut());
                if self.reveal_preview {
                    self.host.borrow_mut().set_reveal_preview(true);
                }
                self.sliders.clear();
                self.inputs.clear();
                self.color_pickers.clear();
                self.session.clear_drafts();
                self.icon_editors.clear();
                self.ensure_sliders(window, cx);
                self.ui_error = None;
            }
            Err(message) => self.ui_error = Some(message),
        }
        let current = self.session.monitor_id().to_string();
        let selected = self.session.all_monitors().iter()
            .position(|profile| profile.id == current)
            .map(IndexPath::new);
        self.monitor_select.update(cx, |picker, cx| {
            picker.set_selected_index(selected, window, cx);
        });
        cx.notify();
    }

    fn subscribe_monitor_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let select = self.monitor_select.clone();
        let subscription = cx.subscribe_in(
            &select,
            window,
            |this, _entity, event: &SelectEvent<SearchableVec<MonitorChoice>>, window, cx| {
                let SelectEvent::Confirm(Some(id)) = event else {
                    return;
                };
                this.apply_monitor_selection(id, window, cx);
            },
        );
        self.subscriptions.push(subscription);
    }

    fn select_overview_monitor(
        &mut self,
        monitor_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_monitor_selection(monitor_id, window, cx);
    }

    /// 概览页每行独立启停：启用时同一次提交把该屏加入并打开任务栏；停用只移除该屏。
    fn toggle_overview_monitor(
        &mut self,
        monitor_id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let result = if enabled {
            self.session
                .enable_dock_on_screen_and_save(monitor_id, self.source.as_ref())
        } else {
            self.session
                .set_monitor_enabled_and_save(monitor_id, false, self.source.as_ref())
        };
        match result {
            Ok(()) => {
                self.ui_error = None;
                self.ui_notice = Some(format!(
                    "{} 已{}，当前编辑屏幕不变",
                    monitor_label(monitor_id),
                    if enabled { "启用" } else { "停用" },
                ));
            }
            Err(message) => self.ui_error = Some(message),
        }
        cx.notify();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn test_overview_toggle_center(
        &self,
        monitor_id: &str,
    ) -> Option<gpui::Point<gpui::Pixels>> {
        self.overview_toggle_bounds
            .borrow()
            .get(monitor_id)
            .map(|bounds| bounds.center())
    }

    // ---- F13c 两种重置的执行入口 ----

    /// 「仅重置图标数量」：成功后立即落盘；失败回滚并给出可定位错误。
    fn apply_reset_count(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.session.reset_icon_count(Some(self.source.as_ref())) {
            Ok(plan) => {
                self.ui_error = None;
                self.ui_notice = Some(plan.confirm_message());
                self.clear_slot_editors_from(0);
            }
            Err(message) => self.ui_error = Some(message),
        }
        self.sliders.clear();
        self.ensure_sliders(window, cx);
        cx.notify();
    }

    /// 「重置快捷方式区所有图标」：只动该区。
    fn apply_reset_area(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        match self.session.reset_icon_area(Some(self.source.as_ref())) {
            Ok(summary) => {
                self.ui_error = None;
                self.ui_notice = Some(summary.confirm_message());
                self.clear_slot_editors_from(0);
            }
            Err(message) => self.ui_error = Some(message),
        }
        cx.notify();
    }

    /// F13c：「仅重置图标数量」——先按当前配置判断是否需要确认，再执行。
    fn confirm_reset_count(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let plan = self.session.plan_reset_icon_count();
        if plan.requires_confirm {
            self.open_reset_confirmation("重置图标数量", plan.confirm_message(), Self::apply_reset_count, window, cx);
        } else {
            self.apply_reset_count(window, cx);
            self.close_reset_menu(window, cx);
        }
    }

    fn confirm_reset_area(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_reset_confirmation(
            "重置快捷方式区",
            self.session.summarize_reset_icon_area().confirm_message(),
            Self::apply_reset_area,
            window,
            cx,
        );
    }

    fn open_reset_confirmation(
        &mut self,
        title: &'static str,
        body: String,
        apply: fn(&mut Self, &mut Window, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let trigger = self.reset_menu_focus.clone();
        let confirmed = self.session.profile();
        self.close_reset_menu(window, cx);
        // Let the menu finish dismissing before the dialog captures the previous focus.
        window.defer(cx, move |window, cx| {
            window.focus(&trigger);
            window.open_dialog(cx, move |dialog, _, _| {
                let view = view.clone();
                let confirmed = confirmed.clone();
                dialog
                    .title(SharedString::from(title))
                    .child(div().text_sm().child(body.clone()))
                    .confirm()
                    .on_ok(move |_, window, cx| {
                        if let Some(view) = view.upgrade() {
                            view.update(cx, |this, cx| {
                                if this.session.reset_confirmation_is_current(&confirmed, this.source.as_ref()) {
                                    apply(this, window, cx);
                                } else {
                                    this.ui_notice = None;
                                    this.ui_error = Some("快捷方式已变化，请重新确认要重置的图标。".into());
                                    cx.notify();
                                }
                            });
                        }
                        true
                    })
                    .on_cancel(|_, _, _| true)
            });
        });
    }

    fn close_reset_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.reset_menu_open {
            return;
        }
        self.reset_menu_open = false;
        self.reset_menu = None;
        self.reset_menu_dismiss = None;
        window.focus(&self.reset_menu_focus);
        cx.notify();
    }

    #[cfg(windows)]
    pub(crate) fn attach_native_touch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::Foundation::HWND;

        let Ok(handle) = HasWindowHandle::window_handle(window) else { return; };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else { return; };
        let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);
        self.touch_subclass = SettingsTouchSubclass::attach(
            hwnd, self.touch_rows.clone(), cx.entity().downgrade(), window.to_async(cx),
        );
    }

    #[cfg(windows)]
    fn drop_state(&self) -> DropState {
        let profile = self.session.profile();
        DropState {
            page: self.session.navigation().page,
            monitor_id: self.session.monitor_id().to_string(),
            epoch: self.edit_epoch,
            read_only: self.session.read_only_reason().is_some(),
            saving: self.session.is_saving(),
            drop_enabled: params::effective_bool(&profile.params, "enableShortcutDrop"),
            slot_count: profile.slot_count,
            occupied: profile
                .shortcuts
                .iter()
                .filter(|binding| !binding.source.trim().is_empty())
                .map(|binding| binding.slot)
                .collect(),
            display_order: self.session.display_order(),
            selected_slot: self.session.selected_slot(),
        }
    }

    #[cfg(windows)]
    fn logical_drop_point(
        &self,
        point: windows::Win32::Foundation::POINTL,
    ) -> Option<gpui::Point<gpui::Pixels>> {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::ScreenToClient;
        use windows::Win32::UI::HiDpi::GetDpiForWindow;

        let hwnd = windows::Win32::Foundation::HWND(self.hwnd? as *mut core::ffi::c_void);
        let mut client = POINT { x: point.x, y: point.y };
        if !unsafe { ScreenToClient(hwnd, &mut client) }.as_bool() {
            return None;
        }
        let scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.;
        Some(gpui::point(
            px(client.x as f32 / scale),
            px(client.y as f32 / scale),
        ))
    }

    #[cfg(windows)]
    fn log_drop(&mut self, message: &str) {
        self.host
            .borrow_mut()
            .log_diagnostics(&format!("[settings-drop] {message}"));
    }

    /// F16 v1.27：OLE 落点回调。左栏按显示顺序填空槽，右栏把整批来源加入
    /// 当前所选槽位；非提交阶段只给悬停提示，提交阶段重新判定并走原子事务。
    /// 任何拒绝都不改配置、不启动源文件、不移动源文件。
    #[cfg(windows)]
    fn native_drop(
        &mut self,
        paths: &[String],
        point: windows::Win32::Foundation::POINTL,
        commit: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.native_drop_modal(paths, point, commit, false, cx)
    }

    /// 与 `native_drop` 相同，但由调用方声明模态状态。
    ///
    /// OLE 回调在进入视图更新前问过窗口（Dialog/Sheet），把结果传进来；
    /// 更新中再读 Root 会与 Root 自身的更新重入。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn native_drop_modal(
        &mut self,
        paths: &[String],
        point: windows::Win32::Foundation::POINTL,
        commit: bool,
        modal: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        // 模态打开时正文被遮住：右下锚定确认框或任一 gpui-component 对话框
        // （如删除槽位确认）都必须整批拒绝外拖，不能命中看不见的槽位。
        // 模态标志由 OLE 回调在进入视图更新前读取，避免更新中重读 Root。
        if self.reset_confirm.is_some() || modal {
            if commit {
                self.log_drop("rejected: a modal dialog is open");
            }
            return false;
        }
        if paths.is_empty() {
            return false;
        }
        if !paths.iter().all(|path| {
            crate::windows::product_drop::is_supported_source(std::path::Path::new(path))
        }) {
            if commit {
                self.reject_drop("只支持 .lnk/.url/.exe 或文件夹", paths, cx);
            } else {
                self.drop_hint = Some("只支持 .lnk/.url/.exe 或文件夹".to_string());
                cx.notify();
            }
            return false;
        }
        let Some(point) = self.logical_drop_point(point) else {
            return false;
        };
        let state = self.drop_state();
        let zones = self.drop_zones.borrow().clone();
        let blockers = self.drop_blockers.borrow().clone();
        let ticket = match super::drop_target::resolve(point, &zones, &blockers, &state) {
            Ok(ticket) => ticket,
            Err(reject) => {
                self.drop_side = None;
                if commit {
                    self.reject_drop(reject.message(), paths, cx);
                } else {
                    self.drop_hint = Some(reject.message().to_string());
                    cx.notify();
                }
                return false;
            }
        };
        self.drop_side = Some(ticket.side);
        let plan = match ticket.side {
            DropSide::Left => super::drop_target::plan_left(&state, ticket.slot, paths.len()),
            DropSide::Right => ticket
                .slot
                .map(|slot| vec![slot])
                .ok_or_else(|| DropReject::NoSelection.message().to_string())
                .map_err(|message: String| message),
        };
        let slots = match plan {
            Ok(slots) => slots,
            Err(message) => {
                if commit {
                    self.reject_drop(&message, paths, cx);
                } else {
                    self.drop_hint = Some(message);
                    cx.notify();
                }
                return false;
            }
        };
        if !commit {
            self.drop_hint = Some(match ticket.side {
                DropSide::Left => format!(
                    "左栏：按显示顺序把 {} 个目标填入空槽（先第 {} 个）",
                    paths.len(),
                    slots.first().map(|slot| slot + 1).unwrap_or_default()
                ),
                DropSide::Right => format!(
                    "右栏：把 {} 个目标加入当前槽位（多程序组）",
                    paths.len()
                ),
            });
            cx.notify();
            return true;
        }
        let current = self.drop_state();
        if !super::drop_target::is_current(&ticket, &current) {
            self.reject_drop("落点已过期，请重新拖入", paths, cx);
            return false;
        }
        let result = {
            let mut host = self.host.borrow_mut();
            match ticket.side {
                DropSide::Left => {
                    let assignments: Vec<(u32, String)> =
                        slots.iter().copied().zip(paths.iter().cloned()).collect();
                    self.session
                        .bind_dropped_slots(&assignments, &mut *host, self.source.as_ref())
                }
                DropSide::Right => self.session.add_dropped_members(
                    slots[0],
                    paths,
                    &mut *host,
                    self.source.as_ref(),
                ),
            }
        };
        self.drop_hint = None;
        self.drop_side = None;
        match result {
            Ok(()) => {
                self.ui_error = None;
                self.session.select_slot(slots.first().copied());
                // 右栏加入的是程序组成员：直接定位「启动程序」页签让用户看到
                // 新成员；左栏绑定的是新槽位，仍回到「基本信息」。
                self.slot_detail = if ticket.side == DropSide::Right { 1 } else { 0 };
                self.request_preview_images(cx);
                self.log_drop(&format!("bound {} target(s) to {:?}", paths.len(), slots));
                cx.notify();
                true
            }
            Err(error) => {
                self.reject_drop(&error, paths, cx);
                false
            }
        }
    }

    #[cfg(windows)]
    fn reject_drop(&mut self, message: &str, paths: &[String], cx: &mut Context<Self>) {
        self.drop_hint = None;
        self.drop_side = None;
        self.ui_error = Some(message.to_string());
        self.log_drop(&format!("rejected {} target(s): {message}", paths.len()));
        cx.notify();
    }

    #[cfg(windows)]
    pub(crate) fn attach_native_drop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let raw = handle.hwnd.get();
        self.hwnd = Some(raw);
        let weak = cx.entity().downgrade();
        let leave_view = cx.entity().downgrade();
        let mut context = window.to_async(cx);
        let leave_context = RefCell::new(window.to_async(cx));
        let installed = crate::windows::product_drop::DropRegistration::install_batch(
            raw,
            move |paths, point, commit| {
                context
                    .update(|window, cx| {
                        // 先问模态（窗口级更新里读 Root 安全），再进入视图更新。
                        let modal = window.has_active_dialog(cx) || window.has_active_sheet(cx);
                        weak.update(cx, |view, cx| {
                            view.native_drop_modal(paths, point, commit, modal, cx)
                        })
                        .unwrap_or(false)
                    })
                    .unwrap_or(false)
            },
            move || {
                let _ = leave_context.borrow_mut().update(|_, cx| {
                    if let Some(view) = leave_view.upgrade() {
                        view.update(cx, |view, cx| {
                            if view.drop_hint.take().is_some() || view.drop_side.take().is_some() {
                                cx.notify();
                            }
                        });
                    }
                });
            },
        );
        match installed {
            Ok(registration) => self.drop_registration = Some(registration),
            Err(error) => self.log_drop(&format!("OLE registration failed: {error}")),
        }
    }

    #[cfg(windows)]
    pub(super) fn handle_native_touch(&mut self, event: TouchEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let coordinates = |point: gpui::Point<gpui::Pixels>| (f32::from(point.x), f32::from(point.y));
        match event {
            TouchEvent::Start { row, point } => {
                if self.session.navigation().page != Page::Shortcuts {
                    return false;
                }
                let point = coordinates(point);
                self.touch_contact = Some((row.slot, TouchPan::new(point)));
                self.begin_slot_press(row.position, point, PointerKind::Touch, window, cx);
            }
            TouchEvent::Move { row, point } => {
                let Some((_, pan)) = self.touch_contact.as_mut() else { return true; };
                let point = coordinates(point);
                if let Some(dy) = pan.advance(point, self.gesture.is_dragging()) {
                    self.gesture.cancel();
                    self.drop_indicator = None;
                    let offset = self.page_scroll.offset();
                    self.page_scroll.set_offset(gpui::point(offset.x, offset.y + px(dy)));
                    cx.notify();
                } else if let Some(row) = row {
                    self.slot_pointer_moved(point, row.position, self.session.profile().slot_count as usize, cx);
                } else if self.gesture.is_dragging() {
                    self.drop_indicator = None;
                    cx.notify();
                }
            }
            TouchEvent::End { row, point } => {
                let Some((slot, pan)) = self.touch_contact.take() else { return true; };
                match row {
                    Some(row) if self.gesture.is_dragging() => {
                        self.slot_pointer_moved(coordinates(point), row.position, self.session.profile().slot_count as usize, cx);
                        self.end_slot_drag(window, cx);
                    }
                    Some(row) if row.slot == slot && !pan.scrolling() => {
                        self.cancel_slot_drag(window, cx);
                        self.select_slot(slot, cx);
                    }
                    _ => self.cancel_slot_drag(window, cx),
                }
            }
            TouchEvent::Cancel => {
                if self.touch_contact.is_some() {
                    self.cancel_slot_drag(window, cx);
                }
            }
        }
        true
    }

    fn has_native_contact(&self) -> bool {
        #[cfg(windows)]
        { self.touch_contact.is_some() }
        #[cfg(not(windows))]
        { false }
    }

    fn select_slot(&mut self, slot: u32, cx: &mut Context<Self>) {
        if self.session.selected_slot() != Some(slot) {
            self.slot_detail = 0;
        }
        self.session.select_slot(Some(slot));
        cx.notify();
    }

    // ---- F17b 手势入口（由列表的鼠标事件调用） ----

    /// 按下某一行：登记候选手势。是否真能起拖由状态机判定
    /// （主键、可写上下文、不落在行内控件上）。
    fn begin_slot_press(&mut self, row: usize, point: (f32, f32), kind: PointerKind, window: &mut Window, cx: &mut Context<Self>) {
        let can_start = self.session.read_only_reason().is_none() && !self.session.is_saving();
        self.suppress_click = false;
        self.drop_indicator = None;
        self.press_generation = self.press_generation.wrapping_add(1);
        let generation = self.press_generation;
        let context = super::reorder::PressContext {
            primary_left: true,
            can_start,
            on_control: false,
        };
        if !self.gesture.press(row as u32, kind, context, point) {
            return;
        }
        let view = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(super::reorder::HOLD_MS))
                .await;
            if let Some(view) = view.upgrade() {
                let _ = view.update_in(cx, |this, _window, cx| {
                    if this.press_generation == generation && this.gesture.phase().is_pressed() {
                        this.gesture.tick(super::reorder::HOLD_MS);
                        this.slot_pointer_moved(point, row, this.session.profile().slot_count as usize, cx);
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// 指针移动：越过阈值（或已按满长按时长）就起拖，并更新插入位。
    fn slot_pointer_moved(
        &mut self,
        point: (f32, f32),
        hovered_row: usize,
        total_rows: usize,
        cx: &mut Context<Self>,
    ) {
        if self.session.navigation().page != Page::Shortcuts {
            return;
        }
        let can_start = self.session.read_only_reason().is_none() && !self.session.is_saving();
        let insert_at = hovered_row.min(total_rows);
        let started = self.gesture.moved(point, 0, can_start, insert_at);
        if started {
            self.suppress_click = true;
        }
        if let Some(from) = self.gesture.phase().dragging_slot() {
            let insert_at = (insert_at + usize::from(insert_at > from as usize)).min(total_rows);
            self.gesture.update_insert(insert_at);
            self.drop_indicator = Some(insert_at);
            cx.notify();
        } else if !self.gesture.phase().is_pressed() {
            self.drop_indicator = None;
        }
    }

    /// 松手：提交一次顺序变化（失败按现有失败回执处理）。
    fn end_slot_drag(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.drop_indicator = None;
        let count = self.session.profile().slot_count as usize;


        let Some((from, to)) = self.gesture.drop_and_take(count) else {
            if !self.gesture.phase().is_pressed() {
                self.suppress_click = false;
            }
            cx.notify();
            return;
        };
        let source = self.source.clone();
        // 落点合法且位置确实变化后才算一次成功提交；重复松手由模型挡住。
        match self.session.apply_drop(from, to, Some(source.as_ref())) {
            Ok(_) => self.ui_error = None,
            Err(message) => self.ui_error = Some(message),
        }
        // 手势写一次就落盘；这里同步重建列表与页脚状态。
        cx.notify();
    }

    /// 取消手势（Esc / 失焦 / 切屏 / 换页 / 移出有效目标）。**不写任何东西。**
    fn cancel_slot_drag(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        { self.touch_contact = None; }
        self.press_generation = self.press_generation.wrapping_add(1);
        self.gesture.cancel();
        self.suppress_click = false;
        self.drop_indicator = None;
        cx.notify();
    }

    fn ensure_sliders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = self.session.profile();
        let monitor = self.session.monitor_id().to_string();
        let mut created: Vec<(String, Entity<SliderState>, String)> = Vec::new();
        for spec in params::PARAMS {
            let ParamKind::Number { min, max, step, .. } = spec.kind else {
                continue;
            };
            let key = format!("{}::{}", monitor, spec.key);
            let value = params::profile_number(&profile, spec.key) as f32;
            if let Some(state) = self.sliders.get(&key) {
                if state.read(cx).value() != SliderValue::Single(value) {
                    state.update(cx, |state, cx| state.set_value(value, window, cx));
                }
                continue;
            }
            let state = cx.new(|_cx| {
                SliderState::new()
                    .min(min as f32)
                    .max(max as f32)
                    .step(step as f32)
                    .default_value(value)
            });
            created.push((key, state, spec.key.to_string()));
        }
        let sound_key = format!("{monitor}::soundVolume");
        let volume = self.session.sound().volume as f32;
        if let Some(state) = self.sliders.get(&sound_key) {
            if state.read(cx).value() != SliderValue::Single(volume) {
                state.update(cx, |state, cx| state.set_value(volume, window, cx));
            }
        } else {
            let state = cx.new(|_| SliderState::new().min(0.).max(100.).step(1.).default_value(volume));
            created.push((sound_key, state, "soundVolume".into()));
        }
        for (key, state, param_key) in created {
            let subscription = cx.subscribe_in(
                &state,
                window,
                move |this, _entity, event: &SliderEvent, window, cx| {
                    if let SliderEvent::Change(SliderValue::Single(value)) = event {
                        let value = f64::from(*value);
                        let result = if param_key == "soundVolume" {
                            let mut sound = this.session.sound();
                            sound.volume = value;
                            this.session.set_sound(sound)
                        } else {
                            this.session.set_param(&param_key, ParamValue::Number(value))
                        };
                        match result {
                            Ok(()) => {
                                this.ui_error = None;
                                this.schedule_save(window, cx);
                            }
                            Err(message) => this.ui_error = Some(message),
                        }
                        cx.notify();
                    }
                },
            );
            self.subscriptions.push(subscription);
            self.sliders.insert(key, state);
        }
    }

    fn pick_identity(&self, slot: u32) -> (String, Option<(String, String)>, u64) {
        let binding = self
            .session
            .profile()
            .shortcuts
            .iter()
            .find(|binding| binding.slot == slot && !binding.source.trim().is_empty())
            .map(|binding| (binding.id.clone(), binding.source.clone()));
        (self.session.monitor_id().to_string(), binding, self.edit_epoch)
    }

    fn check_pick_identity(
        &self,
        slot: u32,
        identity: &(String, Option<(String, String)>, u64),
    ) -> Result<(), String> {
        let (monitor, binding, epoch) = identity;
        if self.session.monitor_id() != monitor || self.edit_epoch != *epoch {
            return Err("选择路径期间编辑屏幕已重载或切换，已丢弃这次选择；请重新选择".into());
        }
        if self.pick_identity(slot).1 != *binding {
            return Err("选择路径期间该槽位的绑定已变化，已丢弃这次选择；请重新选择".into());
        }
        Ok(())
    }

    fn do_save(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.save_generation = self.save_generation.wrapping_add(1);
        let source = self.source.clone();
        let _ = self.session.save(source.as_ref());
        cx.notify();
    }

    fn discard_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_epoch = self.edit_epoch.wrapping_add(1);
        self.save_generation = self.save_generation.wrapping_add(1);
        self.session.discard();
        self.finish_hotkey_capture(cx);
        self.sync_hotkey_draft(None);
        self.color_pickers.clear();
        self.ensure_sliders(window, cx);
        self.ui_error = None;
        cx.notify();
    }

    fn configured_hotkey_text(&self) -> String {
        super::shortcuts::display_hotkey(self.session.raw_settings().quick_summon.as_ref()
            .and_then(|entry| entry.shortcut.as_deref()))
    }

    fn edited_hotkey_text(&self) -> Option<String> {
        let draft = self.session.hotkey_draft();
        (draft != self.configured_hotkey_text()).then(|| draft.to_owned())
    }

    fn hotkey_status_text(&self) -> String {
        let configured = self.session.raw_settings().quick_summon.as_ref()
            .filter(|entry| entry.enabled)
            .and_then(|entry| entry.shortcut.as_deref());
        match self.session.hotkey_state() {
            HotkeyState::Unregistered => match configured {
                Some(shortcut) => format!("配置为 {shortcut}，Windows 尚未登记"),
                None => "未登记".into(),
            },
            HotkeyState::Registered { hotkey } => {
                let mut text = format!("已登记：{hotkey}");
                if let Some(shortcut) = configured {
                    let matches_registration = super::shortcuts::parse_hotkey(shortcut)
                        .is_ok_and(|configured| configured.canonical() == *hotkey);
                    if !matches_registration {
                        text.push_str(&format!("。配置中的 {shortcut} 尚未生效"));
                    }
                }
                text
            }
            HotkeyState::Conflict { hotkey, detail } => format!("冲突：{hotkey}（{detail}）"),
        }
    }

    fn sync_hotkey_draft(&mut self, draft: Option<String>) {
        let text = draft.unwrap_or_else(|| self.configured_hotkey_text());
        self.session.set_hotkey_draft(&text);
    }

    fn finish_hotkey_capture(&mut self, cx: &mut Context<Self>) {
        if self.hotkey_capture.take().is_some() {
            cx.notify();
        }
    }

    fn hotkey_field_text(&self) -> &str {
        if self.hotkey_capture.as_ref().is_some_and(|capture| !capture.has_candidate()) {
            "请按下组合键"
        } else if self.session.hotkey_draft().is_empty() {
            "点击录入热键"
        } else {
            self.session.hotkey_draft()
        }
    }

    fn record_hotkey(&mut self, event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(capture) = self.hotkey_capture.as_mut() else { return; };
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        if stroke.key == "tab" && !modifiers.control && !modifiers.alt && !modifiers.platform {
            self.finish_hotkey_capture(cx);
            return;
        }
        cx.stop_propagation();
        if event.is_held {
            return;
        }
        if stroke.key == "escape" && !modifiers.modified() {
            self.session.set_hotkey_draft(&capture.previous_draft);
            self.finish_hotkey_capture(cx);
            return;
        }

        capture.candidate = Some(match super::shortcuts::capture_keystroke(stroke, window.modifiers().shift) {
            Ok(Some(hotkey)) => {
                self.session.set_hotkey_draft(&hotkey.canonical());
                Ok(())
            }
            Ok(None) => return,
            Err(reason) => {
                self.session.set_hotkey_draft(&capture.previous_draft);
                Err(reason)
            }
        });
        cx.notify();
    }

    fn import_configuration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.file_picker_available(cx) {
            return;
        }
        let hotkey_draft = self.edited_hotkey_text();
        let target_monitor = self.session.monitor_id().to_owned();
        let target_epoch = self.edit_epoch;
        let receiver = self.host.borrow_mut().pick_import_file_async();
        if let Some(receiver) = receiver {
            self.spawn_pick(receiver, window, cx, move |view, result, window, cx| {
                match result {
                    Ok(Some(path)) => {
                        if view.session.monitor_id() != target_monitor || view.edit_epoch != target_epoch {
                            view.ui_error = Some("导入期间编辑屏幕已重载或切换，已丢弃本次选择；请重新导入".into());
                            cx.notify();
                            return;
                        }
                        let result = view.session.import_from_path(&path, view.source.as_ref());
                        view.finish_import(result, hotkey_draft, window, cx);
                    }
                    Ok(None) => {}
                    Err(error) => view.ui_error = Some(error),
                }
            });
            return;
        }
        let result = self.session.import_from(&mut *self.host.borrow_mut(), self.source.as_ref());
        self.finish_import(result, hotkey_draft, window, cx);
    }

    fn finish_import(
        &mut self,
        result: Result<crate::settings::ImportReceipt, String>,
        hotkey_draft: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(receipt) => {
                self.edit_epoch = self.edit_epoch.wrapping_add(1);
                self.save_generation = self.save_generation.wrapping_add(1);
                self.ui_error = None;
                self.ui_notice = Some(format!(
                    "已导入 {}（{} 条快捷方式 / {} 项参数 / {} 块屏）",
                    receipt.path, receipt.summary.shortcuts, receipt.summary.params, receipt.summary.monitors,
                ));
                self.inputs.clear();
                self.color_pickers.clear();
                self.icon_editors.clear();
                self.session.clear_drafts();
                self.ensure_sliders(window, cx);
                self.finish_hotkey_capture(cx);
                self.sync_hotkey_draft(hotkey_draft);
            }
            Err(message) => self.ui_error = Some(message),
        }
        cx.notify();
    }

    fn export_configuration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.file_picker_available(cx) {
            return;
        }
        let receiver = self.host.borrow_mut().pick_export_file_async("astradock-settings.json");
        if let Some(receiver) = receiver {
            self.spawn_pick(receiver, window, cx, |view, result, _window, cx| {
                let result = match result {
                    Ok(Some(path)) => view.session.export_to_path(&path, view.source.as_ref()),
                    Ok(None) => return,
                    Err(error) => Err(error),
                };
                match result {
                    Ok(receipt) => {
                        view.ui_error = None;
                        view.ui_notice = Some(format!(
                            "已导出 {} 字节到 {}",
                            receipt.bytes, receipt.path
                        ));
                    }
                    Err(message) => view.ui_error = Some(message),
                }
                cx.notify();
            });
            return;
        }
        let result = self.session.export_to(&mut *self.host.borrow_mut(), self.source.as_ref());
        match result {
            Ok(receipt) => {
                self.ui_error = None;
                self.ui_notice = Some(format!("已导出 {} 字节到 {}", receipt.bytes, receipt.path));
            }
            Err(message) => self.ui_error = Some(message),
        }
        cx.notify();
    }

    fn schedule_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_generation = self.save_generation.wrapping_add(1);
        let generation = self.save_generation;
        let monitor = self.session.monitor_id().to_owned();
        let view = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(180)).await;
            if let Some(view) = view.upgrade() {
                let _ = view.update_in(cx, |this, window, cx| {
                    if generation == this.save_generation && this.session.monitor_id() == monitor
                        && this.session.dirty() {
                        this.do_save(window, cx);
                    }
                });
            }
        }).detach();
    }

    fn file_picker_available(&mut self, cx: &mut Context<Self>) -> bool {
        if self.pick_in_flight {
            self.ui_error = Some("已有文件选择窗口正在等待操作，请先完成或取消它".into());
            cx.notify();
        }
        !self.pick_in_flight
    }

    /// Poll a platform file-pick receiver without blocking the GPUI thread.
    fn spawn_pick<T: Send + 'static>(
        &mut self,
        receiver: PickReceiver<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
        apply: impl FnOnce(&mut Self, Result<Option<T>, String>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        debug_assert!(!self.pick_in_flight);
        self.pick_in_flight = true;
        let view = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            use std::sync::mpsc::TryRecvError;
            let result = loop {
                if view.upgrade().is_none() {
                    return;
                }
                match receiver.try_recv() {
                    Ok(result) => break result,
                    Err(TryRecvError::Disconnected) => {
                        break Err("文件选择线程未返回结果".to_string())
                    }
                    Err(TryRecvError::Empty) => {}
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;
            };
            let _ = view.update_in(cx, |view, window, cx| {
                view.pick_in_flight = false;
                apply(view, result, window, cx);
                cx.notify();
            });
        }).detach();
    }

    fn report_host_action(
        &mut self, target: FeedbackTarget, pending: &'static str,
        result: Result<Option<SettingsFeedback>, String>, cx: &mut Context<Self>,
    ) {
        self.feedback_generation = self.feedback_generation.wrapping_add(1);
        let generation = self.feedback_generation;
        let monitor = self.session.monitor_id().to_owned();
        self.feedback = match result {
            Ok(None) => None,
            Err(error) => Some((monitor, target, Err(error))),
            Ok(Some(receiver)) => {
                cx.spawn(async move |view, cx| {
                    use std::sync::mpsc::TryRecvError;
                    use std::time::{Duration, Instant};
                    let deadline = Instant::now() + Duration::from_secs(20);
                    let result = loop {
                        match receiver.try_recv() {
                            Ok(result) => break result,
                            Err(TryRecvError::Disconnected) => break Err("未收到执行结果".into()),
                            Err(TryRecvError::Empty) if Instant::now() >= deadline => {
                                break Err("等待执行结果超时".into());
                            }
                            Err(TryRecvError::Empty) => {}
                        }
                        cx.background_executor().timer(Duration::from_millis(50)).await;
                        if view.upgrade().is_none() { return; }
                    };
                    let _ = view.update(cx, |view, cx| {
                        if view.feedback_generation == generation {
                            if let Some((_, _, feedback)) = &mut view.feedback {
                                *feedback = result;
                                cx.notify();
                            }
                        }
                    });
                }).detach();
                Some((monitor, target, Ok(pending.into())))
            }
        };
        cx.notify();
    }

    fn host_action_note(&self, target: &FeedbackTarget, surfaces: &SurfaceColors) -> Option<gpui::Div> {
        let (monitor, active_target, status) = self.feedback.as_ref()?;
        if monitor != self.session.monitor_id() || active_target != target { return None; }
        Some(match status {
            Ok(message) => div().text_xs().child(message.clone()),
            Err(message) => div().text_xs().text_color(color(surfaces.danger)).child(message.clone()),
        })
    }

    fn do_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let monitor = monitor_label(self.session.monitor_id());
        let body = format!(
            "将把「{monitor}」重置为默认 12 槽，并清空该屏参数、外观与运行提醒；其他屏幕与全局热键不受影响。"
        );
        self.open_reset_confirm("恢复当前屏幕默认", body, window, cx);
    }

    /// 打开贴住右下「恢复当前屏默认」按钮的确认框。
    ///
    /// 只有这一个确认框不用 gpui-component 的 Dialog：0.5.1 的 Dialog 横向
    /// 固定居中、纵向只有 margin_top，无法与按钮右对齐（已安装依赖不允许修改）。
    /// Esc/Enter、遮罩、焦点归还与 Dialog::confirm() 的语义保持一致。
    fn open_reset_confirm(
        &mut self,
        title: &'static str,
        body: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let return_focus = window.focused(cx);
        let focus = cx.focus_handle().tab_stop(true);
        self.reset_confirm = Some(ResetConfirm { title, body, focus: focus.clone(), return_focus });
        window.defer(cx, move |window, _cx| {
            window.focus(&focus);
        });
        cx.notify();
    }

    fn cancel_reset_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.reset_confirm.take() else { return; };
        if let Some(return_focus) = confirm.return_focus {
            window.focus(&return_focus);
        }
        cx.notify();
    }

    fn confirm_reset_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.reset_confirm.take() else { return; };
        if let Some(return_focus) = confirm.return_focus {
            window.focus(&return_focus);
        }
        if let Err(message) = self.session.reset_current_monitor() {
            self.ui_error = Some(message);
        } else {
            self.do_save(window, cx);
        }
        self.sliders.clear();
        self.inputs.clear();
        self.session.clear_drafts();
        self.icon_editors.clear();
        self.ensure_sliders(window, cx);
        cx.notify();
    }

    /// 右下锚定确认框：遮罩 + 卡片；位置由 confirm_layout 依按钮真实包围框算出。
    fn render_reset_confirm(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let confirm = self.reset_confirm.as_ref()?;
        let viewport = window.viewport_size();
        let anchor = self.reset_button_bounds.borrow().unwrap_or_else(|| gpui::Bounds {
            origin: gpui::point(viewport.width - px(140.), viewport.height - px(48.)),
            size: gpui::size(px(120.), px(32.)),
        });
        let placement = super::confirm_layout::place(viewport, anchor);
        #[cfg(test)]
        self.test_button_bounds.borrow_mut().insert("reset-confirm-anchor".into(), anchor);
        let focus = confirm.focus.clone();
        let title = confirm.title;
        let body = confirm.body.clone();
        let cancel = Button::new("reset-confirm-cancel")
            .label("Cancel")
            .on_click(cx.listener(|view, _, window, cx| view.cancel_reset_confirm(window, cx)));
        let ok = Button::new("reset-confirm-ok")
            .label("OK")
            .primary()
            .on_click(cx.listener(|view, _, window, cx| view.confirm_reset_confirm(window, cx)));
        let card = div()
            .id("reset-confirm-card")
            .absolute()
            .left(placement.left)
            .when(placement.side == super::confirm_layout::ConfirmSide::Above, |this| {
                this.bottom(placement.offset)
            })
            .when(placement.side == super::confirm_layout::ConfirmSide::Below, |this| {
                this.top(placement.offset)
            })
            .w(placement.width)
            .max_h(placement.max_height)
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius_lg)
            .shadow_lg()
            .track_focus(&focus)
            .tab_group()
            .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    view.cancel_reset_confirm(window, cx);
                    cx.stop_propagation();
                } else if event.keystroke.key == "enter" && !event.keystroke.modifiers.modified() {
                    view.confirm_reset_confirm(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(div().font_semibold().child(title))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scrollbar()
                    .child(div().text_sm().child(body)),
            )
            .child(div().flex().flex_row().justify_end().gap_2().child(cancel).child(ok));
        #[cfg(test)]
        let card = {
            let bounds = self.test_button_bounds.clone();
            card.child(
                gpui::canvas(
                    move |rect, _, _| {
                        bounds.borrow_mut().insert("reset-confirm-card".into(), rect);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        };
        Some(
            div()
                .id("reset-confirm-layer")
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::rgba(0x00000059))
                .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                .child(card)
                .into_any_element(),
        )
    }

    /// 确认框打开时，原生触摸与 OLE 拖入都按模态处理。
    #[cfg(windows)]
    pub(crate) fn reset_confirm_open(&self) -> bool {
        self.reset_confirm.is_some()
    }

    fn do_delete_slot(&mut self, slot: u32, window: &mut Window, cx: &mut Context<Self>) {
        let profile = self.session.profile();
        let bound = profile
            .shortcuts
            .iter()
            .find(|b| b.slot == slot)
            .filter(|b| !b.source.trim().is_empty());
        let Some(binding) = bound else {
            self.commit_slot_deletion(slot, window, cx);
            return;
        };
        let monitor = profile.id;
        let binding = binding.clone();
        let name = if binding.name.trim().is_empty() { &binding.source } else { &binding.name };
        let body = format!(
            "确定删除槽位 {}「{}」吗？后续槽位整体前移；真实应用与快捷方式文件不受影响。",
            slot + 1,
            name
        );
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let this_ok = this.clone();
            let monitor = monitor.clone();
            let binding = binding.clone();
            dialog
                .title(SharedString::from("删除槽位"))
                .child(div().text_sm().child(body.clone()))
                .confirm()
                .on_ok(move |_event, window, cx| {
                    if let Some(this) = this_ok.upgrade() {
                        this.update(cx, |this, cx| {
                            if this.session.monitor_id() != monitor || !this.session.profile().shortcuts.contains(&binding) {
                                this.ui_error = Some("该槽位的绑定已变化，请重新确认删除".into());
                                cx.notify();
                            } else {
                                this.commit_slot_deletion(slot, window, cx);
                            }
                        });
                    }
                    true
                })
                .on_cancel(|_event, _window, _cx| true)
        });
    }

    fn commit_slot_deletion(&mut self, slot: u32, window: &mut Window, cx: &mut Context<Self>) {
        match self.session.delete_slot_and_save(slot, self.source.as_ref()) {
            Ok(_) => {
                self.cancel_slot_drag(window, cx);
                self.clear_slot_editors_from(slot);
                self.slot_detail = 0;
                self.ui_error = None;
            }
            Err(error) => self.ui_error = Some(error),
        }
        cx.notify();
    }

    fn clear_slot_editors_from(&mut self, first: u32) {
        let prefix = format!("{}::slot-", self.session.monitor_id());
        let keep = |key: &String| {
            !key.strip_prefix(&prefix)
                .and_then(|tail| tail.split_once('-'))
                .and_then(|(slot, _)| slot.parse::<u32>().ok())
                .is_some_and(|slot| slot >= first)
        };
        self.inputs.retain(|key, _| keep(key));
        self.color_pickers.retain(|key, _| keep(key));
        self.icon_editors.retain(|slot, _| *slot < first);
        self.requested_icon_choices = None;
        self.icon_choices.clear();
    }

    fn text_field(
        &mut self,
        key: &str,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let input_key = format!("{}::{}", self.session.monitor_id(), key);
        if !self.inputs.contains_key(&input_key) {
            let initial = self.session.draft(key).unwrap_or_default().to_string();
            let state = cx.new(|cx| {
                let mut state = InputState::new(window, cx);
                if !initial.is_empty() {
                    state = state.default_value(initial);
                }
                state.placeholder(placeholder)
            });
            let sub_key = key.to_string();
            let subscription = cx.subscribe_in(
                &state,
                window,
                move |this, entity, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let key = format!("{}::{sub_key}", this.session.monitor_id());
                        if this.inputs.get(&key) != Some(&entity) { return; }
                        let value = entity.read(cx).value().to_string();
                        this.session.set_draft(&sub_key, &value);
                        if let Some(picker) = this.color_pickers.get(&key) {
                            if let Some(rgba) = icon_color(&value) {
                                picker.update(cx, |picker, cx| picker.set_value(gpui::rgba(rgba), window, cx));
                            }
                        }
                        cx.notify();
                    }
                },
            );
            self.subscriptions.push(subscription);
            self.inputs.insert(input_key.clone(), state);
        }
        match self.inputs.get(&input_key) {
            Some(state) => {
                let field = Input::new(state).w_full();
                if key.starts_with("slot-") && key.ends_with("-name") {
                    div().w_full().min_w(px(180.))
                        .child(field.min_w(px(180.)))
                        .into_any_element()
                } else {
                    div().w_full().child(field).into_any_element()
                }
            }
            None => div().into_any_element(),
        }
    }

    fn color_picker(
        &mut self, slot: u32, key: &str, foreground: bool, label: &'static str,
        window: &mut Window, cx: &mut Context<Self>,
    ) -> ColorPicker {
        let scoped = format!("{}::{key}", self.session.monitor_id());
        if let Some(state) = self.color_pickers.get(&scoped) {
            return ColorPicker::new(state).label(label);
        }
        let initial = self.slot_icon_color(slot, key, foreground);
        let state = cx.new(|cx| ColorPickerState::new(window, cx).default_value(gpui::rgba(initial)));
        let draft = key.to_owned();
        let input_key = scoped.clone();
        let subscription = cx.subscribe_in(&state, window, move |view, entity, event, window, cx| {
            if let ColorPickerEvent::Change(Some(value)) = event {
                if view.color_pickers.get(&input_key) != Some(&entity) { return; }
                let color: gpui::Rgba = (*value).into();
                let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
                let alpha = view.slot_icon_color(slot, &draft, foreground) as u8;
                let value = format!("#{:02X}{:02X}{:02X}{alpha:02X}", channel(color.r), channel(color.g), channel(color.b));
                view.session.set_draft(&draft, &value);
                if let Some(input) = view.inputs.get(&input_key) {
                    input.update(cx, |input, cx| input.set_value(value, window, cx));
                }
                cx.notify();
            }
        });
        self.subscriptions.push(subscription);
        self.color_pickers.insert(scoped, state.clone());
        ColorPicker::new(&state).label(label)
    }

    fn slot_icon_color(&self, slot: u32, key: &str, foreground: bool) -> u32 {
        self.session.draft(key).and_then(icon_color).or_else(|| {
            let appearance = self.icon_editors.get(&slot)?.valid_appearance.as_ref()?;
            icon_color(if foreground { &appearance.foreground } else { &appearance.background })
        }).unwrap_or(if foreground { 0xffffffff } else { 0x333333ff })
    }

    // ---- 渲染 ----

    fn card(&self, surfaces: &SurfaceColors) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_lg()
            .bg(color(surfaces.card))
            .border_1()
            .border_color(color(surfaces.border))
    }

    fn stat(&self, label: &str, value: String, surfaces: &SurfaceColors) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_xs().opacity(0.55).child(label.to_string()))
            .child(
                div()
                    .text_sm()
                    .text_color(color(surfaces.text))
                    .child(value),
            )
    }

    fn render_sidebar(
        &mut self,
        surfaces: &SurfaceColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.page_cursor.set(self.session.navigation().page);
        let fixture = self.session.fixture_label().map(|s| s.to_string());
        let brand = div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(gpui::img(crate::product_assets::hub_star()).size(px(22.)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(div().text_sm().child("群星之屿"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(surfaces.text_muted))
                            .child("AstraDock"),
                    ),
            );
        #[cfg(test)]
        let brand = self.watch_test_area("sidebar-brand", brand);
        // 只保留 Select 本身：当前屏名称由选中项显示，完整标签在展开列表里，
        // 不再在下面常显第二份（v1.26 收尾要求节省窄栏空间）。
        let monitor = div()
            .flex()
            .flex_col()
            .gap_1()
            .w_full()
            .child(div().text_xs().opacity(0.6).child("编辑屏幕"))
            .child(div().w_full().child(Select::new(&self.monitor_select)));
        #[cfg(test)]
        let monitor = self.watch_test_area("sidebar-monitor", monitor);
        div()
            .flex()
            .flex_col()
            .w(px(200.))
            .h_full()
            .flex_shrink_0()
            .gap_3()
            .p_3()
            .bg(color(surfaces.sidebar))
            .border_r_1()
            .border_color(color(surfaces.border))
            .child(brand)
            .child(monitor)
            .child(div().flex_1().min_h_0().child(List::new(&self.nav)))
            .child(self.render_sidebar_status(surfaces, cx))
            .when_some(fixture, |this, label| {
                this.child(
                    div()
                        .rounded_md()
                        .p_2()
                        .text_xs()
                        .bg(color(surfaces.accent_soft))
                        .child(format!("隔离夹具：{label}")),
                )
            })
    }

    fn footer_status(&self) -> FooterStatus {
        footer_status::status(FooterInput {
            saving: self.session.is_saving(),
            last_error: self.session.last_error(),
            ui_error: self.ui_error.as_deref(),
            dirty: self.session.dirty(),
            hotkey_dirty: self.edited_hotkey_text().is_some(),
            last_saved_location: self
                .session
                .last_saved()
                .map(|receipt| receipt.location.as_str()),
            config_location: self.session.config_location(),
            read_only_reason: self.session.read_only_reason(),
        })
    }

    /// F13c：状态、配置位置与「放弃修改」固定在左侧导航底部。
    fn render_sidebar_status(
        &mut self,
        surfaces: &SurfaceColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let status = self.footer_status();
        let label = status.label.clone();
        let location = status.location.clone();
        let read_only = status.read_only.clone();
        let discard_visible = status.discard_visible;
        let tone = match status.tone {
            FooterTone::Accent => surfaces.accent.to_string(),
            FooterTone::Danger => surfaces.danger.to_string(),
            FooterTone::Muted => surfaces.text_muted.to_string(),
        };
        let status_line = div()
            .w_full()
            .text_xs()
            .text_color(color(&tone))
            .whitespace_normal()
            .child(label);
        #[cfg(test)]
        let status_line = self.watch_test_area("sidebar-status", status_line);
        let path_line = div()
            .w_full()
            .text_xs()
            .opacity(0.55)
            .whitespace_normal()
            .child(format!("配置位置：{location}"));
        #[cfg(test)]
        let path_line = self.watch_test_area("sidebar-path", path_line);
        let discard = Button::new("discard")
            .label("放弃修改")
            .on_click(cx.listener(|this, _, window, cx| this.discard_settings(window, cx)));
        #[cfg(test)]
        let discard = self.watch_test_area("discard", discard);
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .pt_1()
            .when_some(read_only, |this, reason| {
                this.child(
                    div()
                        .w_full()
                        .text_xs()
                        .text_color(color(surfaces.danger))
                        .whitespace_normal()
                        .child(reason),
                )
            })
            .child(status_line)
            .child(path_line)
            .when(discard_visible, |this| this.child(div().w_full().child(discard)))
    }

    /// v1.26：右下只保留悬浮的两个动作，不设横贯正文的页脚背景与分隔线。
    fn render_floating_actions(
        &mut self,
        _surfaces: &SurfaceColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let status = self.footer_status();
        let read_only = !status.save_enabled;
        let view_save = cx.entity().downgrade();
        let save = Button::new("save")
            .label("保存")
            .primary()
            .disabled(read_only)
            .on_click(move |_event, window: &mut Window, cx: &mut App| {
                if let Some(view) = view_save.upgrade() {
                    view.update(cx, |this, cx| this.do_save(window, cx));
                }
            });
        #[cfg(test)]
        let save = self.watch_test_button("save", save);
        let view_reset = cx.entity().downgrade();
        let reset = Button::new("reset")
            .label("恢复当前屏默认")
            .disabled(read_only)
            .on_click(move |_event, window: &mut Window, cx: &mut App| {
                if let Some(view) = view_reset.upgrade() {
                    view.update(cx, |this, cx| this.do_reset(window, cx));
                }
            });
        // 确认框锚点：记录按钮真实包围框（发布构建也记录，绘制确认框时读取）。
        let reset_bounds = self.reset_button_bounds.clone();
        let reset = div().relative().child(reset).child(
            gpui::canvas(
                move |bounds, _, _| {
                    *reset_bounds.borrow_mut() = Some(bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        );
        #[cfg(test)]
        let reset = self.watch_test_button("reset", reset);
        div()
            .absolute()
            .bottom(px(16.))
            .right(px(20.))
            .child({
                let row = div().relative().flex().flex_row().gap_2().child(reset).child(save);
                #[cfg(windows)]
                let row = {
                    let blockers = self.drop_blockers.clone();
                    row.child(
                        gpui::canvas(
                            move |bounds, window, _| {
                                let bounds = bounds.intersect(&window.content_mask().bounds);
                                if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                                    blockers.borrow_mut().push(bounds);
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                };
                row
            })
    }

    fn render_overview(
        &mut self,
        surfaces: &SurfaceColors,
        window: &mut Window, cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let profile = self.session.profile();
        let bound = profile
            .shortcuts
            .iter()
            .filter(|b| !b.source.trim().is_empty())
            .count();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                self.card(surfaces)
                    .child(div().text_sm().child("当前屏幕"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_6()
                            .child(self.stat("稳定标识", monitor_label(&profile.id), surfaces))
                            .child(self.stat(
                                "槽位",
                                format!(
                                    "{} / {}",
                                    profile.slot_count,
                                    crate::config::MAX_SLOT_COUNT
                                ),
                                surfaces,
                            ))
                            .child(self.stat("已绑定", format!("{bound} 个"), surfaces))
                            .child(self.stat(
                                "状态",
                                if profile.enabled
                                    && params::effective_bool(&profile.params, "enableDock")
                                {
                                    "已启用".to_string()
                                } else if profile.enabled {
                                    "已加入，任务栏关闭".to_string()
                                } else {
                                    "已停用".to_string()
                                },
                                surfaces,
                            )),
                    ),
            )
            .child(
                self.card(surfaces)
                    .child(div().text_sm().child("显示器列表"))
                    .child(div().text_xs().opacity(0.7).child(
                        "用「设为编辑屏幕」选择编辑对象。每行的启用或停用只作用于对应屏幕。",
                    ))
                    .children(self.session.all_monitors().iter().map(|monitor| {
                        let id = monitor.id.clone();
                        let selected = id == self.session.monitor_id();
                        let connected = self.monitor_scales.contains_key(&id);
                        let label = if connected {
                            format!("{} · 已连接", monitor_label(&id))
                        } else {
                            format!("{} · 未连接（离线配置保留）", monitor_label(&id))
                        };
                        let scale_hint = self.monitor_scales.get(&id)
                            .map(|scale| format!(" · 缩放 {:.0}%", scale * 100.0))
                            .unwrap_or_default();
                        let select_view = cx.entity().downgrade();
                        let select_id = id.clone();
                        let select = Button::new(SharedString::from(format!("overview-select-{id}")))
                            .label(if selected { "正在编辑" } else { "设为编辑屏幕" })
                            .when(selected, |button| button.primary())
                            .on_click(move |_event, window: &mut Window, cx: &mut App| {
                                if let Some(view) = select_view.upgrade() {
                                    let monitor = select_id.clone();
                                    view.update(cx, |this, cx| {
                                        this.select_overview_monitor(&monitor, window, cx);
                                    });
                                }
                            });
                        let toggle_view = cx.entity().downgrade();
                        let toggle_id = id.clone();
                        let joined = monitor.enabled;
                        let dock_on = params::effective_bool(&monitor.params, "enableDock");
                        let enabled = joined && dock_on;
                        let activate = Rc::new(move |cx: &mut App| {
                            if let Some(view) = toggle_view.upgrade() {
                                view.update(cx, |this, cx| {
                                    this.toggle_overview_monitor(&toggle_id, !enabled, cx);
                                });
                            }
                        });
                        let focus = window.use_keyed_state(
                            SharedString::from(format!("overview-toggle-focus-{id}")),
                            cx,
                            |_, cx| cx.focus_handle(),
                        ).read(cx).clone().tab_stop(true);
                        let button = Button::new(SharedString::from(format!("overview-enabled-{id}")))
                            .label(if enabled { "停用" } else { "启用" })
                            .tab_stop(false)
                            .on_click({
                                let activate = activate.clone();
                                let focus = focus.clone();
                                move |_, window, cx| {
                                    window.focus(&focus);
                                    activate(cx);
                                }
                            });
                        let toggle = div()
                            .id(gpui::ElementId::Name(format!("overview-toggle-{id}").into()))
                            .relative()
                            .flex()
                            .track_focus(&focus)
                            .on_key_down(move |event: &gpui::KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                    && !event.keystroke.modifiers.modified()
                                {
                                    activate(cx);
                                    cx.stop_propagation();
                                }
                            })
                            .child(button);
                        #[cfg(any(test, feature = "test-hooks"))]
                        let toggle = toggle.child(
                            gpui::canvas(
                                {
                                    let bounds = self.overview_toggle_bounds.clone();
                                    let id = id.clone();
                                    move |rect, _, _| { bounds.borrow_mut().insert(id, rect); }
                                },
                                |_, _, _, _| {},
                            ).absolute().size_full(),
                        );
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .py_2()
                            .border_b_1()
                            .border_color(color(surfaces.border))
                            .child(
                                div().flex().flex_col().gap_1().child(
                                    div().text_sm().child(format!("{label}{scale_hint}")),
                                ).child(
                                    div().text_xs().text_color(color(surfaces.text_muted)).child(
                                        format!("{} 槽 · {}", monitor.slot_count,
                                            if enabled {
                                                "已启用"
                                            } else if joined {
                                                "已加入，任务栏关闭"
                                            } else {
                                                "已停用"
                                            }),
                                    ),
                                ),
                            )
                            .child(div().flex().flex_row().items_center().gap_3()
                                .child(select).child(toggle))
                    }))
            )
            .child(
                self.card(surfaces)
                    .child(div().text_sm().child("快速设置"))
                    .child(self.switch_row("enableDock", surfaces, cx))
                    .child(self.slider_row("overallScale", surfaces, cx))
                    .child(self.switch_row("autoHideDock", surfaces, cx)),
            )
    }

    fn render_appearance(
        &mut self,
        surfaces: &SurfaceColors,
        content_width: f32,
        wide: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let group = self.session.navigation().appearance_group;
        let selected = params::AppearanceGroup::ALL
            .iter()
            .position(|g| *g == group)
            .unwrap_or(0);
        let view = cx.entity().downgrade();
        let tabs = TabBar::new("appearance-tabs")
            .children(
                params::AppearanceGroup::ALL
                    .iter()
                    .map(|g| Tab::new().label(g.title())),
            )
            .selected_index(selected)
            .on_click(move |index: &usize, _window: &mut Window, cx: &mut App| {
                if let Some(view) = view.upgrade() {
                    view.update(cx, |this, cx| {
                        if let Some(group) = params::AppearanceGroup::ALL.get(*index) {
                            this.session.set_appearance_group(*group);
                            cx.notify();
                        }
                    });
                }
            });
        let rows: Vec<gpui::AnyElement> = params::appearance_group(group)
            .map(|spec| match spec.kind {
                ParamKind::Bool => self.switch_row(spec.key, surfaces, cx).into_any_element(),
                ParamKind::Number { .. } => {
                    self.slider_row(spec.key, surfaces, cx).into_any_element()
                }
            })
            .collect();
        let preview_width = if wide { (content_width * 0.42).min(520.) } else { content_width };
        let preview = self.preview_card(surfaces, (preview_width - 34.).max(100.));
        let parameters = div().flex().flex_col().gap_4().min_w_0()
            .child(self.card(surfaces)
                .child(div().id("appearance-tab-row").overflow_x_scroll().child(tabs))
                .children(rows));
        let page = div().flex().flex_col().gap_4();
        if wide {
            page.h_full().min_h_0().child(div().flex().items_start().gap_4().flex_1().min_h_0()
                .child(div().id("appearance-parameters").overflow_y_scroll()
                    .h_full().min_w_0().flex_1().child(parameters))
                .child(div().w(px(preview_width)).flex_shrink_0().child(preview)))
        } else {
            page.child(preview).child(parameters)
        }
    }

    fn preview_card(&self, surfaces: &SurfaceColors, width: f32) -> impl IntoElement {
        let mut snapshot = self.session.build_preview();
        snapshot.dock_style = crate::styles::PRODUCT_DOCK_STYLE.into();
        snapshot.anchor = self.session.profile().layout.anchor;
        let mut preview = div()
            .relative()
            .w_full()
            .h(px(240.))
            .overflow_hidden()
            .rounded_lg()
            .bg(color(surfaces.window))
            .border_1()
            .border_color(color(surfaces.border));
        if let Some(frame) = self.preview.dock_frame(&snapshot, width, 238.) {
            return self.card(surfaces)
                .child(div().text_sm().child("效果预览"))
                .child(preview.child(crate::styles::preview_paint::render_soft(
                    frame, false, *surfaces,
                    |slot, _binding| self.images.get(&slot).map(|image| image.image.clone()),
                    crate::styles::preview::edge_softness_for_snapshot(&snapshot),
                )));
        }
        let shapes = self.preview.render(&snapshot, width);
        for shape in shapes {
            let selected = matches!(
                &shape.kind,
                super::preview::PreviewShapeKind::Slot { selected: true, .. }
            );
            let caption = match &shape.kind {
                super::preview::PreviewShapeKind::Slot { label, .. } => label.clone(),
                super::preview::PreviewShapeKind::DockBase => String::new(),
            };
            preview = preview.child(
                div()
                    .absolute()
                    .left(px(shape.x))
                    .top(px(shape.y))
                    .w(px(shape.w))
                    .h(px(shape.h))
                    .rounded(px(shape.radius))
                    .opacity(shape.opacity)
                    .bg(color(surfaces.card))
                    .border_1()
                    .border_color(color(if selected {
                        surfaces.accent
                    } else {
                        surfaces.border
                    }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .child(div().text_xs().child(caption)),
            );
        }
        self.card(surfaces).child(div().text_sm().child("效果预览")).child(preview)
    }

    fn slot_previews(&self, slot: u32, appearance: Option<SlotAppearance>, image: Option<SlotImage>, surfaces: &SurfaceColors) -> Option<gpui::Div> {
        use crate::styles::preview::DockPreviewFrame;

        let mut snapshot = self.session.build_preview();
        snapshot.dock_style = crate::styles::PRODUCT_DOCK_STYLE.into();
        snapshot.anchor = self.session.profile().layout.anchor;
        if let Some(entry) = snapshot.slots.iter_mut().find(|entry| entry.slot == slot) {
            if let Some(appearance) = &appearance {
                entry.label = appearance.text.clone();
            }
            entry.appearance = appearance;
        }
        let frame = self.preview.dock_frame(&snapshot, 32768., 32768.)?;
        let mut item = frame.items.into_iter().find(|item| item.slot == Some(slot))?;
        let dpi = self.monitor_scales.get(self.session.monitor_id()).copied().unwrap_or(1.).max(1.);
        let logical_size = item.w / dpi;
        item.x = 0.;
        item.y = 0.;
        item.selected = false;
        let icon = |_, _binding: &str| image.as_ref().map(|image| image.image.clone());
        let draw = |width: f32| {
            let mut preview = item.clone();
            let factor = width / item.w.max(1.);
            preview.w *= factor;
            preview.h *= factor;
            preview.radius *= factor;
            crate::styles::preview_paint::render_soft(DockPreviewFrame {
                width: preview.w,
                height: preview.h,
                items: vec![preview],
            }, false, *surfaces, icon,
                crate::styles::preview::edge_softness_for_snapshot(&snapshot))
        };
        Some(div().flex().flex_wrap().items_end().gap_4()
            .child(div().flex().flex_col().gap_2().child(div().text_xs().child("放大预览")).child(draw(96.)))
            .child(div().flex().flex_col().gap_2()
                .child(div().text_xs().child(format!("实际尺寸 · {logical_size:.0} 逻辑像素")))
                .child(draw(logical_size))))
    }

    fn request_preview_images(&mut self, cx: &mut Context<Self>) {
        let profile = self.session.profile();
        if self.requested_images.as_ref().is_some_and(|previous| {
            previous.id == profile.id && previous.shortcuts == profile.shortcuts
                && previous.slot_appearance == profile.slot_appearance
                && crate::product_assets::image_feather_key(previous)
                    == crate::product_assets::image_feather_key(&profile)
        }) { return; }
        self.requested_images = Some(profile.clone());
        self.images.clear();
        self.image_generation += 1;
        if profile.shortcuts.is_empty() { return; }
        let generation = self.image_generation;
        let job = cx.background_executor().spawn(async move { load_profile_images(&profile) });
        cx.spawn(async move |this, cx| {
            let images = job.await;
            if let Some(view) = this.upgrade() {
                let _ = view.update(cx, |view, cx| {
                    if view.image_generation == generation {
                        view.images = images;
                        cx.notify();
                    }
                });
            }
        }).detach();
    }

    fn request_icon_choices(&mut self, profile: &MonitorProfile, binding: &crate::config::SlotBinding, cx: &mut Context<Self>) {
        let request = (profile.id.clone(), binding.clone());
        if self.requested_icon_choices.as_ref() == Some(&request) {
            return;
        }
        self.requested_icon_choices = Some(request.clone());
        self.icon_choices.clear();
        let mut scopes = vec![IconScope::Binding];
        if binding.program_mode == Some(crate::config::ProgramMode::Multiple) {
            scopes.push(IconScope::AllMembers);
            scopes.extend(super::model::legacy_member_of(binding).into_iter()
                .map(|member| IconScope::Member(member.member_id)));
        }
        let profile = profile.clone();
        let slot = binding.slot;
        let job = cx.background_executor().spawn(async move { load_icon_choices(&profile, slot, scopes) });
        cx.spawn(async move |view, cx| {
            let images = job.await;
            let _ = view.update(cx, |view, cx| {
                if view.requested_icon_choices.as_ref() == Some(&request) {
                    view.icon_choices = images;
                    cx.notify();
                }
            });
        }).detach();
    }

    fn render_behavior(
        &mut self,
        surfaces: &SurfaceColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let anchor = self.session.profile().layout.anchor;
        let cell_x = if anchor.x < 0.25 {
            0
        } else if anchor.x > 0.75 {
            2
        } else {
            1
        };
        let cell_y = if anchor.y < 0.25 {
            0
        } else if anchor.y > 0.75 {
            2
        } else {
            1
        };
        let names = [
            ["左上", "上", "右上"],
            ["左", "居中", "右"],
            ["左下", "下", "右下"],
        ];
        let view = cx.entity().downgrade();
        let mut grid = Vec::new();
        for y in 0..3u8 {
            let mut row = Vec::new();
            for x in 0..3u8 {
                let selected = cell_x == x && cell_y == y;
                let view = view.clone();
                row.push(
                    div()
                        .id(SharedString::from(format!("anchor-{x}-{y}")))
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(84.))
                        .h(px(40.))
                        .rounded_md()
                        .border_1()
                        .border_color(color(if selected {
                            surfaces.accent
                        } else {
                            surfaces.border
                        }))
                        .text_xs()
                        .child(names[y as usize][x as usize])
                        .on_click(
                            move |_event: &ClickEvent, window: &mut Window, cx: &mut App| {
                                if let Some(view) = view.upgrade() {
                                    view.update(cx, |this, cx| {
                                        match this.session.set_anchor_preset(x, y) {
                                            Ok(()) => {
                                                this.ui_error = None;
                                                for key in ["defaultPositionX", "defaultPositionY"] {
                                                    this.sliders.remove(&format!("{}::{key}", this.session.monitor_id()));
                                                }
                                                this.ensure_sliders(window, cx);
                                                this.do_save(window, cx);
                                            }
                                            Err(message) => this.ui_error = Some(message),
                                        }
                                        cx.notify();
                                    });
                                }
                            },
                        )
                        .into_any_element(),
                );
            }
            grid.push(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .children(row)
                    .into_any_element(),
            );
        }
        let groups: Vec<gpui::AnyElement> = BehaviorGroup::ALL
            .iter()
            .filter_map(|group| {
                if *group == BehaviorGroup::Position {
                    return None;
                }
                let rows: Vec<gpui::AnyElement> = params::behavior_group(*group)
                    .map(|spec| match spec.kind {
                        ParamKind::Bool => {
                            self.switch_row(spec.key, surfaces, cx).into_any_element()
                        }
                        ParamKind::Number { .. } => {
                            self.slider_row(spec.key, surfaces, cx).into_any_element()
                        }
                    })
                    .collect();
                if rows.is_empty() {
                    return None;
                }
                Some(self.card(surfaces)
                    .child(div().text_sm().child(group.title()))
                    .children(rows)
                    .when(*group == BehaviorGroup::AutoHide, |card| {
                        card.child(Button::new("reveal-preview")
                            .label(if self.reveal_preview { "隐藏触发区" } else { "显示触发区" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reveal_preview = !this.reveal_preview;
                                this.host.borrow_mut().set_reveal_preview(this.reveal_preview);
                                cx.notify();
                            })))
                    })
                    .into_any_element())
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                self.card(surfaces)
                    .child(div().text_sm().child("停靠位置（九宫格）"))
                    .child(div().flex().flex_col().gap_2().children(grid))
                    .child(self.slider_row("defaultPositionX", surfaces, cx))
                    .child(self.slider_row("defaultPositionY", surfaces, cx)),
            )
            .child(
                self.card(surfaces)
                    .child(div().text_sm().child("运行状态提醒"))
                    .child(self.running_indicator_row(surfaces, cx)),
            )
            .children(groups)
            .child(self.sound_card(surfaces, cx))
    }

    fn sound_card(&self, surfaces: &SurfaceColors, cx: &mut Context<Self>) -> impl IntoElement {
        let sound = self.session.sound();
        let key = format!("{}::soundVolume", self.session.monitor_id());
        let tone = [("bright", "清亮"), ("soft", "柔和"), ("deep", "低沉")];
        let controls = tone.map(|(id, title)| {
            Button::new(id).label(title).when(sound.name == id, |button| button.primary())
                .on_click(cx.listener(move |view, _, window, cx| {
                    let mut sound = view.session.sound();
                    sound.name = id.to_owned();
                    view.ui_error = view.session.set_sound(sound).err();
                    if view.ui_error.is_none() { view.do_save(window, cx); }
                    cx.notify();
                }))
        });
        self.card(surfaces)
            .child(div().flex().items_center().justify_between().child("点击音效")
                .child(Switch::new("sound-enabled").checked(sound.enabled).on_click(
                    cx.listener(|view, checked: &bool, window, cx| {
                        let mut sound = view.session.sound();
                        sound.enabled = *checked;
                        view.ui_error = view.session.set_sound(sound).err();
                        if view.ui_error.is_none() { view.do_save(window, cx); }
                        cx.notify();
                    }))))
            .child(div().flex().gap_2().children(controls))
            .child(div().text_sm().child(format!("音量 {:.0}%", sound.volume)))
            .children(self.sliders.get(&key).map(|slider| render_slider(slider, 0.0, 100.0, cx)))
            .child(Button::new("sound-audition").label("试听")
                .on_click(cx.listener(|view, _, _, cx| {
                    let result = view.host.borrow_mut().preview_sound_feedback(&view.session.sound());
                    view.report_host_action(FeedbackTarget::Sound, "正在试听…", result, cx);
                })))
            .children(self.host_action_note(&FeedbackTarget::Sound, surfaces))
    }

    fn begin_capacity(&mut self, cx: &mut Context<Self>) {
        match self.source.inspect_capacity() {
            Ok(inspection) if inspection.can_apply() => {
                let screen = inspection.over_capacity_screens().into_iter().next().unwrap_or(0);
                self.capacity = Some(CapacityDraft { inspection, screen, keep: BTreeSet::new() });
                self.ui_error = None;
            }
            Ok(inspection) => self.ui_error = Some(inspection.reason.unwrap_or_else(|| "当前没有待裁定的槽位".into())),
            Err(error) => self.ui_error = Some(error),
        }
        cx.notify();
    }

    fn capacity_panel(&self, surfaces: &SurfaceColors, cx: &mut Context<Self>) -> impl IntoElement {
        let draft = self.capacity.as_ref().expect("only called while resolving capacity");
        let limit = draft.inspection.limit as usize;
        let screens = draft.inspection.screens.iter().filter(|screen| screen.over_capacity).map(|screen| {
            let index = screen.index;
            Button::new(SharedString::from(format!("capacity-screen-{index}")))
                .label(screen.monitor_id.clone())
                .when(index == draft.screen, |button| button.primary())
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(draft) = &mut view.capacity {
                        draft.screen = index;
                        draft.keep.clear();
                    }
                    cx.notify();
                }))
        }).collect::<Vec<_>>();
        let rows = draft.screen().into_iter().flat_map(|screen| &screen.slots).map(|slot| {
            let index = slot.index;
            let checked = draft.keep.contains(&index);
            let name = slot.binding.as_ref().map(|binding| binding.name.as_str())
                .or(slot.appearance_text.as_deref()).unwrap_or("空槽");
            div().flex().items_center().justify_between().py_1()
                .child(div().text_sm().child(format!("{}　{}", slot.slot_id, name)))
                .child(Switch::new(SharedString::from(format!("capacity-slot-{index}"))).checked(checked)
                    .on_click(cx.listener(move |view, checked: &bool, _, cx| {
                        if let Some(draft) = &mut view.capacity {
                            if !checked {
                                draft.keep.remove(&index);
                            } else if draft.keep.len() < draft.inspection.limit as usize {
                                draft.keep.insert(index);
                            }
                        }
                        cx.notify();
                    })))
        }).collect::<Vec<_>>();
        self.card(surfaces)
            .child(div().text_lg().child("选择要保留的槽位"))
            .child(div().text_sm().child(draft.inspection.read_only_note().unwrap_or_default()))
            .child(div().flex().flex_wrap().gap_2().children(screens))
            .child(div().text_sm().child(format!("已选 {} / {}", draft.keep.len(), limit)))
            .child(div().flex().flex_wrap().gap_2()
                .child(Button::new("capacity-first").label(format!("选中前 {limit} 个"))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(draft) = &mut view.capacity {
                            draft.keep = draft.screen().into_iter().flat_map(|screen| &screen.slots)
                                .take(limit).map(|slot| slot.index).collect();
                        }
                        cx.notify();
                    })))
                .child(Button::new("capacity-apply").primary().label("预览并确认")
                    .disabled(draft.keep.is_empty())
                    .on_click(cx.listener(|view, _, window, cx| view.confirm_capacity(window, cx))))
                .child(Button::new("capacity-cancel").label("返回").on_click(cx.listener(|view, _, _, cx| {
                    view.capacity = None;
                    cx.notify();
                }))))
            .children(rows)
    }

    fn confirm_capacity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.capacity else { return; };
        let dropped = draft.dropped();
        let request = CapApplyRequest::confirmed(
            draft.screen, draft.keep.iter().copied().collect(),
            dropped.iter().map(|(id, _)| id.clone()).collect(), draft.inspection.baseline.clone(),
        );
        let projection = match self.source.preview_capacity(&request) {
            Ok(projection) => projection,
            Err(error) => { self.ui_error = Some(error); cx.notify(); return; }
        };
        let dropped = dropped.into_iter().map(|(_, name)| name).collect::<Vec<_>>();
        let message = if dropped.is_empty() {
            format!("保留 {} 个槽位。原配置将保存到备份。", projection.slot_count)
        } else {
            format!("保留 {} 个槽位。以下绑定移出本屏并保留在原配置备份中：{}",
                projection.slot_count, dropped.join("、"))
        };
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let request = request.clone();
            let this = this.clone();
            dialog.title(SharedString::from("确认槽位裁定"))
                .child(div().text_sm().child(message.clone())).confirm()
                .on_ok(move |_, window, cx| {
                    let Some(view) = this.upgrade() else { return true; };
                    view.update(cx, |view, cx| {
                        if let Err(error) = view.source.apply_capacity(&request) {
                            view.ui_error = Some(error);
                            cx.notify();
                            return true;
                        }
                        view.reload_current_editor(window, cx);
                        view.ui_error = None;
                        view.ui_notice = Some("已保存裁定结果和原配置备份。".into());
                        view.capacity = None;
                        cx.notify();
                        true
                    })
                })
        });
    }

    fn reload_current_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_hotkey_capture(cx);
        let monitor = self.session.monitor_id().to_owned();
        let theme = self.session.window_theme();
        self.session = SettingsSession::open(self.source.as_ref(), &[], Some(&monitor), None);
        self.edit_epoch = self.edit_epoch.wrapping_add(1);
        self.session.navigate(Page::Advanced);
        self.session.set_window_theme(theme);
        self.session.report_editor_monitor(&mut *self.host.borrow_mut());
        self.session.refresh_host_state(&mut *self.host.borrow_mut());
        self.sliders.clear();
        self.inputs.clear();
        self.color_pickers.clear();
        self.icon_editors.clear();
        self.ensure_sliders(window, cx);
    }

    fn restore_capacity_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.file_picker_available(cx) {
            return;
        }
        if self.session.dirty() {
            self.ui_error = Some("请先保存或放弃当前草稿".into());
            cx.notify();
            return;
        }
        let target_monitor = self.session.monitor_id().to_owned();
        let target_epoch = self.edit_epoch;
        let receiver = self.host.borrow_mut().pick_import_file_async();
        if let Some(receiver) = receiver {
            self.spawn_pick(receiver, window, cx, move |view, result, window, cx| {
                match result {
                    Ok(Some(path)) => {
                        if view.session.monitor_id() != target_monitor || view.edit_epoch != target_epoch {
                            view.ui_error = Some("选择备份期间编辑屏幕已重载或切换，已丢弃本次选择；请重新选择".into());
                            cx.notify();
                            return;
                        }
                        view.open_restore_backup_dialog(path, window, cx)
                    }
                    Ok(None) => {}
                    Err(error) => { view.ui_error = Some(error); cx.notify(); }
                }
            });
            return;
        }
        let picked = self.host.borrow_mut().pick_import_file();
        let backup = match picked {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(error) => { self.ui_error = Some(error); cx.notify(); return; }
        };
        self.open_restore_backup_dialog(backup, window, cx);
    }

    fn open_restore_backup_dialog(&mut self, backup: std::path::PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = backup.file_name().and_then(|file| file.to_str()).unwrap_or_default().to_owned();
        if let Err(error) = crate::config::cap_resolve::validate_backup_name(&name) {
            self.ui_error = Some(error.to_string());
            cx.notify();
            return;
        }
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let this = this.clone();
            let backup = backup.clone();
            dialog.title(SharedString::from("还原超限配置"))
                .child(div().text_sm().child(format!("还原 {name}。AstraDock 会先备份当前配置。"))).confirm()
                .on_ok(move |_, window, cx| {
                    if let Some(view) = this.upgrade() {
                        view.update(cx, |view, cx| {
                            match view.source.restore_capacity(&backup) {
                                Ok(()) => {
                                    view.reload_current_editor(window, cx);
                                    view.ui_error = None;
                                    view.ui_notice = Some("已还原原配置备份。".into());
                                }
                                Err(error) => view.ui_error = Some(error),
                            }
                            cx.notify();
                        });
                    }
                    true
                })
        });
    }

    fn running_indicator_row(
        &mut self,
        surfaces: &SurfaceColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let enabled = self.session.profile().running_indicator_enabled;
        let view = cx.entity().downgrade();
        let switch = Switch::new("running-indicator").checked(enabled).on_click(
            move |checked: &bool, window: &mut Window, cx: &mut App| {
                if let Some(view) = view.upgrade() {
                    let value = *checked;
                    view.update(cx, |this, cx| {
                        match this.session.set_running_indicator(value) {
                            Ok(()) => {
                                this.ui_error = None;
                                this.do_save(window, cx);
                            }
                            Err(message) => this.ui_error = Some(message),
                        }
                        cx.notify();
                    });
                }
            },
        );
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_4()
            .py_1()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().child("为本屏启用运行状态提醒"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(surfaces.text_muted))
                            .child("按规范化完整镜像路径判断；无法确认时不点亮。默认关闭。"),
                    ),
            )
            .child(switch)
    }

    fn switch_row(
        &mut self,
        key: &str,
        surfaces: &SurfaceColors,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(spec) = params::spec(key) else {
            return div().into_any_element();
        };
        let profile = self.session.profile();
        let joined = profile.enabled;
        let dock_on = params::effective_bool(&profile.params, key);
        // `enableDock` and the per-screen `enabled` flag both gate the Runtime.
        // Show the effective state and make the user-facing "on" action join the
        // screen so the switch can never read on while no Dock is mounted.
        let value = if key == "enableDock" {
            joined && dock_on
        } else {
            dock_on
        };
        let view = cx.entity().downgrade();
        let param_key = spec.key.to_string();
        let switch = Switch::new(SharedString::from(format!("switch-{key}")))
            .checked(value)
            .on_click(move |checked: &bool, window: &mut Window, cx: &mut App| {
                if let Some(view) = view.upgrade() {
                    let value = *checked;
                    let key = param_key.clone();
                    view.update(cx, |this, cx| {
                        this.apply_behavior_switch(&key, value, window, cx);
                    });
                }
            });
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_4()
            .py_1()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().child(spec.label))
                    .when(!spec.hint.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(color(surfaces.text_muted))
                                .child(spec.hint),
                        )
                    }),
            )
            .child(switch)
            .into_any_element()
    }

    fn apply_behavior_switch(
        &mut self,
        key: &str,
        value: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = if key == "enableDock" && value {
            let monitor_id = self.session.monitor_id().to_owned();
            self.session
                .enable_dock_on_screen_and_save(&monitor_id, self.source.as_ref())
        } else {
            let next = if key == "enableDock" { false } else { value };
            self.session.set_param(key, ParamValue::Bool(next))
        };
        match result {
            Ok(()) => {
                self.ui_error = None;
                if !(key == "enableDock" && value) {
                    self.do_save(window, cx);
                }
            }
            Err(message) => self.ui_error = Some(message),
        }
        cx.notify();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn test_apply_behavior_switch(
        &mut self,
        key: &str,
        value: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_behavior_switch(key, value, window, cx);
    }

    fn slider_row(
        &mut self,
        key: &str,
        surfaces: &SurfaceColors,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(spec) = params::spec(key) else {
            return div().into_any_element();
        };
        let ParamKind::Number { min, max, .. } = spec.kind else {
            return div().into_any_element();
        };
        let slider_key = format!("{}::{}", self.session.monitor_id(), key);
        let value = params::profile_number(&self.session.profile(), key);
        let slider = self.sliders.get(&slider_key).cloned();
        let value_label = format_param_value(key, value);
        let reset_view = cx.entity().downgrade();
        let param_key = spec.key.to_string();
        let reset = Button::new(SharedString::from(format!("reset-param-{key}")))
            .label("恢复默认")
            .on_click(move |_event, window: &mut Window, cx: &mut App| {
                if let Some(view) = reset_view.upgrade() {
                    let key = param_key.clone();
                    view.update(cx, |this, cx| {
                        match this.session.reset_param(&key) {
                            Ok(()) => {
                                this.ui_error = None;
                                this.do_save(window, cx);
                                this.sliders.remove(&format!("{}::{key}", this.session.monitor_id()));
                                this.ensure_sliders(window, cx);
                            }
                            Err(message) => this.ui_error = Some(message),
                        }
                        cx.notify();
                    });
                }
            });
        let control: gpui::AnyElement = match slider {
            Some(state) => {
                let slider = div().w(px(220.)).child(render_slider(&state, min as f32, max as f32, cx));
                #[cfg(test)]
                let slider = self.watch_test_area(format!("slider-{key}"), slider);
                slider.into_any_element()
            }
            None => div().text_xs().child("控件不可用").into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .py_1()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_sm().child(spec.label))
                            .when(!spec.hint.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(color(surfaces.text_muted))
                                        .child(spec.hint),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(div().text_xs().child(value_label))
                            .child(control)
                            .child(reset),
                    ),
            )
            .into_any_element()
    }

    fn render_shortcuts(
        &mut self,
        surfaces: &SurfaceColors,
        content_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let profile = self.session.profile();
        let selected = self.session.selected_slot();
        // F13c：菜单是**就地弹出**的两项菜单（不引入新弹窗体系）。
        // 只创建一次并复用，避免每次 render 新建导致焦点与选中态丢失；
        // 两项的确认文案在执行时按当前 profile 计算，菜单无需随配置重建。
        if self.reset_menu.is_none() {
            let view_menu = cx.entity().downgrade();
            let view_count = view_menu.clone();
            let view_area = view_menu.clone();
            let menu = gpui_component::menu::PopupMenu::build(window, cx, move |menu, _, _| {
                let count_item = PopupMenuItem::new("仅重置图标数量").on_click(
                    move |_event, window: &mut Window, cx: &mut App| {
                        if let Some(view) = view_count.upgrade() {
                            view.update(cx, |this, cx| this.confirm_reset_count(window, cx));
                        }
                    },
                );
                let area_item = PopupMenuItem::new("重置快捷方式区所有图标").on_click(
                    move |_event, window: &mut Window, cx: &mut App| {
                        if let Some(view) = view_area.upgrade() {
                            view.update(cx, |this, cx| this.confirm_reset_area(window, cx));
                        }
                    },
                );
                menu.item(count_item).item(area_item)
            });
            self.reset_menu_dismiss = Some(cx.subscribe_in(
                &menu, window, |view, _, _: &gpui::DismissEvent, window, cx| {
                    view.close_reset_menu(window, cx);
                },
            ));
            self.reset_menu = Some(menu);
        }
        let reset_menu = self.reset_menu.clone();
        #[cfg(test)]
        let reset_menu_bounds = self.reset_menu_bounds.clone();
        let reset_view = cx.entity().downgrade();
        let reset_view_for_open = reset_view.clone();
        let reset_open = self.reset_menu_open;
        let reset_open_fn = Rc::new(move |_: &mut Window, cx: &mut App| {
            if let Some(view) = reset_view_for_open.upgrade() {
                view.update(cx, |this, cx| {
                    this.reset_menu_open = true;
                    cx.notify();
                });
            }
        });
        let reset_trigger = ResetIconTrigger {
            button: Button::new("reset-icons").label("重置图标").tab_stop(false),
            focus: self.reset_menu_focus.clone(),
            #[cfg(test)]
            bounds_sink: self.reset_trigger_bounds.clone(),
            open: reset_open_fn,
            selected: false,
        };
        let reset = gpui_component::popover::Popover::new("reset-icons-popover")
            .appearance(false)
            .anchor(gpui::Corner::TopLeft)
            .open(reset_open)
            .on_open_change(move |open: &bool, window: &mut Window, cx: &mut App| {
                if let Some(view) = reset_view.upgrade() {
                    view.update(cx, |this, cx| {
                        if *open {
                            this.reset_menu_open = true;
                            cx.notify();
                        } else {
                            this.close_reset_menu(window, cx);
                        }
                    });
                }
            })
            .trigger(reset_trigger)
            .content(move |_state, window, cx| {
                let Some(menu) = reset_menu.clone() else {
                    return div().into_any_element();
                };
                // 菜单必须有真实键盘焦点；否则方向键/Enter 只会落到 Popover 容器。
                let handle = menu.read(cx).focus_handle(cx);
                if !handle.contains_focused(window, cx) {
                    handle.focus(window);
                }
                // gpui-component 只把 Enter 绑到 Confirm；空格等价转发，
                // 保证 F13c 的「方向键/Enter/空格可操作」。
                let body = div()
                    .relative()
                    .flex()
                    .on_key_down(|event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.key == "space"
                            && !event.keystroke.modifiers.modified()
                        {
                            window.dispatch_keystroke(
                                gpui::Keystroke::parse("enter")
                                    .expect("enter is a valid keystroke"),
                                cx,
                            );
                        }
                    })
                    .child(menu);
                #[cfg(test)]
                {
                    let bounds_sink = reset_menu_bounds.clone();
                    body.child(
                        gpui::canvas(
                            move |bounds, _, _| {
                                *bounds_sink.borrow_mut() = Some(bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .into_any_element()
                }
                #[cfg(not(test))]
                {
                    body.into_any_element()
                }
            });

        let view_add = cx.entity().downgrade();
        let add = Button::new("add-slot")
            .label("新增空槽")
            .disabled(profile.slot_count >= crate::config::MAX_SLOT_COUNT)
            .on_click(move |_event, window: &mut Window, cx: &mut App| {
                if let Some(view) = view_add.upgrade() {
                    view.update(cx, |this, cx| {
                        match this.session.add_empty_slot() {
                            Ok(slot) => {
                                this.session.select_slot(Some(slot));
                                this.ui_error = None;
                                this.do_save(window, cx);
                            }
                            Err(message) => this.ui_error = Some(message),
                        }
                        cx.notify();
                    });
                }
            });
        #[cfg(test)]
        let add = self.watch_test_button("add-slot", add);
        let detail: gpui::AnyElement = match selected {
            Some(slot) => self
                .render_slot_editor(slot, surfaces, window, cx)
                .into_any_element(),
            None => div()
                .text_sm()
                .opacity(0.65)
                .child("选择一个槽位进行编辑。")
                .into_any_element(),
        };
        let left_column = self
            .card(surfaces)
            .when(content_width >= 760., |list| list.w(px(300.)))
            .when(content_width < 760., |list| list.w_full())
            .flex_shrink_0()
            .child(div().text_sm().child("槽位"))
            .child(div().text_xs().opacity(0.6).child(format!(
                "共 {} 个槽位，上限 {}；空槽可选中后绑定",
                profile.slot_count,
                crate::config::MAX_SLOT_COUNT
            )))
            .child(div().flex().flex_row().gap_2().child(reset).child(add))
            .child(self.render_slot_rows(surfaces, cx));
        #[cfg(windows)]
        let left_column = {
            let zones = self.drop_zones.clone();
            let sink = self.left_column_bounds.clone();
            left_column.relative().child(
                gpui::canvas(
                    move |bounds, window, _| {
                        let bounds = bounds.intersect(&window.content_mask().bounds);
                        if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                            *sink.borrow_mut() = Some(bounds);
                            zones.borrow_mut().push(DropZone {
                                kind: DropZoneKind::LeftColumn,
                                slot: 0,
                                bounds,
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        };
        let right_column = div().relative().flex_1().min_w_0().child(detail);
        #[cfg(windows)]
        let right_column = {
            let zones = self.drop_zones.clone();
            let sink = self.right_column_bounds.clone();
            right_column.child(
                gpui::canvas(
                    move |bounds, window, _| {
                        let bounds = bounds.intersect(&window.content_mask().bounds);
                        if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                            *sink.borrow_mut() = Some(bounds);
                            zones.borrow_mut().push(DropZone {
                                kind: DropZoneKind::RightColumn,
                                slot: 0,
                                bounds,
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        };
        let hint = self.drop_hint.clone();
        let hovered = self.drop_side;
        let left_column = left_column
            .when(hovered == Some(DropSide::Left), |list| {
                list.border_color(color(surfaces.accent)).border_2()
            });
        let right_column = right_column.when(hovered == Some(DropSide::Right), |body| {
            body.border_2().border_color(color(surfaces.accent)).rounded_lg()
        });
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_xs().opacity(0.65).child(
                "拖入左栏：按显示顺序填入空槽；拖入右栏：加入当前所选槽位（多程序组）。",
            ))
            .when(hint.is_some(), |body| {
                body.child(
                    div()
                        .text_xs()
                        .text_color(color(surfaces.accent))
                        .child(hint.unwrap_or_default()),
                )
            })
            .child(
                div()
                    .flex()
                    .when(content_width >= 760., |body| body.flex_row())
                    .when(content_width < 760., |body| body.flex_col())
                    .gap_4()
                    .items_start()
                    .child(left_column)
                    .child(right_column),
            )
    }

    fn render_slot_rows(
        &self,
        surfaces: &SurfaceColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let rows = build_slot_rows(&self.session);
        let total = rows.len();
        let selected = self.session.selected_slot();
        let dragged = self.gesture.phase().dragging_slot().map(|row| row as usize);
        div()
            .flex()
            .flex_col()
            .on_mouse_up_out(MouseButton::Left, cx.listener(|view, _, window, cx| {
                if !view.has_native_contact() && (view.gesture.phase().is_pressed() || view.gesture.is_dragging()) {
                    view.cancel_slot_drag(window, cx);
                }
            }))
            .children(rows.into_iter().enumerate().map(|(position, row)| {
                let slot = row.slot;
                let selected = selected == Some(slot);
                let image = self.images.get(&slot).map(|icon| gpui::img(icon.image.clone()).size(px(22.)));
                let row_element = div()
                    .id(("shortcut-slot", slot as usize))
                    .relative()
                    .focusable()
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_h(px(42.))
                    .px_2()
                    .border_l_2()
                    .border_color(color(if selected { surfaces.accent } else { surfaces.card }))
                    .when(selected, |row| row.bg(color(surfaces.accent_soft)))
                    .when(dragged == Some(position), |row| row.opacity(0.5))
                    .when(self.drop_indicator == Some(position), |row| row.border_t_2().border_color(color(surfaces.accent)))
                    .when(self.drop_indicator == Some(total) && position + 1 == total, |row| row.border_b_2().border_color(color(surfaces.accent)))
                    .children(image)
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(row.label))
                    .child(div().text_xs().text_color(color(surfaces.text_muted)).child(row.detail))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        let point = (f32::from(event.position.x), f32::from(event.position.y));
                        if view.has_native_contact() || view.gesture.is_dragging() || view.gesture.phase().is_pressed() {
                            view.cancel_slot_drag(window, cx);
                        }
                        view.begin_slot_press(position, point, PointerKind::Mouse, window, cx);
                    }))
                    .on_mouse_move(cx.listener(move |view, event: &gpui::MouseMoveEvent, _, cx| {
                        if view.has_native_contact() { return; }
                        let point = (f32::from(event.position.x), f32::from(event.position.y));
                        view.slot_pointer_moved(point, position, total, cx);
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|view, _, window, cx| {
                        if !view.has_native_contact() {
                            view.end_slot_drag(window, cx);
                        }
                    }))
                    .on_click(cx.listener(move |view, event, _, cx| {
                        if matches!(event, ClickEvent::Keyboard(_)) || !view.suppress_click {
                            view.select_slot(slot, cx);
                        }
                    }));
                #[cfg(windows)]
                let row_element = {
                    let hits = self.touch_rows.clone();
                    let zones = self.drop_zones.clone();
                    row_element.child(gpui::canvas(
                        move |bounds, window, _| {
                            let bounds = bounds.intersect(&window.content_mask().bounds);
                            if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                                hits.borrow_mut().push(HitRow { position, slot, bounds });
                                zones.borrow_mut().push(DropZone { kind: DropZoneKind::Row, slot, bounds });
                            }
                        },
                        |_, _, _, _| {},
                    ).absolute().inset_0())
                };
                row_element
            }))
    }

    fn render_slot_editor(
        &mut self,
        slot: u32,
        surfaces: &SurfaceColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let profile = self.session.profile();
        let binding = profile.shortcuts.iter().find(|b| b.slot == slot).cloned();
        let empty = binding
            .as_ref()
            .map(|b| b.source.trim().is_empty())
            .unwrap_or(true);
        let name = binding.as_ref().map(|b| b.name.clone()).unwrap_or_default();
        let source = binding
            .as_ref()
            .map(|b| b.source.clone())
            .unwrap_or_default();
        let members = binding
            .as_ref()
            .map(super::model::legacy_member_of)
            .unwrap_or_default();
        let mode_multiple = binding
            .as_ref()
            .map(|b| matches!(b.program_mode, Some(crate::config::ProgramMode::Multiple)))
            .unwrap_or(false);
        let name_key = format!("slot-{slot}-name");
        if self.session.draft(&name_key).is_none() {
            self.session.set_draft(&name_key, &name);
        }
        let source_key = format!("slot-{slot}-source");
        let name_input = self.text_field(&name_key, "快捷方式名称", window, cx);
        let source_input = self.text_field(&source_key, "文件路径或应用 ID", window, cx);
        #[cfg(test)]
        let name_input = self.watch_test_area(format!("name-input-{slot}"), name_input);
        #[cfg(test)]
        let source_input = self.watch_test_area(format!("source-input-{slot}"), source_input);
        let bind = Button::new("bind-source").label(if empty { "绑定" } else { "添加程序" })
            .on_click(cx.listener(move |this, _, window, cx| {
                let source = this.session.draft(&source_key).unwrap_or_default().trim().to_owned();
                if source.is_empty() { return; }
                this.bind_editor_target(slot, source, empty, window, cx);
            }));
        #[cfg(test)]
        let bind = self.watch_test_button("bind-source", bind);
        let choose = [false, true].map(|folder| {
            let button = Button::new(if folder { "bind-folder" } else { "bind-file" })
                .label(if folder { "选择文件夹" } else { "选择文件" })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.choose_shortcut_target(slot, empty, folder, window, cx);
                }));
            #[cfg(test)]
            let button = self.watch_test_button(if folder { "bind-folder" } else { "bind-file" }, button);
            button
        });
        let rename = Button::new("rename-shortcut").label("保存名称")
            .on_click(cx.listener(move |this, _, window, cx| {
                let name = this.session.draft(&name_key).unwrap_or_default().to_owned();
                let result = this.session.rename_slot(slot, &name);
                this.finish_shortcut_action(slot, result, window, cx);
            }));
        #[cfg(test)]
        let rename = self.watch_test_button("rename-shortcut", rename);
        let file_actions = binding.as_ref().filter(|binding| !binding.id.is_empty()).map(|binding| {
            let launch_id = binding.id.clone();
            let launch_note_id = launch_id.clone();
            let reveal_id = binding.id.clone();
            let reveal_note_id = reveal_id.clone();
            let test_launch = Button::new("test-launch").label("测试启动").on_click(cx.listener(move |this, _, _, cx| {
                let result = this.host.borrow_mut().request_launch_feedback(&launch_id);
                this.report_host_action(FeedbackTarget::Launch(launch_id.clone()), "正在请求启动…", result, cx);
            }));
            #[cfg(test)]
            let test_launch = self.watch_test_button("test-launch", test_launch);
            let reveal = Button::new("reveal-binding").label("打开所在位置").on_click(cx.listener(move |this, _, _, cx| {
                let receiver = this.host.borrow_mut().reveal_in_explorer_async(&reveal_id);
                match receiver {
                    Some(receiver) => this.report_host_action(
                        FeedbackTarget::Reveal(reveal_id.clone()),
                        "正在定位…",
                        Ok(Some(receiver)),
                        cx,
                    ),
                    None => {
                        this.ui_error = this.host.borrow_mut().reveal_in_explorer(&reveal_id).err();
                        cx.notify();
                    }
                }
            }));
            #[cfg(test)]
            let reveal = self.watch_test_button("reveal-binding", reveal);
            div().flex().flex_col().gap_2()
                .children(self.host_action_note(&FeedbackTarget::Launch(launch_note_id), surfaces))
                .children(self.host_action_note(&FeedbackTarget::Reveal(reveal_note_id), surfaces))
                .child(div().flex().gap_2().child(test_launch).child(reveal))
        });

        let view_unbind = cx.entity().downgrade();
        let unbind = Button::new("unbind")
            .label("移除绑定")
            .disabled(empty)
            .on_click(move |_event, window: &mut Window, cx: &mut App| {
                if let Some(view) = view_unbind.upgrade() {
                    view.update(cx, |this, cx| {
                        let result = this.session.unbind_slot(slot);
                        this.finish_shortcut_action(slot, result, window, cx);
                    });
                }
            });
        #[cfg(test)]
        let unbind = self.watch_test_button("unbind", unbind);
        let view_delete = cx.entity().downgrade();
        let delete = Button::new("delete")
            .label("删除槽位")
            .disabled(profile.slot_count <= 1)
            .on_click(move |_event, window: &mut Window, cx: &mut App| {
                if let Some(view) = view_delete.upgrade() {
                    view.update(cx, |this, cx| this.do_delete_slot(slot, window, cx));
                }
            });
        #[cfg(test)]
        let delete = self.watch_test_button("delete", delete);
        let view_mode = cx.entity().downgrade();
        let mode_button = Button::new("mode")
            .label(if mode_multiple {
                "切换为单程序"
            } else {
                "切换为多程序"
            })
            .disabled(empty)
            .on_click(move |_event, window: &mut Window, cx: &mut App| {
                if let Some(view) = view_mode.upgrade() {
                    view.update(cx, |this, cx| {
                        let mode = if mode_multiple {
                            crate::config::ProgramMode::Single
                        } else {
                            crate::config::ProgramMode::Multiple
                        };
                        let result = this.session.set_program_mode(slot, mode);
                        this.finish_shortcut_action(slot, result, window, cx);
                    });
                }
            });
        #[cfg(test)]
        let mode_button = self.watch_test_button("mode", mode_button);
        let member_rows: Vec<gpui::AnyElement> = members
            .iter()
            .enumerate()
            .map(|(index, member)| {
                let buttons = [(-1, "上移"), (1, "下移"), (0, "移除")].map(|(direction, label)| {
                    let id = member.member_id.clone();
                    let button = Button::new(SharedString::from(format!("member-{index}-{direction}"))).label(label)
                        .disabled((direction < 0 && index == 0) || (direction > 0 && index + 1 == members.len()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let result = if direction == 0 { this.session.remove_member(slot, &id) }
                                else { this.session.move_member(slot, &id, direction) };
                            this.finish_shortcut_action(slot, result, window, cx);
                        }));
                    #[cfg(test)]
                    let button = self.watch_test_button(format!("member-{index}-{direction}"), button);
                    button
                });
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(color(surfaces.window))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().truncate().child(format!("{}. {}", index + 1, member.name)))
                            .child(div().text_xs().opacity(0.55).truncate().child(member.source.clone())),
                    )
                    .when(mode_multiple, |row| row.child(
                        div().flex_shrink_0().flex().gap_1().children(buttons)
                    ))
                    .into_any_element()
            })
            .collect();

        let order = self.session.display_order();
        let position = order.iter().position(|id| *id == slot).unwrap_or(0);
        let position_actions = [(position.checked_sub(1), "前移"), ((position + 1 < order.len()).then_some(position + 1), "后移")].map(|(destination, label)| {
            let button = Button::new(label).label(label).disabled(destination.is_none())
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(destination) = destination {
                        let result = view.session.apply_drop(position as u32, destination as u32, Some(view.source.as_ref()));
                        view.ui_error = result.err();
                        cx.notify();
                    }
                }));
            #[cfg(test)]
            let button = self.watch_test_button(format!("position-{label}"), button);
            button
        });
        let detail_tabs = TabBar::new("shortcut-details")
            .children(["基本信息", "启动程序", "图标外观", "顺序与移除"].map(|label| Tab::new().label(label)))
            .selected_index(self.slot_detail)
            .on_click(cx.listener(|view, index: &usize, _, cx| {
                view.slot_detail = *index;
                cx.notify();
            }));
        let content = match self.slot_detail {
            0 => {
                let card = self.card(surfaces)
                    .relative()
                    .child(div().flex().items_center().justify_between()
                        .child(self.stat("槽位", format!("{} / {}", position + 1, profile.slot_count), surfaces))
                        .child(delete))
                    .when(profile.slot_count <= 1, |card| card.child(div().text_xs().child("至少保留 1 个槽位")))
                    .when(empty, |card| card.child(source_input)
                        .child(div().flex().flex_wrap().gap_2().children(choose).child(bind)))
                    .when(!empty, |card| card.child(self.stat("绑定来源", source, surfaces))
                        .child(name_input).child(rename).children(file_actions));
                #[cfg(windows)]
                let card = {
                    let zones = self.drop_zones.clone();
                    let card_slot = slot;
                    if empty {
                        card.child(gpui::canvas(
                            move |bounds, window, _| {
                                let bounds = bounds.intersect(&window.content_mask().bounds);
                                if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                                    let _ = card_slot;
                    zones.borrow_mut().push(DropZone { kind: DropZoneKind::RightColumn, slot: 0, bounds });
                                }
                            },
                            |_, _, _, _| {},
                        ).absolute().inset_0())
                    } else {
                        card
                    }
                };
                card
            }
            1 => self.card(surfaces)
                    .children(member_rows)
                    .when(empty, |card| card.child("请先在基本信息中绑定文件、文件夹或应用。"))
                    .when(!empty, |card| card.child(mode_button))
                    .when(!empty && mode_multiple, |card| card.child(source_input)
                        .child(div().flex().flex_wrap().gap_2().children(choose).child(bind))),
            2 => self.render_slot_icon_editor(slot, surfaces, window, cx),
            _ => self.card(surfaces)
                    .child(div().flex().flex_wrap().gap_2().children(position_actions))
                    .child(div().flex().flex_wrap().gap_2().child(unbind)),
        };
        div().flex().flex_col().gap_3()
            .child(div().id("shortcut-detail-tabs").overflow_x_scroll().child(detail_tabs))
            .child(content)
    }

    fn icon_editor(&mut self, slot: u32) -> Result<&mut SlotIconEditor, String> {
        if !self.icon_editors.contains_key(&slot) {
            let draft = self.session.begin_slot_icon_draft(slot)?;
            let valid_appearance = self.session.profile().slot_appearance.get(&format!("i{}", slot + 1)).cloned();
            self.reset_icon_fields(slot, &draft);
            self.icon_editors.insert(slot, SlotIconEditor { draft, valid_appearance, chosen_image: None });
        }
        Ok(self.icon_editors.get_mut(&slot).expect("icon editor was initialized"))
    }

    fn reset_icon_fields(&mut self, slot: u32, draft: &SlotIconDraft) {
        for (field, value) in [("text", &draft.text), ("fg", &draft.foreground), ("bg", &draft.background)] {
            let key = format!("slot-{slot}-{field}");
            self.session.set_draft(&key, value);
            let scoped = format!("{}::{key}", self.session.monitor_id());
            self.inputs.remove(&scoped);
            self.color_pickers.remove(&scoped);
        }
    }

    fn slot_icon_draft(&mut self, slot: u32) -> Result<SlotIconDraft, String> {
        let mut draft = self.icon_editor(slot)?.draft.clone();
        for (key, field) in [("text", &mut draft.text), ("fg", &mut draft.foreground), ("bg", &mut draft.background)] {
            if let Some(value) = self.session.draft(&format!("slot-{slot}-{key}")) {
                *field = value.to_owned();
            }
        }
        Ok(draft)
    }

    fn slot_icon_projection(&mut self, slot: u32, draft: &SlotIconDraft) -> (MonitorProfile, Option<String>) {
        let key = format!("i{}", slot + 1);
        match self.session.preview_slot_icon_draft(draft) {
            Ok(profile) => {
                if draft.mode == SlotIconMode::Text {
                    if let Some(editor) = self.icon_editors.get_mut(&slot) {
                        editor.valid_appearance = profile.slot_appearance.get(&key).cloned();
                    }
                }
                (profile, None)
            }
            Err(error) => {
                let mut profile = self.session.profile();
                if let Some(appearance) = self.icon_editors.get(&slot).and_then(|editor| editor.valid_appearance.clone()) {
                    profile.slot_appearance.insert(key, appearance);
                }
                (profile, Some(error))
            }
        }
    }

    fn render_slot_icon_editor(&mut self, slot: u32, surfaces: &SurfaceColors, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let draft = match self.slot_icon_draft(slot) {
            Ok(draft) => draft,
            Err(error) => return self.card(surfaces).child(error),
        };
        let (profile, validation) = self.slot_icon_projection(slot, &draft);
        let binding = profile.shortcuts.iter().find(|binding| binding.slot == slot && !binding.source.trim().is_empty());
        let word_mode = draft.mode == SlotIconMode::Text;
        let show_choices = !word_mode && binding.is_some_and(|binding| binding.program_mode == Some(crate::config::ProgramMode::Multiple));
        if let Some(binding) = binding {
            self.request_icon_choices(&profile, binding, cx);
        }
        let custom_selected = draft.image_path().is_some();
        let image_for = |scope: &IconScope| self.icon_choices.iter().find(|(key, _)| key == scope).map(|(_, image)| image.clone());
        let chosen_image = self.icon_editors.get(&slot).and_then(|editor| editor.chosen_image.clone());
        let binding_image = binding.and_then(|_| chosen_image.or_else(|| image_for(&IconScope::Binding)));
        let tabs = [("图片图标", SlotIconMode::Image), ("文字图标", SlotIconMode::Text)].map(|(label, mode)| {
            Button::new(label).label(label).when(draft.mode == mode, |button| button.primary())
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Ok(editor) = view.icon_editor(slot) { editor.draft.mode = mode; }
                    cx.notify();
                }))
        });
        let mut card = self.card(surfaces)
            .child(div().flex().gap_2().children(tabs))
            .child(div().text_xs().child("图标修改只预览当前槽，点击保存图标后应用。"));
        if !show_choices {
            let appearance = profile.slot_appearance.get(&format!("i{}", slot + 1)).cloned();
            card = card.children(self.slot_previews(slot, appearance, binding_image.clone(), surfaces));
        }
        if word_mode {
            let text_key = format!("slot-{slot}-text");
            let fg_key = format!("slot-{slot}-fg");
            let bg_key = format!("slot-{slot}-bg");
            let text = self.text_field(&text_key, "文字（单行居中）", window, cx);
            let fg = self.text_field(&fg_key, "#FFFFFFFF 字色", window, cx);
            let bg = self.text_field(&bg_key, "#333333FF 底色", window, cx);
            let fg_picker = self.color_picker(slot, &fg_key, true, "字色", window, cx);
            let bg_picker = self.color_picker(slot, &bg_key, false, "底色", window, cx);
            card = card.child(text)
                .child(div().flex().gap_2().items_center().child(fg_picker).child(fg))
                .child(div().flex().gap_2().items_center().child(bg_picker).child(bg));
        } else if let Some(binding) = binding {
            let choose_file = Button::new("choose-icon").label("选择自定义图片")
                .when(show_choices && custom_selected, |button| button.primary()
                    .children(binding_image.map(|image| gpui::img(image.image).size(px(28.)))))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.choose_icon_file(slot, window, cx);
                }));
            let mut choices = Vec::new();
            if show_choices {
                let members = super::model::legacy_member_of(binding);
                if let Some(first) = members.first() {
                    choices.push((GroupIconChoice::Primary, "默认".to_owned(), IconScope::Member(first.member_id.clone())));
                }
                if members.len() > 1 {
                    choices.push((GroupIconChoice::All, "全部成员拼图".to_owned(), IconScope::AllMembers));
                }
                choices.extend(members.into_iter().map(|member| (
                    GroupIconChoice::Member { member_id: member.member_id.clone() }, member.name, IconScope::Member(member.member_id)
                )));
            }
            let buttons = choices.into_iter().enumerate().map(|(index, (choice, label, scope))| {
                Button::new(SharedString::from(format!("group-icon-{index}"))).label(label)
                    .children(image_for(&scope).map(|image| gpui::img(image.image).size(px(28.))))
                    .when(!custom_selected && draft.group_icon() == choice, |button| button.primary())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.ui_error = view.icon_editor(slot).and_then(|editor| {
                            editor.draft.choose_group_icon(choice.clone())?;
                            editor.chosen_image = None;
                            Ok(())
                        }).err();
                        cx.notify();
                    }))
            });
            card = card.child(div().flex().flex_wrap().gap_2().children(buttons).child(choose_file));
        }
        let invalid = validation.is_some();
        let save = Button::new("save-icon").label("保存图标").primary()
            .disabled(invalid || self.session.read_only_reason().is_some())
            .on_click(cx.listener(move |view, _, _, cx| view.save_icon_editor(slot, cx)));
        let cancel = Button::new("cancel-icon").label("放弃图标修改")
            .on_click(cx.listener(move |view, _, _, cx| view.cancel_icon_editor(slot, cx)));
        #[cfg(test)]
        let (save, cancel) = (self.watch_test_button("save-icon", save), self.watch_test_button("cancel-icon", cancel));
        card.children(validation.map(|message| div().text_xs().text_color(color(surfaces.danger)).child(message)))
            .child(div().flex().flex_wrap().gap_2()
                .child(save)
                .child(Button::new("clear-appearance").label("恢复默认图标")
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Ok(editor) = view.icon_editor(slot) {
                            editor.draft.reset();
                            editor.chosen_image = None;
                            editor.valid_appearance = None;
                            let draft = editor.draft.clone();
                            view.reset_icon_fields(slot, &draft);
                        }
                        cx.notify();
                    })))
                .child(cancel))
    }

    #[cfg(test)]
    fn watch_test_button(&self, id: impl Into<String>, element: impl gpui::IntoElement) -> gpui::Div {
        self.watch_test_area(id, element)
    }

    #[cfg(test)]
    fn watch_test_area(&self, id: impl Into<String>, element: impl gpui::IntoElement) -> gpui::Div {
        let id = id.into();
        let bounds = self.test_button_bounds.clone();
        div().relative().child(element).child(gpui::canvas(
            move |rect, _, _| { bounds.borrow_mut().insert(id.clone(), rect); },
            |_, _, _, _| {},
        ).absolute().inset_0())
    }

    fn save_icon_editor(&mut self, slot: u32, cx: &mut Context<Self>) {
        let result = self.slot_icon_draft(slot).and_then(|draft|
            self.session.save_slot_icon_draft(&draft, self.source.as_ref()).map(|_| ())
        );
        self.ui_error = result.err();
        if self.ui_error.is_none() {
            self.icon_editors.remove(&slot);
            let _ = self.icon_editor(slot);
        }
        cx.notify();
    }

    fn cancel_icon_editor(&mut self, slot: u32, cx: &mut Context<Self>) {
        self.icon_editors.remove(&slot);
        self.ui_error = self.icon_editor(slot).err();
        cx.notify();
    }

    fn choose_shortcut_target(&mut self, slot: u32, empty: bool, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.file_picker_available(cx) {
            return;
        }
        let identity = self.pick_identity(slot);
        let receiver = {
            let mut host = self.host.borrow_mut();
            if folder { host.pick_shortcut_folder_async() } else { host.pick_shortcut_file_async() }
        };
        if let Some(receiver) = receiver {
            self.spawn_pick(receiver, window, cx, move |view, result, window, cx| {
                match result {
                    Ok(Some(source)) => {
                        if let Err(error) = view.check_pick_identity(slot, &identity) {
                            view.ui_error = Some(error);
                            cx.notify();
                            return;
                        }
                        view.bind_editor_target(slot, source, empty, window, cx)
                    }
                    Ok(None) => {}
                    Err(error) => { view.ui_error = Some(error); cx.notify(); }
                }
            });
            return;
        }
        let picked = {
            let mut host = self.host.borrow_mut();
            if folder { host.pick_shortcut_folder() } else { host.pick_shortcut_file() }
        };
        match picked {
            Ok(Some(source)) => {
                if let Err(error) = self.check_pick_identity(slot, &identity) {
                    self.ui_error = Some(error);
                    cx.notify();
                } else {
                    self.bind_editor_target(slot, source, empty, window, cx)
                }
            }
            Ok(None) => {}
            Err(error) => { self.ui_error = Some(error); cx.notify(); }
        }
    }

    fn bind_editor_target(&mut self, slot: u32, source: String, empty: bool, window: &mut Window, cx: &mut Context<Self>) {
        let result = {
            let mut host = self.host.borrow_mut();
            if empty { self.session.bind_slot(slot, &source, "", "", &mut *host) }
            else { self.session.add_member(slot, &source, &mut *host) }
        };
        self.finish_shortcut_action(slot, result, window, cx);
    }

    fn finish_shortcut_action(&mut self, slot: u32, result: Result<(), String>, _window: &mut Window, cx: &mut Context<Self>) {
        self.ui_error = result.and_then(|_| self.session.save_slot_binding(slot, self.source.as_ref()).map(|_| ())).err();
        if self.ui_error.is_none() {
            self.icon_editors.remove(&slot);
            let name_key = format!("slot-{slot}-name");
            let profile = self.session.profile();
            let name = profile.shortcuts.iter().find(|binding| binding.slot == slot)
                .map_or("", |binding| binding.name.as_str());
            self.session.set_draft(&name_key, name);
            self.session.set_draft(&format!("slot-{slot}-source"), "");
            let prefix = format!("{}::slot-{slot}-", self.session.monitor_id());
            self.inputs.retain(|key, _| !key.starts_with(&prefix));
            self.color_pickers.retain(|key, _| !key.starts_with(&prefix));
        }
        cx.notify();
    }

    fn choose_icon_file(&mut self, slot: u32, window: &mut Window, cx: &mut Context<Self>) {
        if !self.file_picker_available(cx) {
            return;
        }
        let identity = self.pick_identity(slot);
        let receiver = self.host.borrow_mut().pick_icon_file_async();
        if let Some(receiver) = receiver {
            self.spawn_pick(receiver, window, cx, move |view, result, window, cx| {
                view.choose_slot_image_checked(slot, identity, result, window, cx);
            });
            return;
        }
        let picked = self.host.borrow_mut().pick_icon_file();
        self.choose_slot_image_checked(slot, identity, picked, window, cx);
    }

    fn choose_slot_image_checked(
        &mut self,
        slot: u32,
        identity: (String, Option<(String, String)>, u64),
        picked: Result<Option<std::path::PathBuf>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self.check_pick_identity(slot, &identity) {
            self.ui_error = Some(error);
            cx.notify();
            return;
        }
        self.choose_slot_image(slot, picked, window, cx);
    }

    fn choose_slot_image(&mut self, slot: u32, picked: Result<Option<std::path::PathBuf>, String>, _window: &mut Window, cx: &mut Context<Self>) {
        match picked {
            Ok(Some(path)) => {
                self.ui_error = crate::services::icon_art::read_custom_icon(&path).and_then(|art| {
                    let image = crate::product_assets::render_image(art)
                        .ok_or_else(|| "无法显示该自定义图标".to_owned())?;
                    let editor = self.icon_editor(slot)?;
                    editor.draft.choose_image(path.to_str().ok_or("图标路径含有无法保存的字符")?)?;
                    editor.chosen_image = Some(image);
                    Ok(())
                }).err();
                cx.notify();
            }
            Ok(None) => {}
            Err(error) => { self.ui_error = Some(error); cx.notify(); }
        }
    }

    fn render_advanced(
        &mut self,
        surfaces: &SurfaceColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme_choice = self.session.window_theme();
        let view_theme = cx.entity().downgrade();
        let theme_buttons: Vec<gpui::AnyElement> = [
            theme::WindowThemeChoice::System,
            theme::WindowThemeChoice::Light,
            theme::WindowThemeChoice::Dark,
        ]
        .iter()
        .map(|choice| {
            let choice = *choice;
            let active = theme_choice == choice;
            let view = view_theme.clone();
            let button = Button::new(SharedString::from(format!("theme-{}", choice.as_str())))
                .label(theme::choice_label(choice))
                .w(px(96.))
                .when(active, |this| this.primary())
                .on_click(move |_event, window: &mut Window, cx: &mut App| {
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |this, cx| {
                            match this.source.write_theme(choice) {
                                Ok(()) => {
                                    this.session.set_window_theme(choice);
                                    this.ui_error = None;
                                }
                                Err(error) => this.ui_error = Some(error),
                            }
                            window.refresh();
                            cx.notify();
                        });
                    }
                });
            #[cfg(test)]
            let button = self.watch_test_button(format!("theme-{}", choice.as_str()), button);
            button.into_any_element()
        })
        .collect();

        let (autostart_detail, autostart_label, autostart_request) = match self.session.autostart() {
            AutostartState::Enabled { target } => (format!("已登记：{target}"), "关闭开机自启", Some(false)),
            AutostartState::Disabled => ("未登记".into(), "开启开机自启", Some(true)),
            AutostartState::Mismatched { target } => (format!("登记指向旧程序：{target}"), "设为当前程序", Some(true)),
            AutostartState::Unknown { detail } => (format!("无法读取开机自启状态：{detail}"), "重新读取", None),
        };
        let autostart_action = Button::new("autostart")
            .label(autostart_label)
            .on_click(cx.listener(move |this, _, _, cx| {
                let mut host = this.host.borrow_mut();
                if let Some(enabled) = autostart_request {
                    let _ = this.session.request_autostart(enabled, &mut *host);
                } else {
                    this.session.refresh_autostart(&mut *host);
                }
                cx.notify();
            }));
        let remove_old_registration = matches!(self.session.autostart(), AutostartState::Mismatched { .. })
            .then(|| Button::new("autostart-remove-old")
                .label("移除旧登记")
                .on_click(cx.listener(|this, _, _, cx| {
                    let _ = this.session.request_autostart(false, &mut *this.host.borrow_mut());
                    cx.notify();
                })));

        let hotkey_state = self.hotkey_status_text();
        let waiting_for_chord = self.hotkey_capture.as_ref().is_some_and(|capture| !capture.has_candidate());
        let summon = Button::new("apply-summon").label("登记热键")
            .disabled(waiting_for_chord)
            .on_click(cx.listener(|this, _, _, cx| {
                this.finish_hotkey_capture(cx);
                let result = this.session.apply_summon(true, &mut *this.host.borrow_mut());
                if result.is_ok() && matches!(this.session.hotkey_state(), HotkeyState::Registered { .. }) {
                    this.sync_hotkey_draft(None);
                }
                cx.notify();
            }));
        #[cfg(test)]
        let summon = self.watch_test_button("apply-summon", summon);
        let disable_summon = Button::new("disable-summon")
            .label("清除热键并关闭快捷唤出")
            .disabled(!self.session.has_summon_configuration() && !matches!(self.session.hotkey_state(), HotkeyState::Registered { .. }))
            .on_click(cx.listener(|this, _, _, cx| {
                this.finish_hotkey_capture(cx);
                let result = this.session.apply_summon(false, &mut *this.host.borrow_mut());
                if result.is_ok() {
                    this.sync_hotkey_draft(None);
                }
                cx.notify();
            }));
        #[cfg(test)]
        let disable_summon = self.watch_test_button("disable-summon", disable_summon);
        let accent = color(surfaces.accent);
        let hotkey_input = div()
            .id("capture-summon")
            .track_focus(&self.hotkey_focus)
            .flex().items_center().w_full().h_8().px_3().rounded_md().border_1()
            .bg(color(surfaces.window))
            .border_color(if self.hotkey_capture.is_some() { accent } else { color(surfaces.border) })
            .focus(|field| field.border_color(accent))
            .hover(|field| field.border_color(accent))
            .text_sm()
            .text_color(color(if waiting_for_chord || self.session.hotkey_draft().is_empty() {
                surfaces.text_muted
            } else {
                surfaces.text
            }))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.hotkey_focus);
                if this.hotkey_capture.is_none() {
                    this.hotkey_capture = Some(HotkeyCapture {
                        previous_draft: this.session.hotkey_draft().to_owned(),
                        candidate: None,
                    });
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(Self::record_hotkey))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.finish_hotkey_capture(cx)))
            .child(self.hotkey_field_text().to_owned());
        #[cfg(test)]
        let hotkey_input = self.watch_test_area("capture-summon", hotkey_input);
        let (hotkey_hint, hint_color) = match self.hotkey_capture.as_ref() {
            Some(HotkeyCapture { candidate: Some(Err(reason)), .. }) => (reason.clone(), surfaces.danger),
            Some(_) => ("按 Esc 取消。录入后点「登记热键」生效。".into(), surfaces.text_muted),
            None => ("点击输入框后按下组合键（例如 Ctrl+Alt+D），再点「登记热键」。".into(), surfaces.text_muted),
        };

        let export = Button::new("export-config").label("导出配置")
            .on_click(cx.listener(|this, _, window, cx| this.export_configuration(window, cx)));
        #[cfg(test)]
        let export = self.watch_test_button("export-config", export);
        let import = Button::new("import-config").label("导入配置")
            .on_click(cx.listener(|this, _, window, cx| this.import_configuration(window, cx)));
        let notice = self.ui_notice.clone();

        self.card(surfaces)
            .child(div().text_sm().child("设置窗口主题"))
            .child(div().flex().flex_row().gap_2().children(theme_buttons))
            .child(
                div()
                    .text_xs()
                    .opacity(0.6)
                    .child("主题只影响设置窗口本身，不改变 Dock 外观或配置 schema。"),
            )
            .child(div().text_sm().child("开机自启"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(div().text_xs().opacity(0.7).child(autostart_detail))
                    .child(div().flex().flex_wrap().gap_2()
                        .child(autostart_action)
                        .children(remove_old_registration)),
            )
            .child(div().text_sm().child("快捷唤出热键"))
            .child(div().text_xs().opacity(0.7).child(hotkey_state))
            .child(hotkey_input)
            .child(div().text_xs().text_color(color(hint_color)).child(hotkey_hint))
            .child(div().flex().flex_wrap().gap_2().child(summon).child(disable_summon))
            .child(div().text_sm().child("配置管理"))
            .child(
                div()
                    .text_xs()
                    .opacity(0.7)
                    .child("导入会先备份当前配置再校验；校验失败不改动内存与磁盘。"),
            )
            .child(div().flex().flex_row().gap_2().child(export).child(import))
            .when_some(notice, |this, notice| {
                this.child(
                    div()
                        .rounded_md()
                        .p_2()
                        .text_xs()
                        .bg(color(surfaces.success_soft))
                        .child(notice),
                )
            })
            .child(div().text_sm().child("关于"))
            .child(
                div()
                    .text_xs()
                    .opacity(0.7)
                    .child(format!(
                        "群星之屿 AstraDock · GPUI 设置窗口 · schema {} · 权限：本地配置，不联网",
                        self.session.raw_settings().schema_version
                    )),
            )
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // F17b：换页 / 离开快捷方式页必须取消进行中的拖动，且不写任何东西。
        // 放在 render 顶部而不是每个导航回调里：导航入口不止一个（侧栏、
        // 切屏、外部调用），统一在一个地方收口才不会漏。
        #[cfg(windows)]
        self.touch_rows.borrow_mut().clear();
        #[cfg(windows)]
        self.drop_zones.borrow_mut().clear();
        #[cfg(windows)]
        self.drop_blockers.borrow_mut().clear();
        let on_shortcuts = self.session.navigation().page == Page::Shortcuts;
        #[cfg(windows)]
        if !on_shortcuts {
            self.touch_contact = None;
        }
        if !on_shortcuts && (self.gesture.is_dragging() || self.gesture.phase().is_pressed()) {
            self.gesture.cancel();
            self.suppress_click = false;
            self.drop_indicator = None;
        }
        let resolved_window_theme = self.session.window_theme().resolve(is_light(window));
        let component_mode = match resolved_window_theme {
            theme::ResolvedWindowTheme::Light => gpui_component::ThemeMode::Light,
            theme::ResolvedWindowTheme::Dark => gpui_component::ThemeMode::Dark,
        };
        if gpui_component::Theme::global(cx).mode != component_mode {
            gpui_component::Theme::change(component_mode, Some(window), cx);
        }
        let surfaces = theme::surfaces(resolved_window_theme);
        let page = self.session.navigation().page;
        if page != Page::Shortcuts {
            self.reset_menu_open = false;
            self.reset_menu = None;
            self.reset_menu_dismiss = None;
        }
        if page != Page::Behavior && self.reveal_preview {
            self.reveal_preview = false;
            self.host.borrow_mut().set_reveal_preview(false);
        }
        if matches!(page, Page::Appearance | Page::Shortcuts) {
            self.request_preview_images(cx);
        }
        let content_width = (f32::from(window.viewport_size().width) - 248.).max(240.);
        let wide_appearance = page == Page::Appearance && content_width >= 880.;
        let body: gpui::AnyElement = match page {
            Page::Overview => self.render_overview(surfaces, window, cx).into_any_element(),
            Page::Appearance => self.render_appearance(surfaces, content_width, wide_appearance, cx).into_any_element(),
            Page::Behavior => self.render_behavior(surfaces, cx).into_any_element(),
            Page::Shortcuts => self
                .render_shortcuts(surfaces, content_width, window, cx)
                .into_any_element(),
            Page::Advanced if self.capacity.is_some() => self.capacity_panel(surfaces, cx).into_any_element(),
            Page::Advanced => div().flex().flex_col().gap_4()
                .when(self.session.read_only_reason().is_some(), |body| {
                    body.child(Button::new("check-capacity").label("检查并裁定超限槽位")
                        .on_click(cx.listener(|view, _, _, cx| view.begin_capacity(cx))))
                }).child(self.render_advanced(surfaces, cx))
                .child(Button::new("restore-capacity").label("还原超限备份…")
                    .on_click(cx.listener(|view, _, window, cx| view.restore_capacity_backup(window, cx))))
                .into_any_element(),
        };
        div()
            .id("settings-root")
            .relative()
            .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && (view.gesture.phase().is_pressed() || view.gesture.is_dragging()) {
                    view.cancel_slot_drag(window, cx);
                }
            }))
            .flex()
            .flex_row()
            .size_full()
            .bg(color(surfaces.window))
            .text_color(color(surfaces.text))
            .child(self.render_sidebar(surfaces, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id("settings-page-body")
                                    .flex_1()
                                    .min_h_0()
                                    .p_6()
                                    .track_scroll(&self.page_scroll)
                                    .when(!wide_appearance, |body| body.overflow_y_scroll())
                                    .child(body)
                                    .child(div().h(px(56.))),
                            )
                            .child(self.render_floating_actions(surfaces, cx)),
                    ),
            )
            .children(gpui_component::Root::render_dialog_layer(window, cx))
            .children(self.render_reset_confirm(window, cx))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::time::Duration;

    use gpui::{Application, Timer, WindowHandle};
    use gpui_component::Root;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::{HWND, POINT, POINTL},
        Graphics::Gdi::ClientToScreen,
        UI::{
            Input::Pointer::{
                InitializeTouchInjection, InjectTouchInput, POINTER_FLAGS, POINTER_FLAG_CANCELED,
                POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_UP,
                POINTER_FLAG_UPDATE, POINTER_TOUCH_INFO, TOUCH_FEEDBACK_NONE,
            },
            WindowsAndMessaging::{
                GetAncestor, GetWindowRect, SetWindowPos, WindowFromPoint, GA_ROOT, HWND_TOPMOST,
                PT_TOUCH, SWP_NOMOVE, SWP_NOSIZE, SWP_NOACTIVATE,
            },
        },
    };

    use super::*;
    use crate::settings::{fixtures::RecordingHost, DirectoryConfigSource, PlaceholderPreviewRenderer};

    struct ShortcutHost {
        recording: RecordingHost,
        source: Rc<DirectoryConfigSource>,
        monitor: String,
        file_pick: Option<String>,
        folder_pick: Option<String>,
        async_file_pick: Option<(String, std::time::Duration)>,
        export_pick_async: Option<std::path::PathBuf>,
        launcher: std::sync::Arc<crate::services::shortcut_runtime::ShortcutLauncher>,
    }

    impl ShortcutHost {
        fn new(source: Rc<DirectoryConfigSource>, monitor: impl Into<String>) -> Self {
            Self {
                recording: RecordingHost::new(),
                source,
                monitor: monitor.into(),
                file_pick: None,
                folder_pick: None,
                async_file_pick: None,
                export_pick_async: None,
                launcher: std::sync::Arc::new(crate::services::shortcut_runtime::ShortcutLauncher::default()),
            }
        }
    }

    impl crate::settings::SettingsHost for ShortcutHost {
        fn resolve_shortcut(&mut self, source: &str) -> Result<crate::config::ProgramMember, String> {
            self.recording.resolve_shortcut(source)?;
            crate::services::shortcut_runtime::resolve_member(source)
        }

        fn request_launch(&mut self, binding_id: &str) -> Result<(), String> {
            self.recording.request_launch(binding_id)
        }

        fn request_launch_feedback(
            &mut self,
            binding_id: &str,
        ) -> Result<Option<crate::settings::model::SettingsFeedback>, String> {
            self.recording.request_launch(binding_id)?;
            let settings = std::sync::Arc::new(self.source.load().settings);
            let monitor = self.monitor.clone();
            let launcher = self.launcher.clone();
            let binding = binding_id.to_owned();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("shortcut-e2e-launch".into())
                .spawn(move || {
                    let result = launcher.launch(settings, &monitor, &binding);
                    let message = if result.already_running {
                        Ok("此快捷方式正在启动".to_string())
                    } else if result.outcome.ok {
                        Ok("系统已接受启动请求".to_string())
                    } else {
                        Err(result.outcome.error.unwrap_or_else(|| "Windows 未接受启动请求".to_string()))
                    };
                    let _ = tx.send(message);
                })
                .map_err(|error| error.to_string())?;
            Ok(Some(rx))
        }

        fn reveal_in_explorer(&mut self, binding_id: &str) -> Result<(), String> {
            self.recording.reveal_in_explorer(binding_id)
        }

        fn request_icon(
            &mut self,
            binding_id: &str,
            scope: crate::settings::IconScope,
        ) -> Result<crate::settings::IconHandle, String> {
            self.recording.request_icon(binding_id, scope)
        }

        fn pick_icon_file(&mut self) -> Result<Option<std::path::PathBuf>, String> {
            self.recording.pick_icon_file()
        }

        fn autostart_state(&mut self) -> Result<crate::settings::AutostartState, String> {
            self.recording.autostart_state()
        }

        fn set_autostart(&mut self, enabled: bool) -> Result<crate::settings::AutostartState, String> {
            self.recording.set_autostart(enabled)
        }

        fn hotkey_state(&mut self) -> crate::settings::HotkeyState {
            self.recording.hotkey_state()
        }

        fn request_hotkey(
            &mut self,
            hotkey: Option<&crate::settings::Hotkey>,
        ) -> Result<crate::settings::HotkeyState, String> {
            self.recording.request_hotkey(hotkey)
        }

        fn pick_shortcut_file(&mut self) -> Result<Option<String>, String> {
            Ok(self.file_pick.clone())
        }

        fn pick_shortcut_file_async(&mut self) -> Option<crate::settings::model::PickReceiver<String>> {
            let (source, delay) = self.async_file_pick.take()?;
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                let _ = tx.send(Ok(Some(source)));
            });
            Some(crate::settings::model::PickReceiver::new(rx, || {}))
        }

        fn pick_shortcut_folder(&mut self) -> Result<Option<String>, String> {
            Ok(self.folder_pick.clone())
        }

        fn pick_import_file(&mut self) -> Result<Option<std::path::PathBuf>, String> {
            self.recording.pick_import_file()
        }

        fn pick_export_file_async(
            &mut self,
            _suggested: &str,
        ) -> Option<crate::settings::model::PickReceiver<std::path::PathBuf>> {
            let path = self.export_pick_async.clone()?;
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || { let _ = tx.send(Ok(Some(path))); });
            Some(crate::settings::model::PickReceiver::new(rx, || {}))
        }

        fn pick_export_file(&mut self, _suggested: &str) -> Result<Option<std::path::PathBuf>, String> {
            Err("sync export picker must not be called from the GPUI callback".into())
        }

        fn reveal_in_explorer_async(&mut self, _binding_id: &str) -> Option<crate::settings::model::SettingsFeedback> {
            let (tx, rx) = std::sync::mpsc::channel();
            let _ = tx.send(Ok("已在资源管理器中定位".to_string()));
            Some(rx)
        }


        fn preview_snapshot(&mut self, snapshot: &crate::settings::PreviewSnapshot) -> Result<(), String> {
            self.recording.preview_snapshot(snapshot)
        }
    }

    fn require(condition: bool, message: &str) -> Result<(), String> {
        condition.then_some(()).ok_or_else(|| message.to_owned())
    }

    fn contact(point: POINT, flags: POINTER_FLAGS) -> Result<(), String> {
        let mut touch = POINTER_TOUCH_INFO::default();
        touch.pointerInfo.pointerType = PT_TOUCH;
        touch.pointerInfo.pointerId = 0;
        touch.pointerInfo.pointerFlags = flags;
        touch.pointerInfo.ptPixelLocation = point;
        unsafe { InjectTouchInput(&[touch]) }.map_err(|error| format!("InjectTouchInput {flags:?}: {error}"))?;
        Ok(())
    }

    fn view_update<T>(
        handle: WindowHandle<Root>,
        cx: &mut gpui::AsyncApp,
        f: impl FnOnce(&mut SettingsView, &mut Window, &mut Context<SettingsView>) -> T,
    ) -> Result<T, String> {
        handle.update(cx, |root, window, app| {
            let view = root.view().clone().downcast::<SettingsView>().unwrap();
            view.update(app, |view, cx| f(view, window, cx))
        }).map_err(|error| error.to_string())
    }

    async fn exercise(
        handle: WindowHandle<Root>,
        cx: &mut gpui::AsyncApp,
        source: Rc<DirectoryConfigSource>,
    ) -> Result<(), String> {
        Timer::after(Duration::from_millis(350)).await;
        let (hwnd, points, before) = view_update(handle, cx, |view, window, _| {
            let RawWindowHandle::Win32(raw) = window.window_handle().unwrap().as_raw() else {
                unreachable!("Windows settings uses a Win32 handle");
            };
            let hwnd = HWND(raw.hwnd.get() as *mut core::ffi::c_void);
            let scale = window.scale_factor();
            let rows = view.touch_rows.borrow();
            let mut points = Vec::new();
            for row in rows.iter().take(3) {
                let point = row.bounds.center();
                let mut point = POINT {
                    x: (f32::from(point.x) * scale).round() as i32,
                    y: (f32::from(point.y) * scale).round() as i32,
                };
                if unsafe { ClientToScreen(hwnd, &mut point) }.as_bool() {
                    points.push(point);
                }
            }
            (hwnd, points, view.session.display_order())
        })?;
        require(points.len() == 3, "shortcut rows must be laid out before touch")?;
        unsafe {
            SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)
        }.map_err(|error| error.to_string())?;
        Timer::after(Duration::from_millis(45)).await;
        let handles: Vec<_> = points.iter().map(|point| unsafe { GetAncestor(WindowFromPoint(*point), GA_ROOT) }).collect();
        if handles.iter().any(|target| *target != hwnd) {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
            return Err(format!("test window {hwnd:?} at {rect:?} must own touch points {points:?}, found {handles:?}"));
        }
        unsafe { InitializeTouchInjection(1, TOUCH_FEEDBACK_NONE) }.map_err(|error| error.to_string())?;
        let held = POINTER_FLAG_INCONTACT | POINTER_FLAG_INRANGE;
        let delay = Duration::from_millis(70);

        contact(points[0], held | POINTER_FLAG_DOWN)?;
        Timer::after(delay).await;
        contact(points[0], held | POINTER_FLAG_UPDATE)?;
        Timer::after(delay).await;
        contact(points[0], POINTER_FLAG_UP)?;
        Timer::after(delay).await;
        let selected = view_update(handle, cx, |view, _, _| view.session.selected_slot())?;
        require(selected == Some(before[0]), "a brief touch must select its row")?;

        contact(points[2], held | POINTER_FLAG_DOWN)?;
        Timer::after(delay).await;
        contact(points[0], held | POINTER_FLAG_UPDATE)?;
        Timer::after(delay).await;
        contact(points[0], POINTER_FLAG_UP)?;
        Timer::after(delay).await;
        let (scroll, after_swipe) = view_update(handle, cx, |view, _, _| {
            (view.page_scroll.offset().y, view.session.display_order())
        })?;
        require(scroll < px(0.) && after_swipe == before, "a quick swipe must pan the shared page without reordering")?;
        view_update(handle, cx, |view, _, cx| {
            view.page_scroll.set_offset(gpui::point(px(0.), px(0.)));
            cx.notify();
        })?;
        Timer::after(delay).await;

        contact(points[0], held | POINTER_FLAG_DOWN)?;
        for _ in 0..6 {
            Timer::after(delay).await;
            contact(points[0], held | POINTER_FLAG_UPDATE)?;
        }
        let dragging = view_update(handle, cx, |view, _, _| view.gesture.is_dragging())?;
        contact(points[2], held | POINTER_FLAG_UPDATE)?;
        Timer::after(delay).await;
        contact(points[2], POINTER_FLAG_UP)?;
        Timer::after(delay).await;
        require(dragging, "a stationary native contact must start sorting before release")?;
        let sorted = view_update(handle, cx, |view, _, _| view.session.display_order())?;
        require(sorted[..3] == [before[1], before[2], before[0]], "native release must reorder the slot")?;
        let persisted = source.load().settings;
        let persisted = persisted.profile("touch-test").unwrap();
        require(super::super::reset::display_slots(persisted) == sorted, "native release must persist the order")?;

        contact(points[0], held | POINTER_FLAG_DOWN)?;
        for _ in 0..6 {
            Timer::after(delay).await;
            contact(points[0], held | POINTER_FLAG_UPDATE)?;
        }
        contact(points[2], held | POINTER_FLAG_UPDATE)?;
        Timer::after(delay).await;
        contact(points[2], POINTER_FLAG_UP | POINTER_FLAG_CANCELED)?;
        Timer::after(delay).await;
        let after_cancel = view_update(handle, cx, |view, _, _| view.session.display_order())?;
        require(after_cancel == sorted, "cancelled contact must not change slot order")?;
        Ok(())
    }

    #[test]
    #[ignore = "sends Windows touch input only to its own settings window on an interactive desktop"]
    fn windows_touch_tap_swipe_long_press_and_cancel_reach_shortcut_settings() {
        let directory = tempfile::tempdir().unwrap();
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some("touch-test".into())));
        source.save(&crate::config::Settings {
            monitors: vec![MonitorProfile { id: "touch-test".into(), slot_count: 20, ..Default::default() }],
            ..Default::default()
        }).unwrap();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx,
                source.clone(),
                Rc::new(RefCell::new(RecordingHost::new())),
                Rc::new(PlaceholderPreviewRenderer),
                &["touch-test".into()],
                Some("touch-test"),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result = async {
                    view_update(handle, cx, |view, _, cx| {
                        view.session.navigate(Page::Shortcuts);
                        cx.notify();
                    })?;
                    exercise(handle, cx, source).await
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    fn native_test_window(handle: WindowHandle<Root>, cx: &mut gpui::AsyncApp) -> Result<(HWND, f32), String> {
        handle.update(cx, |_, window, _| {
            let raw = window.window_handle().map_err(|error| error.to_string())?;
            let RawWindowHandle::Win32(raw) = raw.as_raw() else {
                return Err("settings window is not Win32".into());
            };
            Ok((HWND(raw.hwnd.get() as *mut core::ffi::c_void), window.scale_factor()))
        }).map_err(|error| error.to_string())?
    }

    fn dispatch_key(
        handle: WindowHandle<Root>,
        cx: &mut gpui::AsyncApp,
        key: &str,
    ) -> Result<(), String> {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::{
                Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_VSC, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SPACE},
                WindowsAndMessaging::{SendMessageW, WM_KEYDOWN, WM_KEYUP},
            },
        };
        let (hwnd, _) = native_test_window(handle, cx)?;
        let keycode = match key {
            "enter" => VK_RETURN,
            "space" => VK_SPACE,
            "down" => VK_DOWN,
            "escape" => VK_ESCAPE,
            _ => return Err(format!("unsupported test key {key:?}")),
        };
        let scan = unsafe { MapVirtualKeyW(u32::from(keycode.0), MAPVK_VK_TO_VSC) };
        let down = ((scan & 0xff) << 16) | 1;
        unsafe {
            SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(usize::from(keycode.0))), Some(LPARAM(down as isize)));
            SendMessageW(hwnd, WM_KEYUP, Some(WPARAM(usize::from(keycode.0))), Some(LPARAM((down | 0xc000_0000) as isize)));
        }
        Ok(())
    }

    async fn click_mouse(
        handle: WindowHandle<Root>,
        cx: &mut gpui::AsyncApp,
        position: gpui::Point<gpui::Pixels>,
    ) -> Result<(), String> {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::WindowsAndMessaging::{SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE},
        };
        let (hwnd, scale) = native_test_window(handle, cx)?;
        let coordinate = |axis: gpui::Pixels| -> Result<u16, String> {
            i16::try_from((f32::from(axis) * scale).round() as i32)
                .map(|px| px as u16).map_err(|error| error.to_string())
        };
        let coords = u32::from(coordinate(position.x)?) | u32::from(coordinate(position.y)?) << 16;
        let param = Some(LPARAM(coords as isize));
        unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), param) };
        Timer::after(Duration::from_millis(32)).await;
        unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), param) };
        Timer::after(Duration::from_millis(32)).await;
        unsafe { SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), param) };
        Timer::after(Duration::from_millis(90)).await;
        Ok(())
    }

    async fn click_settings_button(handle: WindowHandle<Root>, cx: &mut gpui::AsyncApp, id: &str) -> Result<(), String> {
        Timer::after(Duration::from_millis(180)).await;
        if id != "discard" {
            view_update(handle, cx, |view, _, cx| {
                let body = view.page_scroll.bounds();
                if let Some(rect) = view.test_button_bounds.borrow().get(id) {
                    let extra = rect.origin.y + rect.size.height + px(24.) - (body.origin.y + body.size.height);
                    if extra > px(0.) {
                        let offset = view.page_scroll.offset();
                        view.page_scroll.set_offset(gpui::point(offset.x, offset.y - extra));
                        cx.notify();
                    }
                }
            })?;
            Timer::after(Duration::from_millis(80)).await;
        }
        let (center, known) = view_update(handle, cx, |view, _, _| {
            let bounds = view.test_button_bounds.borrow();
            (bounds.get(id).map(|rect| rect.center()), bounds.keys().cloned().collect::<Vec<_>>())
        })?;
        let center = center.ok_or_else(|| format!("settings button {id} was not visible; known: {known:?}"))?;
        click_mouse(handle, cx, center).await
    }

    fn press_settings_key(
        handle: WindowHandle<Root>,
        cx: &mut gpui::AsyncApp,
        key: &str,
    ) -> Result<(), String> {
        let keystroke = gpui::Keystroke::parse(key).map_err(|error| error.to_string())?;
        gpui::AnyWindowHandle::from(handle).update(cx, |_, window, app| {
            window.dispatch_keystroke(keystroke, app);
        }).map_err(|error| error.to_string())
    }

    fn press_shifted_settings_digit(
        handle: WindowHandle<Root>,
        cx: &mut gpui::AsyncApp,
    ) -> Result<(), String> {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::{
                Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState, MapVirtualKeyW,
                    MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_1, VK_2, VK_LSHIFT, VK_SHIFT},
                WindowsAndMessaging::{SendMessageW, WM_KEYDOWN, WM_KEYUP},
            },
        };
        let (hwnd, _) = native_test_window(handle, cx)?;
        let send = |key: VIRTUAL_KEY, message, flags: u32| unsafe {
            let scan = MapVirtualKeyW(u32::from(key.0), MAPVK_VK_TO_VSC);
            let bits = ((scan & 0xff) << 16) | flags | 1;
            SendMessageW(hwnd, message, Some(WPARAM(usize::from(key.0))), Some(LPARAM(bits as isize)));
        };
        // Both the simulated modifier state and the messages stay on this test window's thread.
        let mut previous = [0; 256];
        unsafe { GetKeyboardState(&mut previous) }.map_err(|error| error.to_string())?;
        let mut shifted = previous.map(|key| key & 0x7f);
        shifted[usize::from(VK_SHIFT.0)] = 0x80;
        shifted[usize::from(VK_LSHIFT.0)] = 0x80;
        unsafe { SetKeyboardState(&shifted) }.map_err(|error| error.to_string())?;
        send(VK_SHIFT, WM_KEYDOWN, 0);
        send(VK_1, WM_KEYDOWN, 0);
        send(VK_1, WM_KEYUP, 0xc000_0000);
        send(VK_2, WM_KEYDOWN, 0x4000_0000);
        send(VK_2, WM_KEYUP, 0xc000_0000);
        unsafe { SetKeyboardState(&previous) }.map_err(|error| error.to_string())?;
        send(VK_SHIFT, WM_KEYUP, 0xc000_0000);
        Ok(())
    }

    /// F13c：真实隔离窗口里的键盘焦点链。
    ///
    /// 通过向测试自有窗口发送 Win32 按键与鼠标消息驱动，不直接调用菜单处理函数：
    /// 键盘打开获焦、方向键选择、Enter/空格执行、Esc/外点关闭后焦点回到触发按钮，
    /// 以及鼠标打开与鼠标点击菜单项。
    #[test]
    #[ignore = "drives the F13c reset menu keyboard focus in its own isolated settings window"]
    fn windows_f13c_reset_menu_keyboard_focus_chain() {
        let directory = tempfile::tempdir().unwrap();
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some("menu-test".into())));
        let mut profile = MonitorProfile {
            id: "menu-test".into(),
            enabled: true,
            slot_count: 15,
            ..Default::default()
        };
        // 15 槽、4 绑定：第一项只删空槽、不需要确认；第二项始终需要确认。
        for slot in 0..4u32 {
            profile.shortcuts.push(crate::config::SlotBinding {
                id: format!("menu-{slot}"),
                slot,
                name: format!("应用 {slot}"),
                source: format!("https://example/{slot}/"),
                kind: "url".into(),
                ..Default::default()
            });
        }
        source.save(&crate::config::Settings {
            monitors: vec![profile],
            ..Default::default()
        }).unwrap();

        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx,
                source.clone(),
                Rc::new(RefCell::new(RecordingHost::new())),
                Rc::new(PlaceholderPreviewRenderer),
                &["menu-test".into()],
                Some("menu-test"),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    view_update(handle, cx, |view, _, cx| {
                        view.session.navigate(Page::Shortcuts);
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(350)).await;

                    let trigger_handle = view_update(handle, cx, |view, window, cx| {
                        let handle = view.reset_menu_focus.clone();
                        window.focus(&handle);
                        require(
                            view.session.profile().shortcuts.len() == 4 && view.session.profile().slot_count == 15,
                            "the reset menu must start with the four saved bindings",
                        )?;
                        require(
                            handle.contains_focused(window, cx),
                            "the reset trigger must accept focus before the menu opens",
                        )?;
                        Ok::<_, String>(handle)
                    })??;

                    // 键盘打开：Enter 在触发按钮上触发菜单，菜单真实获得焦点。
                    dispatch_key(handle, cx, "enter")?;
                    Timer::after(Duration::from_millis(80)).await;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(view.reset_menu_open, "Enter must open the reset menu")?;
                        let menu = view.reset_menu.clone().ok_or("menu entity missing")?;
                        let menu_focus = menu.read(cx).focus_handle(cx);
                        require(
                            menu_focus.contains_focused(window, cx),
                            "the opened menu must actually hold keyboard focus",
                        )?;
                        Ok(())
                    })??;

                    // The menu starts without a selection. Two Down presses select the second item.
                    dispatch_key(handle, cx, "down")?;
                    dispatch_key(handle, cx, "down")?;
                    Timer::after(Duration::from_millis(50)).await;
                    dispatch_key(handle, cx, "enter")?;
                    Timer::after(Duration::from_millis(120)).await;
                    view_update(handle, cx, |view, _, _| -> Result<(), String> {
                        require(!view.reset_menu_open, "Enter on the second item must close the menu")?;
                        require(
                            view.session.profile().shortcuts.len() == 4,
                            "the reset-area action must wait for its confirmation",
                        )?;
                        Ok(())
                    })??;

                    let any: gpui::AnyWindowHandle = handle.into();
                    let dialog_state = |cx: &mut gpui::AsyncApp| any.update(cx, |_, window, cx| {
                        (window.has_active_dialog(cx), window.focused(cx))
                    }).map_err(|error| error.to_string());
                    require(dialog_state(cx)?.0, "the second action opens a confirmation")?;
                    // 取消确认框：不执行重置，焦点回到触发按钮。
                    dispatch_key(handle, cx, "escape")?;
                    Timer::after(Duration::from_millis(120)).await;
                    let after_cancel = view_update(handle, cx, |view, window, cx| {
                        Ok::<_, String>((
                            view.session.profile().slot_count,
                            trigger_handle.contains_focused(window, cx),
                        ))
                    })??;
                    require(
                        after_cancel.0 == 15,
                        "Esc on the confirmation must not reset the slot count",
                    )?;
                    require(
                        after_cancel.1,
                        &format!("Esc must focus the trigger {:?}; dialog/focus after Esc: {:?}", trigger_handle, dialog_state(cx)?),
                    )?;

                    // 空格等价 Enter：打开菜单后用空格选中第一项（无需确认）并执行。
                    dispatch_key(handle, cx, "enter")?;
                    Timer::after(Duration::from_millis(80)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(view.reset_menu_open, "Enter must reopen the reset menu")?;
                        Ok::<_, String>(())
                    })??;
                    dispatch_key(handle, cx, "down")?;
                    Timer::after(Duration::from_millis(50)).await;
                    dispatch_key(handle, cx, "space")?;
                    Timer::after(Duration::from_millis(150)).await;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(!view.reset_menu_open, "Space on the first item must close the menu")?;
                        require(
                            view.session.profile().slot_count == 12,
                            "Space on the first item must apply the count reset",
                        )?;
                        require(
                            trigger_handle.contains_focused(window, cx),
                            "closing the menu must return focus to the reset trigger",
                        )?;
                        Ok(())
                    })??;

                    // Esc 关闭菜单：焦点回到触发按钮。
                    dispatch_key(handle, cx, "enter")?;
                    Timer::after(Duration::from_millis(80)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(view.reset_menu_open, "Enter must open the menu for the Esc check")?;
                        Ok::<_, String>(())
                    })??;
                    dispatch_key(handle, cx, "escape")?;
                    Timer::after(Duration::from_millis(120)).await;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(!view.reset_menu_open, "Esc must close the reset menu")?;
                        require(
                            trigger_handle.contains_focused(window, cx),
                            "Esc must return focus to the reset trigger",
                        )?;
                        Ok(())
                    })??;

                    // 外点关闭菜单：焦点回到触发按钮。
                    dispatch_key(handle, cx, "enter")?;
                    Timer::after(Duration::from_millis(80)).await;
                    let outside_point = view_update(handle, cx, |view, _, _| {
                        let bounds = view
                            .reset_trigger_bounds
                            .borrow()
                            .clone()
                            .ok_or("trigger bounds must be recorded")?;
                        Ok::<_, String>(gpui::point(
                            gpui::px(
                                f32::from(bounds.origin.x)
                                    + f32::from(bounds.size.width)
                                    + 40.,
                            ),
                            gpui::px(
                                f32::from(bounds.origin.y)
                                    + f32::from(bounds.size.height) / 2.,
                            ),
                        ))
                    })??;
                    click_mouse(handle, cx, outside_point).await?;
                    Timer::after(Duration::from_millis(150)).await;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(!view.reset_menu_open, "outside click must close the reset menu")?;
                        require(
                            trigger_handle.contains_focused(window, cx),
                            "outside click must return focus to the reset trigger",
                        )?;
                        Ok(())
                    })??;

                    // 鼠标打开：点击触发按钮，菜单真实获得焦点。
                    let trigger_point = view_update(handle, cx, |view, _, _| {
                        Ok::<_, String>(
                            view.reset_trigger_bounds
                                .borrow()
                                .clone()
                                .expect("trigger bounds must be recorded")
                                .center(),
                        )
                    })??;
                    click_mouse(handle, cx, trigger_point).await?;
                    Timer::after(Duration::from_millis(150)).await;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(view.reset_menu_open, "mouse click must open the reset menu")?;
                        let menu = view.reset_menu.clone().ok_or("menu entity missing")?;
                        let menu_focus = menu.read(cx).focus_handle(cx);
                        require(
                            menu_focus.contains_focused(window, cx),
                            "the mouse-opened menu must hold focus",
                        )?;
                        Ok(())
                    })??;

                    // 鼠标点击第一项：关闭菜单、执行、还焦点。
                    let item_point = view_update(handle, cx, |view, _, _| {
                        let bounds = view
                            .reset_menu_bounds
                            .borrow()
                            .clone()
                            .ok_or("menu bounds must be recorded")?;
                        Ok::<_, String>(gpui::point(
                            gpui::px(f32::from(bounds.origin.x) + 12.),
                            gpui::px(f32::from(bounds.origin.y) + 17.),
                        ))
                    })??;
                    click_mouse(handle, cx, item_point).await?;
                    Timer::after(Duration::from_millis(150)).await;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(!view.reset_menu_open, "mouse click on the first item must close the menu")?;
                        require(
                            view.session.profile().slot_count == 12,
                            "mouse click on the first item must apply the count reset",
                        )?;
                        require(
                            trigger_handle.contains_focused(window, cx),
                            "mouse click must return focus to the reset trigger",
                        )?;
                        Ok(())
                    })??;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    /// F07：真实隔离窗口里用键盘启停概览每屏，编辑对象保持不变。
    #[test]
    #[ignore = "drives F07 per-screen keyboard enable in its own isolated settings window"]
    fn windows_f07_overview_toggle_keyboard_enables_only_that_screen() {
        let directory = tempfile::tempdir().unwrap();
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some("f07-test".into())));
        let mut first = MonitorProfile {
            id: "F07-A".into(),
            enabled: true,
            slot_count: 12,
            ..Default::default()
        };
        first.shortcuts.push(crate::config::SlotBinding {
            id: "f07-a".into(),
            slot: 0,
            name: "A".into(),
            source: "https://example/a/".into(),
            kind: "url".into(),
            ..Default::default()
        });
        let second = MonitorProfile {
            id: "F07-B".into(),
            enabled: false,
            slot_count: 12,
            ..Default::default()
        };
        source.save(&crate::config::Settings {
            monitors: vec![first, second],
            ..Default::default()
        }).unwrap();

        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx,
                source.clone(),
                Rc::new(RefCell::new(RecordingHost::new())),
                Rc::new(PlaceholderPreviewRenderer),
                &["F07-A".into(), "F07-B".into()],
                Some("F07-A"),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    view_update(handle, cx, |view, _, cx| {
                        view.session.navigate(Page::Overview);
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(350)).await;
                    let target = view_update(handle, cx, |view, _, _| {
                        view.overview_toggle_bounds.borrow().get("F07-A").map(|bounds| bounds.center())
                            .ok_or("missing bounds for the overview button")
                    })??;
                    click_mouse(handle, cx, target).await?;
                    let after_click = source.load().settings;
                    require(!after_click.profile("F07-A").unwrap().enabled, "click disables F07-A")?;
                    dispatch_key(handle, cx, "space")?;
                    Timer::after(Duration::from_millis(120)).await;
                    require(source.load().settings.profile("F07-A").unwrap().enabled, "Space re-enables the focused screen")?;
                    dispatch_key(handle, cx, "enter")?;
                    Timer::after(Duration::from_millis(120)).await;
                    let persisted = source.load().settings;
                    require(!persisted.profile("F07-A").unwrap().enabled, "Enter disables the focused screen")?;
                    require(persisted.profile("F07-B") == after_click.profile("F07-B"), "the other screen must be unchanged")?;
                    require(view_update(handle, cx, |view, _, _| view.session.monitor_id().to_owned())? == "F07-A",
                        "the overview action must not change the edited screen")?;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }
    #[test]
    #[ignore = "opens an isolated Windows settings window and exercises numeric control subscriptions"]
    fn windows_every_numeric_control_writes_through_its_real_subscription() {
        let dir = tempfile::tempdir().unwrap();
        let monitor = "settings-numeric-test";
        let source = Rc::new(DirectoryConfigSource::new(dir.path(), Some(monitor.into())));
        source.save(&crate::config::Settings {
            monitors: vec![MonitorProfile { id: monitor.into(), enabled: true, ..Default::default() }],
            ..Default::default()
        }).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), Rc::new(RefCell::new(RecordingHost::new())),
                Rc::new(PlaceholderPreviewRenderer), &[monitor.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result = async {
                    Timer::after(Duration::from_millis(350)).await;
                    let track = view_update(handle, cx, |view, _, _| {
                        view.test_button_bounds.borrow().get("slider-overallScale").copied()
                    })?.ok_or("the Overview slider was not rendered")?;
                    click_mouse(handle, cx, gpui::point(
                        track.right() - px(40.), track.center().y,
                    )).await?;
                    Timer::after(Duration::from_millis(400)).await;
                    let clicked = source.load().settings;
                    let profile = clicked.profile(monitor).ok_or("missing fixture monitor")?;
                    require(params::profile_number(profile, "overallScale") > 1.4,
                        "the actual slider must accept clicks through the paint-only layer")?;
                    for upper in [true, false] {
                        let values = params::PARAMS.iter().filter_map(|spec| match spec.kind {
                            ParamKind::Number { min, max, .. } => Some((spec.key, if upper { max } else { min })),
                            _ => None,
                        }).chain([("soundVolume", if upper { 83.0 } else { 17.0 })]).collect::<Vec<_>>();
                        view_update(handle, cx, |view, window, cx| {
                            view.ensure_sliders(window, cx);
                            for &(key, value) in &values {
                                view.sliders[&format!("{monitor}::{key}")].update(cx, |slider, cx| {
                                    let value = SliderValue::Single(value as f32);
                                    slider.set_value(value, window, cx);
                                    cx.emit(SliderEvent::Change(value));
                                });
                            }
                        })?;
                        Timer::after(Duration::from_millis(400)).await;
                        let saved = source.load().settings;
                        let profile = saved.profile(monitor).ok_or("missing fixture monitor")?;
                        for (key, expected) in values {
                            let actual = if key == "soundVolume" {
                                profile.sound.as_ref().map(|sound| sound.volume).unwrap_or(50.0)
                            } else {
                                params::profile_number(profile, key)
                            };
                            require((actual - expected).abs() < 1e-5,
                                &format!("{key}: expected {expected}, got {actual}"))?;
                        }
                    }
                    Ok::<(), String>(())
                }.await;
                let _ = tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "opens an isolated GPUI settings window with an in-memory host and temporary configuration"]
    fn windows_settings_icon_pick_waits_for_save() {
        let directory = tempfile::tempdir().unwrap();
        let monitor = "settings-icon-fixture";
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some(monitor.into())));
        let mut profile = MonitorProfile { id: monitor.into(), slot_count: 3, ..Default::default() };
        profile.shortcuts.push(crate::config::SlotBinding {
            id: "fixture-item".into(), name: "测试程序".into(),
            source: "fixture.exe".into(), ..Default::default()
        });
        profile.shortcuts.push(crate::config::SlotBinding {
            id: "fixture-last".into(), slot: 2, name: "末尾程序".into(),
            source: "last.exe".into(), ..Default::default()
        });
        profile.slot_appearance.insert("i1".into(), crate::config::SlotAppearance {
            kind: "text".into(), text: "原图标".into(), foreground: "#FFFFFFFF".into(),
            background: "#333333FF".into(), unknown: Default::default(),
        });
        source.save(&crate::config::Settings { monitors: vec![profile], ..Default::default() }).unwrap();
        let chosen = directory.path().join("chosen.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([240, 40, 80, 255])).save(&chosen).unwrap();
        let (result_tx, result_rx) = std::sync::mpsc::channel();

        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let host = Rc::new(RefCell::new(RecordingHost::default()));
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), host, Rc::new(crate::styles::preview::DockPreviewRenderer::default()),
                &[monitor.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result = async {
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                    view.session.navigate(Page::Shortcuts);
                    view.session.select_slot(Some(0));
                    view.slot_detail = 2;
                    view.choose_slot_image(0, Ok(Some(chosen.clone())), window, cx);
                    require(view.ui_error.is_none(), "valid PNG must be available as an icon draft")?;
                    let saved = source.load();
                    let profile = saved.settings.profile(monitor).unwrap();
                    require(profile.shortcuts[0].user_icon_override.is_none() && profile.slot_appearance.contains_key("i1"),
                        "picking a custom icon must leave saved configuration untouched")?;
                    require(view.icon_editors[&0].chosen_image.as_ref().is_some_and(|image| image.dominant == [240, 40, 80]),
                        "the selected PNG must be decoded into the preview texture")?;
                    view.choose_slot_image(0, Ok(None), window, cx);
                    require(view.slot_icon_draft(0)?.image_path() == chosen.to_str(),
                        "cancelling the picker must retain the existing icon draft")
                    })??;
                    click_settings_button(handle, cx, "cancel-icon").await?;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(view.slot_icon_draft(0)?.mode == SlotIconMode::Text,
                            "discarding the icon editor must restore its saved text mode")?;
                        require(view.icon_editors[&0].chosen_image.is_none(),
                            "discarded pixels must not remain in the icon editor")?;
                        view.choose_slot_image(0, Ok(Some(chosen.clone())), window, cx);
                        view.session.set_param("overallScale", ParamValue::Number(1.8))?;
                        Ok(())
                    })??;
                    click_settings_button(handle, cx, "save-icon").await?;
                    let saved = source.load();
                    let profile = saved.settings.profile(monitor).unwrap();
                    require(profile.shortcuts[0].user_icon_override.as_deref() == chosen.to_str()
                        && !profile.slot_appearance.contains_key("i1"), "saving applies the image and removes the text appearance")?;
                    require(!profile.params.contains_key("overallScale"), "saving one icon must not commit an unrelated draft")?;
                    view_update(handle, cx, |view, _, cx| -> Result<(), String> {
                        view.icon_editor(0)?.draft.mode = SlotIconMode::Text;
                        view.session.set_draft("slot-0-text", "图标");
                        view.session.set_draft("slot-0-fg", "rgba(25%, 0%, 50%, 50%)");
                        view.session.set_draft("slot-0-bg", "hsl(120, 100%, 50%)");
                        let draft = view.slot_icon_draft(0)?;
                        let (projected, error) = view.slot_icon_projection(0, &draft);
                        require(error.is_none() && projected.slot_appearance["i1"].background == "#00FF00FF",
                            "functional colors must appear in the draft preview")?;
                        view.session.set_draft("slot-0-bg", "invalid color");
                        let draft = view.slot_icon_draft(0)?;
                        let (projected, error) = view.slot_icon_projection(0, &draft);
                        require(error.is_some() && projected.slot_appearance["i1"].background == "#00FF00FF",
                            "invalid input must retain the last valid preview")?;
                        view.session.set_draft("slot-0-bg", "#0F0");
                        cx.notify();
                        Ok(())
                    })??;
                    click_settings_button(handle, cx, "save-icon").await?;
                    let saved = source.load();
                    let profile = saved.settings.profile(monitor).unwrap();
                    let ui_error = view_update(handle, cx, |view, _, _| view.ui_error.clone())?;
                    require(profile.slot_appearance.get("i1").is_some_and(|item| item.foreground == "#40008080")
                        && profile.shortcuts[0].user_icon_override.as_deref() == chosen.to_str(),
                        &format!("saving text must preserve the underlying custom image; error: {ui_error:?}"))?;

                    let (launch_tx, launch_rx) = std::sync::mpsc::channel();
                    let (sound_tx, sound_rx) = std::sync::mpsc::channel();
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        view.session.set_draft("slot-1-name", "stale name");
                        let _ = view.text_field("slot-1-name", "快捷方式名称", window, cx);
                        let _ = view.slot_icon_draft(2)?;
                        view.do_delete_slot(1, window, cx);
                        require(view.ui_error.is_none(), "deleting an empty slot must save immediately")?;
                        require(!view.inputs.contains_key(&format!("{monitor}::slot-1-name"))
                            && !view.icon_editors.contains_key(&2), "renumbered slots must release stale editors")?;
                        let saved = source.load();
                        let profile = saved.settings.profile(monitor).unwrap();
                        require(profile.slot_count == 2 && profile.shortcuts[1].slot == 1
                            && profile.shortcuts[1].name == "末尾程序", "delete must renumber the actual saved binding")?;
                        view.report_host_action(FeedbackTarget::Launch("fixture-item".into()), "等待启动", Ok(Some(launch_rx)), cx);
                        view.report_host_action(FeedbackTarget::Sound, "等待音效", Ok(Some(sound_rx)), cx);
                        require(view.feedback.as_ref().is_some_and(|(_, _, status)| status.as_deref() == Ok("等待音效")),
                            "pending feedback must be visible while waiting for the host")
                    })??;
                    sound_tx.send(Ok("音效已播放".into())).unwrap();
                    let _ = launch_tx.send(Err("晚到的启动失败".into()));
                    Timer::after(Duration::from_millis(180)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(view.feedback.as_ref().is_some_and(|(_, _, status)| status.as_deref() == Ok("音效已播放")),
                            "late launch feedback must not overwrite the more recent sound result")
                    })?
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "opens an isolated real GPUI settings window on Windows"]
    fn windows_settings_reconcile_import_discard_and_hotkey_draft() {
        struct ImportFixture(DirectoryConfigSource);

        impl ConfigSource for ImportFixture {
            fn load(&self) -> crate::config::LoadOutcome {
                self.0.load()
            }

            fn save(&self, settings: &crate::config::Settings) -> Result<(), String> {
                self.0.save(settings)
            }

            fn location(&self) -> String {
                self.0.location()
            }

            fn import_transaction(
                &self,
                text: &str,
                monitor: Option<&str>,
            ) -> Option<Result<crate::config::Settings, String>> {
                Some((|| {
                    let payload = crate::config::validate_import_text(text)
                        .map_err(|error| error.to_string())?;
                    let (settings, _) = payload.apply_to(&self.load().settings, monitor);
                    self.save(&settings)?;
                    Ok(settings)
                })())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let monitor = "settings-sync-fixture";
        let source = Rc::new(ImportFixture(DirectoryConfigSource::new(
            directory.path(),
            Some(monitor.into()),
        )));
        let mut original = crate::config::Settings {
            monitors: vec![MonitorProfile { id: monitor.into(), ..Default::default() }],
            ..Default::default()
        };
        original.monitors[0].params.insert("overallScale".into(), 1.1.into());
        source.save(&original).unwrap();

        let incoming_path = directory.path().join("import.json");
        let mut incoming = original.clone();
        incoming.monitors[0].params.insert("overallScale".into(), 1.8.into());
        incoming.monitors[0].sound = Some(crate::config::SoundSettings {
            volume: 83.0, ..Default::default()
        });
        incoming.quick_summon = Some(crate::config::QuickSummonSettings {
            enabled: true, shortcut: Some("Ctrl+Alt+B".into()), ..Default::default()
        });
        std::fs::write(&incoming_path, crate::config::to_pretty(&incoming)).unwrap();
        let host = Rc::new(RefCell::new(RecordingHost { import_pick: Some(incoming_path), ..Default::default() }));
        let (result_tx, result_rx) = std::sync::mpsc::channel();

        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), host.clone(), Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result = async {
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                    let scale_key = format!("{monitor}::overallScale");
                    let volume_key = format!("{monitor}::soundVolume");
                    view.session.set_hotkey_draft("Ctrl+Alt+A");
                    view.session.apply_summon(true, &mut *host.borrow_mut())?;
                    view.do_save(window, cx);

                    view.import_configuration(window, cx);
                    require(view.sliders.get(&scale_key).is_some_and(|slider| {
                        slider.read(cx).value() == SliderValue::Single(1.8)
                    }), "import must refresh overview slider immediately")?;
                    require(view.sliders.get(&volume_key).is_some_and(|slider| {
                        slider.read(cx).value() == SliderValue::Single(83.0)
                    }), "import must refresh sound slider immediately")?;
                    require(view.session.hotkey_draft() == "Ctrl+Alt+B",
                        "import must refresh an untouched hotkey editor")?;
                    require(view.session.hotkey_state() == &HotkeyState::Registered { hotkey: "Ctrl+Alt+A".into() },
                        "import must keep the actual registration until runtime reconciliation")?;
                    require(view.hotkey_status_text() == "已登记：Ctrl+Alt+A。配置中的 Ctrl+Alt+B 尚未生效",
                        "pending registration text must distinguish actual and saved shortcuts")?;

                    view.session.set_hotkey_draft("Ctrl+Alt+C");
                    view.refresh_configuration(&BTreeMap::new(), window, cx);
                    require(view.session.hotkey_state() == &HotkeyState::Unregistered,
                        "configuration refresh must read the actual registration")?;
                    require(view.hotkey_status_text() == "配置为 Ctrl+Alt+B，Windows 尚未登记",
                        "advanced status must describe the actual unregistered shortcut")?;
                    require(view.session.hotkey_draft() == "Ctrl+Alt+C",
                        "runtime refresh must preserve user-drafted hotkey")?;
                    require(view.hotkey_field_text() == "Ctrl+Alt+C",
                        "runtime refresh must preserve visible hotkey editor text")?;

                    view.session.set_param("overallScale", ParamValue::Number(2.1))?;
                    view.sliders.get(&scale_key).unwrap().update(cx, |slider, cx| {
                        slider.set_value(SliderValue::Single(2.1), window, cx);
                    });
                    cx.notify();
                    Ok(())
                    })??;
                    click_settings_button(handle, cx, "discard").await?;
                    view_update(handle, cx, |view, _, cx| -> Result<(), String> {
                        let scale_key = format!("{monitor}::overallScale");
                        require(view.sliders[&scale_key].read(cx).value() == SliderValue::Single(1.8),
                            "discard must restore slider thumb to last saved value")?;
                        require(view.session.hotkey_draft() == "Ctrl+Alt+B",
                            "discard must restore the latest saved hotkey text")?;
                        require(!view.session.dirty(), "discard must leave the loaded profile clean")
                    })?
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    struct ShortcutFixture {
        _temp: tempfile::TempDir,
        file: std::path::PathBuf,
        folder: std::path::PathBuf,
        url: std::path::PathBuf,
    }

    #[cfg(windows)]
    fn shortcut_fixture() -> Result<ShortcutFixture, String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let dir = temp.path().to_path_buf();
        let windows = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
        let file = dir.join("target.exe");
        std::fs::copy(windows.join("System32/where.exe"), &file)
            .map_err(|error| format!("copy target.exe: {error}"))?;
        let folder = dir.join("folder");
        std::fs::create_dir(&folder).map_err(|error| error.to_string())?;
        let url = dir.join("page.url");
        std::fs::write(&url, "[InternetShortcut]\nURL=https://example.invalid/astradock-e2e\n")
            .map_err(|error| error.to_string())?;
        Ok(ShortcutFixture { _temp: temp, file, folder, url })
    }

    #[cfg(windows)]
    fn shortcut_row_center(view: &SettingsView, slot: u32) -> Option<gpui::Point<gpui::Pixels>> {
        view.touch_rows
            .borrow()
            .iter()
            .find(|row| row.slot == slot)
            .map(|row| row.bounds.center())
    }

    #[test]
    #[ignore = "drives the real isolated Windows settings shortcut page"]
    #[cfg(windows)]
    fn windows_shortcuts_crud_picks_and_reload_persist() {
        let fixture = shortcut_fixture().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let monitor = "shortcut-e2e";
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some(monitor.into())));
        source.save(&crate::config::Settings {
            monitors: vec![MonitorProfile {
                id: monitor.into(),
                enabled: true,
                slot_count: 2,
                ..Default::default()
            }],
            ..Default::default()
        }).unwrap();
        let host = Rc::new(RefCell::new(ShortcutHost::new(source.clone(), monitor)));
        host.borrow_mut().file_pick = Some(fixture.file.to_string_lossy().into_owned());
        host.borrow_mut().folder_pick = Some(fixture.folder.to_string_lossy().into_owned());
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx,
                source.clone(),
                host.clone(),
                Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()],
                Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    view_update(handle, cx, |view, _, cx| {
                        view.session.navigate(Page::Shortcuts);
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(350)).await;
                    click_settings_button(handle, cx, "add-slot").await?;
                    Timer::after(Duration::from_millis(120)).await;
                    click_settings_button(handle, cx, "add-slot").await?;
                    Timer::after(Duration::from_millis(180)).await;
                    let loaded = source.load().settings;
                    let profile = loaded.profile(monitor).cloned().ok_or_else(|| {
                        format!("saved config lost monitor {monitor}: {:?} at {}",
                            loaded.monitors.iter().map(|item| (&item.id, item.slot_count)).collect::<Vec<_>>(),
                            source.location())
                    })?;
                    require(profile.slot_count == 4, "two Add clicks must persist four slots")?;

                    let row0 = view_update(handle, cx, |view, _, _| shortcut_row_center(view, 0))?
                        .ok_or("slot 0 row is missing")?;
                    click_mouse(handle, cx, row0).await?;
                    click_settings_button(handle, cx, "bind-file").await?;
                    Timer::after(Duration::from_millis(220)).await;
                    let profile = source.load().settings.profile(monitor).unwrap().clone();
                    require(
                        profile.shortcuts.iter().any(|binding| binding.slot == 0
                            && binding.source == fixture.file.to_string_lossy()
                            && binding.kind == "exe"),
                        "real file pick must bind and persist slot 0",
                    )?;

                    view_update(handle, cx, |view, _, _| {
                        view.session.set_draft("slot-0-name", "重命名程序");
                    })?;
                    click_settings_button(handle, cx, "rename-shortcut").await?;
                    Timer::after(Duration::from_millis(160)).await;
                    let profile = source.load().settings.profile(monitor).unwrap().clone();
                    require(
                        profile.shortcuts.iter().any(|binding| binding.slot == 0 && binding.name == "重命名程序"),
                        "Save Name button must persist the edited name",
                    )?;

                    view_update(handle, cx, |view, _, cx| {
                        view.slot_detail = 3;
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(180)).await;
                    click_settings_button(handle, cx, "unbind").await?;
                    Timer::after(Duration::from_millis(160)).await;
                    let profile = source.load().settings.profile(monitor).unwrap().clone();
                    require(
                        profile.shortcuts.iter().find(|binding| binding.slot == 0).is_some_and(|binding| binding.source.is_empty()),
                        "Remove Binding must clear source but keep the slot",
                    )?;

                    view_update(handle, cx, |view, _, cx| {
                        view.slot_detail = 0;
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(180)).await;
                    click_settings_button(handle, cx, "delete").await?;
                    Timer::after(Duration::from_millis(180)).await;
                    require(
                        source.load().settings.profile(monitor).unwrap().slot_count == 3,
                        "deleting an empty slot must remove it immediately",
                    )?;

                    click_settings_button(handle, cx, "add-slot").await?;
                    Timer::after(Duration::from_millis(120)).await;
                    let row0 = view_update(handle, cx, |view, _, _| shortcut_row_center(view, 0))?
                        .ok_or("slot 0 row is missing after add")?;
                    click_mouse(handle, cx, row0).await?;
                    click_settings_button(handle, cx, "bind-file").await?;
                    Timer::after(Duration::from_millis(220)).await;
                    click_settings_button(handle, cx, "delete").await?;
                    Timer::after(Duration::from_millis(120)).await;
                    dispatch_key(handle, cx, "escape")?;
                    Timer::after(Duration::from_millis(160)).await;
                    let profile = source.load().settings.profile(monitor).unwrap().clone();
                    require(
                        profile.slot_count == 4 && profile.shortcuts.iter().any(|binding| binding.slot == 0 && !binding.source.is_empty()),
                        "Esc on the bound-slot delete confirmation must keep the slot and binding",
                    )?;
                    click_settings_button(handle, cx, "delete").await?;
                    Timer::after(Duration::from_millis(120)).await;
                    dispatch_key(handle, cx, "enter")?;
                    Timer::after(Duration::from_millis(220)).await;
                    require(
                        source.load().settings.profile(monitor).unwrap().slot_count == 3,
                        "Enter on the bound-slot delete confirmation must remove the slot",
                    )?;

                    click_settings_button(handle, cx, "add-slot").await?;
                    Timer::after(Duration::from_millis(160)).await;
                    let folder_slot = source.load().settings.profile(monitor).unwrap().slot_count - 1;
                    let folder_row = view_update(handle, cx, |view, _, _| shortcut_row_center(view, folder_slot))?
                        .ok_or("new folder slot row is missing")?;
                    click_mouse(handle, cx, folder_row).await?;
                    click_settings_button(handle, cx, "bind-folder").await?;
                    Timer::after(Duration::from_millis(220)).await;
                    let profile = source.load().settings.profile(monitor).unwrap().clone();
                    require(
                        profile.shortcuts.iter().any(|binding| binding.slot == folder_slot
                            && binding.kind == "folder"
                            && binding.source == fixture.folder.to_string_lossy()),
                        "real folder pick must bind and persist its kind",
                    )?;

                    click_settings_button(handle, cx, "add-slot").await?;
                    Timer::after(Duration::from_millis(160)).await;
                    let url_slot = source.load().settings.profile(monitor).unwrap().slot_count - 1;
                    host.borrow_mut().file_pick = Some(fixture.url.to_string_lossy().into_owned());
                    let url_row = view_update(handle, cx, |view, _, _| shortcut_row_center(view, url_slot))?
                        .ok_or("new URL slot row is missing")?;
                    click_mouse(handle, cx, url_row).await?;
                    click_settings_button(handle, cx, "bind-file").await?;
                    Timer::after(Duration::from_millis(220)).await;
                    let profile = source.load().settings.profile(monitor).unwrap().clone();
                    require(
                        profile.shortcuts.iter().any(|binding| binding.slot == url_slot
                            && binding.kind == "url"
                            && binding.source == fixture.url.to_string_lossy()),
                        "real .url pick must bind and persist URL kind",
                    )?;

                    let reloaded = crate::settings::SettingsSession::open(
                        source.as_ref(),
                        &[monitor.to_string()],
                        Some(monitor),
                        None,
                    );
                    let profile = reloaded.profile();
                    require(profile.slot_count == 5, "a fresh session must reload the saved slot count")?;
                    require(profile.shortcuts.iter().any(|binding| binding.slot == folder_slot && binding.kind == "folder"),
                        "a fresh session must reload the folder binding")?;
                    require(profile.shortcuts.iter().any(|binding| binding.slot == url_slot && binding.kind == "url"),
                        "a fresh session must reload the URL binding")?;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "drives the real isolated Windows advanced-page export button"]
    #[cfg(windows)]
    fn windows_shortcuts_export_button_uses_async_pick_and_writes_backup() {
        let directory = tempfile::tempdir().unwrap();
        let export_dir = tempfile::tempdir().unwrap();
        let monitor = "shortcut-export";
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some(monitor.into())));
        source.save(&crate::config::Settings {
            monitors: vec![MonitorProfile { id: monitor.into(), enabled: true, slot_count: 2, ..Default::default() }],
            ..Default::default()
        }).unwrap();
        let export_path = export_dir.path().join("settings-backup.json");
        let host = Rc::new(RefCell::new(ShortcutHost::new(source.clone(), monitor)));
        host.borrow_mut().export_pick_async = Some(export_path.clone());
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), host.clone(), Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    view_update(handle, cx, |view, _, cx| {
                        view.session.navigate(Page::Advanced);
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(350)).await;
                    click_settings_button(handle, cx, "export-config").await?;
                    Timer::after(Duration::from_millis(400)).await;
                    require(export_path.is_file(), "async export must write the chosen path")?;
                    let text = std::fs::read_to_string(&export_path).map_err(|error| error.to_string())?;
                    require(text.contains("schemaVersion"), "export must contain the saved schema")?;
                    let notice = view_update(handle, cx, |view, _, _| view.ui_notice.clone())?;
                    require(notice.as_deref().is_some_and(|text| text.contains("已导出")), "export notice must be visible")?;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "opens an isolated real settings window to measure the v1.26 sidebar and floating actions"]
    #[cfg(windows)]
    fn windows_settings_sidebar_status_and_floating_actions_stay_usable() {
        let base = tempfile::tempdir().unwrap();
        let long_dir = base.path().join("very-long-configuration-directory-name-for-astradock-footer-check-0123456789");
        std::fs::create_dir(&long_dir).unwrap();
        let monitor = "footer-layout";
        let second = "footer-layout-b";
        let source = Rc::new(DirectoryConfigSource::new(&long_dir, Some(monitor.into())));
        source.save(&crate::config::Settings {
            monitors: vec![
                MonitorProfile { id: monitor.into(), enabled: true, slot_count: 2, ..Default::default() },
                MonitorProfile { id: second.into(), enabled: true, slot_count: 2, ..Default::default() },
            ],
            ..Default::default()
        }).unwrap();
        let host = Rc::new(RefCell::new(ShortcutHost::new(source.clone(), monitor)));
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), host.clone(), Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into(), second.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    Timer::after(Duration::from_millis(350)).await;
                    view_update(handle, cx, |view, _, cx| -> Result<(), String> {
                        view.session.set_param("overallScale", ParamValue::Number(1.5))?;
                        view.navigate_page(Page::Shortcuts);
                        view.session.select_slot(Some(0));
                        cx.notify();
                        Ok(())
                    })??;
                    Timer::after(Duration::from_millis(250)).await;
                    let (brand, monitor_select, status, path, discard, save, reset, viewport, monitor_index) =
                        view_update(handle, cx, |view, window, cx| {
                            let bounds = view.test_button_bounds.borrow();
                            (bounds.get("sidebar-brand").copied(),
                             bounds.get("sidebar-monitor").copied(),
                             bounds.get("sidebar-status").copied(),
                             bounds.get("sidebar-path").copied(),
                             bounds.get("discard").copied(),
                             bounds.get("save").copied(),
                             bounds.get("reset").copied(),
                             (f32::from(window.viewport_size().width), f32::from(window.viewport_size().height)),
                             view.monitor_select.read(cx).selected_index(cx).map(|index| index.row))
                        })?;
                    let brand = brand.ok_or("brand bounds missing")?;
                    let monitor_select = monitor_select.ok_or("monitor select bounds missing")?;
                    let status = status.ok_or("sidebar status bounds missing")?;
                    let path = path.ok_or("sidebar path bounds missing")?;
                    let discard = discard.ok_or("sidebar discard bounds missing")?;
                    let save = save.ok_or("save button bounds missing")?;
                    let reset = reset.ok_or("reset button bounds missing")?;
                    require(f32::from(brand.origin.x) < 200.0 && f32::from(brand.size.width) <= 200.0,
                        "brand must live in the 200px sidebar")?;
                    require(f32::from(monitor_select.origin.x) < 200.0 && f32::from(monitor_select.size.width) <= 200.0,
                        "edit-screen selector must live in the sidebar")?;
                    require(f32::from(monitor_select.size.height) <= 64.0,
                        "monitor block must be Select-only, without a duplicated detail line")?;
                    require(f32::from(status.origin.x) < 200.0 && f32::from(path.origin.x) < 200.0,
                        "save status and config location must live in the sidebar")?;
                    require(f32::from(path.size.height) >= 20.0,
                        "a long config path must wrap instead of being clipped to one line")?;
                    require(f32::from(discard.origin.x) < 200.0,
                        "discard must stay on the left when dirty")?;
                    require(f32::from(discard.origin.y) > viewport.1 * 0.5,
                        "discard must sit in the sidebar bottom")?;
                    require(f32::from(save.size.width) >= 40.0 && f32::from(reset.size.width) >= 40.0,
                        "both bottom-right actions must stay clickable")?;
                    require(f32::from(save.origin.x) > viewport.0 - 240.0 && f32::from(save.origin.y) > viewport.1 - 90.0,
                        "save must float at the bottom right")?;
                    require(f32::from(reset.origin.x) > viewport.0 - 320.0 && f32::from(reset.origin.y) > viewport.1 - 90.0,
                        "reset must float next to save")?;
                    require(f32::from(save.origin.x) + f32::from(save.size.width) <= viewport.0 - 8.0,
                        "save must stay inside the window")?;
                    require(monitor_index == Some(0), "selector must align with the edited screen")?;

                    view_update(handle, cx, |view, _, _| -> Result<(), String> {
                        view.navigate_page(Page::Advanced);
                        require(view.session.navigation().page == Page::Advanced,
                            "navigation must switch pages")?;
                        Ok(())
                    })??;
                    click_settings_button(handle, cx, "save").await?;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(!view.session.dirty(),
                            "bottom-right save must clear the pending edit")?;
                        view.test_select_monitor(second, window, cx);
                        require(view.session.monitor_id() == second,
                            "selector must switch the edited screen")?;
                        let aligned = view.monitor_select.read(cx).selected_index(cx).map(|index| index.row);
                        require(aligned == Some(1), "selector must realign after switching")?;
                        Ok(())
                    })??;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "opens an isolated real settings window and feeds a synthetic OLE drop point"]
    #[cfg(windows)]
    fn windows_settings_empty_slot_drop_binds_at_pointer_and_keeps_dock_rules() {
        let base = tempfile::tempdir().unwrap();
        let monitor = "drop-layout";
        let source = Rc::new(DirectoryConfigSource::new(base.path(), Some(monitor.into())));
        source.save(&crate::config::Settings {
            monitors: vec![MonitorProfile { id: monitor.into(), enabled: true, slot_count: 2, ..Default::default() }],
            ..Default::default()
        }).unwrap();
        let host = Rc::new(RefCell::new(ShortcutHost::new(source.clone(), monitor)));
        let dropped_dir = base.path().join("DeepSeek Harness");
        std::fs::create_dir(&dropped_dir).unwrap();
        let dropped_text = dropped_dir.to_string_lossy().to_string();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), host.clone(), Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    Timer::after(Duration::from_millis(350)).await;
                    view_update(handle, cx, |view, _, cx| {
                        view.navigate_page(Page::Shortcuts);
                        view.session.select_slot(Some(0));
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(250)).await;
                    let (hwnd, scale, zones, blockers, registered) = view_update(handle, cx, |view, window, _| {
                        let RawWindowHandle::Win32(raw) = window.window_handle().unwrap().as_raw() else {
                            unreachable!("Windows settings uses a Win32 handle");
                        };
                        (HWND(raw.hwnd.get() as *mut core::ffi::c_void), window.scale_factor(),
                         view.drop_zones.borrow().clone(), view.drop_blockers.borrow().clone(),
                         view.drop_registration.is_some())
                    })?;
                    require(registered, "settings window must own a real OLE drop target")?;
                    let blocker = blockers.first().copied().ok_or("floating action blocker bounds missing")?;
                    require(f32::from(blocker.size.width) <= 360.0 && f32::from(blocker.size.height) <= 96.0,
                        "floating action blocker must cover only the button row")?;
                    let card = zones.iter()
                        .find(|zone| zone.kind == DropZoneKind::RightColumn)
                        .ok_or("right column zone missing")?;
                    let row0 = zones.iter()
                        .find(|zone| zone.kind == DropZoneKind::Row && zone.slot == 0)
                        .ok_or("slot 0 row zone missing")?;
                    let row1 = zones.iter()
                        .find(|zone| zone.kind == DropZoneKind::Row && zone.slot == 1)
                        .ok_or("slot 1 row zone missing")?;
                    let point = |bounds: gpui::Bounds<gpui::Pixels>| {
                        let center = bounds.center();
                        let mut screen = POINT {
                            x: (f32::from(center.x) * scale).round() as i32,
                            y: (f32::from(center.y) * scale).round() as i32,
                        };
                        unsafe { ClientToScreen(hwnd, &mut screen) }.as_bool()
                            .then_some(POINTL { x: screen.x, y: screen.y })
                    };
                    let card_point = point(card.bounds).ok_or("card point")?;
                    let row0_point = point(row0.bounds).ok_or("row 0 point")?;
                    let row1_point = point(row1.bounds).ok_or("row 1 point")?;
                    let mut gap = POINT {
                        x: (f32::from(row0.bounds.origin.x) * scale).round() as i32,
                        y: ((f32::from(row0.bounds.origin.y) - 8.0) * scale).round() as i32,
                    };
                    if !unsafe { ClientToScreen(hwnd, &mut gap) }.as_bool() {
                        return Err("gap point could not be mapped".to_string());
                    }
                    let gap_point = POINTL { x: gap.x, y: gap.y };

                    // 右下悬浮动作盖住的正文槽位：即使几何上落在一个槽位区域里，
                    // 也必须拒绝（窄窗单列/滚动时正文可以滚到按钮下面）。
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        let blocker = view.drop_blockers.borrow()[0];
                        let center = blocker.center();
                        let mut screen = POINT {
                            x: (f32::from(center.x) * scale).round() as i32,
                            y: (f32::from(center.y) * scale).round() as i32,
                        };
                        if !unsafe { ClientToScreen(hwnd, &mut screen) }.as_bool() {
                            return Err("blocker point could not be mapped".to_string());
                        }
                        view.drop_zones.borrow_mut().push(DropZone {
                            kind: DropZoneKind::RightColumn,
                            slot: 0,
                            bounds: blocker,
                        });
                        let blocker_point = POINTL { x: screen.x, y: screen.y };
                        let batch = [dropped_text.clone()];
                        require(!view.native_drop(&batch, blocker_point, false, window, cx),
                            "floating actions must block feedback for a covered slot")?;
                        require(!view.native_drop(&batch, blocker_point, true, window, cx),
                            "commit under floating actions must not bind")?;
                        view.drop_zones.borrow_mut().pop();
                        Ok(())
                    })??;
                    require(source.load().settings.profile(monitor).unwrap().shortcuts.is_empty(),
                        "blocked commit must not write")?;

                    let batch = [dropped_text.clone()];
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(view.native_drop(&batch, card_point, false, window, cx),
                            "the right column must accept a supported target")?;
                        require(view.drop_side == Some(DropSide::Right),
                            "right column hover must use the right semantics")?;
                        // v1.27：左栏整列都接收，行间空隙也算左栏。
                        require(view.native_drop(&batch, gap_point, false, window, cx),
                            "the left column must accept between rows")?;
                        require(view.drop_side == Some(DropSide::Left),
                            "left column hover must use the left semantics")?;
                        Ok(())
                    })??;
                    require(source.load().settings.profile(monitor).unwrap().shortcuts.is_empty(),
                        "hover feedback must not write")?;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(view.native_drop(&batch, card_point, true, window, cx),
                            "commit must bind the empty slot")?;
                        Ok(())
                    })??;
                    let saved = source.load().settings;
                    let profile = saved.profile(monitor).unwrap();
                    let binding = profile.shortcuts.iter().find(|binding| binding.slot == 0)
                        .ok_or("binding missing after drop")?;
                    require(binding.source == dropped_text, "drop must save the real target")?;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(!view.native_drop(&batch, row1_point, true, window, cx),
                            "duplicate target must be refused")?;
                        require(!view.native_drop(&batch, row0_point, true, window, cx),
                            "occupied slot must be refused")?;
                        view.session.set_param("enableShortcutDrop", ParamValue::Bool(false))?;
                        require(!view.native_drop(&batch, row1_point, false, window, cx),
                            "disabled switch must refuse feedback")?;
                        Ok(())
                    })??;
                    let after = source.load().settings;
                    require(after.profile(monitor).unwrap().shortcuts.len() == 1,
                        "refusals must not write additional bindings")?;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "opens an isolated real settings window to verify component theme sync"]
    #[cfg(windows)]
    fn windows_settings_component_theme_follows_surface_choice() {
        let directory = tempfile::tempdir().unwrap();
        let monitor = "theme-sync";
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some(monitor.into())));
        source.save(&crate::config::Settings {
            monitors: vec![MonitorProfile { id: monitor.into(), enabled: true, slot_count: 2, ..Default::default() }],
            ..Default::default()
        }).unwrap();
        let host = Rc::new(RefCell::new(ShortcutHost::new(source.clone(), monitor)));
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), host.clone(), Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    Timer::after(Duration::from_millis(350)).await;
                    view_update(handle, cx, |view, _, cx| {
                        view.session.navigate(Page::Advanced);
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(250)).await;
                    view_update(handle, cx, |view, _, _| {
                        let bounds = view.test_button_bounds.borrow();
                        let theme = bounds.get("theme-light").ok_or("theme control must be visible")?;
                        let offset = theme.origin.y - view.page_scroll.bounds().origin.y;
                        require(offset >= px(0.) && offset < px(92.),
                            &format!("Advanced must start with the theme controls, offset: {offset:?}"))
                    })??;
                    click_settings_button(handle, cx, "theme-light").await?;
                    Timer::after(Duration::from_millis(250)).await;
                    view_update(handle, cx, |_, _, cx| {
                        require(gpui_component::Theme::global(cx).mode == gpui_component::ThemeMode::Light,
                            "light surface choice must set the gpui-component theme to Light")
                    })??;
                    click_settings_button(handle, cx, "theme-dark").await?;
                    Timer::after(Duration::from_millis(250)).await;
                    view_update(handle, cx, |_, _, cx| {
                        require(gpui_component::Theme::global(cx).mode == gpui_component::ThemeMode::Dark,
                            "dark surface choice must set the gpui-component theme to Dark")
                    })??;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "directly drives the slot reorder handler in a real settings window"]
    #[cfg(windows)]
    fn windows_shortcuts_reorder_handler_path() {
        let directory = tempfile::tempdir().unwrap();
        let monitor = "shortcut-reorder-handler";
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some(monitor.into())));
        let mut profile = MonitorProfile { id: monitor.into(), enabled: true, slot_count: 6, ..Default::default() };
        for (index, name) in ["A", "B", "C", "D"].iter().enumerate() {
            profile.shortcuts.push(crate::config::SlotBinding {
                id: format!("reorder-{index}"),
                slot: index as u32,
                name: (*name).into(),
                source: format!("https://example.invalid/{name}"),
                kind: "url".into(),
                ..Default::default()
            });
        }
        source.save(&crate::config::Settings { monitors: vec![profile], ..Default::default() }).unwrap();
        let host = Rc::new(RefCell::new(ShortcutHost::new(source.clone(), monitor)));
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), host.clone(), Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    view_update(handle, cx, |view, _, cx| {
                        view.session.navigate(Page::Shortcuts);
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(350)).await;
                    let (from, to) = view_update(handle, cx, |view, _, _| {
                        let rows = view.touch_rows.borrow();
                        (rows.iter().find(|row| row.slot == 0).map(|row| row.bounds.center()),
                         rows.iter().find(|row| row.slot == 2).map(|row| row.bounds.center()))
                    })?;
                    let from = from.ok_or("missing source row")?;
                    let to = to.ok_or("missing target row")?;
                    view_update(handle, cx, |view, window, cx| {
                        let point = (f32::from(from.x), f32::from(from.y));
                        view.begin_slot_press(0, point, PointerKind::Mouse, window, cx);
                    })?;
                    Timer::after(Duration::from_millis(420)).await;
                    view_update(handle, cx, |view, _, cx| {
                        view.slot_pointer_moved((f32::from(to.x), f32::from(to.y)), 2, 6, cx);
                    })?;
                    view_update(handle, cx, |view, window, cx| view.end_slot_drag(window, cx))?;
                    Timer::after(Duration::from_millis(250)).await;
                    let saved = source.load().settings;
                    let saved = saved.profile(monitor).ok_or("saved monitor missing")?;
                    let names: Vec<String> = crate::settings::reset::display_slots(saved).into_iter()
                        .filter_map(|slot| saved.shortcuts.iter().find(|binding| binding.slot == slot)
                            .map(|binding| binding.name.clone()))
                        .filter(|name| !name.is_empty())
                        .collect();
                    require(names == vec!["B", "C", "A", "D"], &format!("reorder handler must persist B,C,A,D, got {names:?}"))
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "drives the real isolated Windows hotkey field, buttons and discard"]
    #[cfg(windows)]
    fn windows_settings_hotkey_register_is_atomic_and_discard_keeps_clean() {
        let directory = tempfile::tempdir().unwrap();
        let monitor = "hotkey-atomic";
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some(monitor.into())));
        source.save(&crate::config::Settings {
            monitors: vec![MonitorProfile { id: monitor.into(), enabled: true, slot_count: 2, ..Default::default() }],
            ..Default::default()
        }).unwrap();
        let host = Rc::new(RefCell::new(ShortcutHost::new(source.clone(), monitor)));
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), host.clone(), Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    view_update(handle, cx, |view, _, cx| {
                        view.navigate_page(Page::Advanced);
                        cx.notify();
                    })?;
                    click_settings_button(handle, cx, "capture-summon").await?;
                    press_settings_key(handle, cx, "shift")?;
                    view_update(handle, cx, |view, _, _| {
                        require(view.hotkey_capture.as_ref().is_some_and(|capture| capture.candidate.is_none()),
                            "a modifier alone must keep waiting without an error")
                    })??;
                    press_settings_key(handle, cx, "d")?;
                    view_update(handle, cx, |view, _, _| {
                        require(view.hotkey_capture.as_ref().is_some_and(|capture| matches!(capture.candidate, Some(Err(_)))),
                            "a bare letter must produce local capture feedback")?;
                        require(view.session.last_error().is_none(), "invalid capture must not start registration")
                    })??;
                    press_shifted_settings_digit(handle, cx)?;
                    view_update(handle, cx, |view, _, _| {
                        require(view.hotkey_field_text() == "Shift+1",
                            "the translated Windows Shift+1 key must be captured and auto-repeat ignored")
                    })??;
                    press_settings_key(handle, cx, "ctrl-alt-d")?;
                    view_update(handle, cx, |view, _, _| {
                        require(view.session.hotkey_draft() == "Ctrl+Alt+D",
                            "clicking the hotkey field then pressing Ctrl+Alt+D must fill its draft")?;
                        require(view.session.raw_settings().quick_summon.is_none(),
                            "recording must wait for explicit registration")
                    })??;
                    press_settings_key(handle, cx, "tab")?;
                    Timer::after(Duration::from_millis(100)).await;
                    press_settings_key(handle, cx, "alt-f7")?;
                    view_update(handle, cx, |view, window, _| {
                        require(view.hotkey_capture.is_none() && !view.hotkey_focus.is_focused(window),
                            "Tab must leave the focused recorder")?;
                        require(view.hotkey_field_text() == "Ctrl+Alt+D", "Tab must keep the captured draft")
                    })??;
                    click_settings_button(handle, cx, "capture-summon").await?;
                    press_settings_key(handle, cx, "super-f7")?;
                    view_update(handle, cx, |view, _, _| {
                        require(view.hotkey_field_text() == "Win+F7", "the Windows modifier and F-key must normalize")
                    })??;
                    press_settings_key(handle, cx, "escape")?;
                    view_update(handle, cx, |view, _, _| {
                        require(view.hotkey_capture.is_none() && view.hotkey_field_text() == "Ctrl+Alt+D",
                            "Escape must leave capture and restore the previous draft")
                    })??;
                    click_settings_button(handle, cx, "capture-summon").await?;
                    press_settings_key(handle, cx, "ctrl-right")?;
                    gpui::AnyWindowHandle::from(handle).update(cx, |_, window, _| window.blur())
                        .map_err(|error| error.to_string())?;
                    Timer::after(Duration::from_millis(100)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(view.hotkey_capture.is_none() && view.hotkey_field_text() == "Ctrl+Right",
                            "blur must leave capture and keep the completed named-key draft")
                    })??;
                    click_settings_button(handle, cx, "capture-summon").await?;
                    press_settings_key(handle, cx, "ctrl-alt-d")?;
                    view_update(handle, cx, |view, _, cx| {
                        view.navigate_page(Page::Overview);
                        require(view.hotkey_capture.is_none(), "navigation must end hotkey capture")?;
                        view.navigate_page(Page::Advanced);
                        cx.notify();
                        Ok::<(), String>(())
                    })??;
                    click_settings_button(handle, cx, "capture-summon").await?;
                    press_settings_key(handle, cx, "ctrl-alt-d")?;
                    click_settings_button(handle, cx, "apply-summon").await?;
                    Timer::after(Duration::from_millis(250)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(!view.session.dirty(), "atomic hotkey registration must clear dirty")?;
                        require(view.session.raw_settings().quick_summon.as_ref()
                            .and_then(|entry| entry.shortcut.as_deref()) == Some("Ctrl+Alt+D"),
                            "registered hotkey must remain in the session")?;
                        Ok::<(), String>(())
                    })??;
                    let before_scale = view_update(handle, cx, |view, _, _| {
                        params::profile_number(&view.session.profile(), "overallScale")
                    })?;
                    view_update(handle, cx, |view, _, cx| {
                        let draft_scale = if before_scale < 2.0 { before_scale + 0.5 } else { before_scale - 0.5 };
                        view.session.set_param("overallScale", ParamValue::Number(draft_scale))?;
                        cx.notify();
                        Ok::<(), String>(())
                    })??;
                    Timer::after(Duration::from_millis(180)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(view.session.dirty(), "screen draft must still be dirty before discard")?;
                        Ok::<(), String>(())
                    })??;
                    click_settings_button(handle, cx, "discard").await?;
                    Timer::after(Duration::from_millis(220)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(!view.session.dirty(), "discard after atomic hotkey must clear all dirty state")?;
                        let scale = params::profile_number(&view.session.profile(), "overallScale");
                        require((scale - before_scale).abs() < 0.0001, "discard must restore the screen draft")?;
                        require(view.session.raw_settings().quick_summon.as_ref()
                            .and_then(|entry| entry.shortcut.as_deref()).is_some(),
                            "discard must not erase the atomically registered hotkey")?;
                        Ok::<(), String>(())
                    })??;
                    click_settings_button(handle, cx, "disable-summon").await?;
                    Timer::after(Duration::from_millis(220)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(!view.session.dirty(), "clearing a hotkey must also clear dirty")?;
                        require(view.session.raw_settings().quick_summon.as_ref()
                            .is_none_or(|entry| !entry.enabled && entry.shortcut.is_none()),
                            "clearing must remove the persisted hotkey")?;
                        Ok::<(), String>(())
                    })??;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "opens an isolated real settings window to measure long member rows and async reveal"]
    #[cfg(windows)]
    fn windows_shortcuts_long_member_layout_and_async_reveal() {
        let directory = tempfile::tempdir().unwrap();
        let monitor = "MON-A";
        let long_path = format!("C:\\{}", "very-long-folder-name\\".repeat(7)) + "target.exe";
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some(monitor.into())));
        let mut settings = crate::settings::fixtures::fixture_settings();
        let profile = settings.monitors.iter_mut().find(|profile| profile.id == monitor).unwrap();
        let binding = profile.shortcuts.iter_mut().find(|binding| binding.id == "b-notepad").unwrap();
        binding.source = long_path.clone();
        for (index, member) in binding.programs.as_mut().unwrap().iter_mut().enumerate() {
            member.source = format!("{long_path}.{index}");
        }
        source.save(&settings).unwrap();
        let host = Rc::new(RefCell::new(ShortcutHost::new(source.clone(), monitor)));
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), host.clone(), Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    view_update(handle, cx, |view, _, cx| {
                        view.session.navigate(Page::Shortcuts);
                        view.session.select_slot(Some(0));
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(300)).await;
                    let (name_width, viewport) = view_update(handle, cx, |view, window, _| {
                        (view.test_button_bounds.borrow().get("name-input-0").map(|rect| f32::from(rect.size.width)),
                         f32::from(window.viewport_size().width))
                    })?;
                    require(name_width.unwrap_or(0.) >= 180., &format!("name input must fill the detail pane, got {name_width:?}"))?;
                    let (name_point, original_name) = view_update(handle, cx, |view, _, _| {
                        let bounds = view.test_button_bounds.borrow()["name-input-0"];
                        (gpui::point(bounds.origin.x + px(90.), bounds.center().y),
                         view.session.draft("slot-0-name").unwrap_or_default().to_owned())
                    })?;
                    click_mouse(handle, cx, name_point).await?;
                    let (hwnd, _) = native_test_window(handle, cx)?;
                    unsafe {
                        use windows::Win32::{
                            Foundation::{LPARAM, WPARAM},
                            UI::WindowsAndMessaging::{SendMessageW, WM_CHAR},
                        };
                        SendMessageW(hwnd, WM_CHAR, Some(WPARAM('Q' as usize)), Some(LPARAM(1)));
                    }
                    let edited_name = view_update(handle, cx, |view, _, _| {
                        view.session.draft("slot-0-name").unwrap_or_default().to_owned()
                    })?;
                    require(edited_name.len() == original_name.len() + 1 && edited_name.contains('Q'),
                        "clicking inside the visible name field must allow typing")?;
                    view_update(handle, cx, |view, _, cx| {
                        view.slot_detail = 1;
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(220)).await;
                    let (member_right, member_width) = view_update(handle, cx, |view, _, _| {
                        let bounds = view.test_button_bounds.borrow();
                        let button = bounds.get("member-0-1").or_else(|| bounds.get("member-0--1"));
                        button.map(|rect| (f32::from(rect.origin.x) + f32::from(rect.size.width), f32::from(rect.size.width))).unwrap_or((9999., 0.))
                    })?;
                    require(member_width >= 24., "member move button must stay clickable")?;
                    require(member_right <= viewport - 8., "member buttons must stay inside the window")?;
                    view_update(handle, cx, |view, _, cx| {
                        view.slot_detail = 0;
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(180)).await;
                    click_settings_button(handle, cx, "reveal-binding").await?;
                    Timer::after(Duration::from_millis(320)).await;
                    let feedback = view_update(handle, cx, |view, _, _| view.feedback.as_ref().map(|(_, _, result)| result.clone()))?;
                    require(feedback.is_some_and(|result| result.is_ok()), "async reveal must report success")?;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "verifies a stale async shortcut pick cannot bind to a changed slot"]
    #[cfg(windows)]
    fn windows_shortcuts_async_pick_identity_guard() {
        let fixture = shortcut_fixture().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let monitor = "shortcut-pick-identity";
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some(monitor.into())));
        let old_source = fixture.file.to_string_lossy().into_owned();
        let new_source = fixture.url.to_string_lossy().into_owned();
        let profile = MonitorProfile {
            id: monitor.into(), enabled: true, slot_count: 2,
            shortcuts: vec![crate::config::SlotBinding {
                id: crate::config::binding_id_for(&old_source), slot: 0,
                name: "old".into(), source: old_source.clone(), kind: "exe".into(),
                program_mode: Some(crate::config::ProgramMode::Multiple),
                programs: Some(vec![crate::config::ProgramMember {
                    member_id: "old-member".into(), name: "old".into(), source: old_source.clone(), kind: "exe".into(), ..Default::default()
                }]),
                ..Default::default()
            }],
            ..Default::default()
        };
        source.save(&crate::config::Settings { monitors: vec![profile], ..Default::default() }).unwrap();
        let host = Rc::new(RefCell::new(ShortcutHost::new(source.clone(), monitor)));
        host.borrow_mut().async_file_pick = Some((new_source.clone(), std::time::Duration::from_millis(850)));
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx, source.clone(), host.clone(), Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()], Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    view_update(handle, cx, |view, _, cx| {
                        view.session.navigate(Page::Shortcuts);
                        view.session.select_slot(Some(0));
                        view.slot_detail = 1;
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(300)).await;
                    click_settings_button(handle, cx, "bind-file").await?;
                    Timer::after(Duration::from_millis(80)).await;
                    host.borrow_mut().async_file_pick =
                        Some((new_source.clone(), Duration::from_millis(800)));
                    click_settings_button(handle, cx, "bind-file").await?;
                    require(host.borrow().async_file_pick.is_some(),
                        "a second click must not start another platform picker")?;
                    view_update(handle, cx, |view, _, cx| {
                        view.session.unbind_slot(0)?;
                        cx.notify();
                        Ok::<(), String>(())
                    })??;
                    Timer::after(Duration::from_millis(950)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(view.ui_error.as_deref().is_some_and(|error| error.contains("绑定已变化")),
                            &format!("stale pick must fail explicitly, got {:?}", view.ui_error))?;
                        require(view.session.profile().shortcuts.iter().all(|binding| binding.source != new_source),
                            "stale pick must not bind the new source")?;
                        Ok::<(), String>(())
                    })??;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    /// 「恢复当前屏默认」确认框：真实窗口里贴住右下按钮；Esc 不写、Enter 重置；
    /// 最小窗口尺寸下仍夹在视口内。
    #[test]
    #[ignore = "drives the anchored reset confirmation in its own isolated settings window"]
    fn windows_reset_confirm_anchors_above_floating_actions_and_keeps_semantics() {
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOZORDER};

        let directory = tempfile::tempdir().unwrap();
        let monitor = "reset-confirm";
        let source = Rc::new(DirectoryConfigSource::new(directory.path(), Some(monitor.into())));
        let mut profile = MonitorProfile {
            id: monitor.into(),
            enabled: true,
            slot_count: 15,
            ..Default::default()
        };
        profile.shortcuts.push(crate::config::SlotBinding {
            id: "keep".into(),
            slot: 0,
            name: "保留".into(),
            source: "https://example/keep/".into(),
            kind: "url".into(),
            ..Default::default()
        });
        source.save(&crate::config::Settings {
            monitors: vec![profile],
            ..Default::default()
        }).unwrap();
        let source_for_test = source.clone();

        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx,
                source.clone(),
                Rc::new(RefCell::new(RecordingHost::new())),
                Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()],
                Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let check_placement = |view: &SettingsView| -> Result<(), String> {
                    let bounds = view.test_button_bounds.borrow();
                    let card = bounds.get("reset-confirm-card").copied()
                        .ok_or("confirmation card bounds missing")?;
                    let reset = bounds.get("reset").copied()
                        .ok_or("reset button bounds missing")?;
                    let anchor = bounds.get("reset-confirm-anchor").copied().unwrap_or(reset);
                    let card_right = f32::from(card.origin.x) + f32::from(card.size.width);
                    let reset_right = f32::from(reset.origin.x) + f32::from(reset.size.width);
                    require((card_right - reset_right).abs() <= 2.0,
                        &format!("card {card:?} (anchor {anchor:?}, reset {reset:?}) must align with reset right {reset_right}"))?;
                    let gap = f32::from(reset.origin.y)
                        - (f32::from(card.origin.y) + f32::from(card.size.height));
                    require((0.0..=16.0).contains(&gap),
                        &format!("card bottom must sit just above the reset button (gap {gap})"))?;
                    require((300.0..=360.0).contains(&f32::from(card.size.width)),
                        "card width must follow the 360px reference")?;
                    require(f32::from(card.origin.y) >= 0.0,
                        "card must stay inside the viewport")?;
                    Ok(())
                };
                let result: Result<(), String> = async {
                    Timer::after(Duration::from_millis(400)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(view.reset_button_bounds.borrow().is_some(),
                            "the floating reset button bounds must be recorded before the confirmation opens")?;
                        Ok::<(), String>(())
                    })??;
                    click_settings_button(handle, cx, "reset").await?;
                    Timer::after(Duration::from_millis(250)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(view.reset_confirm.is_some(),
                            "clicking the floating reset action must open the confirmation")?;
                        check_placement(view)
                    })??;
                    dispatch_key(handle, cx, "escape")?;
                    Timer::after(Duration::from_millis(150)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(view.reset_confirm.is_none(), "Esc must close the confirmation")?;
                        require(view.session.profile().slot_count == 15,
                            "Esc must not reset the slot count")?;
                        Ok::<(), String>(())
                    })??;
                    require(source_for_test.load().settings.profile(monitor).unwrap().slot_count == 15,
                        "cancel must not write the configuration")?;

                    click_settings_button(handle, cx, "reset").await?;
                    Timer::after(Duration::from_millis(200)).await;
                    dispatch_key(handle, cx, "enter")?;
                    Timer::after(Duration::from_millis(350)).await;
                    view_update(handle, cx, |view, _, _| {
                        require(view.reset_confirm.is_none(), "Enter must close the confirmation")?;
                        require(view.session.profile().slot_count == 12,
                            "Enter must reset the current screen to 12 slots")?;
                        Ok::<(), String>(())
                    })??;
                    let saved = source_for_test.load().settings;
                    let saved = saved.profile(monitor).unwrap();
                    require(saved.slot_count == 12,
                        "confirmation must save the reset slot count")?;
                    require(saved.shortcuts.iter().all(|binding| binding.source.trim().is_empty()),
                        "reset must clear the current screen bindings")?;

                    // 最小窗口尺寸：确认框仍夹在视口内并贴住按钮。
                    let (hwnd, _) = native_test_window(handle, cx)?;
                    unsafe {
                        SetWindowPos(hwnd, None, 0, 0, 720, 480,
                            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE)
                    }.map_err(|error| error.to_string())?;
                    Timer::after(Duration::from_millis(400)).await;
                    click_settings_button(handle, cx, "reset").await?;
                    Timer::after(Duration::from_millis(250)).await;
                    view_update(handle, cx, |view, window, _| {
                        require(view.reset_confirm.is_some(),
                            "the narrow window must still open the confirmation")?;
                        check_placement(view)?;
                        let viewport = window.viewport_size();
                        let bounds = view.test_button_bounds.borrow();
                        let card = bounds.get("reset-confirm-card").copied()
                            .ok_or("card bounds missing in the narrow window")?;
                        require(f32::from(card.origin.x) >= 0.0
                            && f32::from(card.origin.x) + f32::from(card.size.width)
                                <= f32::from(viewport.width) + 0.5,
                            "narrow window card must stay inside the viewport width")?;
                        require(f32::from(card.origin.y) + f32::from(card.size.height)
                                <= f32::from(viewport.height) + 0.5,
                            "narrow window card must stay inside the viewport height")?;
                        Ok::<(), String>(())
                    })??;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

    /// F16 v1.27：真实隔离窗口里用合成 OLE 坐标验证左右两栏的批处理。
    ///
    /// 左栏按显示顺序填空槽、不足整批不写；右栏把整批加入当前所选槽位并切到
    /// 多程序组；两列之间的间隙、侧栏、右下控件都拒绝。窄窗两列堆叠后仍按
    /// 各自真实区域识别。
    #[test]
    #[ignore = "opens an isolated real settings window and feeds synthetic OLE drop points"]
    fn windows_settings_left_and_right_columns_batch_drop_semantics() {
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOZORDER};

        let base = tempfile::tempdir().unwrap();
        let monitor = "batch-drop";
        let source = Rc::new(DirectoryConfigSource::new(base.path(), Some(monitor.into())));
        let mut profile = MonitorProfile {
            id: monitor.into(),
            enabled: true,
            slot_count: 3,
            ..Default::default()
        };
        profile.shortcuts.push(crate::config::SlotBinding {
            id: "kept".into(),
            slot: 0,
            name: "保留".into(),
            source: "https://example/kept/".into(),
            kind: "url".into(),
            ..Default::default()
        });
        source.save(&crate::config::Settings {
            monitors: vec![profile],
            ..Default::default()
        }).unwrap();
        let source_for_test = source.clone();
        let dropped: Vec<String> = (0..2)
            .map(|i| {
                let dir = base.path().join(format!("Drop Target {i}"));
                std::fs::create_dir(&dir).unwrap();
                dir.to_string_lossy().to_string()
            })
            .collect();

        let (result_tx, result_rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            init(cx);
            let handle = crate::settings_window::open_settings(
                cx,
                source.clone(),
                Rc::new(RefCell::new(RecordingHost::new())),
                Rc::new(PlaceholderPreviewRenderer),
                &[monitor.into()],
                Some(monitor),
            ).unwrap();
            cx.spawn(async move |cx| {
                let to_screen = |hwnd: HWND, scale: f32, bounds: gpui::Bounds<gpui::Pixels>| {
                    let center = bounds.center();
                    let mut screen = POINT {
                        x: (f32::from(center.x) * scale).round() as i32,
                        y: (f32::from(center.y) * scale).round() as i32,
                    };
                    unsafe { ClientToScreen(hwnd, &mut screen) }.as_bool()
                        .then_some(POINTL { x: screen.x, y: screen.y })
                };
                let result: Result<(), String> = async {
                    Timer::after(Duration::from_millis(400)).await;
                    view_update(handle, cx, |view, _, cx| {
                        view.navigate_page(Page::Shortcuts);
                        view.session.select_slot(Some(0));
                        cx.notify();
                    })?;
                    Timer::after(Duration::from_millis(300)).await;
                    let (hwnd, scale) = native_test_window(handle, cx)?;
                    let (left, right, blocker) = view_update(handle, cx, |view, _, _| {
                        let left = view.left_column_bounds.borrow().ok_or("left column bounds missing")?;
                        let right = view.right_column_bounds.borrow().ok_or("right column bounds missing")?;
                        let blocker = view.drop_blockers.borrow().first().copied()
                            .ok_or("floating action blocker missing")?;
                        Ok::<_, String>((left, right, blocker))
                    })??;
                    let left_point = to_screen(hwnd, scale, left).ok_or("left point")?;
                    let right_point = to_screen(hwnd, scale, right).ok_or("right point")?;
                    let blocker_point = to_screen(hwnd, scale, blocker).ok_or("blocker point")?;
                    // 两列之间的间隙：两列之外，必须拒绝。
                    let mut gap = POINT {
                        x: ((f32::from(left.origin.x) + f32::from(left.size.width)
                            + (f32::from(right.origin.x) - f32::from(left.origin.x) - f32::from(left.size.width)) / 2.) * scale).round() as i32,
                        y: (f32::from(left.origin.y) + 40.) as i32,
                    };
                    if !unsafe { ClientToScreen(hwnd, &mut gap) }.as_bool() {
                        return Err("gap point could not be mapped".to_string());
                    }
                    let gap_point = POINTL { x: gap.x, y: gap.y };
                    let sidebar = POINTL { x: (60. * scale) as i32, y: (left_point.y as f32) as i32 };

                    // 左栏两目标：先第 1 个空槽，再按显示顺序。
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(view.native_drop(&dropped, left_point, false, window, cx),
                            "left column must accept hover feedback")?;
                        require(view.drop_side == Some(DropSide::Left),
                            "left hover must highlight the left column")?;
                        require(!view.native_drop(&dropped, gap_point, false, window, cx),
                            "the gap between columns must not accept")?;
                        require(!view.native_drop(&dropped, sidebar, false, window, cx),
                            "the sidebar must not accept")?;
                        require(!view.native_drop(&dropped, blocker_point, false, window, cx),
                            "floating actions must not accept")?;
                        require(source_for_test.load().settings.profile(monitor).unwrap().shortcuts.len() == 1,
                            "hover must not write")?;
                        require(view.native_drop(&dropped, left_point, true, window, cx),
                            "left column commit must bind the batch")?;
                        Ok(())
                    })??;
                    let after_left = source_for_test.load().settings;
                    let after_left = after_left.profile(monitor).unwrap();
                    let bound: Vec<&crate::config::SlotBinding> = after_left
                        .shortcuts
                        .iter()
                        .filter(|binding| !binding.source.trim().is_empty())
                        .collect();
                    require(bound.len() == 3, "left batch must bind both targets into empty slots")?;
                    require(bound.iter().any(|binding| binding.source == "https://example/kept/"),
                        "the existing binding must be preserved")?;
                    require(bound.iter().all(|binding| binding.program_mode != Some(crate::config::ProgramMode::Multiple)),
                        "left batch must bind one program per slot")?;

                    // 右栏两目标：加入当前所选槽位，自动多程序组。
                    view_update(handle, cx, |view, _window, cx| -> Result<(), String> {
                        view.session.select_slot(Some(0));
                        view.slot_detail = 0;
                        cx.notify();
                        Ok(())
                    })??;
                    Timer::after(Duration::from_millis(120)).await;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(view.native_drop(&dropped, right_point, false, window, cx),
                            "right column must accept hover feedback")?;
                        require(view.drop_side == Some(DropSide::Right),
                            "right hover must highlight the right column")?;
                        require(view.native_drop(&dropped, right_point, true, window, cx),
                            "right column commit must add the batch")?;
                        require(view.slot_detail == 1,
                            "a right-column drop must land on the 启动程序 tab so the new members are visible")?;
                        Ok(())
                    })??;
                    let after_right = source_for_test.load().settings;
                    let after_right = after_right.profile(monitor).unwrap();
                    let binding = after_right.shortcuts.iter().find(|binding| binding.slot == 0)
                        .ok_or("selected slot binding missing")?;
                    require(binding.program_mode == Some(crate::config::ProgramMode::Multiple),
                        "right batch must switch the slot to multiple mode")?;
                    let members = binding.programs.as_ref().ok_or("group members missing")?;
                    require(members.len() == 3, "right batch must keep the first member and add both targets")?;
                    require(members[0].source == "https://example/kept/",
                        "the existing first member must stay first")?;

                    // 没有选中槽位时右栏明确拒绝。
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        view.session.select_slot(None);
                        require(!view.native_drop(&dropped, right_point, true, window, cx),
                            "right column must refuse without a selected slot")?;
                        require(view.ui_error.as_deref().is_some_and(|error| error.contains("先选择一个槽位")),
                            "the refusal must explain that a slot must be selected first")?;
                        view.session.select_slot(Some(0));
                        Ok(())
                    })??;

                    // 模态（gpui-component Dialog）打开时外拖整批拒绝。
                    view_update(handle, cx, |view, _window, cx| -> Result<(), String> {
                        view.session.select_slot(Some(0));
                        view.slot_detail = 0;
                        cx.notify();
                        Ok(())
                    })??;
                    click_settings_button(handle, cx, "delete").await?;
                    Timer::after(Duration::from_millis(250)).await;
                    let any: gpui::AnyWindowHandle = handle.into();
                    let dialog_open = |cx: &mut gpui::AsyncApp| {
                        any.update(cx, |_, window, cx| window.has_active_dialog(cx))
                            .map_err(|error| error.to_string())
                    };
                    require(dialog_open(cx)?,
                        "the delete confirmation must be an active dialog")?;
                    view_update(handle, cx, |view, _window, cx| -> Result<(), String> {
                        // 与 OLE 回调一致：进入视图更新前已知模态打开。
                        require(!view.native_drop_modal(&dropped, right_point, true, true, cx),
                            "an open dialog must block external drops")?;
                        Ok(())
                    })??;
                    press_settings_key(handle, cx, "escape")?;
                    Timer::after(Duration::from_millis(300)).await;
                    require(!dialog_open(cx)?,
                        "Esc must close the delete confirmation")?;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        require(view.native_drop(&dropped, right_point, false, window, cx),
                            "drops must be accepted again once the dialog is gone")?;
                        Ok(())
                    })??;

                    // 窄窗：两列堆叠后仍按各自真实区域识别。
                    unsafe {
                        SetWindowPos(hwnd, None, 0, 0, 720, 480,
                            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE)
                    }.map_err(|error| error.to_string())?;
                    Timer::after(Duration::from_millis(400)).await;
                    let (left_narrow, right_narrow) = view_update(handle, cx, |view, _, _| {
                        let left = view.left_column_bounds.borrow().ok_or("narrow left bounds missing")?;
                        let right = view.right_column_bounds.borrow().ok_or("narrow right bounds missing")?;
                        Ok::<_, String>((left, right))
                    })??;
                    require(f32::from(left_narrow.origin.y) + f32::from(left_narrow.size.height)
                            <= f32::from(right_narrow.origin.y) + 1.0,
                        "the stacked narrow layout must put the right column below the left column")?;
                    let top_point = |bounds: gpui::Bounds<gpui::Pixels>| gpui::Bounds {
                        origin: gpui::point(bounds.origin.x, bounds.origin.y + px(12.)),
                        size: gpui::size(bounds.size.width, px(16.)),
                    };
                    let left_narrow_point = to_screen(hwnd, scale, top_point(left_narrow)).ok_or("narrow left point")?;
                    let right_narrow_point = to_screen(hwnd, scale, top_point(right_narrow)).ok_or("narrow right point")?;
                    view_update(handle, cx, |view, window, cx| -> Result<(), String> {
                        // 左栏已填满，先释放一个槽位，让窄窗悬停有落点。
                        view.session.unbind_slot(2)?;
                        view.session.select_slot(Some(0));
                        cx.notify();
                        // 悬停也要整批放得下：窄窗里只剩一个空槽时，用单项批次
                        // 只验证两列的真实区域识别。
                        let single = &dropped[..1];
                        require(view.native_drop(single, left_narrow_point, false, window, cx),
                            &format!("the stacked left column must still accept (left {left_narrow:?}, right {right_narrow:?})"))?;
                        require(view.drop_side == Some(DropSide::Left), "stacked left hover")?;
                        require(view.native_drop(single, right_narrow_point, false, window, cx),
                            "the stacked right column must still accept")?;
                        require(view.drop_side == Some(DropSide::Right), "stacked right hover")?;
                        Ok(())
                    })??;
                    Ok(())
                }.await;
                let _ = result_tx.send(result);
                let _ = cx.update(|app| app.quit());
            }).detach();
        });
        result_rx.try_recv().unwrap().unwrap();
    }

}

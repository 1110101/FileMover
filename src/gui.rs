//! Native Win32 window and system tray icon for FileMover.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;

use filemover::{is_same_folder, FileMoverApp, LogFn, RegistryStore};
use native_windows_gui as nwg;
use winapi::shared::minwindef::{LPARAM, LRESULT};
use winapi::shared::windef::{HWND, RECT};
use winapi::um::commctrl::{
    CDDS_PREPAINT, CDIS_FOCUS, CDIS_HOT, CDIS_SELECTED, CDRF_SKIPDEFAULT, NMCUSTOMDRAW,
    NM_CUSTOMDRAW,
};
use winapi::um::wingdi::{
    CreateSolidBrush, DeleteObject, SelectObject, SetBkMode, SetTextColor, RGB, TRANSPARENT,
};
use winapi::um::winuser::{
    CreateWindowExW, DrawFocusRect, DrawTextW, FillRect, FrameRect, GetWindowLongPtrW, InflateRect,
    RedrawWindow, RegisterWindowMessageW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, BS_GROUPBOX, DT_CENTER, DT_SINGLELINE, DT_VCENTER, EM_REPLACESEL,
    EM_SETSEL, GWL_STYLE, HWND_BOTTOM, NMHDR, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_GETFONT, WM_NOTIFY, WM_SETFONT,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE,
};

const WINDOW_SIZE: (i32, i32) = (800, 680);
const LOG_TRIM_THRESHOLD: u32 = 200_000;
// Ids up to 0xFFFF are reserved by native-windows-gui
const RAW_HANDLER_ID: usize = 0x10001;

type Rgb = (u8, u8, u8);
const WHITE: Rgb = (255, 255, 255);
const BLACK: Rgb = (0, 0, 0);
const TOGGLE_ON: Rgb = (0x2e, 0x7d, 0x32);
const TOGGLE_PAUSED: Rgb = (0xc6, 0x28, 0x28);
const TOGGLE_OFF: Rgb = (0xe0, 0xe0, 0xe0);

/// Mixes a color with white for positive amounts and with black for negative ones.
fn shade((r, g, b): Rgb, amount: i32) -> Rgb {
    let target = if amount >= 0 { 255 } else { 0 };
    let weight = amount.abs();
    let mix = |channel: u8| ((i32::from(channel) * (100 - weight) + target * weight) / 100) as u8;
    (mix(r), mix(g), mix(b))
}

enum UiMessage {
    Log(String),
    MoveFinished { dry_run: bool },
}

/// Hands messages from worker threads to the UI thread and wakes its event loop.
#[derive(Clone)]
struct UiSender {
    sender: Sender<UiMessage>,
    notice: Arc<OnceLock<nwg::NoticeSender>>,
}

impl UiSender {
    fn send(&self, message: UiMessage) {
        if self.sender.send(message).is_ok() {
            if let Some(notice) = self.notice.get() {
                notice.notice();
            }
        }
    }
}

#[derive(Default)]
struct Controls {
    window: nwg::Window,
    icon: nwg::Icon,
    tray_icon: nwg::Icon,
    font: nwg::Font,
    hint_font: nwg::Font,
    log_font: nwg::Font,

    rule_group: GroupBox,
    source_label: nwg::Label,
    source_input: nwg::TextInput,
    source_browse: nwg::Button,
    target_label: nwg::Label,
    target_input: nwg::TextInput,
    target_browse: nwg::Button,
    extensions_label: nwg::Label,
    extensions_input: nwg::TextInput,
    extensions_hint: nwg::Label,
    add_button: nwg::Button,
    cancel_button: nwg::Button,
    remove_button: nwg::Button,

    list_group: GroupBox,
    rule_list: nwg::ListBox<String>,
    list_hint: nwg::Label,

    settings_group: GroupBox,
    delay_group: GroupBox,
    delay_input: nwg::TextInput,
    delay_unit: nwg::Label,
    delay_save: nwg::Button,
    auto_move_button: nwg::Button,
    autostart_button: nwg::Button,
    move_now_button: nwg::Button,
    test_run_button: nwg::Button,
    queue_button: nwg::Button,

    log_group: GroupBox,
    log_box: nwg::TextBox,
    status_bar: nwg::StatusBar,

    notice: nwg::Notice,
    folder_dialog: nwg::FileDialog,
    tray: RefCell<nwg::TrayNotification>,
    tray_menu: nwg::Menu,
    tray_open: nwg::MenuItem,
    tray_quit: nwg::MenuItem,
}

struct Gui {
    app: Arc<FileMoverApp>,
    c: Controls,
    messages: Receiver<UiMessage>,
    sender: UiSender,
    editing_index: Cell<Option<usize>>,
    minimized: Cell<bool>,
    auto_move_on: Cell<bool>,
    autostart_on: Cell<bool>,
}

pub fn run() -> Result<(), String> {
    let (sender, messages) = mpsc::channel();
    let sender = UiSender {
        sender,
        notice: Arc::default(),
    };
    let log_sender = sender.clone();
    let log: LogFn = Arc::new(move |message| log_sender.send(UiMessage::Log(message.to_string())));

    let app =
        FileMoverApp::new(Arc::new(RegistryStore::from_env()), log).map_err(|e| e.to_string())?;

    nwg::init().map_err(|e| e.to_string())?;
    let controls = build_controls(&app).map_err(|e| e.to_string())?;
    let _ = sender.notice.set(controls.notice.sender());

    let gui = Rc::new(Gui {
        app: Arc::new(app),
        c: controls,
        messages,
        sender,
        editing_index: Cell::new(None),
        minimized: Cell::new(false),
        auto_move_on: Cell::new(true),
        autostart_on: Cell::new(false),
    });

    gui.apply_tab_order();
    gui.layout();
    gui.update_rule_list();
    gui.update_auto_move_button();
    gui.update_autostart_button();
    gui.drain_messages();

    let weak = Rc::downgrade(&gui);
    let handler = nwg::full_bind_event_handler(&gui.c.window.handle, move |event, data, handle| {
        if let Some(gui) = weak.upgrade() {
            gui.handle_event(event, &data, handle);
        }
    });

    // Explorer broadcasts this message after a restart, when all tray icons are gone
    let taskbar_created = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
    let weak = Rc::downgrade(&gui);
    let raw_handler = nwg::bind_raw_event_handler(
        &gui.c.window.handle,
        RAW_HANDLER_ID,
        move |_hwnd, message, _wparam, lparam| {
            let gui = weak.upgrade()?;
            if message == taskbar_created {
                gui.restore_tray_icon();
            } else if message == WM_NOTIFY {
                return gui.draw_toggle_button(lparam);
            }
            None
        },
    )
    .map_err(|e| e.to_string())?;

    // Without rules there is nothing to do in the background, so the window opens for setup
    if gui.app.rule_count() == 0 {
        gui.show_window();
    }

    nwg::dispatch_thread_events();
    nwg::unbind_event_handler(&handler);
    let _ = nwg::unbind_raw_event_handler(&raw_handler);
    Ok(())
}

fn build_controls(app: &FileMoverApp) -> Result<Controls, nwg::NwgError> {
    let mut c = Controls::default();

    let embedded = nwg::EmbedResource::load(None)?;
    let missing_icon = || nwg::NwgError::resource_create("Application icon resource is missing");
    c.icon = embedded.icon(1, None).ok_or_else(missing_icon)?;
    let small = (16.0 * nwg::scale_factor()).round() as u32;
    c.tray_icon = embedded
        .icon(1, Some((small, small)))
        .ok_or_else(missing_icon)?;

    let font = |family: &str, size: u32, weight: u32, out: &mut nwg::Font| {
        nwg::Font::builder()
            .family(family)
            .size(size)
            .weight(weight)
            .build(out)
    };
    font("Segoe UI", 16, 400, &mut c.font)?;
    font("Segoe UI", 14, 400, &mut c.hint_font)?;
    font("Consolas", 15, 400, &mut c.log_font)?;

    nwg::Window::builder()
        .title("FileMover")
        .size(WINDOW_SIZE)
        .center(true)
        .icon(Some(&c.icon))
        .flags(nwg::WindowFlags::MAIN_WINDOW)
        .build(&mut c.window)?;

    // The window must erase the area inside the group frames, which draw nothing but their border
    unsafe {
        let hwnd = hwnd_of(&c.window.handle);
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_CLIPCHILDREN as isize));
    }
    c.rule_group = GroupBox::create(&c.window, "Add Rule", &c.font)?;
    c.list_group = GroupBox::create(&c.window, "Active Rules", &c.font)?;
    c.settings_group = GroupBox::create(&c.window, "Settings and Actions", &c.font)?;
    c.delay_group = GroupBox::create(&c.window, "Wait Time", &c.font)?;
    c.log_group = GroupBox::create(&c.window, "Activity Log", &c.font)?;

    let label = |text: &str, font: &nwg::Font, out: &mut nwg::Label| {
        nwg::Label::builder()
            .parent(&c.window)
            .text(text)
            .font(Some(font))
            .build(out)
    };
    label("Source Folder:", &c.font, &mut c.source_label)?;
    label("Target Folder:", &c.font, &mut c.target_label)?;
    label("File Extensions:", &c.font, &mut c.extensions_label)?;
    label(
        "Example: .pdf, .jpg or pdf, jpg",
        &c.hint_font,
        &mut c.extensions_hint,
    )?;
    label(
        "Tip: Double click a rule to edit its configuration safely.",
        &c.hint_font,
        &mut c.list_hint,
    )?;
    label("Minutes", &c.font, &mut c.delay_unit)?;

    let input = |out: &mut nwg::TextInput| {
        nwg::TextInput::builder()
            .parent(&c.window)
            .font(Some(&c.font))
            .build(out)
    };
    input(&mut c.source_input)?;
    input(&mut c.target_input)?;
    input(&mut c.extensions_input)?;

    nwg::TextInput::builder()
        .parent(&c.window)
        .font(Some(&c.font))
        .text(&app.delay_minutes().to_string())
        .limit(2)
        .flags(
            nwg::TextInputFlags::VISIBLE
                | nwg::TextInputFlags::NUMBER
                | nwg::TextInputFlags::TAB_STOP,
        )
        .build(&mut c.delay_input)?;

    let button = |text: &str, out: &mut nwg::Button| {
        nwg::Button::builder()
            .parent(&c.window)
            .text(text)
            .font(Some(&c.font))
            .build(out)
    };
    button("Browse...", &mut c.source_browse)?;
    button("Browse...", &mut c.target_browse)?;
    button("Add Rule", &mut c.add_button)?;
    button("Cancel", &mut c.cancel_button)?;
    button("Remove Selected", &mut c.remove_button)?;
    button("Save", &mut c.delay_save)?;
    button("AutoMove: ON", &mut c.auto_move_button)?;
    button("Autostart: OFF", &mut c.autostart_button)?;
    button("Move Now", &mut c.move_now_button)?;
    button("Test Run", &mut c.test_run_button)?;
    button("Show Waiting Files", &mut c.queue_button)?;
    c.cancel_button.set_visible(false);

    nwg::ListBox::builder()
        .parent(&c.window)
        .font(Some(&c.font))
        .build(&mut c.rule_list)?;

    nwg::TextBox::builder()
        .parent(&c.window)
        .font(Some(&c.log_font))
        .readonly(true)
        .limit(4_000_000)
        .flags(
            nwg::TextBoxFlags::VISIBLE
                | nwg::TextBoxFlags::VSCROLL
                | nwg::TextBoxFlags::AUTOVSCROLL
                | nwg::TextBoxFlags::TAB_STOP,
        )
        .build(&mut c.log_box)?;

    nwg::StatusBar::builder()
        .parent(&c.window)
        .font(Some(&c.font))
        .text(&format!(
            "Ready. Wait time: {} minute(s)",
            app.delay_minutes()
        ))
        .build(&mut c.status_bar)?;

    nwg::Notice::builder()
        .parent(&c.window)
        .build(&mut c.notice)?;

    nwg::FileDialog::builder()
        .title("Select Folder")
        .action(nwg::FileDialogAction::OpenDirectory)
        .build(&mut c.folder_dialog)?;

    build_tray_icon(&c, &mut c.tray.borrow_mut())?;

    nwg::Menu::builder()
        .popup(true)
        .parent(&c.window)
        .build(&mut c.tray_menu)?;
    nwg::MenuItem::builder()
        .text("Open")
        .parent(&c.tray_menu)
        .build(&mut c.tray_open)?;
    nwg::MenuItem::builder()
        .text("Quit")
        .parent(&c.tray_menu)
        .build(&mut c.tray_quit)?;

    Ok(c)
}

fn build_tray_icon(c: &Controls, tray: &mut nwg::TrayNotification) -> Result<(), nwg::NwgError> {
    // Dropping the previous icon removes it from the shell, which must happen before the new one is added
    *tray = nwg::TrayNotification::default();
    nwg::TrayNotification::builder()
        .parent(&c.window)
        .icon(Some(&c.tray_icon))
        .tip(Some("FileMover"))
        .build(tray)
}

/// Labeled frame around related controls, the native counterpart of a Tk LabelFrame.
/// It is a sibling of the controls it surrounds and is destroyed together with the window.
#[derive(Default)]
struct GroupBox {
    handle: nwg::ControlHandle,
}

impl GroupBox {
    fn create(parent: &nwg::Window, text: &str, font: &nwg::Font) -> Result<Self, nwg::NwgError> {
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | BS_GROUPBOX,
                0,
                0,
                10,
                10,
                hwnd_of(&parent.handle),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return Err(nwg::NwgError::control_create(
                "Failed to create group frame",
            ));
        }
        unsafe {
            SendMessageW(hwnd, WM_SETFONT, font.handle as usize, 1);
        }
        Ok(Self {
            handle: nwg::ControlHandle::Hwnd(hwnd),
        })
    }

    fn set_text(&self, text: &str) {
        unsafe {
            SetWindowTextW(hwnd_of(&self.handle), wide(text).as_ptr());
        }
    }
}

fn hwnd_of(handle: &nwg::ControlHandle) -> HWND {
    handle.hwnd().expect("control is a window")
}

/// Positions a control in logical pixels, scaled to the screen DPI.
fn place(handle: &nwg::ControlHandle, x: i32, y: i32, width: i32, height: i32) {
    let scale = nwg::scale_factor();
    let px = |value: i32| (f64::from(value) * scale).round() as i32;
    unsafe {
        SetWindowPos(
            hwnd_of(handle),
            std::ptr::null_mut(),
            px(x),
            px(y),
            px(width.max(1)),
            px(height.max(1)),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

unsafe fn window_text(hwnd: HWND) -> String {
    let mut buffer = [0u16; 64];
    let length =
        winapi::um::winuser::GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

impl Gui {
    /// Keyboard navigation follows the z-order, which does not match the creation order here.
    fn apply_tab_order(&self) {
        let c = &self.c;
        let order = [
            &c.source_input.handle,
            &c.source_browse.handle,
            &c.target_input.handle,
            &c.target_browse.handle,
            &c.extensions_input.handle,
            &c.add_button.handle,
            &c.cancel_button.handle,
            &c.remove_button.handle,
            &c.rule_list.handle,
            &c.delay_input.handle,
            &c.delay_save.handle,
            &c.auto_move_button.handle,
            &c.autostart_button.handle,
            &c.move_now_button.handle,
            &c.test_run_button.handle,
            &c.queue_button.handle,
            &c.log_box.handle,
            // The frames clip against everything above them, so they go below all controls
            &c.delay_group.handle,
            &c.rule_group.handle,
            &c.list_group.handle,
            &c.settings_group.handle,
            &c.log_group.handle,
        ];
        for handle in order {
            unsafe {
                SetWindowPos(
                    hwnd_of(handle),
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    fn layout(&self) {
        const MARGIN: i32 = 10;
        const PADDING: i32 = 12;
        const GROUP_TOP: i32 = 24;
        const GROUP_BOTTOM: i32 = 12;
        const GROUP_GAP: i32 = 6;
        const LABEL_WIDTH: i32 = 104;
        const SIDE_WIDTH: i32 = 190;
        const CONTROL_HEIGHT: i32 = 24;
        const BUTTON_HEIGHT: i32 = 28;
        const HINT_HEIGHT: i32 = 18;
        const DELAY_GROUP_HEIGHT: i32 = GROUP_TOP + BUTTON_HEIGHT + 10;
        const STATUS_HEIGHT: i32 = 24;

        let c = &self.c;
        let (width, height) = c.window.size();
        let (width, height) = (width as i32, height as i32);
        let group_width = width - 2 * MARGIN;
        let left = MARGIN + PADDING;
        let content_width = group_width - 2 * PADDING;
        let input_x = left + LABEL_WIDTH + 6;
        let side_x = (left + content_width - SIDE_WIDTH).max(input_x + 88);
        let input_width = side_x - 8 - input_x;

        let rule_height = GROUP_TOP + 3 * (CONTROL_HEIGHT + 6) + 2 + BUTTON_HEIGHT + GROUP_BOTTOM;
        let settings_height = GROUP_TOP + DELAY_GROUP_HEIGHT + 8 + BUTTON_HEIGHT + GROUP_BOTTOM;
        let list_frame = GROUP_TOP + 4 + HINT_HEIGHT + GROUP_BOTTOM - 4;
        let log_frame = GROUP_TOP + GROUP_BOTTOM;
        let fixed = 4
            + rule_height
            + settings_height
            + list_frame
            + log_frame
            + 3 * GROUP_GAP
            + 6
            + STATUS_HEIGHT;
        let flexible = height - fixed;
        let list_height = (flexible / 3).max(40);
        let log_height = (flexible - list_height).max(40);

        let mut top = 4;
        place(&c.rule_group.handle, MARGIN, top, group_width, rule_height);
        let mut y = top + GROUP_TOP;
        let rows = [
            (
                &c.source_label,
                &c.source_input,
                &c.source_browse.handle,
                90,
            ),
            (
                &c.target_label,
                &c.target_input,
                &c.target_browse.handle,
                90,
            ),
            (
                &c.extensions_label,
                &c.extensions_input,
                &c.extensions_hint.handle,
                SIDE_WIDTH,
            ),
        ];
        for (label, input, side, side_width) in rows {
            place(&label.handle, left, y, LABEL_WIDTH, CONTROL_HEIGHT);
            place(&input.handle, input_x, y, input_width, CONTROL_HEIGHT);
            place(side, side_x, y, side_width, CONTROL_HEIGHT);
            y += CONTROL_HEIGHT + 6;
        }
        y += 2;
        let mut x = input_x;
        place(&c.add_button.handle, x, y, 130, BUTTON_HEIGHT);
        x += 138;
        if self.editing_index.get().is_some() {
            place(&c.cancel_button.handle, x, y, 90, BUTTON_HEIGHT);
            x += 98;
        }
        place(&c.remove_button.handle, x, y, 130, BUTTON_HEIGHT);
        top += rule_height + GROUP_GAP;

        let list_group_height = list_frame + list_height;
        place(
            &c.list_group.handle,
            MARGIN,
            top,
            group_width,
            list_group_height,
        );
        y = top + GROUP_TOP;
        place(&c.rule_list.handle, left, y, content_width, list_height);
        y += list_height + 4;
        place(&c.list_hint.handle, left, y, content_width, HINT_HEIGHT);
        top += list_group_height + GROUP_GAP;

        place(
            &c.settings_group.handle,
            MARGIN,
            top,
            group_width,
            settings_height,
        );
        y = top + GROUP_TOP;
        place(&c.delay_group.handle, left, y, 210, DELAY_GROUP_HEIGHT);
        let row_y = y + GROUP_TOP - 2;
        let text_y = row_y + (BUTTON_HEIGHT - CONTROL_HEIGHT) / 2;
        place(&c.delay_input.handle, left + 10, text_y, 44, CONTROL_HEIGHT);
        place(&c.delay_unit.handle, left + 60, text_y, 54, CONTROL_HEIGHT);
        place(&c.delay_save.handle, left + 126, row_y, 72, BUTTON_HEIGHT);
        place(
            &c.auto_move_button.handle,
            left + 230,
            row_y,
            140,
            BUTTON_HEIGHT,
        );
        place(
            &c.autostart_button.handle,
            left + 378,
            row_y,
            140,
            BUTTON_HEIGHT,
        );
        y += DELAY_GROUP_HEIGHT + 8;
        place(&c.move_now_button.handle, left, y, 120, BUTTON_HEIGHT);
        place(&c.test_run_button.handle, left + 128, y, 120, BUTTON_HEIGHT);
        place(&c.queue_button.handle, left + 256, y, 156, BUTTON_HEIGHT);
        top += settings_height + GROUP_GAP;

        place(
            &c.log_group.handle,
            MARGIN,
            top,
            group_width,
            log_frame + log_height,
        );
        place(
            &c.log_box.handle,
            left,
            top + GROUP_TOP,
            content_width,
            log_height,
        );

        // The frames only draw their border, so stale pixels of the old layout have to be erased
        unsafe {
            RedrawWindow(
                hwnd_of(&c.window.handle),
                std::ptr::null(),
                std::ptr::null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    fn handle_event(&self, event: nwg::Event, data: &nwg::EventData, handle: nwg::ControlHandle) {
        use nwg::Event as E;
        let c = &self.c;

        match event {
            E::OnWindowClose if handle == c.window.handle => {
                // Closing only hides the window, the application keeps running in the tray
                if let nwg::EventData::OnWindowClose(close) = data {
                    close.close(false);
                }
                self.hide_window();
            }
            E::OnResize | E::OnWindowMaximize if handle == c.window.handle => {
                self.minimized.set(false);
                self.layout();
            }
            E::OnWindowMinimize if handle == c.window.handle => self.minimized.set(true),
            E::OnMinMaxInfo if handle == c.window.handle => {
                if let nwg::EventData::OnMinMaxInfo(info) = data {
                    info.set_min_size(WINDOW_SIZE.0 + 16, WINDOW_SIZE.1 + 39);
                }
            }
            E::OnButtonClick => self.handle_click(handle),
            E::OnListBoxDoubleClick if handle == c.rule_list.handle => self.edit_rule(),
            E::OnNotice if handle == c.notice.handle => self.drain_messages(),
            E::OnContextMenu if handle == c.tray.borrow().handle => {
                let (x, y) = nwg::GlobalCursor::position();
                c.tray_menu.popup(x, y);
            }
            E::OnMousePress(nwg::MousePressEvent::MousePressLeftUp)
                if handle == c.tray.borrow().handle =>
            {
                self.show_window();
            }
            E::OnMenuItemSelected if handle == c.tray_open.handle => self.show_window(),
            E::OnMenuItemSelected if handle == c.tray_quit.handle => self.quit(),
            _ => {}
        }
    }

    fn handle_click(&self, handle: nwg::ControlHandle) {
        let c = &self.c;
        if handle == c.source_browse.handle {
            self.select_folder(&c.source_input);
        } else if handle == c.target_browse.handle {
            self.select_folder(&c.target_input);
        } else if handle == c.add_button.handle {
            self.save_or_add_rule();
        } else if handle == c.cancel_button.handle {
            self.cancel_edit();
        } else if handle == c.remove_button.handle {
            self.remove_rule();
        } else if handle == c.delay_save.handle {
            self.update_delay();
        } else if handle == c.auto_move_button.handle {
            self.toggle_auto_move();
        } else if handle == c.autostart_button.handle {
            self.toggle_autostart();
        } else if handle == c.move_now_button.handle {
            self.start_move(false);
        } else if handle == c.test_run_button.handle {
            self.start_move(true);
        } else if handle == c.queue_button.handle {
            self.show_queue();
        }
    }

    fn set_status(&self, text: &str) {
        self.c.status_bar.set_text(0, text);
    }

    fn append_log(&self, message: &str) {
        let log_box = &self.c.log_box;
        if log_box.len() > LOG_TRIM_THRESHOLD {
            let text = log_box.text();
            let keep_from = text.len() / 2;
            let keep_from = text[keep_from..]
                .find('\n')
                .map_or(keep_from, |offset| keep_from + offset + 1);
            log_box.set_text(&text[keep_from..]);
        }

        let hwnd = hwnd_of(&log_box.handle);
        let line = wide(&format!("{message}\r\n"));
        let end = log_box.len() as usize;
        unsafe {
            SendMessageW(hwnd, EM_SETSEL as u32, end, end as isize);
            SendMessageW(hwnd, EM_REPLACESEL as u32, 0, line.as_ptr() as isize);
        }
        log_box.scroll_lastline();
    }

    fn drain_messages(&self) {
        while let Ok(message) = self.messages.try_recv() {
            match message {
                UiMessage::Log(text) => self.append_log(&text),
                UiMessage::MoveFinished { dry_run: true } => {
                    self.c.test_run_button.set_enabled(true);
                    self.set_status("Test run complete. Check Activity Log.");
                }
                UiMessage::MoveFinished { dry_run: false } => {
                    self.c.move_now_button.set_enabled(true);
                    self.set_status("Files moved immediately");
                }
            }
        }
    }

    fn select_folder(&self, input: &nwg::TextInput) {
        let dialog = &self.c.folder_dialog;
        let current = input.text();
        if Path::new(current.trim()).is_dir() {
            let _ = dialog.set_default_folder(current.trim());
        }
        if !dialog.run(Some(&self.c.window)) {
            return;
        }
        if let Ok(folder) = dialog.get_selected_item() {
            input.set_text(&folder.to_string_lossy());
        }
    }

    fn save_or_add_rule(&self) {
        let c = &self.c;
        let unquote = |text: String| text.trim().trim_matches(['\'', '"']).to_string();
        let source = unquote(c.source_input.text());
        let target = unquote(c.target_input.text());
        let extensions: Vec<String> = c
            .extensions_input
            .text()
            .split(',')
            .map(|ext| ext.trim().to_string())
            .filter(|ext| !ext.is_empty())
            .collect();

        if source.is_empty() || target.is_empty() || extensions.is_empty() {
            self.set_status("Please fill in all rule fields");
            return;
        }
        if is_same_folder(&source, &target) {
            self.set_status("Source folder and target folder cannot be identical");
            return;
        }
        if !Path::new(&source).exists() {
            self.set_status("Source folder does not exist");
            return;
        }

        let result = match self.editing_index.get() {
            Some(index) => self
                .app
                .update_rule(index, &source, &target, &extensions)
                .map(|()| {
                    self.cancel_edit();
                    format!("Updated rule: {source} -> {target}")
                }),
            None => self.app.add_rule(&source, &target, &extensions).map(|()| {
                c.target_input.set_text("");
                c.extensions_input.set_text("");
                format!("Rule added: {source} -> {target}")
            }),
        };

        match result {
            Ok(status) => {
                self.update_rule_list();
                self.set_status(&status);
            }
            Err(e) => self.set_status(&format!("Error saving rule: {e}")),
        }
    }

    /// Loads the selected rule into the form. The rule itself stays active until the edit is saved.
    fn edit_rule(&self) {
        let c = &self.c;
        let Some(index) = c.rule_list.selection() else {
            return;
        };
        let Some(rule) = self.app.get_rule(index) else {
            return;
        };

        self.editing_index.set(Some(index));
        c.source_input.set_text(&rule.source_folder);
        c.target_input.set_text(&rule.target_folder);
        c.extensions_input.set_text(&rule.extensions.join(", "));
        c.rule_group.set_text(&format!("Edit Rule {}", index + 1));
        c.add_button.set_text("Save Changes");
        c.cancel_button.set_visible(true);
        self.layout();
        self.set_status(&format!(
            "Editing Rule {}. Click Save Changes to apply.",
            index + 1
        ));
    }

    fn cancel_edit(&self) {
        let c = &self.c;
        self.editing_index.set(None);
        c.source_input.set_text("");
        c.target_input.set_text("");
        c.extensions_input.set_text("");
        c.rule_group.set_text("Add Rule");
        c.add_button.set_text("Add Rule");
        c.cancel_button.set_visible(false);
        self.layout();
        self.set_status("Editing cancelled");
    }

    fn remove_rule(&self) {
        let Some(index) = self.c.rule_list.selection() else {
            self.set_status("Please select a rule to remove");
            return;
        };

        match self.app.remove_rule(index) {
            Ok(_) => {
                match self.editing_index.get() {
                    Some(editing) if editing == index => self.cancel_edit(),
                    Some(editing) if editing > index => {
                        self.editing_index.set(Some(editing - 1));
                        self.c.rule_group.set_text(&format!("Edit Rule {editing}"));
                    }
                    _ => {}
                }
                self.update_rule_list();
                self.set_status("Rule removed");
            }
            Err(e) => self.set_status(&format!("Error removing rule: {e}")),
        }
    }

    /// Runs the move on a worker thread so the window stays responsive.
    fn start_move(&self, dry_run: bool) {
        if dry_run {
            self.set_status("Running test check without moving files...");
            self.c.test_run_button.set_enabled(false);
        } else {
            self.set_status("Moving matching files immediately...");
            self.c.move_now_button.set_enabled(false);
        }

        let app = Arc::clone(&self.app);
        let sender = self.sender.clone();
        thread::spawn(move || {
            app.move_now(dry_run);
            sender.send(UiMessage::MoveFinished { dry_run });
        });
    }

    fn update_delay(&self) {
        match self.c.delay_input.text().trim().parse::<u32>() {
            Ok(minutes) if (1..=60).contains(&minutes) => match self.app.update_delay(minutes) {
                Ok(()) => self.set_status(&format!("Wait time updated to {minutes} minute(s)")),
                Err(e) => self.set_status(&format!("Error updating delay: {e}")),
            },
            _ => self.set_status("Wait time must be between 1 and 60 minutes"),
        }
    }

    fn toggle_auto_move(&self) {
        match self.app.toggle_auto_move() {
            Ok(true) => self.set_status("Automatic file moving enabled"),
            Ok(false) => self.set_status("Automatic file moving paused"),
            Err(e) => self.set_status(&format!("Error toggling auto-move: {e}")),
        }
        self.update_auto_move_button();
    }

    fn toggle_autostart(&self) {
        if self.app.toggle_autostart() {
            self.set_status("Windows autostart enabled");
        } else {
            self.set_status("Windows autostart disabled");
        }
        self.update_autostart_button();
    }

    /// Paints the two toggle buttons in their state color. Every other control keeps the system look.
    fn draw_toggle_button(&self, lparam: LPARAM) -> Option<LRESULT> {
        let c = &self.c;
        let header = unsafe { &*(lparam as *const NMHDR) };
        if header.code != NM_CUSTOMDRAW {
            return None;
        }
        let (background, text_color) = if header.hwndFrom == hwnd_of(&c.auto_move_button.handle) {
            match self.auto_move_on.get() {
                true => (TOGGLE_ON, WHITE),
                false => (TOGGLE_PAUSED, WHITE),
            }
        } else if header.hwndFrom == hwnd_of(&c.autostart_button.handle) {
            match self.autostart_on.get() {
                true => (TOGGLE_ON, WHITE),
                false => (TOGGLE_OFF, BLACK),
            }
        } else {
            return None;
        };

        let draw = unsafe { &*(lparam as *const NMCUSTOMDRAW) };
        if draw.dwDrawStage != CDDS_PREPAINT {
            return None;
        }

        let fill = if draw.uItemState & CDIS_SELECTED != 0 {
            shade(background, -18)
        } else if draw.uItemState & CDIS_HOT != 0 {
            shade(background, 12)
        } else {
            background
        };
        let colorref = |(r, g, b): Rgb| RGB(r, g, b);
        let label = wide(&unsafe { window_text(header.hwndFrom) });

        unsafe {
            let mut rect: RECT = draw.rc;
            let border = CreateSolidBrush(colorref(shade(background, -30)));
            let brush = CreateSolidBrush(colorref(fill));
            FillRect(draw.hdc, &rect, brush);
            FrameRect(draw.hdc, &rect, border);
            DeleteObject(brush as _);
            DeleteObject(border as _);

            let font = SendMessageW(header.hwndFrom, WM_GETFONT, 0, 0);
            let previous_font = SelectObject(draw.hdc, font as _);
            SetBkMode(draw.hdc, TRANSPARENT as i32);
            SetTextColor(draw.hdc, colorref(text_color));
            DrawTextW(
                draw.hdc,
                label.as_ptr(),
                -1,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            SelectObject(draw.hdc, previous_font);

            if draw.uItemState & CDIS_FOCUS != 0 {
                InflateRect(&mut rect, -3, -3);
                DrawFocusRect(draw.hdc, &rect);
            }
        }
        Some(CDRF_SKIPDEFAULT as LRESULT)
    }

    fn update_auto_move_button(&self) {
        self.auto_move_on.set(self.app.is_auto_move_enabled());
        let state = if self.auto_move_on.get() { "ON" } else { "OFF" };
        self.c
            .auto_move_button
            .set_text(&format!("AutoMove: {state}"));
    }

    fn update_autostart_button(&self) {
        self.autostart_on.set(self.app.is_autostart_enabled());
        let state = if self.autostart_on.get() { "ON" } else { "OFF" };
        self.c
            .autostart_button
            .set_text(&format!("Autostart: {state}"));
    }

    fn show_queue(&self) {
        let queue = self.app.get_queue_status();
        if queue.is_empty() {
            self.append_log("Queue is currently empty.");
            return;
        }

        self.append_log("=== Files Waiting in Queue ===");
        for item in &queue {
            let retry_info = if item.retries > 0 {
                format!(", retry {}", item.retries)
            } else {
                String::new()
            };
            self.append_log(&format!(
                "  File: {} -> {} (in {}m {}s{retry_info})",
                item.filename,
                item.target_folder,
                item.remaining_seconds / 60,
                item.remaining_seconds % 60
            ));
        }
        self.append_log(&format!("Total: {} file(s) waiting", queue.len()));
    }

    fn update_rule_list(&self) {
        let items = self
            .app
            .get_all_rules()
            .iter()
            .enumerate()
            .map(|(i, rule)| {
                format!(
                    "Rule {}: {} -> {} ({})",
                    i + 1,
                    rule.source_folder,
                    rule.target_folder,
                    rule.extensions.join(", ")
                )
            })
            .collect();
        self.c.rule_list.set_collection(items);
    }

    fn show_window(&self) {
        let window = &self.c.window;
        window.set_visible(true);
        if self.minimized.get() {
            window.restore();
        }
        unsafe {
            SetForegroundWindow(hwnd_of(&window.handle));
        }
        self.update_autostart_button();
    }

    fn restore_tray_icon(&self) {
        // The hidden window can only be reached through the tray icon
        if let Ok(mut tray) = self.c.tray.try_borrow_mut() {
            let _ = build_tray_icon(&self.c, &mut tray);
        }
    }

    fn hide_window(&self) {
        self.c.window.set_visible(false);
    }

    fn quit(&self) {
        self.app.shutdown();
        self.c.tray.borrow().set_visibility(false);
        nwg::stop_thread_dispatch();
    }
}

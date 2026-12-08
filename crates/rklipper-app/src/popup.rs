//! GTK4 popup window.
//!
//! A borderless, always-visible-on-request popup with an instant search bar
//! and keyboard-first navigation, Klipper style. Every `ShowAtCursor` request
//! destroys the previous window and creates a fresh one. Positioning: on
//! plain X11 the daemon moves its own window to the clamped cursor position
//! (`x11_native`); under Wayland the GNOME Shell extension moves it
//! compositor-side (GTK4 has no client-side positioning API).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    ActionBar, Application, ApplicationWindow, Box as GtkBox, Button, EventControllerKey, Inhibit,
    Label, ListBox, ListBoxRow, Orientation, PropagationPhase, ScrolledWindow, SearchEntry,
};

use rklipper_core::actions::substitute;
use rklipper_core::{ActionSpec, Actions, Entry, Store};

/// Default CSS for the popup, loaded from a string so no external assets
/// are required.
const POPUP_CSS: &str = "
window {
    border-radius: 12px;
}
.rklipper-search {
    margin: 8px;
}
.rklipper-row {
    padding: 6px 10px;
}
.rklipper-row:selected {
    background-color: alpha(@accent_bg_color, 0.35);
}
.rklipper-pin {
    min-width: 22px;
}
.rklipper-text {
    padding: 2px 0;
}
.rklipper-actions {
    padding: 4px;
}
";

/// How many entries the popup lists per refresh.
const MAX_ROWS: u32 = 200;

/// Popup geometry, shared between the GTK builder and the native X11
/// positioning path.
const POPUP_W: i32 = 480;
/// Close requests for the Win+V toggle within this window after opening are
/// treated as accidental double-taps and ignored.
const TOGGLE_GUARD: Duration = Duration::from_millis(500);
const POPUP_H: i32 = 440;

/// Shared UI state, all accessed from the GTK main thread only.
struct UiState {
    store: Store,
    actions: Arc<Actions>,
    app: Application,
    window: RefCell<Option<ApplicationWindow>>,
    search: RefCell<Option<SearchEntry>>,
    list: RefCell<Option<ListBox>>,
    action_bar: RefCell<Option<ActionBar>>,
    /// Buttons we packed into the action bar. GtkActionBar's own first
    /// child is an internal revealer, so it cannot be iterated to clear it;
    /// the packed buttons must be removed by reference.
    action_buttons: RefCell<Vec<Button>>,
    /// Snapshot of the entries currently displayed; row index indexes this.
    entries: RefCell<Vec<Entry>>,
    /// The X window that had keyboard focus when the popup was opened —
    /// Enter pastes the selected entry straight into it (Win+V behaviour).
    paste_target: RefCell<Option<u32>>,
    /// When the popup was last opened. Guards the Win+V toggle: a habitual
    /// double-tap of the hotkey must not close the popup the instant it
    /// opens (learned from the pre-0.2.2 double-press behaviour).
    opened_at: RefCell<Option<Instant>>,
}

impl UiState {
    fn new(store: Store, actions: Arc<Actions>, app: Application) -> Rc<Self> {
        Rc::new(Self {
            store,
            actions,
            app,
            window: RefCell::new(None),
            search: RefCell::new(None),
            list: RefCell::new(None),
            action_bar: RefCell::new(None),
            action_buttons: RefCell::new(Vec::new()),
            entries: RefCell::new(Vec::new()),
            paste_target: RefCell::new(None),
            opened_at: RefCell::new(None),
        })
    }

    /// Current search filter text.
    fn query(&self) -> String {
        self.search
            .borrow()
            .as_ref()
            .map(|s| s.text().to_string())
            .unwrap_or_default()
    }

    /// The currently selected entry, if any.
    fn selected(&self) -> Option<Entry> {
        let list = self.list.borrow().clone()?;
        let index = list.selected_row()?.index();
        self.entries.borrow().get(index as usize).cloned()
    }
}

/// Entry point for the GUI build: serves the D-Bus manager on a background
/// thread and runs the GTK main loop.
pub fn run(store: Store, actions: Arc<Actions>) -> Result<(), Box<dyn std::error::Error>> {
    glib::set_prgname(Some("rklipper"));
    glib::set_application_name("rklipper");

    let app = Application::builder()
        // Distinct from the zbus bus name `org.rklipper` so GApplication's
        // own session-bus registration can never collide with the service.
        .application_id("org.rklipper.App")
        .build();

    let (show_tx, mut show_rx) = tokio::sync::mpsc::unbounded_channel::<(i32, i32)>();

    // Native X11 clipboard watch and hotkey — on a plain X11 session the
    // daemon needs no GNOME Shell extension at all. (The hotkey hook clones
    // the sender before the D-Bus thread below takes ownership of it.)
    #[cfg(feature = "x11")]
    if crate::x11_native::session_is_x11() {
        crate::x11_native::spawn_watch(store.clone());
        let hotkey_tx = show_tx.clone();
        let hotkey: crate::dbus_service::ShowHook = Arc::new(move |x: i32, y: i32| {
            eprintln!("rklipper: hotkey <Super>v show at ({x}, {y})");
            let _ = hotkey_tx.send((x, y));
        });
        crate::x11_native::spawn_hotkey(hotkey);
    }

    // D-Bus service on its own tokio runtime.
    let dbus_store = store.clone();
    let dbus_actions = Arc::clone(&actions);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let hook: crate::dbus_service::ShowHook = Arc::new(move |x: i32, y: i32| {
                let _ = show_tx.send((x, y));
            });
            match crate::dbus_service::serve(
                dbus_store,
                dbus_actions,
                hook,
                crate::dbus_service::BUS_NAME,
            )
            .await
            {
                // Dropping the connection releases the bus name, so park
                // this thread forever while the connection stays alive.
                Ok(_conn) => std::future::pending::<()>().await,
                Err(err) => eprintln!("rklipper: D-Bus service failed: {err}"),
            }
        });
    });

    let ui = UiState::new(store, actions, app.clone());

    // Popup show requests arrive from the D-Bus thread; forward them into
    // the GTK main loop.
    let ui_for_show = Rc::clone(&ui);
    glib::MainContext::default().spawn_local(async move {
        // Coalesce duplicate show deliveries (hotkey auto-repeat, both grab
        // sources firing for one press): requests closer than 150 ms are one.
        let mut last_request: Option<Instant> = None;
        while let Some((x, y)) = show_rx.recv().await {
            let now = Instant::now();
            if last_request
                .map(|t| now.duration_since(t) < Duration::from_millis(150))
                .unwrap_or(false)
            {
                continue;
            }
            last_request = Some(now);
            // Win+V toggle: when the popup is already on screen the hotkey
            // dismisses it instead of re-anchoring it. But a habitual
            // double-tap must not close the popup the instant it opens, so
            // close requests are ignored within the toggle guard window.
            if let Some(win) = ui_for_show.window.borrow().as_ref() {
                if win.is_visible() {
                    let can_toggle = ui_for_show
                        .opened_at
                        .borrow()
                        .map(|t| t.elapsed() >= TOGGLE_GUARD)
                        .unwrap_or(true);
                    if can_toggle {
                        win.hide();
                    }
                    continue;
                }
            }
            open_popup(&ui_for_show);
            // On plain X11 the daemon positions its own popup; on Wayland
            // the shell extension does it compositor-side. The move runs on
            // its own thread so the GTK loop (which maps the window) is
            // never blocked.
            #[cfg(feature = "x11")]
            if crate::x11_native::session_is_x11() {
                std::thread::spawn(move || {
                    crate::x11_native::position_popup(x, y, POPUP_W, POPUP_H);
                });
            }
            #[cfg(not(feature = "x11"))]
            let _ = (x, y);
        }
    });

    // Windows are created on demand by `open_popup`; activate marks the
    // application as started. GTK is only initialized inside `run()`, so
    // CSS must be loaded here (activate) — not before.
    app.connect_activate(|_app| {
        load_css();
    });

    // With no window registered yet, GtkApplication would exit right after
    // activation; hold the application so the daemon (and its D-Bus
    // service) stays alive until the first ShowAtCursor arrives. The guard
    // releases the hold when dropped, so it must live until run() returns.
    let _hold = app.hold();
    let _ = app.run();
    Ok(())
}

fn load_css() {
    let provider = gtk4::CssProvider::new();
    provider.load_from_data(POPUP_CSS);
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

/// Create (or recreate) the popup window and show it. Called on every
/// `ShowAtCursor`; a fresh window makes the Shell extension's
/// `window-created` hook fire so the popup is moved to the cursor.
fn open_popup(ui: &Rc<UiState>) {
    if let Some(old) = ui.window.borrow_mut().take() {
        old.destroy();
    }
    *ui.opened_at.borrow_mut() = Some(Instant::now());

    // Remember where the user came from before the popup takes focus, so
    // Enter can paste into that field (X11 only; the extension handles
    // positioning only on Wayland, where this path is not used).
    #[cfg(feature = "x11")]
    if crate::x11_native::session_is_x11() {
        let target = crate::x11_native::focused_window()
            .filter(|w| !crate::x11_native::window_is_rklipper(*w));
        *ui.paste_target.borrow_mut() = target;
    }

    let window = ApplicationWindow::builder()
        .application(&ui.app)
        .title("rklipper")
        .decorated(false)
        .resizable(false)
        .default_width(POPUP_W)
        .default_height(POPUP_H)
        .hide_on_close(true)
        .build();

    // Super+v while the popup is focused must close it, not type "v" into
    // the search box: with focus on the popup the key never reaches the
    // daemon's global grab, so GTK would see a plain "v". Capture it before
    // the search entry can insert it.
    {
        let ui_hotkey = Rc::clone(ui);
        let hotkey = EventControllerKey::new();
        hotkey.set_propagation_phase(PropagationPhase::Capture);
        hotkey.connect_key_pressed(move |_ctrl, keyval, _keycode, state| {
            let super_held = state.contains(gdk::ModifierType::SUPER_MASK);
            if super_held && (keyval == gdk::Key::v || keyval == gdk::Key::V) {
                let can_toggle = ui_hotkey
                    .opened_at
                    .borrow()
                    .map(|t| t.elapsed() >= TOGGLE_GUARD)
                    .unwrap_or(true);
                if can_toggle {
                    if let Some(win) = ui_hotkey.window.borrow().as_ref() {
                        win.hide();
                    }
                }
                Inhibit(true)
            } else {
                Inhibit(false)
            }
        });
        window.add_controller(hotkey);
    }

    let vbox = GtkBox::new(Orientation::Vertical, 0);

    let search = SearchEntry::new();
    search.add_css_class("rklipper-search");

    // Arrow keys and Enter must work even while the search entry is focused:
    // GtkText consumes them in the bubble phase (arrows move its cursor,
    // Enter triggers its activate), so intercept in capture. Without this,
    // the natural type-filter-then-Enter flow and arrows-then-Enter both
    // dead-end in the text widget.
    {
        let ui_ref = Rc::clone(ui);
        let nav = EventControllerKey::new();
        nav.set_propagation_phase(PropagationPhase::Capture);
        nav.connect_key_pressed(move |_ctrl, keyval, _keycode, _state| match keyval {
            gdk::Key::Up | gdk::Key::KP_Up => Inhibit(move_selection(&ui_ref, -1)),
            gdk::Key::Down | gdk::Key::KP_Down => Inhibit(move_selection(&ui_ref, 1)),
            gdk::Key::Return | gdk::Key::KP_Enter => {
                if let Some(entry) = ui_ref.selected() {
                    copy_and_hide(&ui_ref, &entry);
                }
                Inhibit(true)
            }
            _ => Inhibit(false),
        });
        search.add_controller(nav);
    }

    vbox.append(&search);

    let list = ListBox::new();
    list.set_selection_mode(gtk4::SelectionMode::Single);
    list.set_activate_on_single_click(false);

    let scrolled = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .child(&list)
        .vexpand(true)
        .build();
    vbox.append(&scrolled);

    let action_bar = ActionBar::new();
    action_bar.set_revealed(false);
    action_bar.add_css_class("rklipper-actions");
    vbox.append(&action_bar);

    window.set_child(Some(&vbox));

    // Live search filtering.
    {
        let ui_ref = Rc::clone(ui);
        search.connect_search_changed(move |_| refresh_list(&ui_ref));
    }
    // Escape clears/dismisses (SearchEntry emits stop-search for Escape).
    {
        let window_for_stop = window.clone();
        search.connect_stop_search(move |_| window_for_stop.hide());
    }

    // Selection drives the Klipper action bar.
    {
        let ui_ref = Rc::clone(ui);
        list.connect_row_selected(move |_, _| update_action_bar(&ui_ref));
    }
    // Double-click / Enter on a row copies it.
    {
        let ui_ref = Rc::clone(ui);
        list.connect_row_activated(move |_, row| {
            activate_row(&ui_ref, row);
        });
    }

    // Global keyboard navigation.
    let controller = EventControllerKey::new();
    controller.set_propagation_phase(PropagationPhase::Bubble);
    {
        let ui_ref = Rc::clone(ui);
        controller.connect_key_pressed(move |_ctrl, keyval, _keycode, state| {
            handle_key(&ui_ref, keyval, state)
        });
    }
    window.add_controller(controller);

    *ui.window.borrow_mut() = Some(window.clone());
    *ui.search.borrow_mut() = Some(search.clone());
    *ui.list.borrow_mut() = Some(list.clone());
    *ui.action_bar.borrow_mut() = Some(action_bar);
    // The old action buttons belonged to the destroyed window.
    ui.action_buttons.borrow_mut().clear();

    refresh_list(ui);
    window.present();
    search.grab_focus();
}

/// Re-query the store and rebuild the list rows.
fn refresh_list(ui: &Rc<UiState>) {
    let list = match ui.list.borrow().clone() {
        Some(list) => list,
        None => return,
    };

    let query = ui.query();
    let entries = match ui.store.history(&query, MAX_ROWS) {
        Ok(entries) => entries,
        Err(err) => {
            eprintln!("rklipper: history query failed: {err}");
            Vec::new()
        }
    };

    while let Some(child) = list.first_child() {
        list.remove(&child);
    }

    for entry in &entries {
        list.append(&build_row(entry));
    }

    *ui.entries.borrow_mut() = entries;

    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
    } else {
        update_action_bar(ui);
    }
}

/// Build the row widget for one history entry.
fn build_row(entry: &Entry) -> ListBoxRow {
    let row = ListBoxRow::new();
    row.add_css_class("rklipper-row");

    let hbox = GtkBox::new(Orientation::Horizontal, 6);

    let pin = Label::new(Some(if entry.pinned { "📌" } else { "" }));
    pin.add_css_class("rklipper-pin");
    hbox.append(&pin);

    let text = Label::new(Some(&entry.text));
    text.add_css_class("rklipper-text");
    text.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    text.set_max_width_chars(48);
    text.set_single_line_mode(true);
    hbox.append(&text);

    row.set_child(Some(&hbox));
    row
}

/// Rebuild the action bar for the currently selected row: it is revealed
/// only when the entry matches at least one regex action rule.
fn update_action_bar(ui: &Rc<UiState>) {
    let bar = match ui.action_bar.borrow().clone() {
        Some(bar) => bar,
        None => return,
    };

    // Remove only the buttons we packed — GtkActionBar's first child is an
    // internal revealer and rejecting it would loop forever.
    for button in ui.action_buttons.borrow_mut().drain(..) {
        bar.remove(&button);
    }

    let entry = match ui.selected() {
        Some(entry) => entry,
        None => {
            bar.set_revealed(false);
            return;
        }
    };

    let specs: Vec<ActionSpec> = ui.actions.matches(&entry.text);
    if specs.is_empty() {
        bar.set_revealed(false);
        return;
    }

    for spec in specs {
        let command = substitute(&spec.command, &entry.text);
        let window = ui.window.borrow().clone();
        let button = Button::with_label(&spec.description);
        button.connect_clicked(move |_| {
            run_command(&command);
            if let Some(window) = &window {
                window.hide();
            }
        });
        bar.pack_start(&button);
        ui.action_buttons.borrow_mut().push(button);
    }

    bar.set_revealed(true);
}

/// Execute an action command in the user's shell, detached.
fn run_command(command: &str) {
    match std::process::Command::new("sh")
        .arg("-c")
        .arg(command)
        .spawn()
    {
        Ok(mut child) => {
            // Reap the child so it doesn't linger as a zombie.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(err) => eprintln!("rklipper: failed to run action '{command}': {err}"),
    }
}

/// Copy the selected entry to the clipboard and dismiss the popup.
fn activate_row(ui: &Rc<UiState>, row: &ListBoxRow) {
    let index = row.index();
    let entry = match ui.entries.borrow().get(index as usize) {
        Some(entry) => entry.clone(),
        None => return,
    };
    copy_and_hide(ui, &entry);
}

fn copy_and_hide(ui: &Rc<UiState>, entry: &Entry) {
    if let Some(window) = ui.window.borrow().as_ref() {
        window.clipboard().set_text(&entry.text);
        window.hide();
    }
    // Klipper/Win+V behaviour: Enter pastes the selected entry straight into
    // the field the user came from. The thread gives the popup's unmap and
    // the clipboard ownership transfer a beat to settle first.
    #[cfg(feature = "x11")]
    if crate::x11_native::session_is_x11() {
        if let Some(target) = ui.paste_target.borrow().as_ref() {
            crate::x11_native::paste_to_window(*target);
        }
    }
}

/// Handle a key press on the popup window. Returns `Inhibit(true)` when the
/// key was consumed.
fn handle_key(ui: &Rc<UiState>, keyval: gdk::Key, state: gdk::ModifierType) -> Inhibit {
    use gdk::Key;

    match keyval {
        Key::Up | Key::KP_Up => Inhibit(move_selection(ui, -1)),
        Key::Down | Key::KP_Down => Inhibit(move_selection(ui, 1)),
        Key::Return | Key::KP_Enter => {
            if let Some(entry) = ui.selected() {
                copy_and_hide(ui, &entry);
            }
            Inhibit(true)
        }
        Key::Escape => {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.hide();
            }
            Inhibit(true)
        }
        Key::Delete if state.contains(gdk::ModifierType::CONTROL_MASK) || state.is_empty() => {
            if let Some(entry) = ui.selected() {
                let _ = ui.store.delete(entry.id);
                refresh_list(ui);
            }
            Inhibit(true)
        }
        Key::p if state.contains(gdk::ModifierType::CONTROL_MASK) => {
            if let Some(entry) = ui.selected() {
                let _ = ui.store.toggle_pin(entry.id);
                refresh_list_and_restore(ui, &entry.text);
            }
            Inhibit(true)
        }
        _ => Inhibit(false),
    }
}

/// Move the list selection by `delta` rows, scrolling it into view while
/// keeping keyboard focus on the search entry.
fn move_selection(ui: &Rc<UiState>, delta: i32) -> bool {
    let list = match ui.list.borrow().clone() {
        Some(list) => list,
        None => return false,
    };
    let count = ui.entries.borrow().len() as i32;
    if count == 0 {
        return false;
    }

    let current = list.selected_row().map(|row| row.index()).unwrap_or(0);
    let next = (current + delta).clamp(0, count - 1);

    if let Some(row) = list.row_at_index(next) {
        // GTK4's grab_focus() on a ListBoxRow moves focus without selecting;
        // select explicitly so the highlight and the action bar follow.
        list.select_row(Some(&row));
        row.grab_focus(); // scroll the newly selected row into view
        if let Some(search) = ui.search.borrow().as_ref() {
            search.grab_focus(); // hand focus back so typing keeps working
        }
    }
    true
}

/// Refresh the list after a pin toggle and try to keep the entry with
/// `text` selected.
fn refresh_list_and_restore(ui: &Rc<UiState>, text: &str) {
    refresh_list(ui);
    let list = match ui.list.borrow().clone() {
        Some(list) => list,
        None => return,
    };
    let entries = ui.entries.borrow();
    if let Some(pos) = entries.iter().position(|e| e.text == text) {
        if let Some(row) = list.row_at_index(pos as i32) {
            list.select_row(Some(&row));
        }
    }
}

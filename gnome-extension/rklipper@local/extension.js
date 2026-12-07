// rklipper Bridge — GNOME Shell extension (GNOME 42+).
//
// Responsibilities:
//   * watch the clipboard and forward new text to org.rklipper.Manager
//     (RecordEntry) over the session bus;
//   * register the <Super>v keybinding and a top-bar indicator;
//   * on trigger, read the exact pointer position (global.get_pointer()),
//     call ShowAtCursor(x, y) and move the freshly created rklipper window
//     to those (clamped) coordinates — required because Wayland clients
//     cannot position themselves.
//
// The extension imports 'imports.gi.*' / 'imports.misc.*' which only exist
// inside GNOME Shell's GJS; plain `node --check` syntax validation works
// because the file uses no GJS-specific syntax.

'use strict';

const { Gio, GLib, Meta, Shell, St } = imports.gi;

const ExtensionUtils = imports.misc.extensionUtils;
const Main = imports.ui.main;

const INDICATOR_ICON = 'edit-paste-symbolic';

// Match the rklipper window: X11 WM_CLASS is "rklipper" (from the prgname)
// and the Wayland app_id is "org.rklipper.App"; both contain "rklipper".
const WINDOW_MATCH = 'rklipper';

class Extension {
    constructor() {
        this._proxy = null;
        this._indicator = null;
        this._keybinding = null;
        this._selectionId = 0;
        this._windowCreatedId = 0;
        this._pendingPosition = null;
        this._lastText = null;
        this._debounceId = 0;
    }

    enable() {
        this._settings = ExtensionUtils.getSettings('org.gnome.shell.extensions.rklipper');

        this._proxy = new Gio.DBusProxy({
            g_connection: Gio.DBus.session,
            g_interface_name: 'org.rklipper.Manager',
            g_name: 'org.rklipper',
            g_object_path: '/org/rklipper/Manager',
            g_flags: Gio.DBusProxyFlags.NONE,
        });
        this._proxy.init_async(GLib.PRIORITY_DEFAULT, null, null);

        this._addIndicator();
        this._addKeybinding();
        this._watchClipboard();
        this._watchWindows();
    }

    disable() {
        if (this._debounceId) {
            GLib.source_remove(this._debounceId);
            this._debounceId = 0;
        }
        if (this._selectionId) {
            global.display.get_selection().disconnect(this._selectionId);
            this._selectionId = 0;
        }
        if (this._windowCreatedId) {
            global.display.disconnect(this._windowCreatedId);
            this._windowCreatedId = 0;
        }
        this._removeKeybinding();
        this._removeIndicator();
        this._proxy = null;
        this._settings = null;
        this._pendingPosition = null;
        this._lastText = null;
    }

    // --- top bar indicator -------------------------------------------------

    _addIndicator() {
        this._indicator = new St.Bin({
            style_class: 'panel-button rklipper-indicator',
            reactive: true,
            can_focus: true,
            track_hover: true,
        });
        const icon = new St.Icon({
            icon_name: INDICATOR_ICON,
            style_class: 'system-status-icon',
        });
        this._indicator.set_child(icon);
        this._indicator.connect('button-press-event', () => this._showAtPointer());
        Main.panel.addToStatusArea('rklipper', this._indicator);
    }

    _removeIndicator() {
        if (this._indicator) {
            this._indicator.destroy();
            this._indicator = null;
        }
    }

    // --- keybinding ---------------------------------------------------------

    _addKeybinding() {
        this._keybinding = 'show-history';
        Main.wm.addKeybinding(
            this._keybinding,
            this._settings,
            Meta.KeyBindingFlags.NONE,
            Shell.ActionMode.ALL,
            () => this._showAtPointer()
        );
    }

    _removeKeybinding() {
        if (this._keybinding) {
            Main.wm.removeKeybinding(this._keybinding);
            this._keybinding = null;
        }
    }

    // --- clipboard monitoring ------------------------------------------------

    _watchClipboard() {
        // GNOME 42 moved clipboard tracking to Meta.Selection; St.Clipboard
        // remains the way to read the text.
        const selection = global.display.get_selection();
        this._selectionId = selection.connect('owner-changed',
            (sel, selectionType, selectionSource) => {
                if (selectionType !== Meta.SelectionType.SELECTION_CLIPBOARD)
                    return;
                if (!selectionSource)
                    return; // clipboard cleared — keep history
                this._scheduleRead();
            });
    }

    _scheduleRead() {
        // Debounce bursts (e.g. a file manager copying many items).
        if (this._debounceId)
            GLib.source_remove(this._debounceId);
        this._debounceId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 150, () => {
            this._debounceId = 0;
            this._readClipboard();
            return GLib.SOURCE_REMOVE;
        });
    }

    _readClipboard() {
        const clipboard = St.Clipboard.get_default(global.display);
        clipboard.get_text(St.ClipboardType.CLIPBOARD, (clip, text) => {
            if (!text || !text.length)
                return;
            if (text === this._lastText)
                return; // unchanged
            this._lastText = text;
            this._callRecordEntry(text);
        });
    }

    // --- popup positioning ----------------------------------------------------

    _showAtPointer() {
        const [x, y, _mods] = global.get_pointer();
        this._pendingPosition = { x, y };
        this._callShowAtCursor(x, y);
    }

    _watchWindows() {
        this._windowCreatedId = global.display.connect('window-created',
            (_display, metaWindow) => this._onWindowCreated(metaWindow));
    }

    _onWindowCreated(metaWindow) {
        if (!this._pendingPosition)
            return;
        const wmClass = metaWindow.get_wm_class() || '';
        const sandboxedAppId = metaWindow.get_gtk_application_id
            ? metaWindow.get_gtk_application_id() : null;
        if (!wmClass.includes(WINDOW_MATCH) &&
            !(sandboxedAppId && String(sandboxedAppId).includes(WINDOW_MATCH)))
            return;

        const pos = this._pendingPosition;
        this._pendingPosition = null;
        this._moveWindow(metaWindow, pos.x, pos.y);

        // Re-assert on map in case the compositor placed it late.
        const mapId = metaWindow.connect('map', () => {
            metaWindow.disconnect(mapId);
            this._moveWindow(metaWindow, pos.x, pos.y);
        });
    }

    _moveWindow(metaWindow, x, y) {
        // Clamp against the work area of the monitor the pointer is on so
        // the popup never renders off-screen (mirrors rklipper-core's
        // clamp_to_monitor, which the app also applies to its own size).
        const workspace = metaWindow.get_workspace();
        const monitorIndex = global.display.get_monitor_at_point(x, y);
        const area = workspace.get_work_area_for_monitor(monitorIndex);

        let px = x;
        let py = y;
        if (area) {
            const width = metaWindow.get_frame_rect().width;
            const height = metaWindow.get_frame_rect().height;
            if (px + width > area.x + area.width)
                px = area.x + area.width - width;
            if (py + height > area.y + area.height)
                py = area.y + area.height - height;
            if (px < area.x)
                px = area.x;
            if (py < area.y)
                py = area.y;
        }

        metaWindow.move_frame(false, px, py);
        metaWindow.focus(global.get_current_time());
    }

    // --- D-Bus calls ------------------------------------------------------------

    _callRecordEntry(text) {
        if (!this._proxy)
            return;
        this._proxy.call(
            'RecordEntry',
            new GLib.Variant('(ss)', [text, 'text/plain']),
            Gio.DBusCallFlags.NONE,
            -1,
            null,
            (proxy, result) => {
                try {
                    proxy.call_finish(result);
                } catch (err) {
                    log(`rklipper: RecordEntry failed: ${err}`);
                }
            });
    }

    _callShowAtCursor(x, y) {
        if (!this._proxy)
            return;
        this._proxy.call(
            'ShowAtCursor',
            new GLib.Variant('(ii)', [x, y]),
            Gio.DBusCallFlags.NONE,
            -1,
            null,
            (proxy, result) => {
                try {
                    proxy.call_finish(result);
                } catch (err) {
                    log(`rklipper: ShowAtCursor failed: ${err}`);
                }
            });
    }
}

function init() {
    // Metadata/schema wiring handled by ExtensionUtils at enable().
}

let _extension = null;

function enable() {
    _extension = new Extension();
    _extension.enable();
}

function disable() {
    if (_extension) {
        _extension.disable();
        _extension = null;
    }
}

// Keybard Overlay Focus (GNOME 45 and later).
//
// Tells Keybard Overlay which window is in front, so a Svalboard's App Layers can follow it:
// GNOME on Wayland gives other programs no way to ask. It shares the front window's app ID,
// title, process ID and a window number on the session bus, and nothing else: no window
// contents, no keyboard, no network, nothing stored.
//
// The 42-44 copy (../../42/) has the same Focus class: keep the part between the two
// "shared" lines identical in both (tests/test_gnome.py checks it).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Shell from 'gi://Shell';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

// ---- shared with ../../42/keybard-overlay-focus@svalboard.com/extension.js
const NAME = 'com.svalboard.KeybardOverlay.Focus';
const PATH = '/com/svalboard/KeybardOverlay/Focus';
// Raised only when a reply or signal changes in a way an older Overlay can't read.
const INTERFACE_VERSION = 1;

const XML = `<node>
  <interface name="com.svalboard.KeybardOverlay.Focus">
    <method name="GetFocus">
      <arg name="focus" type="a{sv}" direction="out"/>
    </method>
    <signal name="FocusChanged">
      <arg name="focus" type="a{sv}"/>
    </signal>
    <property name="InterfaceVersion" type="u" access="read"/>
  </interface>
</node>`;

// The window in front, on the session bus: GetFocus() and a FocusChanged signal when another
// window comes to the front or its title or app ID changes. An empty reply: no window in front.
class Focus {
    constructor() {
        this._window = null;
        this._windowSignals = [];
        this._dbus = Gio.DBusExportedObject.wrapJSObject(XML, this);
        this._dbus.export(Gio.DBus.session, PATH);
        this._name = Gio.bus_own_name_on_connection(Gio.DBus.session, NAME,
            Gio.BusNameOwnerFlags.NONE, null, null);
        this._focusSignal = global.display.connect('notify::focus-window', () => this._follow());
        this._follow();
    }

    get InterfaceVersion() {
        return INTERFACE_VERSION;
    }

    GetFocus() {
        return this._describe();
    }

    _describe() {
        const window = this._window;
        if (!window)
            return {};
        const app = Shell.WindowTracker.get_default().get_window_app(window);
        return {
            // The Wayland app_id, or the X11 WM_CLASS class for an XWayland window.
            wm_class: new GLib.Variant('s', window.get_wm_class() ?? ''),
            // The app's .desktop file ID ("org.gnome.TextEditor.desktop"), when GNOME knows it.
            app_id: new GLib.Variant('s', app?.get_id() ?? ''),
            app_name: new GLib.Variant('s', app?.get_name() ?? ''),
            title: new GLib.Variant('s', window.get_title() ?? ''),
            pid: new GLib.Variant('u', Math.max(window.get_pid(), 0)),
            window: new GLib.Variant('t', window.get_id()),
        };
    }

    _follow() {
        const window = global.display.focus_window;
        if (window === this._window)
            return;
        this._unwatch();
        this._window = window;
        if (window) {
            this._windowSignals = [
                window.connect('notify::title', () => this._emit()),
                window.connect('notify::wm-class', () => this._emit()),
                window.connect('unmanaged', () => {
                    this._unwatch();
                    this._window = null;
                    this._emit();
                }),
            ];
        }
        this._emit();
    }

    _unwatch() {
        for (const id of this._windowSignals)
            this._window?.disconnect(id);
        this._windowSignals = [];
    }

    _emit() {
        this._dbus.emit_signal('FocusChanged', new GLib.Variant('(a{sv})', [this._describe()]));
    }

    destroy() {
        global.display.disconnect(this._focusSignal);
        this._unwatch();
        this._window = null;
        Gio.bus_unown_name(this._name);
        this._dbus.unexport();
    }
}
// ---- shared

export default class KeybardOverlayFocus extends Extension {
    enable() {
        this._focus = new Focus();
    }

    disable() {
        this._focus?.destroy();
        this._focus = null;
    }
}

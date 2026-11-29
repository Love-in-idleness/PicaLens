// SPDX-License-Identifier: GPL-2.0-or-later
const Clutter = imports.gi.Clutter;
const Gio = imports.gi.Gio;
const GLib = imports.gi.GLib;
const Meta = imports.gi.Meta;
const St = imports.gi.St;

const Main = imports.ui.main;
const ModalDialog = imports.ui.modalDialog;

const APP = 'io.github.LoveInIdleness.PicaLens';
const OBJECT = '/io/github/LoveInIdleness/PicaLens/Cinnamon';
const LAYOUTS = ['fit', 'fill', 'stretch'];
const INTERFACE = `<node>
  <interface name="${APP}.Cinnamon1">
    <method name="GetLayouts"><arg type="as" direction="out"/></method>
    <method name="GetActiveAppId"><arg type="s" direction="out"/></method>
    <method name="Start">
      <arg name="layout" type="s" direction="in"/>
      <arg name="labels" type="a{ss}" direction="in"/>
      <arg name="error" type="s" direction="out"/>
    </method>
    <method name="StartActive">
      <arg name="layout" type="s" direction="in"/>
      <arg name="error" type="s" direction="out"/>
    </method>
    <method name="StartWithOptions">
      <arg name="options" type="a{sv}" direction="in"/>
      <arg name="labels" type="a{ss}" direction="in"/>
      <arg name="error" type="s" direction="out"/>
    </method>
    <method name="StartActiveWithOptions">
      <arg name="options" type="a{sv}" direction="in"/>
      <arg name="error" type="s" direction="out"/>
    </method>
    <method name="Stop"/>
    <signal name="Finished"><arg name="reason" type="s"/></signal>
  </interface>
</node>`;

let instance = null;

function isWaylandSession() {
    if (typeof Meta.is_wayland_compositor === 'function')
        return Meta.is_wayland_compositor();
    return GLib.getenv('XDG_SESSION_TYPE') === 'wayland';
}

function getWorkspaceManager() {
    return global.workspace_manager || global.screen;
}

function getActiveWorkspace() {
    const manager = getWorkspaceManager();
    return manager ? manager.get_active_workspace() : null;
}

function clampInt(value, max) {
    const number = typeof value === 'number' && Number.isFinite(value) ? Math.trunc(value) : 0;
    return Math.max(0, Math.min(max, number));
}

function parseOptions(raw) {
    const get = key => {
        const entry = raw ? raw[key] : undefined;
        return entry instanceof GLib.Variant ? entry.deep_unpack() : entry;
    };
    return {
        layout: typeof get('layout') === 'string' ? get('layout') : 'fit',
        crop: {
            left: clampInt(get('cropLeft'), 4096),
            top: clampInt(get('cropTop'), 4096),
            right: clampInt(get('cropRight'), 4096),
            bottom: clampInt(get('cropBottom'), 4096),
        },
        hideCursorMs: clampInt(get('hideCursorMs'), 60000),
    };
}

function windowAppId(win) {
    const gtkId = typeof win.get_gtk_application_id === 'function' ? win.get_gtk_application_id() : null;
    if (gtkId)
        return gtkId;
    const wmClass = typeof win.get_wm_class === 'function' ? win.get_wm_class() : null;
    if (wmClass)
        return wmClass;
    return typeof win.get_wm_class_instance === 'function' ? (win.get_wm_class_instance() || '') : '';
}

function supportsXwaylandInput(actor) {
    if (typeof actor.transform_xwayland_input === 'boolean')
        return true;
    return GLib.getenv('PICALENS_CINNAMON_ALLOW_XWAYLAND') === '1';
}

function isXwaylandWindow(win) {
    if (typeof win.get_client_type !== 'function' || !Meta.WindowClientType)
        return false;
    return win.get_client_type() === Meta.WindowClientType.X11;
}

function eligible(actor) {
    if (!actor || !actor.meta_window)
        return false;
    const win = actor.meta_window;
    let interactive = true;
    if (typeof win.get_client_type === 'function' && Meta.WindowClientType) {
        const client = win.get_client_type();
        interactive = client === Meta.WindowClientType.WAYLAND ||
            (client === Meta.WindowClientType.X11 && supportsXwaylandInput(actor));
    }
    const workspace = getActiveWorkspace();
    const onWorkspace = !workspace || typeof win.located_on_workspace !== 'function' ||
        win.located_on_workspace(workspace);
    const appId = windowAppId(win);
    const wmClass = typeof win.get_wm_class === 'function' ? win.get_wm_class() : null;
    return actor.is_mapped() &&
        actor.get_parent() === global.window_group &&
        interactive &&
        win.get_window_type() === Meta.WindowType.NORMAL &&
        !win.is_skip_taskbar() && !win.minimized &&
        onWorkspace &&
        appId !== APP &&
        wmClass !== APP;
}

function isScreenLocked() {
    if (Main.locked)
        return true;
    try {
        if (Main.screenSaverProxy && typeof Main.screenSaverProxy.GetActiveSync === 'function') {
            const [active] = Main.screenSaverProxy.GetActiveSync();
            return Boolean(active);
        }
    } catch (_e) {
        // Ignore unavailable screensaver proxy during session startup.
    }
    return false;
}

function isOverviewOpen() {
    return Boolean((Main.overview && Main.overview.visible) || (Main.expo && Main.expo.visible));
}

function panelsForMonitor(index) {
    if (!Main.panelManager)
        return [];
    let panels = [];
    if (typeof Main.panelManager.getPanelsInMonitor === 'function')
        panels = Main.panelManager.getPanelsInMonitor(index) || [];
    else if (Array.isArray(Main.panelManager.panels))
        panels = Main.panelManager.panels.filter(p => p && p.monitorIndex === index);
    return panels.filter(p => p && p.actor && p.actor.visible);
}

function getCursorTracker() {
    if (global.backend && typeof global.backend.get_cursor_tracker === 'function')
        return global.backend.get_cursor_tracker();
    if (Meta.CursorTracker && typeof Meta.CursorTracker.get_for_display === 'function')
        return Meta.CursorTracker.get_for_display(global.display);
    return null;
}

class PicaLensCinnamonBackend {
    enable() {
        this._session = null;
        this._dbus = Gio.DBusExportedObject.wrapJSObject(INTERFACE, this);
        this._dbus.export(Gio.DBus.session, OBJECT);
    }

    disable() {
        this._finish('extension disabled');
        if (this._dbus) {
            this._dbus.unexport();
            this._dbus = null;
        }
    }

    GetLayouts() {
        return isWaylandSession() ? LAYOUTS : [];
    }

    GetActiveAppIdAsync(_parameters, invocation) {
        const focused = global.display.focus_window;
        this._withOwner(invocation, active => {
            if (!active || !isWaylandSession()) {
                invocation.return_value(new GLib.Variant('(s)', ['']));
                return;
            }
            const actor = focused ? focused.get_compositor_private() : null;
            const appId = actor && global.display.focus_window === focused && eligible(actor)
                ? windowAppId(focused)
                : '';
            invocation.return_value(new GLib.Variant('(s)', [appId]));
        });
    }

    StartAsync([layout, labels], invocation) {
        this._requestStart({layout, crop: {left: 0, top: 0, right: 0, bottom: 0}, hideCursorMs: 0}, labels, invocation);
    }

    StartActiveAsync([layout], invocation) {
        this._requestStart({layout, crop: {left: 0, top: 0, right: 0, bottom: 0}, hideCursorMs: 0}, null, invocation);
    }

    StartWithOptionsAsync([options, labels], invocation) {
        this._requestStart(parseOptions(options), labels, invocation);
    }

    StartActiveWithOptionsAsync([options], invocation) {
        this._requestStart(parseOptions(options), null, invocation);
    }

    StopAsync(_parameters, invocation) {
        if (this._session && this._session.owner === invocation.get_sender())
            this._finish('requested stop');
        invocation.return_value(new GLib.Variant('()', []));
    }

    _withOwner(invocation, handler) {
        const exported = this._dbus;
        const bus = invocation.get_connection();
        const sender = invocation.get_sender();
        // Only the active PicaLens GApplication owner may inspect or transform windows.
        bus.call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
            'GetNameOwner', new GLib.Variant('(s)', [APP]), new GLib.VariantType('(s)'),
            Gio.DBusCallFlags.NONE, 1000, null, (connection, result) => {
                let owner = null;
                try {
                    [owner] = connection.call_finish(result).deep_unpack();
                } catch (_e) {
                    owner = null;
                }
                if (sender !== owner) {
                    invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied',
                        'Only the active PicaLens application can start a session');
                    return;
                }
                handler(this._dbus === exported, sender);
            });
    }

    _requestStart(options, labels, invocation) {
        const focused = labels ? null : global.display.focus_window;
        this._withOwner(invocation, (active, sender) => {
            let error;
            try {
                error = active && isWaylandSession() && LAYOUTS.includes(options.layout)
                    ? this._start(sender, options, labels, focused)
                    : 'cinnamon_unavailable';
            } catch (e) {
                global.logError(`PicaLens window selection error: ${e}`);
                this._finish('cinnamon_unavailable');
                error = 'cinnamon_unavailable';
            }
            invocation.return_value(new GLib.Variant('(s)', [error]));
        });
    }

    _connect(session, object, signal, callback) {
        if (object && typeof object.connect === 'function')
            session.signals.push([object, object.connect(signal, callback)]);
    }

    _start(owner, options, labels, focused) {
        if (this._session || isScreenLocked() || isOverviewOpen())
            return 'cinnamon_unavailable';

        let actor = null;
        let actors = null;
        if (labels) {
            const workspace = getActiveWorkspace();
            const recent = global.display.get_tab_list(Meta.TabList.NORMAL_ALL, workspace);
            actors = recent
                .map(win => win.get_compositor_private())
                .filter(candidate => candidate && eligible(candidate));
            if (!actors.length)
                return 'cinnamon_no_windows';
        } else {
            actor = focused ? focused.get_compositor_private() : null;
            if (!actor || global.display.focus_window !== focused || !eligible(actor))
                return 'no_active_window';
        }

        const session = {
            owner,
            layout: options.layout,
            crop: options.crop,
            hideCursorMs: options.hideCursorMs,
            signals: [],
            panels: [],
        };
        this._session = session;
        session.watcher = Gio.bus_watch_name_on_connection(Gio.DBus.session, owner,
            Gio.BusNameWatcherFlags.NONE, null, () => this._finish('client disconnected'));
        if (Main.overview)
            this._connect(session, Main.overview, 'showing', () => this._finish('overview'));
        if (Main.expo)
            this._connect(session, Main.expo, 'showing', () => this._finish('expo'));
        if (Main.screenSaverProxy) {
            this._connect(session, Main.screenSaverProxy, 'g-signal', (_proxy, _sender, name, params) => {
                if (name === 'ActiveChanged' && params && params.deep_unpack()[0])
                    this._finish('session locked');
            });
        }
        this._connect(session, Main.layoutManager, 'monitors-changed', () => this._finish('display changed'));
        const wsManager = getWorkspaceManager();
        if (wsManager)
            this._connect(session, wsManager, 'active-workspace-changed', () => this._finish('workspace changed'));

        if (actor) {
            this._present(session, actor);
            return '';
        }
        return this._choose(session, actors, labels);
    }

    _choose(session, actors, labels) {
        const dialog = new ModalDialog.ModalDialog({styleClass: 'picalens-dialog', destroyOnClose: false});
        session.dialog = dialog;
        const addChild = (parent, child) => {
            if (typeof parent.add_child === 'function')
                parent.add_child(child);
            else if (typeof parent.add_actor === 'function')
                parent.add_actor(child);
            else
                parent.add(child);
        };
        addChild(dialog.contentLayout, new St.Label({
            text: labels.heading || 'Choose Window',
            style_class: 'prompt-dialog-headline',
        }));
        addChild(dialog.contentLayout, new St.Label({
            text: labels.description || '',
        }));
        const rows = new St.BoxLayout({vertical: true, style: 'spacing: 6px;'});
        const scroll = new St.ScrollView({
            overlay_scrollbars: true,
            x_expand: true,
            style: 'min-width: 320px; max-height: 320px;',
        });
        if (typeof scroll.set_child === 'function')
            scroll.set_child(rows);
        else
            scroll.add_actor(rows);
        addChild(dialog.contentLayout, scroll);

        for (const actor of actors) {
            const title = actor.meta_window.get_title() || labels.untitled || 'Untitled window';
            const text = new St.Label({text: Array.from(title).slice(0, 70).join(''), x_expand: true});
            const row = new St.Button({
                child: text,
                accessible_name: title,
                style_class: 'button',
                can_focus: true,
                x_expand: true,
                x_align: Clutter.ActorAlign.FILL,
            });
            row.connect('clicked', () => {
                session.selected = actor;
                dialog.close();
            });
            addChild(rows, row);
        }
        dialog.setButtons([{
            label: labels.cancel || 'Cancel',
            key: Clutter.KEY_Escape,
            action: () => dialog.close(),
        }]);
        this._connect(session, dialog, 'closed', () => {
            if (session.selected)
                this._activate(session);
            else
                this._finish('selection cancelled');
        });
        if (dialog.open())
            return '';
        this._finish('selection unavailable');
        return 'cinnamon_unavailable';
    }

    _activate(session) {
        const actor = session.selected;
        if (!eligible(actor)) {
            this._finish('cinnamon_source_lost');
            return;
        }
        const win = actor.meta_window;
        if (typeof Main.activateWindow === 'function')
            Main.activateWindow(win);
        else
            win.activate(global.get_current_time());
        session.activateId = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
            session.activateId = 0;
            if (!eligible(actor) || global.display.focus_window !== win) {
                this._finish('cinnamon_source_lost');
                return GLib.SOURCE_REMOVE;
            }
            try {
                this._present(session, actor);
            } catch (e) {
                global.logError(`PicaLens presentation error: ${e}`);
                this._finish('cinnamon_unavailable');
            }
            return GLib.SOURCE_REMOVE;
        });
    }

    _present(session, actor) {
        const win = actor.meta_window;
        const index = win.get_monitor();
        const monitor = Main.layoutManager.monitors[index];
        const frame = win.get_frame_rect();
        if (!monitor || frame.width <= 0 || frame.height <= 0) {
            this._finish('cinnamon_source_lost');
            return;
        }
        const crop = session.crop || {left: 0, top: 0, right: 0, bottom: 0};
        const source = {
            x: frame.x + crop.left,
            y: frame.y + crop.top,
            width: frame.width - crop.left - crop.right,
            height: frame.height - crop.top - crop.bottom,
        };
        if (source.width < 16 || source.height < 16) {
            this._finish('invalid_crop');
            return;
        }
        const ratioX = monitor.width / source.width;
        const ratioY = monitor.height / source.height;
        const uniform = session.layout === 'fill' ? Math.max(ratioX, ratioY) : Math.min(ratioX, ratioY);
        const sx = session.layout === 'stretch' ? ratioX : uniform;
        const sy = session.layout === 'stretch' ? ratioY : uniform;
        const x = monitor.x + (monitor.width - source.width * sx) / 2;
        const y = monitor.y + (monitor.height - source.height * sy) / 2;
        const width = Math.min(source.width, monitor.width / sx);
        const height = Math.min(source.height, monitor.height / sy);

        const pivot = actor.get_pivot_point();
        const [scaleX, scaleY] = actor.get_scale();
        const [tx, ty, tz] = actor.get_translation();
        const clip = actor.has_clip ? actor.get_clip() : null;
        const xwayland = isXwaylandWindow(win);
        const hasXwaylandProp = xwayland && typeof actor.transform_xwayland_input === 'boolean';
        const previousXwaylandInput = hasXwaylandProp ? actor.transform_xwayland_input : null;
        session.restore = () => {
            if (hasXwaylandProp)
                actor.transform_xwayland_input = previousXwaylandInput;
            actor.set_pivot_point(...pivot);
            actor.set_scale(scaleX, scaleY);
            actor.set_translation(tx, ty, tz);
            if (clip)
                actor.set_clip(...clip);
            else
                actor.remove_clip();
        };

        const backdrop = new St.Widget({
            style: 'background-color: black;',
            reactive: true,
            x: monitor.x,
            y: monitor.y,
            width: monitor.width,
            height: monitor.height,
        });
        session.backdrop = backdrop;
        actor.get_parent().insert_child_below(backdrop, actor);
        if (hasXwaylandProp)
            actor.transform_xwayland_input = true;
        if (xwayland && typeof global.display.grab_accelerator === 'function') {
            try {
                const flags = Meta.KeyBindingFlags ? Meta.KeyBindingFlags.IGNORE_AUTOREPEAT : 0;
                session.escapeAction = global.display.grab_accelerator('Escape', flags);
                if (session.escapeAction) {
                    this._connect(session, global.display, 'accelerator-activated', (_display, action) => {
                        if (action === session.escapeAction)
                            this._finish('Escape');
                    });
                }
            } catch (_e) {
                session.escapeAction = 0;
            }
        }

        actor.set_pivot_point(0, 0);
        actor.set_scale(sx, sy);
        actor.set_translation(
            x - actor.x + (actor.x - source.x) * sx,
            y - actor.y + (actor.y - source.y) * sy,
            tz
        );
        actor.set_clip(
            source.x - actor.x + (source.width - width) / 2,
            source.y - actor.y + (source.height - height) / 2,
            width,
            height
        );

        const cursorTracker = session.hideCursorMs > 0 ? getCursorTracker() : null;
        if (cursorTracker && (typeof cursorTracker.inhibit_cursor_visibility === 'function' ||
            typeof cursorTracker.set_pointer_visible === 'function')) {
            const setHidden = hidden => {
                if (typeof cursorTracker.inhibit_cursor_visibility === 'function') {
                    if (hidden)
                        cursorTracker.inhibit_cursor_visibility();
                    else
                        cursorTracker.uninhibit_cursor_visibility();
                } else if (typeof cursorTracker.set_pointer_visible === 'function') {
                    cursorTracker.set_pointer_visible(!hidden);
                }
            };
            session.showCursor = () => {
                if (session.cursorHidden) {
                    session.cursorHidden = false;
                    setHidden(false);
                }
            };
            session.armCursorTimer = () => {
                if (session.cursorTimerId) {
                    GLib.source_remove(session.cursorTimerId);
                    session.cursorTimerId = 0;
                }
                session.cursorTimerId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, session.hideCursorMs, () => {
                    session.cursorTimerId = 0;
                    if (this._session === session && !session.cursorHidden) {
                        session.cursorHidden = true;
                        setHidden(true);
                    }
                    return GLib.SOURCE_REMOVE;
                });
            };
            session.armCursorTimer();
        }

        for (const panel of panelsForMonitor(index)) {
            panel.actor.hide();
            session.panels.push(panel.actor);
        }
        for (const signal of ['unmanaged', 'position-changed', 'size-changed', 'notify::minimized'])
            this._connect(session, win, signal, () => this._finish('source changed'));
        this._connect(session, actor, 'destroy', () => {
            session.restore = null;
            this._finish('source closed');
        });
        this._connect(session, global.display, 'notify::focus-window', () => {
            if (global.display.focus_window !== win)
                this._finish('source lost focus');
        });
        this._connect(session, global.display, 'restacked', () => {
            if (backdrop.get_parent() === actor.get_parent())
                actor.get_parent().set_child_below_sibling(backdrop, actor);
        });
        this._connect(session, global.stage, 'captured-event', (_stage, event) => {
            const type = event.type();
            if (session.armCursorTimer && (type === Clutter.EventType.MOTION ||
                type === Clutter.EventType.BUTTON_PRESS || type === Clutter.EventType.SCROLL ||
                type === Clutter.EventType.TOUCH_BEGIN)) {
                session.showCursor();
                session.armCursorTimer();
            }
            if (type === Clutter.EventType.KEY_PRESS && event.get_key_symbol() === Clutter.KEY_Escape) {
                this._finish('Escape');
                return Clutter.EVENT_STOP;
            }
            if (type !== Clutter.EventType.BUTTON_PRESS && type !== Clutter.EventType.SCROLL &&
                type !== Clutter.EventType.TOUCH_BEGIN)
                return Clutter.EVENT_PROPAGATE;
            const [px, py] = event.get_coords();
            if (px < monitor.x || px >= monitor.x + monitor.width ||
                py < monitor.y || py >= monitor.y + monitor.height)
                return Clutter.EVENT_PROPAGATE;
            const target = global.stage.get_actor_at_pos(Clutter.PickMode.REACTIVE, px, py);
            return target && actor.contains(target) ? Clutter.EVENT_PROPAGATE : Clutter.EVENT_STOP;
        });
        global.log(`PicaLens: interactive ${xwayland ? 'XWayland' : 'Wayland'} magnification started`);
    }

    _finish(reason) {
        const session = this._session;
        if (!session)
            return;
        this._session = null;
        for (const [object, id] of session.signals) {
            try {
                object.disconnect(id);
            } catch (_e) {
                // Ignore already-destroyed actors.
            }
        }
        if (session.activateId)
            GLib.source_remove(session.activateId);
        if (session.cursorTimerId)
            GLib.source_remove(session.cursorTimerId);
        if (session.showCursor)
            session.showCursor();
        if (session.watcher)
            Gio.bus_unwatch_name(session.watcher);
        if (session.escapeAction && typeof global.display.ungrab_accelerator === 'function') {
            try {
                global.display.ungrab_accelerator(session.escapeAction);
            } catch (_e) {
                // Ignore accelerator cleanup error.
            }
        }
        try {
            if (session.dialog) {
                session.dialog.close();
                session.dialog.destroy();
            }
            if (session.restore)
                session.restore();
        } finally {
            if (session.backdrop)
                session.backdrop.destroy();
            for (const panelActor of session.panels) {
                try {
                    panelActor.show();
                } catch (_e) {
                    // Ignore destroyed panel actors.
                }
            }
            if (this._dbus)
                this._dbus.emit_signal('Finished', new GLib.Variant('(s)', [reason]));
            global.log(`PicaLens: interactive session ended (${reason})`);
        }
    }
}

function init(_metadata) {
    if (!instance)
        instance = new PicaLensCinnamonBackend();
}

function enable() {
    if (!instance)
        instance = new PicaLensCinnamonBackend();
    instance.enable();
}

function disable() {
    if (instance) {
        instance.disable();
        instance = null;
    }
}

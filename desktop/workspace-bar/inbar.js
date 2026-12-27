import { barPopover, positionAway } from './popover.js';

// In-bar editing chrome — the bar itself is an editor:
//
//  - PLUS SIGNS: while the layout is edited, a plus sits in every gap of every slot. A
//    click opens the tray of parts, and the part you pick flies to exactly that gap
//    (insert.js, tray.js).
//  - ITEM CONTEXT MENU: right-click any mounted extension or spacer (edit mode or not) for
//    a per-item menu: move to another slot, nudge earlier/later, spacer grow/size, remove.
//
// Edits route through the SAME channel as the popup editor: while it's open they merge into
// its pending preview (one Save/Discard covers both editors); while it's closed a context-
// menu edit commits straight to the user config — item edits are small and individually
// reversible (re-add from the "+" picker), unlike the popup's riskier surface geometry.
//
// The right-click router CLAIMS the press when it lands on a mounted item, which also means
// extensions can't see right-clicks of their own — fine today (none use button 3), revisit
// if one ever needs it.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gdk from 'gi://Gdk?version=4.0';

import {
    reorderSeq,
    removeSpacer,
    patchSpacer,
    extHide,
    extMoveToSlot,
} from './items.js';
import { makeChoiceRow } from './editor.js';
import { menuItem, menuChoices, menuTitle, appendSeparator } from './menuitem.js';
import { inEditMode } from './edit-flag.js';
import { attachInsert } from './insert.js';
import { spawnArgvOnCore, spawnOnCore } from '../workspace-launcher/apps.js';

// Fixed-spacer stepper bounds — the same range the popup editor offers.
const SPACER_MIN = 8;
const SPACER_MAX = 512;
const SPACER_STEP = 8;

// `overlay` = the Gtk.Overlay wrapping the bar (right-click target + popover parent).
// `slots` = the { start, center, end } boxes; `host` = the ExtensionHost (identify /
// slotSequence / listExtensions). `editor` = attachEditor's handle. `commitItems(items)`
// persists an items[] edit when the editor is closed. The rest is for the plus signs
// (attachInsert). Returns { sync, closeTray, destroy }: call sync whenever the mounted
// content changes so the plus signs re-seat around it.
export function attachInbar({ app, LayerShell, window, overlay, slots, packed, still, host, getBarCfg, editor, commitItems, left }) {
    const edge = () => getBarCfg().edge || 'top';
    // The items[] baseline for a transform: the editor's previewed state while it's open
    // (so in-bar edits stack with unsaved popup edits), the saved config otherwise.
    const currentItems = () => {
        const c = editor.isOpen() ? editor.current() : getBarCfg();
        return (c.items || []).slice();
    };
    // Returns whether the edit TOOK: an open editor always accepts (it's a preview), a
    // closed-editor commit can fail to persist — callers keep their menu open then, so a
    // failed Save isn't mistaken for a done one (same contract as the popup editor).
    const apply = (items) => {
        if (editor.isOpen()) {
            editor.setItems(items);
            return true;
        }
        return commitItems(items) !== false;
    };

    const insert = attachInsert({
        app, LayerShell, window, overlay, slots, packed, still, host, getBarCfg,
        getItems: currentItems,
        apply,
        busy: () => editor.isOpen(),
        left,
    });

    // --- right-click router (capture phase, ahead of the popup editor's bubble gesture) --
    // On a mounted item → claim + open its context menu; anywhere else (bar background,
    // insertion markers, the popup's own content) → deny, releasing the sequence to the
    // popup editor's open/close gesture.
    const rclick = new Gtk.GestureClick({
        button: 3,
        propagation_phase: Gtk.PropagationPhase.CAPTURE,
    });
    rclick.connect('pressed', (_g, _n, x, y) => {
        const picked = overlay.pick(x, y, Gtk.PickFlags.DEFAULT);
        // A right-click on a "+" marker OR inside any popover (item menu, picker, the
        // popup editor itself — popovers are widget-tree children of the overlay) is
        // neither an item menu nor a bar-background click: SWALLOW it. Denying would
        // let it bubble to the popup editor's gesture, which reads right-click-while-
        // open as discard+close — losing the whole edit session to a mis-click.
        for (let c = picked; c && c !== overlay; c = c.get_parent()) {
            if (c._isInsertPoint || c instanceof Gtk.Popover) {
                rclick.set_state(Gtk.EventSequenceState.CLAIMED);
                return;
            }
        }
        const hit = insert.partAt(x, y);
        if (!hit) {
            if (editor.isOpen()) {
                // Editor open: release to the popup editor's gesture (discard + close).
                rclick.set_state(Gtk.EventSequenceState.DENIED);
            } else {
                // Editor closed: quick-add at the click, with "Edit bar..." one entry away.
                rclick.set_state(Gtk.EventSequenceState.CLAIMED);
                openBackgroundMenu(x, y);
            }
            return;
        }
        rclick.set_state(Gtk.EventSequenceState.CLAIMED);
        openItemMenu(hit, x, y);
    });
    overlay.add_controller(rclick);

    // A transient, self-releasing popover pointing at (x, y) in overlay coords: autohide
    // (click-outside closes) + unparent on close so repeated opens don't leak parented
    // popovers — the same pattern as the popup editor's palette. Parented to the OVERLAY,
    // never to a widget an edit might unmount from under it.
    // Detected task manager: first hit from GUI monitors, then terminal ones
    // (spawned inside the user's terminal? no — launched via their .desktop when
    // GUI, else in the default terminal is out of scope: TUI ones run headless
    // nowhere, so only offer them when a GUI one is absent and a terminal
    // emulator can host: keep it simple — GUI first, else flatpak-style ids,
    // else btop/htop/top inside foot/gnome-terminal if present).
    const TASK_MANAGERS = [
        { bin: 'missioncenter', label: 'Mission Center', desktop: 'io.missioncenter.MissionCenter' },
        { bin: 'resources', label: 'Resources', desktop: 'net.nokyan.Resources' },
        { bin: 'gnome-system-monitor', label: 'System Monitor', desktop: 'org.gnome.SystemMonitor' },
        { bin: 'plasma-systemmonitor', label: 'System Monitor', desktop: 'org.kde.plasma-systemmonitor' },
        { bin: 'btop', label: 'btop', terminal: true },
        { bin: 'htop', label: 'htop', terminal: true },
        { bin: 'top', label: 'top', terminal: true },
    ];
    let _tm; // cached detection: { label, launch }
    function taskManager() {
        if (_tm !== undefined) return _tm;
        _tm = null;
        const has = (bin) => GLib.find_program_in_path(bin) !== null;
        for (const t of TASK_MANAGERS) {
            // GUI monitors launch via their DESKTOP ENTRY when one exists: the
            // bare binary skips the app's launch context (Flatpak wrapper, env,
            // helper paths) — Mission Center's Magpie gatherer failed to spawn
            // that way (user report). Exec from the entry inherits our display.
            if (t.desktop) {
                const info = Gio.DesktopAppInfo.new(`${t.desktop}.desktop`);
                if (info) {
                    _tm = { label: `Open ${t.label}`, info };
                    break;
                }
            }
            if (!has(t.bin)) continue;
            if (t.terminal) {
                const term = ['foot', 'kgx', 'gnome-terminal', 'konsole', 'xterm'].find(has);
                if (!term) continue;
                _tm = { label: `Open ${t.label}`, argv: [term, '-e', t.bin] };
            } else {
                _tm = { label: `Open ${t.label}`, argv: [t.bin] };
            }
            break;
        }
        return _tm;
    }
    function terminalArgv() {
        const has = (bin) => GLib.find_program_in_path(bin) !== null;
        const term = ['ptyxis', 'kgx', 'gnome-terminal', 'foot', 'konsole', 'alacritty', 'xterm'].find(has);
        return term ? [term] : null;
    }

    function appendSystemEntries(list, close) {
        appendSeparator(list);
        // Through the launcher's helper, not a plain subprocess: that would leave
        // the app in the bar's cgroup, where a bar restart kills it, and hand it
        // the bar's gtk4-layer-shell LD_PRELOAD. The helper strips the preload and
        // starts the app in app.slice under a systemd session, or in a session of
        // its own (setsid) without one.
        const spawnDetached = (argv) => {
            try {
                spawnArgvOnCore(argv, `bar menu: ${GLib.path_get_basename(argv[0])}`);
            } catch (e) {
                logError(e, 'bar: system menu spawn failed');
            }
        };
        const term = terminalArgv();
        if (term) {
            const termBtn = menuItem({ label: 'New terminal' });
            termBtn.connect('clicked', () => {
                close();
                spawnDetached(term);
            });
            list.append(termBtn);
        }
        const settingsBtn = menuItem({ label: 'Workspace settings…' });
        settingsBtn.connect('clicked', () => {
            close();
            const root = GLib.getenv('WORKSPACE_ROOT');
            const selfDir = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
            const script = root
                ? GLib.build_filenamev([root, 'workspace-settings', 'run-settings.sh'])
                : GLib.build_filenamev([selfDir, '..', 'workspace-settings', 'run-settings.sh']);
            spawnDetached([script]);
        });
        list.append(settingsBtn);
        const tm = taskManager();
        if (tm) {
            const tmBtn = menuItem({ label: tm.label });
            tmBtn.connect('clicked', () => {
                close();
                if (tm.info) {
                    try {
                        spawnOnCore(tm.info);
                    } catch (e) {
                        logError(e, 'bar: task manager launch failed');
                    }
                } else {
                    spawnDetached(tm.argv);
                }
            });
            list.append(tmBtn);
        }
    }

    function transientPopover(x, y) {
        const pop = barPopover(Gtk);
        pop.add_css_class('workspace-menu');
        pop.add_css_class('workspace-context-menu');
        pop.set_autohide(true);
        // The tray lies over the bar, so its window carries the menu while it is open.
        if (!insert.openMenu(pop, x, y)) {
            pop.set_parent(overlay);
            pop.set_position(positionAway(Gtk, edge()));
            pop.set_pointing_to(new Gdk.Rectangle({ x: Math.round(x), y: Math.round(y), width: 1, height: 1 }));
        }
        pop.connect('closed', () => pop.unparent());
        return pop;
    }

    function openItemMenu(hit, x, y) {
        let pop = null;
        const close = () => pop && pop.popdown();
        const outer = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 2,
            margin_top: 2,
            margin_bottom: 2,
        });
        // The builders own `box` and may CLEAR it (the spacer menu re-renders in
        // place), so the footer lives in `outer`, outside their reach.
        const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const ok =
            hit.kind === 'extension'
                ? buildExtMenu(box, close, hit, x, y)
                : buildSpacerMenu(box, close, hit, x, y);
        if (!ok) return; // item vanished between click and menu — nothing to edit
        outer.append(box);

        // Always-available door into edit mode: a right-click ON an item never reaches
        // the bar-background gesture, and a fully-covered bar has no background left to
        // right-click — so every item menu carries the entry. Skipped while the editor
        // is ALREADY open (it would be a silent no-op; the menu is rebuilt per open, so
        // this reflects the state at right-click time).
        if (!editor.isOpen() && inEditMode()) {
            outer.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL }));
            const edit = menuItem({ label: 'Edit bar…' });
            edit.connect('clicked', () => {
                close();
                if (!editor.isOpen()) editor.open(x, y); // anchor the editor at the original click
            });
            outer.append(edit);
        }

        pop = transientPopover(x, y);
        pop.set_child(outer);
        pop.popup();
    }

    // Per-extension menu. Every action re-reads the LIVE state (catalog + items + sequence)
    // at click time — the menu can outlive several nudges without going stale.
    function buildExtMenu(box, close, hit, x, y) {
        const e = host.listExtensions().find((c) => c.uuid === hit.uuid);
        if (!e) return false;

        // Extension-contributed entries (the `{ widget, contextMenu }` enable() shape,
        // e.g. a taskbar's "Pin app") sit on top, above the generic placement rows.
        // The click's overlay coordinates translate into the extension widget's space
        // so a multi-item widget can offer entries for the exact item under the cursor.
        let lx = -1;
        let ly = -1;
        const w = host.extensionWidget(hit.uuid);
        if (w && typeof x === 'number') {
            const [tok, tx, ty] = overlay.translate_coordinates(w, x, y);
            if (tok) {
                lx = tx;
                ly = ty;
            }
        }
        const custom = host.contextMenuFor(hit.uuid, lx, ly);
        // The item's name heads the menu only when something below belongs to it:
        // its own entries, or the placement rows of edit mode. The generic system
        // entries alone carry no title.
        if (custom.length || inEditMode()) box.append(menuTitle(e.name));
        if (custom.length) {
            // Re-resolve at click time: the extension may have hot-reloaded or
            // been torn down while the menu sat open — the captured activate
            // would run a RETIRED instance against its disposed ctx and leak
            // every resource it acquires.
            //
            // Matched on the entry's own id when it has one, because a label is
            // not an identity. Every app's entry in the taskbar is called "Pin
            // to Dock", so if the icons re-rendered while the menu sat open —
            // a window opening is enough — position i at the same coordinates
            // could be a DIFFERENT app whose entry passes a label check, and
            // the click pinned an app the user never picked.
            const freshEntry = (item, i) => {
                const fresh = host.contextMenuFor(hit.uuid, lx, ly)[i];
                if (!fresh) return null;
                const sameEntry = item.id || fresh.id
                    ? fresh.id === item.id
                    : fresh.label === item.label;
                // A setting that changed while the menu sat open (another program
                // wrote it) must not be flipped the other way from what the menu
                // showed: the shown state has to still hold.
                const sameState = fresh.checked === item.checked && fresh.value === item.value;
                return sameEntry && sameState ? fresh : null;
            };
            const run = (fn, what) => {
                insert.closeTray(); // what the entry opens could come up behind the tray
                try {
                    fn();
                } catch (err) {
                    logError(err, `bar: '${what}' menu entry threw`);
                }
            };
            custom.forEach((item, i) => {
                if (item.choices) {
                    // A choice closes the menu like any other entry; the same
                    // re-resolve applies, and the choice must still carry the
                    // label the user clicked.
                    box.append(menuChoices(item, (k) => {
                        close();
                        const fresh = freshEntry(item, i);
                        const pick = fresh?.choices?.[k];
                        if (!pick || pick.label !== item.choices[k].label) return;
                        run(pick.activate, `${item.label}: ${pick.label}`);
                    }));
                    return;
                }
                const b = menuItem(item);
                b.connect('clicked', () => {
                    // Close FIRST: an activate() that opens its own grabbing popover
                    // must not nest it under this menu's live grab (xdg-shell demands
                    // grabbing popups parent the topmost grabbing popup).
                    close();
                    const fresh = freshEntry(item, i);
                    if (fresh) run(fresh.activate, item.label);
                });
                box.append(b);
            });
            // No trailing separator here: appendSystemEntries and the edit
            // chrome each bring their own, and an app-only menu ends clean.
        }

        // Placement chrome (slot / nudge / add / remove) is EDIT-MODE ONLY: the
        // everyday item menu is the extension's own actions + system entries
        // (user feedback — the full editing surface on every right-click felt
        // bloated).
        if (!inEditMode()) {
            // System entries only where the extension contributed nothing of its
            // own: an app icon's menu is an APP menu — global launchers on it
            // read as clutter (user report). The bar-background menu still
            // carries them everywhere.
            if (!custom.length) appendSystemEntries(box, close);
            return true;
        }
        // Edit mode: placement chrome below — keep the visual break from the
        // extension's own entries.
        if (custom.length) appendSeparator(box);
        box.append(
            makeChoiceRow([['Start', 'start'], ['Center', 'center'], ['End', 'end']], e.currentSlot, (slot) => {
                const cat = host.listExtensions();
                const now = cat.find((c) => c.uuid === hit.uuid);
                const items = now && extMoveToSlot(currentItems(), cat, now, slot);
                if (items && !apply(items)) return; // persist failed — keep the menu
                close();
            })
        );

        // Nudge one step within the slot — through the MIXED sequence, so an extension
        // steps over an adjacent spacer instead of teleporting past it.
        const horiz = edge() === 'top' || edge() === 'bottom';
        const nudgeRow = new Gtk.Box({ spacing: 6, homogeneous: true });
        const mkNudge = (label, dir, tip) => {
            const b = new Gtk.Button({ label });
            b.set_tooltip_text(tip);
            b.connect('clicked', () => {
                const now = host.listExtensions().find((c) => c.uuid === hit.uuid);
                if (!now) return close();
                const seq = host.slotSequence(now.currentSlot);
                const from = seq.findIndex((s) => s.kind === 'extension' && s.uuid === hit.uuid);
                const items = from >= 0 && reorderSeq(currentItems(), seq, now.currentSlot, from, dir);
                if (items) apply(items);
            });
            return b;
        };
        nudgeRow.append(mkNudge(horiz ? '◀' : '▲', -1, 'Move earlier in slot'));
        nudgeRow.append(mkNudge(horiz ? '▶' : '▼', +1, 'Move later in slot'));
        box.append(nudgeRow);

        if (!editor.isOpen()) box.append(makeAddHere(close, x, y));

        const rm = menuItem({ label: 'Remove from bar' }, { destructive: true });
        rm.connect('clicked', () => {
            const now = host.listExtensions().find((c) => c.uuid === hit.uuid);
            if (now && !apply(extHide(currentItems(), now))) return; // keep the menu
            close();
        });
        box.append(rm);
        appendSystemEntries(box, close);
        return true;
    }

    // 'Add here...' opens the tray of parts for the plus sign nearest to the click.
    function makeAddHere(close, x, y) {
        const b = menuItem({ label: 'Add here\u2026' });
        b.connect('clicked', () => {
            close();
            insert.openAt(x, y);
        });
        return b;
    }

    // Per-spacer menu: grow/fixed (+ size steppers when fixed) and remove. spacerIndex is
    // stable across patches (array order never changes), so live re-reads stay valid. The
    // content re-renders IN PLACE on a grow/fixed switch, so the size steppers appear the
    // moment Fixed is chosen — no close-and-reopen dance.
    function buildSpacerMenu(box, close, hit, x, y) {
        // Spacers are layout furniture — outside edit mode a right-click on one
        // behaves like the bar background (system entries only).
        if (!inEditMode()) {
            appendSystemEntries(box, close);
            return true;
        }
        const nthSpacer = (items) => items.filter((it) => it && it.type === 'spacer')[hit.spacerIndex];
        if (!nthSpacer(currentItems())) return false;

        function render() {
            for (let c = box.get_first_child(); c; c = box.get_first_child()) box.remove(c);
            const sp = nthSpacer(currentItems());
            if (!sp) return close(); // vanished under the menu (external edit)
            box.append(menuTitle('Spacer'));

            box.append(
                makeChoiceRow([['Grow', true], ['Fixed', false]], sp.grow !== false, (grow) => {
                    if (apply(patchSpacer(currentItems(), hit.spacerIndex, { grow }))) render();
                })
            );

            if (sp.grow === false) {
                const row = new Gtk.Box({ spacing: 6 });
                const minus = new Gtk.Button({ label: '−' });
                const plus = new Gtk.Button({ label: '+' });
                const val = new Gtk.Label({ label: `${sp.size > 0 ? sp.size : 32}px`, width_chars: 5 });
                const step = (d) => {
                    const cur = nthSpacer(currentItems());
                    if (!cur) return close();
                    const base = cur.size > 0 ? cur.size : 32;
                    const size = Math.max(SPACER_MIN, Math.min(SPACER_MAX, base + d));
                    if (apply(patchSpacer(currentItems(), hit.spacerIndex, { size }))) val.set_label(`${size}px`);
                };
                minus.connect('clicked', () => step(-SPACER_STEP));
                plus.connect('clicked', () => step(+SPACER_STEP));
                row.append(minus);
                row.append(val);
                row.append(plus);
                box.append(row);
            }

            if (!editor.isOpen()) box.append(makeAddHere(close, x, y));

            const rm = menuItem({ label: 'Remove' }, { destructive: true });
            rm.connect('clicked', () => {
                if (!apply(removeSpacer(currentItems(), hit.spacerIndex))) return; // keep the menu
                close();
            });
            box.append(rm);
        }
        render();
        return true;
    }

    // Right-click on the bar's background: the system entries, or in edit mode the tray of
    // parts for the plus sign next to the click and the full editor.
    function openBackgroundMenu(x, y) {
        const pop = transientPopover(x, y);
        const list = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 2,
            margin_top: 2,
            margin_bottom: 2,
        });
        // EDIT MODE OFF → a lean desktop-style menu (terminal / task manager /
        // settings), not layout furniture: the add-picker and Edit bar… only
        // exist while the layout is explicitly being edited (user feedback —
        // the always-on picker made every right-click feel like a config UI).
        if (!inEditMode()) {
            appendSystemEntries(list, () => pop.popdown());
            pop.set_child(list);
            pop.popup();
            return;
        }
        list.append(makeAddHere(() => pop.popdown(), x, y));
        const edit = menuItem({ label: 'Edit bar\u2026' });
        edit.connect('clicked', () => {
            pop.popdown();
            if (!editor.isOpen()) editor.open(x, y);
        });
        list.append(edit);
        pop.set_child(list);
        pop.popup();
    }

    return { sync: insert.sync, closeTray: insert.closeTray, destroy: insert.destroy };
}

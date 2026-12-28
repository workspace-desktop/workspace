// Read-only D-Bus inspection for workspace-grid (`org.workspacedesktop.Grid1`).
//
// Reports runtime lifecycle state (pre-warmed, visible, built, idle exit),
// sort mode, grid shape, page counts, and folder counts. Search query text
// and user-defined folder names are omitted so private labels never cross D-Bus.

import Gio from 'gi://Gio';

export const GRID_INSPECT_PATH = '/org/workspacedesktop/Grid';
export const GRID_INSPECT_IFACE = 'org.workspacedesktop.Grid1';

export const GRID_INSPECT_XML = `
<node>
  <interface name="org.workspacedesktop.Grid1">
    <method name="Inspect">
      <arg type="s" direction="out" name="json"/>
    </method>
  </interface>
</node>`;

/**
 * Build a read-only inspection snapshot for the app grid process.
 * Pure function: tested without GTK or D-Bus.
 */
export function buildGridInspection(state = {}) {
    let folderCount = 0;
    let folderAppTotal = 0;
    if (state.folders && typeof state.folders === 'object') {
        for (const f of Object.values(state.folders)) {
            if (!f || typeof f !== 'object') continue;
            folderCount += 1;
            if (Array.isArray(f.apps)) folderAppTotal += f.apps.length;
        }
    }

    const visible = Boolean(state.visible);
    const warmPainted = Boolean(state.warmPainted);
    const gridBuilt = Boolean(state.gridBuilt);
    const shownOnce = Boolean(state.shownOnce);
    const windowCreated = Boolean(state.windowCreated);

    let phase = 'starting';
    if (visible) phase = 'visible';
    else if (shownOnce && gridBuilt) phase = 'cached';
    else if (warmPainted || gridBuilt) phase = 'pre-warmed';
    else if (windowCreated) phase = 'initialized';

    const shape = state.shape ?? {};
    const searchActive = Boolean(state.searchActive);
    const pageCount = Number.isFinite(state.pageCount) ? Math.max(0, state.pageCount) : 0;
    const currentPage = !searchActive && pageCount > 0 && Number.isFinite(state.currentPage)
        ? Math.max(0, state.currentPage)
        : null;
    return {
        version: 1,
        loaded: true,
        phase,
        windowCreated,
        visible,
        shownOnce,
        warmPainted,
        gridBuilt,
        overviewState: Number.isInteger(state.overviewState) ? state.overviewState : null,
        sort: typeof state.sort === 'string' ? state.sort : 'alpha',
        appCount: Number.isFinite(state.appCount) ? Math.max(0, state.appCount) : 0,
        folderCount,
        folderAppTotal,
        pageCount,
        currentPage,
        folderOpen: Boolean(state.folderOpen),
        searchActive,
        shape: {
            cols: Number.isFinite(shape.cols) ? shape.cols : 0,
            rows: Number.isFinite(shape.rows) ? shape.rows : 0,
            perPage: Number.isFinite(shape.perPage) ? shape.perPage : 0,
            iconPx: Number.isFinite(shape.iconPx) ? shape.iconPx : 0,
        },
        keepLoaded: Boolean(state.keepLoaded),
        lowMemory: Boolean(state.lowMemory),
        idleExitScheduled: Boolean(state.idleExitScheduled),
    };
}

/**
 * Export `org.workspacedesktop.Grid1` on the application's session D-Bus connection.
 * Returns a cleanup callback that unexports the object.
 */
export function exportGridInspector(app, getSnapshot) {
    const conn = app?.get_dbus_connection?.();
    if (!conn) return () => {};
    const path = app.get_dbus_object_path?.() || GRID_INSPECT_PATH;
    const service = {
        Inspect() {
            try {
                return JSON.stringify(getSnapshot());
            } catch (e) {
                logError(e, 'workspace-grid: Grid1.Inspect failed');
                return JSON.stringify({ version: 1, loaded: true, error: 'inspect failed' });
            }
        },
    };
    const exported = Gio.DBusExportedObject.wrapJSObject(GRID_INSPECT_XML, service);
    try {
        exported.export(conn, path);
    } catch (e) {
        logError(e, `workspace-grid: failed to export ${GRID_INSPECT_IFACE} at ${path}`);
        return () => {};
    }
    return () => {
        try { exported.unexport(); } catch (e) { /* already unexported */ }
    };
}

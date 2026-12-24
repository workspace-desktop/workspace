// The app grid's own style sheet, at application priority. A theme.css (user
// priority) may restyle any of it.

// The space between the top edge of the grid's sheet and the sort bar.
export const SORT_BAR_TOP = 16;

export const GRID_CSS = `
    /* The shared backdrop color at the configured transparency (workspace-theme). */
    /* See-through: the Core draws the blurred, dimmed backdrop and the
       workspace row behind the window. A theme can tint the icon area
       below the row through .workspace-grid. */
    window.workspace-grid-window { background: transparent; }
    .grid-cell { border-radius: 16px; padding: 12px; }
    /* The row outlines only the card under a dragged app, in its CSS color,
       not itself: no stock drop-target highlight around the whole band. */
    .row-zone { color: rgba(64, 217, 115, 0.95); }
    .row-zone:drop(active) { box-shadow: none; outline: none; border: none; background: none; }
    .grid-cell:hover { background: rgba(255, 255, 255, 0.08); }
    .grid-cell.drop-hover { background: alpha(@workspace_accent, 0.25); }
    .page-dot { min-width: 10px; min-height: 10px; border-radius: 6px; padding: 0;
                background: rgba(255, 255, 255, 0.25); }
    .page-dot.current { background: rgba(255, 255, 255, 0.85); }
    .grid-label { color: #e4e4e8; font-size: 12px; }
    /* The search field: built from workspace-theme/search-field.json below, the
       file the Core draws the window picker's field from. */
    /* The grid floats over a dark overlay, so its chrome must read dark too, not
       stock light theme buttons. Translucent pills, accent for the active sort.
       A pill in every state: a theme that rounds buttons less must leave the
       sort bar alone (tests/sort-bar.test.gjs checks the bundled themes). */
    .sort-bar button { min-height: 24px; padding: 2px 16px; border-radius: 999px;
                       border: none; box-shadow: none; background: rgba(255, 255, 255, 0.08);
                       color: #e6e8ee; }
    .sort-bar button:hover { background: rgba(255, 255, 255, 0.16); }
    .sort-bar button.suggested-action { background: @workspace_accent; color: @workspace_accent_fg; }
    .sort-bar button.suggested-action:hover { background: mix(@workspace_accent, @workspace_accent_fg, 0.12); }
    .workspace-grid .folder-head button { border: none; box-shadow: none;
                       border-radius: 999px; background: rgba(255, 255, 255, 0.08); color: #e6e8ee; }
    .workspace-grid .folder-head button:hover { background: rgba(255, 255, 255, 0.16); }
    .workspace-grid .folder-head label { color: #e6e8ee; }
`;

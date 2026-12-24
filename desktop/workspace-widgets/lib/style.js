// How widgets look without a theme. Only tokens of the theme contract, so every
// theme colors them, and THEMING.md names the classes a theme may restyle.
export const CSS = `
.workspace-widget-window { background: transparent; }
.workspace-widget {
  background-color: @workspace_panel_bg; color: @workspace_panel_fg;
  border-radius: 18px; border: 1px solid alpha(currentColor, 0.1);
}
.workspace-widget .content { padding: 15px 17px; }
.workspace-widget.small .content { padding: 11px 13px; }
.workspace-widget label { letter-spacing: 0; }
.workspace-widget .text-small { font-size: 0.86em; }
.workspace-widget .text-title { font-weight: 600; opacity: 0.8; }
.workspace-widget .text-large { font-size: 1.3em; font-weight: 600; }
.workspace-widget .bold { font-weight: 700; }
.workspace-widget .number { font-size: 2.35em; font-weight: 700; letter-spacing: -0.02em; font-feature-settings: "tnum"; }
.workspace-widget .number-large { font-size: 3.5em; }
.workspace-widget .unit { font-size: 1.05em; font-weight: 600; opacity: 0.8; }
.workspace-widget .time { font-feature-settings: "tnum"; }
.workspace-widget .time-small { font-size: 0.86em; }
.workspace-widget .time-large { font-size: 2.35em; font-weight: 700; letter-spacing: -0.02em; }
.workspace-widget .time-huge { font-size: 4em; font-weight: 700; letter-spacing: -0.03em; }
.workspace-widget .tone-dim { opacity: 0.75; }
.workspace-widget .tone-accent { color: mix(@workspace_accent, @workspace_panel_fg, 0.28); }
.workspace-widget .paint-accent { color: @workspace_accent; }
.workspace-widget .tone-good { color: mix(#2aa55a, @workspace_panel_fg, 0.28); }
.workspace-widget .tone-warning { color: mix(#e0930f, @workspace_panel_fg, 0.28); }
.workspace-widget .tone-bad { color: mix(#e0413c, @workspace_panel_fg, 0.28); }
.workspace-widget .dot { min-width: 1.95em; min-height: 1.95em; border-radius: 99px; font-size: 0.88em; font-weight: 700; background: alpha(currentColor, 0.12); }
.workspace-widget .dot-on { background: @workspace_accent; color: @workspace_accent_fg; }
.workspace-widget .dot-future { background: transparent; box-shadow: inset 0 0 0 1px alpha(currentColor, 0.28); }
.workspace-widget .dot-small { min-width: 9px; min-height: 9px; }
.workspace-widget .letter { border-radius: 28%; background: alpha(currentColor, 0.12); font-weight: 700; }
.workspace-widget .round { border-radius: 99px; }
.workspace-widget separator { background: alpha(currentColor, 0.14); min-height: 1px; min-width: 1px; }
.workspace-widget button.act {
  background: alpha(currentColor, 0.1); color: inherit; border: none; box-shadow: none; text-shadow: none;
  border-radius: 10px; padding: 6px 12px; min-height: 20px; font-weight: 600;
}
.workspace-widget button.act:hover { background: alpha(currentColor, 0.17); }
.workspace-widget button.act:active { background: alpha(currentColor, 0.25); }
.workspace-widget button.act.accent { background: @workspace_accent; color: @workspace_accent_fg; }
.workspace-widget button.act.accent:hover { background: mix(@workspace_accent, @workspace_accent_fg, 0.1); }
.workspace-widget button.act.accent:active { background: mix(@workspace_accent, @workspace_accent_fg, 0.2); }
.workspace-widget button.act.plain { background: transparent; padding: 5px 8px; margin: -4px -8px; }
.workspace-widget button.act.plain:hover { background: alpha(currentColor, 0.1); }
.workspace-widget button.act:disabled { opacity: 0.55; }
.workspace-widget button.link { background: transparent; border: none; box-shadow: none; text-shadow: none; padding: 1px 0; min-height: 0; min-width: 0; border-radius: 4px; color: inherit; font-weight: 500; }
.workspace-widget button.link label { text-decoration: none; }
.workspace-widget button.link:hover label { text-decoration: underline; }
.workspace-widget .tap { border-radius: 12px; padding: 5px; margin: -5px; transition: background-color 120ms; }
.workspace-widget .tap:hover { background-color: alpha(currentColor, 0.08); }
.workspace-widget .tap:active { background-color: alpha(currentColor, 0.15); }
.workspace-widget .tap:focus-visible, .workspace-widget button:focus-visible { outline: 2px solid @workspace_accent; outline-offset: 1px; }
.workspace-widget entry {
  background: alpha(currentColor, 0.08); color: inherit; border: 1px solid alpha(currentColor, 0.1); box-shadow: none;
  border-radius: 10px; min-height: 32px; padding: 0 10px; outline: none;
}
.workspace-widget entry:focus-within { border-color: @workspace_accent; box-shadow: inset 0 0 0 1px @workspace_accent; }
/* Ticks stand close together and are easy to hit. GTK puts no room between the tick and its text. */
.workspace-widget checkbutton { padding: 4px 2px; margin: -4px 0; border-radius: 8px; outline: none; }
.workspace-widget checkbutton:focus-visible { box-shadow: inset 0 0 0 2px @workspace_accent; }
.workspace-widget checkbutton label { margin-left: 6px; }
.workspace-widget .crossed { text-decoration: line-through; opacity: 0.7; }
.workspace-widget .note { font-size: 0.84em; padding: 5px 17px 9px 17px; opacity: 0.85; }
.workspace-widget.small .note { padding: 3px 13px 7px 13px; }
.workspace-widget .stale { opacity: 0.6; }
.workspace-widget scrolledwindow, .workspace-widget viewport { background: transparent; border: none; box-shadow: none; }
.workspace-widget scrolledwindow undershoot, .workspace-widget scrolledwindow overshoot { background: none; box-shadow: none; }
`;

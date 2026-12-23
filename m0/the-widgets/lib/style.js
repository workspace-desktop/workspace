// How widgets look without a theme. Only tokens of the theme contract, so every
// theme colors them, and THEMING.md names the classes a theme may restyle.
export const CSS = `
.theshell-widget-window { background: transparent; }
.theshell-widget {
  background-color: @theshell_panel_bg; color: @theshell_panel_fg;
  border-radius: 18px; border: 1px solid alpha(currentColor, 0.1);
}
.theshell-widget .content { padding: 15px 17px; }
.theshell-widget.small .content { padding: 11px 13px; }
.theshell-widget label { letter-spacing: 0; }
.theshell-widget .text-small { font-size: 0.86em; }
.theshell-widget .text-title { font-weight: 600; opacity: 0.8; }
.theshell-widget .text-large { font-size: 1.3em; font-weight: 600; }
.theshell-widget .bold { font-weight: 700; }
.theshell-widget .number { font-size: 2.35em; font-weight: 700; letter-spacing: -0.02em; font-feature-settings: "tnum"; }
.theshell-widget .number-large { font-size: 3.5em; }
.theshell-widget .unit { font-size: 1.05em; font-weight: 600; opacity: 0.8; }
.theshell-widget .time { font-feature-settings: "tnum"; }
.theshell-widget .time-small { font-size: 0.86em; }
.theshell-widget .time-large { font-size: 2.35em; font-weight: 700; letter-spacing: -0.02em; }
.theshell-widget .time-huge { font-size: 4em; font-weight: 700; letter-spacing: -0.03em; }
.theshell-widget .tone-dim { opacity: 0.75; }
.theshell-widget .tone-accent { color: mix(@theshell_accent, @theshell_panel_fg, 0.28); }
.theshell-widget .paint-accent { color: @theshell_accent; }
.theshell-widget .tone-good { color: mix(#2aa55a, @theshell_panel_fg, 0.28); }
.theshell-widget .tone-warning { color: mix(#e0930f, @theshell_panel_fg, 0.28); }
.theshell-widget .tone-bad { color: mix(#e0413c, @theshell_panel_fg, 0.28); }
.theshell-widget .dot { min-width: 1.95em; min-height: 1.95em; border-radius: 99px; font-size: 0.88em; font-weight: 700; background: alpha(currentColor, 0.12); }
.theshell-widget .dot-on { background: @theshell_accent; color: @theshell_accent_fg; }
.theshell-widget .dot-future { background: transparent; box-shadow: inset 0 0 0 1px alpha(currentColor, 0.28); }
.theshell-widget .dot-small { min-width: 9px; min-height: 9px; }
.theshell-widget .letter { border-radius: 28%; background: alpha(currentColor, 0.12); font-weight: 700; }
.theshell-widget .round { border-radius: 99px; }
.theshell-widget separator { background: alpha(currentColor, 0.14); min-height: 1px; min-width: 1px; }
.theshell-widget button.act {
  background: alpha(currentColor, 0.1); color: inherit; border: none; box-shadow: none; text-shadow: none;
  border-radius: 10px; padding: 6px 12px; min-height: 20px; font-weight: 600;
}
.theshell-widget button.act:hover { background: alpha(currentColor, 0.17); }
.theshell-widget button.act:active { background: alpha(currentColor, 0.25); }
.theshell-widget button.act.accent { background: @theshell_accent; color: @theshell_accent_fg; }
.theshell-widget button.act.accent:hover { background: mix(@theshell_accent, @theshell_accent_fg, 0.1); }
.theshell-widget button.act.accent:active { background: mix(@theshell_accent, @theshell_accent_fg, 0.2); }
.theshell-widget button.act.plain { background: transparent; padding: 5px 8px; margin: -4px -8px; }
.theshell-widget button.act.plain:hover { background: alpha(currentColor, 0.1); }
.theshell-widget button.act:disabled { opacity: 0.55; }
.theshell-widget button.link { background: transparent; border: none; box-shadow: none; text-shadow: none; padding: 1px 0; min-height: 0; min-width: 0; border-radius: 4px; color: inherit; font-weight: 500; }
.theshell-widget button.link label { text-decoration: none; }
.theshell-widget button.link:hover label { text-decoration: underline; }
.theshell-widget .tap { border-radius: 12px; padding: 5px; margin: -5px; transition: background-color 120ms; }
.theshell-widget .tap:hover { background-color: alpha(currentColor, 0.08); }
.theshell-widget .tap:active { background-color: alpha(currentColor, 0.15); }
.theshell-widget .tap:focus-visible, .theshell-widget button:focus-visible { outline: 2px solid @theshell_accent; outline-offset: 1px; }
.theshell-widget entry {
  background: alpha(currentColor, 0.08); color: inherit; border: 1px solid alpha(currentColor, 0.1); box-shadow: none;
  border-radius: 10px; min-height: 32px; padding: 0 10px; outline: none;
}
.theshell-widget entry:focus-within { border-color: @theshell_accent; box-shadow: inset 0 0 0 1px @theshell_accent; }
/* Ticks stand close together and are easy to hit. GTK puts no room between the tick and its text. */
.theshell-widget checkbutton { padding: 4px 2px; margin: -4px 0; border-radius: 8px; outline: none; }
.theshell-widget checkbutton:focus-visible { box-shadow: inset 0 0 0 2px @theshell_accent; }
.theshell-widget checkbutton label { margin-left: 6px; }
.theshell-widget .crossed { text-decoration: line-through; opacity: 0.7; }
.theshell-widget .note { font-size: 0.84em; padding: 5px 17px 9px 17px; opacity: 0.85; }
.theshell-widget.small .note { padding: 3px 13px 7px 13px; }
.theshell-widget .stale { opacity: 0.6; }
.theshell-widget scrolledwindow, .theshell-widget viewport { background: transparent; border: none; box-shadow: none; }
.theshell-widget scrolledwindow undershoot, .theshell-widget scrolledwindow overshoot { background: none; box-shadow: none; }
`;

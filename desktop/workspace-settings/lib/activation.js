// A second `run-settings.sh` hands this Settings the activation token of the click
// that started it. With it the Core knows the user asked for the window. GTK 4 uses
// the token only when the window is given it: present() asks for one of its own,
// which the Core refuses in front of a fullscreen window, or more than 3 seconds
// after the click.
export function passActivationToken(commandLine, window) {
    const token = commandLine.get_platform_data()?.lookup_value('activation-token', null);
    if (token?.get_type_string() === 's') window?.set_startup_id(token.get_string()[0]);
}

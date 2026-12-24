import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';

const name = ARGV[0];
const app = new Gtk.Application({ application_id: `org.test.${name}` });
app.connect('activate', () => {
    const win = new Gtk.ApplicationWindow({
        application: app, title: name, default_width: 780, default_height: 520,
    });
    let count = 0;
    const button = new Gtk.Button();
    function record() {
        button.set_label(`${name}    /    Clicks    ${count}`);
        GLib.file_set_contents(`${GLib.get_user_runtime_dir()}/${name}.clicks`, String(count));
    }
    const clicks = new Gtk.GestureClick({ button: 0, propagation_phase: Gtk.PropagationPhase.CAPTURE });
    clicks.connect('pressed', () => {
        count++;
        record();
    });
    win.add_controller(clicks);
    const keys = new Gtk.EventControllerKey({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    keys.connect('key-pressed', (_controller, sym, _code, mods) => {
        if (sym === Gdk.KEY_Tab && (mods & Gdk.ModifierType.ALT_MASK))
            GLib.file_set_contents(`${GLib.get_user_runtime_dir()}/alt-tab`, name);
        if (sym === Gdk.KEY_F8)
            GLib.file_set_contents(`${GLib.get_user_runtime_dir()}/leaked-key`, name);
        return false;
    });
    win.add_controller(keys);
    win.set_child(button);
    record();
    win.present();
});
app.run([]);

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { accountWidget } from '../lib/chatgpt-widget.js';
import { accountCommand } from '../lib/chatgpt.js';

export async function testAccount(Gtk, dir, check, until) {
    const fake = dir + '/account';
    GLib.file_set_contents(fake, `#!/bin/sh
echo '{"open":"https://auth.openai.com/api/accounts/authorize?fake"}'
exec sleep 10
`);
    Gio.File.new_for_path(fake).set_attribute_uint32('unix::mode', 0o700, Gio.FileQueryInfoFlags.NONE, null);
    const cancel = new Gio.Cancellable();
    const result = await accountCommand(fake, 'login', null, cancel, () => cancel.cancel());
    check(result.cancelled, 'cancelling stops the account helper');

    let selected = null;
    let approved = false;
    let welcomed = 0;
    let signedIn = false;
    let localOnly = false;
    let waiting = true;
    const profile = 'a'.repeat(32);
    const events = [];
    async function command(_binary, action, _id, stop) {
        events.push(action);
        if (action === 'login' && waiting)
            return new Promise(resolve => stop.connect(() => resolve({ cancelled: true })));
        if (action === 'login') signedIn = true;
        if (action === 'logout') signedIn = false;
        return {
            accounts: signedIn ? [{ label: 'Test account', profile, signedIn, welcomed: !!welcomed }] : [],
            models: signedIn ? [{ slug: 'other', name: 'Other' }, { slug: 'gpt-6-luna', name: 'Luna' }] : [],
            revoked: true,
        };
    }
    const win = new Gtk.Window();
    const panel = accountWidget({
        window: () => win, binary: () => fake, command, privacy: () => 'Test',
        localOnly: () => localOnly,
        selection: () => selected,
        select: choice => { selected = choice; return true; },
        ask: async (_win, _title, _detail, welcome) => {
            if (welcome) welcomed++;
            return approved;
        },
    });
    function find(name, w = panel.widget) {
        if (w._title?.label === name || w.has_css_class(name) || (w instanceof Gtk.Button && w.label === name)) return w;
        for (let child = w.get_first_child(); child; child = child.get_next_sibling()) {
            const match = find(name, child);
            if (match) return match;
        }
        return null;
    }
    win.set_child(panel.widget);
    win.present();
    await until(() => events.includes('status') && find('chatgpt-login'), 'signed out');
    find('chatgpt-login').emit('clicked');
    find('Cancel').emit('clicked');
    check(!selected && find('chatgpt-login'), 'cancel restores the signed-out view');
    waiting = false;
    find('chatgpt-login').emit('clicked');
    await until(() => find('Sign out'), 'signed in after browser approval');
    check(!selected, 'sign-in alone never sends text');
    approved = true;
    find('Send my words to ChatGPT')._switch.set_active(true);
    await until(() => selected && find('ChatGPT model'), 'consent saves the selection');
    check(selected.profile === profile && selected.model === 'gpt-6-luna', 'prefer a fast listed model');
    find('ChatGPT model')._dropdown.set_selected(0);
    check(selected.model === 'other', 'save a different model');
    find('Refresh').emit('clicked');
    await until(() => find('Sign out'), 'refresh finished');
    check(welcomed === 1, 'show the plan notice once');
    find('Sign out').emit('clicked');
    await until(() => find('chatgpt-login'), 'sign out');
    check(!selected && !signedIn, 'sign out turns off the connection');
    find('chatgpt-login').emit('clicked');
    await until(() => selected && find('Sign out'), 'returning sign-in');
    check(welcomed === 1, 'returning sign-in skips the welcome');
    localOnly = true;
    events.length = 0;
    win.set_visible(false);
    win.present();
    await until(() => events.length && find('ChatGPT is paused'), 'local only');
    check(events.join() === 'status' && !find('ChatGPT model'), 'local only skips the model catalog');
    find('Sign out').emit('clicked');
    await until(() => !selected && !signedIn, 'sign out while paused');
    check(events.join() === 'status,logout', 'local only still allows sign out');
    win.destroy();
}

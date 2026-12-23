import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import { chooseDialog } from './dialog.js';
import { group, row, switchRow, comboRow, dim, clearCard } from './widgets.js';
import { accountCommand, errors, fastModel } from './chatgpt.js';

const usage = 'https://chatgpt.com/settings/usage';
const access = 'https://chatgpt.com/#settings/Security';

function button(label, click) {
    const b = new Gtk.Button({ label, valign: Gtk.Align.CENTER });
    b.connect('clicked', click);
    return b;
}

function branded(click) {
    const b = button('Continue with ChatGPT', click);
    const content = new Gtk.Box({ spacing: 9 });
    // Official asset from developers.openai.com/assets/siwc/sign-in-buttons/
    const logo = Gio.File.new_for_uri(import.meta.url).get_parent().get_child('chatgpt-logo-symbolic.svg');
    // The name makes GTK draw it in the color of the text next to it.
    content.append(new Gtk.Image({ gicon: new Gio.FileIcon({ file: logo }), pixel_size: 21 }));
    content.append(new Gtk.Label({ label: 'Continue with ChatGPT' }));
    b.set_child(content);
    b.add_css_class('chatgpt-login');
    return b;
}

const confirm = (window, message, detail, welcome, cancel) => chooseDialog(window, {
    message, detail, buttons: welcome ? ['Got it'] : ['Cancel', 'Allow'],
    cancel_button: 0, default_button: 0,
}, cancel).then(picked => picked === (welcome ? 0 : 1));

// The calling page owns consent and the selected profile and model.
export function accountWidget({ binary, selection, select, window, privacy, localOnly = () => false, command = accountCommand, ask = confirm }) {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
    let job = null;
    let accounts = [];
    let profile = null;
    let models = [];
    let message = '';
    let action = '';
    let preferred = null;
    let error = '';
    const current = () => accounts.find(a => a.profile === profile);

    function stop() {
        const old = job;
        job = null;
        if (action !== 'logout') old?.cancel();
        action = '';
    }

    async function run(next, id = null) {
        stop();
        const cancel = new Gio.Cancellable();
        job = cancel;
        action = next;
        error = message = '';
        render();
        const call = (op, key) => command(binary(), op, key, cancel);
        let reply = await call(next, id);
        if (job !== cancel) {
            // Signing out goes on when the page closes. What a new visit read may be older.
            if (next === 'logout' && ['', 'status'].includes(action) && box.get_mapped()) run('status');
            return;
        }
        if (reply.error) {
            error = reply.error;
            if (next !== 'status') reply = await call('status', null);
            if (job !== cancel) return;
        }
        if (reply.accounts) accounts = reply.accounts;
        const chosen = reply.profile ?? id ?? selection()?.profile ?? accounts[0]?.profile;
        if (profile !== chosen || error) models = [];
        profile = chosen;
        if (next === 'logout' && !error) {
            message = (reply.revoked ? 'Signed out. ' : 'Signed out here. OpenAI could not confirm sign-out. ')
                + 'To remove access, open Security and login in ChatGPT. Under Sign in with ChatGPT, choose Workspace and Disconnect.';
            models = [];
        }
        if (next === 'status' && current()?.signedIn && !error && !localOnly()) {
            reply = await call('cached', profile);
            if (job !== cancel) return;
            error = reply.paused ? 'quota' : reply.error || '';
        }
        if (reply.models) models = reply.models;
        if (current()?.signedIn && models.length && !error && ['login', 'models'].includes(next)) {
            const saved = selection();
            if (saved?.profile !== profile) {
                const approved = await ask(window(), 'Send your words to ChatGPT?', privacy(), false, cancel);
                if (job !== cancel) return;
                if (approved) select({ profile, model: fastModel(models, preferred).slug });
            } else if (!models.some(m => m.slug === saved.model)) {
                message = 'Your model is no longer available. Choose another.';
            }
            if (!current().welcomed && selection()?.profile === profile) {
                await ask(window(), "You're using your ChatGPT plan",
                    'Eligible requests use your plan or credits. You can manage usage and set limits in ChatGPT settings.', true, cancel);
                if (job !== cancel) return;
                const seen = await call('welcome', profile);
                if (job !== cancel) return;
                current().welcomed = !seen.error;
            }
        }
        action = '';
        job = null;
        render();
    }

    function render() {
        clearCard(box);
        const rows = [];
        const account = current();
        const active = selection();
        if (active && !action && !localOnly() && ((error && !models.length) || !account?.signedIn || active.profile !== profile)) {
            rows.push(row('Using ChatGPT plan', 'Turning this off stops requests.', button('Turn off', () => { select(null); render(); })));
        }
        if (action) {
            const waiting = action === 'login';
            rows.push(row(waiting ? 'Waiting for your browser' : action === 'logout' ? 'Signing out' : 'Checking your account',
                waiting ? 'Approve Workspace in your browser, then return here.' : null,
                waiting ? button('Cancel', () => { stop(); render(); }) : new Gtk.Spinner({ spinning: true })));
        } else if (localOnly()) {
            rows.push(row('ChatGPT is paused', 'Only assistants on this computer may answer. You can change this in AI assistants.',
                active ? button('Turn off ChatGPT', () => { select(null); render(); }) : null));
            if (error) rows.push(row('Could not check the account', errors[error] || errors.unavailable,
                button('Try again', () => run('status'))));
            for (const a of accounts.filter(a => a.signedIn)) {
                rows.push(row(a.label, null, button('Sign out', () => {
                    if (active?.profile === a.profile && !select(null)) return;
                    run('logout', a.profile);
                })));
            }
        } else if (!binary()) {
            rows.push(row('ChatGPT is unavailable', 'This installation has no account helper.'));
        } else {
            if (accounts.length) {
                rows.push(comboRow('ChatGPT account', null, [...accounts.map(a =>
                    a.label + (active?.profile === a.profile ? ' • In use' : '')), 'Add another account'],
                account ? accounts.indexOf(account) : accounts.length, i => {
                    profile = accounts[i]?.profile;
                    models = [];
                    preferred = null;
                    message = error = '';
                    if (current()?.signedIn) run('models', profile);
                    else render();
                }));
            }
            if (error === 'quota') rows.push(row('ChatGPT usage limit reached',
                'Check the limit for your plan or this app. Choose Refresh when you can use it again.',
                Gtk.LinkButton.new_with_label(usage, 'Manage usage')));
            else if (error) rows.push(row('Could not use ChatGPT', errors[error] || errors.unavailable,
                button('Try again', () => run(account?.signedIn ? 'models' : 'status', account?.profile))));
            if (account?.signedIn) {
                if (models.length) {
                    const selected = active?.profile === profile;
                    const pick = fastModel(models, selected ? active.model : preferred);
                    const choose = model => select({ profile, model: model.slug });
                    const missing = selected && pick.slug !== active.model;
                    const names = models.map(m => m.name);
                    if (missing) names.unshift('Choose a model');
                    const model = comboRow('ChatGPT model', missing ? 'Choose an available model.' : selected ? 'Using ChatGPT plan' : null,
                        names, missing ? 0 : models.indexOf(pick), i => {
                            const choice = models[i - Number(missing)];
                            if (!choice) return;
                            preferred = choice.slug;
                            if (selected && (!choose(choice) || missing)) render();
                        });
                    model.append(button('Refresh', () => run('models', profile)));
                    rows.push(model);
                    rows.push(switchRow('Send my words to ChatGPT', privacy(), selected, on => {
                        if (on) run('models', profile);
                        else { select(null); render(); }
                    }));
                } else if (!error || error === 'quota') rows.push(row('Choose a model', null, button('Refresh', () => run('models', profile))));
                rows.push(row('ChatGPT plan', 'Eligible requests use your plan or credits.',
                    button('Sign out', () => {
                        if (active?.profile === profile && !select(null)) return;
                        run('logout', profile);
                    })));
                if (error === 'authentication' || error === 'signInExpired')
                    rows.push(row('Sign in again', null, branded(() => run('login', profile))));
            } else if (error !== 'keyring') {
                const login = row('Sign in with ChatGPT',
                    'OpenAI checks your account. Workspace saves your sign-in in the keyring and keeps your account name after sign-out.',
                    branded(() => run('login', account?.profile)));
                login.orientation = Gtk.Orientation.VERTICAL;
                login.get_last_child().halign = Gtk.Align.START;
                rows.push(login);
            }
        }
        box.append(group(null, rows));
        if (message) box.append(dim(message));
        if (!action && (accounts.length || error === 'quota')) {
            const links = new Gtk.Box({ spacing: 8 });
            if (error !== 'quota') links.append(Gtk.LinkButton.new_with_label(usage, 'Manage usage'));
            links.append(Gtk.LinkButton.new_with_label(access, 'Disconnect in ChatGPT'));
            box.append(links);
        }
    }
    render();
    box.connect('map', () => { if (binary()) run('status'); });
    box.connect('unmap', stop);
    return { widget: box, stop, refresh: render };
}

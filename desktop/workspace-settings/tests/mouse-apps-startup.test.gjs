// Headless broadway tests for Mouse extra buttons, Default apps icons and
// dropdowns, shared icon fallback, and the Startup apps ListView picker.
// Uses a scratch XDG tree and private gtk4-broadwayd socket so nothing in
// the user's real config, autostart, or mimeapps is touched.
// Run: dbus-run-session -- gjs -m desktop/workspace-settings/tests/mouse-apps-startup.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_MOUSE_APPS_TEST_CHILD';

if (!GLib.getenv(CHILD)) {
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: mouse-apps-startup.test.gjs needs gtk4-broadwayd');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-mouse-apps-test-XXXXXX');
    const runtime = `${scratch}/runtime`;
    const cfgDir = `${scratch}/config`;
    const dataDir = `${scratch}/data`;
    const flatpakDir = `${scratch}/flatpak/exports/share`;
    const appDir = `${dataDir}/applications`;
    const autoDir = `${cfgDir}/autostart`;
    GLib.mkdir_with_parents(runtime, 0o700);
    GLib.mkdir_with_parents(`${cfgDir}/workspace`, 0o700);
    GLib.mkdir_with_parents(appDir, 0o755);
    GLib.mkdir_with_parents(`${dataDir}/mime`, 0o755);
    GLib.file_set_contents(`${dataDir}/mime/aliases`, 'video/x-matroska video/matroska\nvideo/x-msvideo video/vnd.avi\n');
    GLib.mkdir_with_parents(`${flatpakDir}/applications`, 0o755);
    GLib.mkdir_with_parents(autoDir, 0o755);
    // A one-icon hicolor theme so setAppIcon has a themed name that resolves.
    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>';
    GLib.mkdir_with_parents(`${dataDir}/icons/hicolor/scalable/apps`, 0o755);
    GLib.file_set_contents(`${dataDir}/icons/hicolor/index.theme`, [
        '[Icon Theme]', 'Name=Hicolor', 'Directories=scalable/apps', '',
        '[scalable/apps]', 'Size=16', 'MinSize=8', 'MaxSize=512', 'Type=Scalable', '',
    ].join('\n'));
    // The fallback names too: with no icon theme installed in the scratch tree
    // and none built into GTK, a missing fallback makes GTK's lookup recurse
    // until the stack overflows.
    for (const name of ['ws-test-app', 'application-x-executable-symbolic', 'image-missing']) {
        GLib.file_set_contents(`${dataDir}/icons/hicolor/scalable/apps/${name}.svg`, svg);
    }
    GLib.file_set_contents(`${scratch}/icon-file.svg`, svg);

    const writeDesktop = (dir, file, body) => GLib.file_set_contents(`${dir}/${file}`, body);
    writeDesktop(appDir, 'demo-browser.desktop', [
        '[Desktop Entry]',
        'Type=Application',
        'Name=Web Browser',
        'Exec=/usr/bin/env demo-browser %u',
        'Icon=web-browser-symbolic',
        'MimeType=x-scheme-handler/http;x-scheme-handler/https;text/html;',
        '',
    ].join('\n'));
    writeDesktop(`${flatpakDir}/applications`, 'org.example.FlatpakPlayer.desktop', [
        '[Desktop Entry]',
        'Type=Application',
        'Name=Flatpak Player',
        'Exec=/usr/bin/true %f',
        'Icon=ws-test-app',
        'MimeType=video/mp4;',
        'X-Flatpak=org.example.FlatpakPlayer',
        '',
    ].join('\n'));
    writeDesktop(appDir, 'demo-alt.desktop', [
        '[Desktop Entry]',
        'Type=Application',
        'Name=Alt Browser',
        'Exec=/usr/bin/env demo-alt %u',
        'Icon=nonexistent-icon-xyz',
        'MimeType=x-scheme-handler/https;',
        '',
    ].join('\n'));
    writeDesktop(appDir, 'demo-notes.desktop', [
        '[Desktop Entry]',
        'Type=Application',
        'Name=Notes',
        'Exec=/usr/bin/env demo-notes',
        'Icon=document-edit-symbolic',
        'MimeType=inode/directory;',
        '',
    ].join('\n'));
    writeDesktop(appDir, 'demo-hidden.desktop', [
        '[Desktop Entry]',
        'Type=Application',
        'Name=Hidden Tool',
        'Exec=/usr/bin/true',
        'NoDisplay=true',
        'MimeType=text/plain;application/pdf;',
        '',
    ].join('\n'));
    writeDesktop(appDir, 'demo-folder.desktop', [
        '[Desktop Entry]',
        'Type=Application',
        'Name=Folder Tool',
        'Exec=/usr/bin/true',
        'NoDisplay=true',
        '',
    ].join('\n'));
    writeDesktop(autoDir, 'demo-notes.desktop', [
        '[Desktop Entry]',
        'Type=Application',
        'Name=Notes',
        'Exec=/usr/bin/env demo-notes',
        'Icon=document-edit-symbolic',
        'Hidden=true',
        'X-GNOME-Autostart-enabled=false',
        '',
    ].join('\n'));

    const updateDb = GLib.find_program_in_path('update-desktop-database');
    if (updateDb) {
        Gio.Subprocess.new([updateDb, appDir], Gio.SubprocessFlags.NONE).wait(null);
        Gio.Subprocess.new([updateDb, `${flatpakDir}/applications`], Gio.SubprocessFlags.NONE).wait(null);
    }

    GLib.file_set_contents(`${cfgDir}/mimeapps.list`, [
        '[Default Applications]',
        'x-scheme-handler/http=demo-browser.desktop',
        'x-scheme-handler/https=demo-browser.desktop',
        'text/html=demo-browser.desktop',
        'inode/directory=missing.desktop;demo-folder.desktop;',
        'application/pdf=missing.desktop;',
        'application/x-example=demo-notes.desktop;',
        '',
        '[Added Associations]',
        'x-scheme-handler/http=demo-notes.desktop;',
        'application/x-example=demo-notes.desktop;',
        '',
        '[Removed Associations]',
        'application/x-example=demo-hidden.desktop;',
        '',
    ].join('\n'));
    GLib.file_set_contents(`${cfgDir}/workspace-mimeapps.list`, [
        '[Default Applications]',
        'text/plain=demo-hidden.desktop;',
        '',
    ].join('\n'));
    GLib.file_set_contents(`${appDir}/mimeapps.list`, [
        '[Default Applications]',
        'text/plain=demo-notes.desktop;',
        'application/pdf=demo-hidden.desktop;',
        '',
    ].join('\n'));
    GLib.file_set_contents(`${cfgDir}/workspace/config.json`, JSON.stringify({ bars: [] }));

    let display = null;
    let server = null;
    const launcher = new Gio.SubprocessLauncher({
        flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE,
    });
    launcher.setenv('XDG_RUNTIME_DIR', runtime, true);
    for (let i = 0; i < 5 && !server; i++) {
        display = `:${60 + Math.floor(Math.random() * 400)}`;
        const s = launcher.spawnv([broadwayd, '-u', `${scratch}/http-${i}.sock`, display]);
        GLib.usleep(300 * 1000);
        while (GLib.MainContext.default().iteration(false)) { /* drain */ }
        if (s.get_identifier() !== null) server = s;
        else s.wait(null);
    }
    if (!server) throw new Error('could not start gtk4-broadwayd');

    try {
        let env = GLib.get_environ();
        for (const [k, v] of [
            [CHILD, '1'],
            ['XDG_CONFIG_HOME', cfgDir],
            ['XDG_CONFIG_DIRS', `${scratch}/empty-config`],
            ['XDG_CURRENT_DESKTOP', 'Workspace:GNOME'],
            ['XDG_DATA_HOME', dataDir],
            ['XDG_DATA_DIRS', flatpakDir],
            ['XDG_STATE_HOME', `${scratch}/state`],
            ['XDG_CACHE_HOME', `${scratch}/cache`],
            ['XDG_RUNTIME_DIR', runtime],
            ['GIO_USE_VFS', 'local'],
            ['GTK_A11Y', 'none'],
            ['GDK_DEBUG', 'no-portals'],
            ['GSETTINGS_BACKEND', 'memory'],
            ['GDK_BACKEND', 'broadway'],
            ['BROADWAY_DISPLAY', display],
        ]) env = GLib.environ_setenv(env, k, v, true);
        for (const k of ['WAYLAND_DISPLAY', 'DISPLAY', 'WORKSPACE_CONFIG']) {
            env = GLib.environ_unsetenv(env, k);
        }
        const self = GLib.filename_from_uri(import.meta.url)[0];
        const [, out, err, status] = GLib.spawn_sync(
            null,
            [GLib.find_program_in_path('gjs') ?? 'gjs', '-m', self],
            env,
            GLib.SpawnFlags.DEFAULT,
            null,
        );
        const text = (bytes) => new TextDecoder().decode(bytes).trim();
        if (text(out)) print(text(out));
        if (text(err)) printerr(text(err));
        GLib.spawn_check_wait_status(status);
    } finally {
        server.force_exit();
        server.wait(null);
        Gio.Subprocess.new(['rm', '-rf', '--', scratch], Gio.SubprocessFlags.NONE).wait(null);
    }
} else {
    await runChild();
}

async function runChild() {
    let assertions = 0;
    const assert = (ok, msg) => {
        if (!ok) throw new Error(msg);
        assertions++;
    };
    const wait = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        resolve();
        return GLib.SOURCE_REMOVE;
    }));
    const all = (w, fn, out = []) => {
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            if (fn(c)) out.push(c);
            all(c, fn, out);
        }
        return out;
    };
    const isDescendant = (ancestor, node) => {
        for (let cur = node; cur; cur = cur.get_parent()) {
            if (cur === ancestor) return true;
        }
        return false;
    };
    const findPicker = (parentWin) => {
        const toplevels = Gtk.Window.get_toplevels();
        for (let i = 0; i < toplevels.get_n_items(); i++) {
            const w = toplevels.get_item(i);
            if (w !== parentWin && w.get_title() === 'Add startup app') return w;
        }
        return null;
    };

    assert(GLib.get_user_config_dir().includes('workspace-mouse-apps-test-'),
        'refusing to run outside scratch XDG_CONFIG_HOME');

    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const Gdk = (await import('gi://Gdk?version=4.0')).default;

    const { group, row, inputConfig, setAppIcon } = await import('../lib/widgets.js');
    const { default: mousePage } = await import('../pages/mouse.js');
    const { default: appsPage } = await import('../pages/apps.js');
    const { default: startupPage, targetFilename } = await import('../pages/startup.js');

    // 1. group() positional description matches PR #294 and leaves plain callers unchanged.
    const plainGroup = group('Plain', [row('One', null, null)]);
    assert(plainGroup._description === null, 'group() without description sets _description to null');
    assert(!all(plainGroup, (c) => c.has_css_class('settings-group-description')).length,
        'group() without description creates no description label');

    const descGroup = group('With desc', [row('One', null, null)], 'Explains group.');
    const descLabels = all(descGroup, (c) => c.has_css_class('settings-group-description'));
    assert(descLabels.length === 1 && descLabels[0].get_label() === 'Explains group.',
        'group() with description adds a settings-group-description label');
    assert(descGroup._description === descLabels[0], 'group() exposes _description handle');
    assert(!all(descGroup._card, (c) => c.has_css_class('settings-group-description')).length,
        'group description sits outside the card');

    // 2. Shared setAppIcon helper falls back cleanly when an icon is missing.
    const testImg = new Gtk.Image({ pixel_size: 20 });
    setAppIcon(testImg, 'nonexistent-icon-xyz');
    assert(testImg.get_icon_name() === 'application-x-executable-symbolic',
        'setAppIcon falls back to application-x-executable-symbolic for missing names');
    setAppIcon(testImg, null);
    assert(testImg.get_icon_name() === 'application-x-executable-symbolic',
        'setAppIcon falls back to application-x-executable-symbolic for null');
    setAppIcon(testImg, 'ws-test-app');
    assert(testImg.get_gicon() instanceof Gio.ThemedIcon
        && testImg.get_gicon().get_names().includes('ws-test-app'),
        'setAppIcon keeps an installed themed icon');
    const iconFile = `${GLib.path_get_dirname(GLib.get_user_config_dir())}/icon-file.svg`;
    setAppIcon(testImg, iconFile);
    assert(testImg.get_gicon() instanceof Gio.FileIcon
        && testImg.get_gicon().get_file().get_path() === iconFile,
        'setAppIcon keeps a regular icon file path as a Gio.FileIcon');
    const bigIcon = `${GLib.path_get_dirname(GLib.get_user_config_dir())}/huge-icon.png`;
    GLib.spawn_sync(null, ['/usr/bin/truncate', '-s', '3M', bigIcon], null, 0, null);
    for (const bad of [GLib.get_user_config_dir(), '/dev/zero', bigIcon, '/proc/self/pagemap']) {
        setAppIcon(testImg, bad);
        assert(testImg.get_icon_name() === 'application-x-executable-symbolic',
            `setAppIcon falls back for the non-regular path ${bad}`);
    }

    // 2b. A desktop id never names a file outside the autostart dir.
    for (const [id, want] of [['../evil', 'evil.desktop'], ['a/b.desktop', 'b.desktop'],
        ['..', 'app.desktop'], ['', 'app.desktop'], ['demo.desktop', 'demo.desktop']]) {
        const got = targetFilename({ get_filename: () => null, get_id: () => id });
        assert(got === want, `targetFilename(${JSON.stringify(id)}) is ${want}, got ${got}`);
    }

    // 3. Mouse page: Extra mouse buttons description, concise button label, and (default) in open list.
    const win = new Gtk.Window();
    const teardowns = [];
    const ctx = {
        getWindow: () => win,
        oops: (m) => { throw new Error(`unexpected oops: ${m}`); },
        onTeardown: (fn) => teardowns.push(fn),
    };
    win.set_child(mousePage.build(ctx));
    win.present();
    await wait(50);

    const extraHeading = all(win, (c) => c instanceof Gtk.Label && c.get_label() === 'Extra mouse buttons')[0];
    assert(extraHeading, 'Extra mouse buttons heading is present');
    const extraGroup = extraHeading.get_parent().get_parent();
    assert(all(extraGroup, (c) => c.has_css_class('settings-group-description')).length === 1,
        'Extra mouse buttons group has one description under its heading');
    assert(!all(extraGroup._card, (c) => c instanceof Gtk.Label && c.get_label().includes('Most mice')).length,
        'Extra mouse buttons card does not contain the loose description text');

    const mouseDropdowns = all(extraGroup._card, (c) => c instanceof Gtk.DropDown);
    assert(mouseDropdowns.length === 5, `expected 5 extra button dropdowns, got ${mouseDropdowns.length}`);
    const firstDd = mouseDropdowns[0];
    assert(firstDd.get_selected_item().get_string() === 'Send to app',
        `expected button label "Send to app", got "${firstDd.get_selected_item().get_string()}"`);
    assert(firstDd.get_list_factory(), 'Mouse extra-button dropdown sets a separate list_factory');

    // Open the dropdown list and check that item 0 marks the default as "Send to app (default)".
    const mousePop = all(firstDd, (c) => c instanceof Gtk.Popover)[0];
    if (mousePop) mousePop.set_autohide(false);
    const mouseToggle = all(firstDd, (c) => c instanceof Gtk.ToggleButton)[0];
    assert(mouseToggle, 'Mouse dropdown has a toggle button');
    mouseToggle.set_active(true);
    let openLabels = [];
    for (let i = 0; i < 80 && openLabels.length < 2; i++) {
        await wait(25);
        openLabels = all(mousePop, (c) => c instanceof Gtk.Label).map((l) => l.get_label());
    }
    assert(openLabels.includes('Send to app (default)'),
        `expected "Send to app (default)" in open dropdown list, got ${JSON.stringify(openLabels)}`);
    mouseToggle.set_active(false);
    await wait(20);

    firstDd.set_selected(1);
    assert(inputConfig().mouse.buttons.back === 'overview', 'picking overview writes back=overview');
    firstDd.set_selected(0);
    assert(!inputConfig().mouse.buttons?.back, 'picking Send to app removes back binding');
    for (const fn of teardowns.splice(0)) fn();

    // 4. Default apps page: category icons, dropdown icons, fallback, and default setting.
    let appsHasGiconCalls = 0;
    const origHasGicon = Gtk.IconTheme.prototype.has_gicon;
    Gtk.IconTheme.prototype.has_gicon = function (...args) {
        appsHasGiconCalls++;
        return origHasGicon.apply(this, args);
    };
    try {
        win.set_child(appsPage.build(ctx));
        await wait(50);
        // 4 distinct non-null themed icons exist across the fixture's installed apps;
        // each should be resolved once even when bound in both button and list views.
        assert(appsHasGiconCalls <= 4,
            `Default apps resolves each distinct icon once on build (got ${appsHasGiconCalls} has_gicon calls)`);
    } finally {
        Gtk.IconTheme.prototype.has_gicon = origHasGicon;
    }

    const catIcons = all(win, (c) => c instanceof Gtk.Image && c.has_css_class('apps-category-icon'));
    assert(catIcons.length === 8, `expected 8 category icons, got ${catIcons.length}`);
    const dropdownFor = (label) => {
        const title = all(win, (c) => c instanceof Gtk.Label && c.get_label() === label)[0];
        const dd = title && all(title.get_parent().get_parent(), (c) => c instanceof Gtk.DropDown)[0];
        assert(dd, `${label} category has a dropdown`);
        return dd;
    };
    const labels = (dd) => {
        const model = dd.get_model();
        return Array.from({ length: model.get_n_items() }, (_, i) => model.get_item(i).label).join(', ');
    };
    const webDd = dropdownFor('Web');
    assert(webDd.get_factory() && webDd.get_list_factory(), 'Default apps dropdown sets both factory and list_factory');
    assert(webDd.get_selected_item().label === 'Web Browser',
        `expected Web Browser selected, got ${webDd.get_selected_item().label}`);
    assert(labels(webDd) === 'Alt Browser, Web Browser',
        `Web candidates are sorted and declare a Web type, got ${labels(webDd)}`);
    const webBtnImages = all(webDd, (c) => c instanceof Gtk.Image && c.has_css_class('apps-item-icon'));
    assert(webBtnImages.length >= 1, 'Default apps dropdown button renders an app icon');

    const filesDd = dropdownFor('Files');
    assert(filesDd.get_selected_item().label === 'Folder Tool' && labels(filesDd) === 'Folder Tool, Notes',
        'Files uses the first installed explicit default even if it is hidden and declares no related MIME type');
    assert(dropdownFor('Text').get_selected_item().label === 'Hidden Tool',
        'The desktop-specific default takes precedence over a data-directory default');
    assert(dropdownFor('PDF').get_selected_item().label === 'Hidden Tool',
        'A stale user default falls through to the next mimeapps.list');
    const mailDd = dropdownFor('Mail');
    assert(mailDd.get_selected_item().label === 'None set' && !mailDd.get_sensitive(),
        'Mail shows None set and disables the picker when it has no handlers');
    const videoDd = dropdownFor('Video');
    assert(labels(videoDd) === 'None set, Flatpak Player' && videoDd.get_selected_item().label === 'None set',
        'Video shows None set when its only handler is an implicit default');
    const player = videoDd.get_model().get_item(1).app;
    assert(player.get_id() === 'org.example.FlatpakPlayer.desktop' &&
        player.get_icon().get_names().includes('ws-test-app'),
        'Flatpak export keeps its desktop ID and icon');

    const webModelBefore = webDd.get_model();
    const mailModelBefore = mailDd.get_model();
    let getAllCount = 0;
    let selHasGiconCalls = 0;
    const origGetAll = Gio.AppInfo.get_all;
    const origSelHasGicon = Gtk.IconTheme.prototype.has_gicon;
    Gio.AppInfo.get_all = function (...args) {
        getAllCount++;
        return origGetAll.apply(this, args);
    };
    Gtk.IconTheme.prototype.has_gicon = function (...args) {
        selHasGiconCalls++;
        return origSelHasGicon.apply(this, args);
    };
    try {
        webDd.set_selected(0);
        videoDd.set_selected(1);
        filesDd.set_selected(1);
        await wait(30);
        assert(getAllCount === 0,
            `local default changes reuse the cached app list instead of calling get_all (got ${getAllCount})`);
        assert(selHasGiconCalls === 0,
            `local default changes reuse cached icons instead of re-checking the icon theme (got ${selHasGiconCalls})`);
        assert(webDd.get_model() === webModelBefore,
            'switching Web between already-listed choices keeps its ListStore without rebuilding');
        assert(mailDd.get_model() === mailModelBefore,
            'unrelated rows keep their ListStore when another category changes');
    } finally {
        Gio.AppInfo.get_all = origGetAll;
        Gtk.IconTheme.prototype.has_gicon = origSelHasGicon;
    }
    const mimeappsPath = `${GLib.get_user_config_dir()}/mimeapps.list`;
    const written = new GLib.KeyFile();
    written.load_from_file(mimeappsPath, GLib.KeyFileFlags.NONE);
    const defaults = 'Default Applications';
    const assertDefault = (type, id) => {
        const canonical = Gio.content_type_from_mime_type(type);
        assert(written.get_string_list(defaults, canonical)[0] === id,
            `mimeapps.list stores ${id} as the default for ${type}`);
        assert(Gio.AppInfo.get_default_for_type(type, false)?.get_id() === id,
            `Gio resolves ${id} as the default for ${type}`);
    };
    for (const type of ['x-scheme-handler/http', 'x-scheme-handler/https', 'text/html']) {
        assertDefault(type, 'demo-alt.desktop');
    }
    for (const type of ['video/mp4', 'video/x-matroska', 'video/webm', 'video/quicktime', 'video/mpeg', 'video/x-msvideo']) {
        assertDefault(type, 'org.example.FlatpakPlayer.desktop');
    }
    assert(written.get_string_list(defaults, 'video/matroska')[0] === 'org.example.FlatpakPlayer.desktop',
        'Video writes the canonical Matroska type when the MIME database maps its alias');
    assertDefault('inode/directory', 'demo-notes.desktop');
    assert(labels(filesDd) === 'Notes' && filesDd.get_selected_item().label === 'Notes',
        'Changing the Files default removes the old undeclared handler from its choices');
    assert(written.get_string_list(defaults, 'application/x-example')[0] === 'demo-notes.desktop' &&
        written.get_string_list('Added Associations', 'application/x-example')[0] === 'demo-notes.desktop' &&
        written.get_string_list('Removed Associations', 'application/x-example')[0] === 'demo-hidden.desktop',
        'Changing defaults preserves unrelated defaults, additions and removals');
    assert(labels(videoDd) === 'Flatpak Player' && videoDd.get_selected_item().label === 'Flatpak Player',
        'Selecting an explicit video default removes the None set placeholder');
    const videoIcon = all(videoDd, (c) => c instanceof Gtk.Image && c.has_css_class('apps-item-icon'))[0];
    assert(videoIcon?.get_gicon()?.get_names().includes('ws-test-app'),
        'The selected Flatpak app renders its exported icon');
    const altIcon = all(webDd, (c) => c instanceof Gtk.Image && c.has_css_class('apps-item-icon'))[0];
    assert(altIcon?.get_icon_name() === 'application-x-executable-symbolic',
        `missing app icon falls back to application-x-executable-symbolic, got ${altIcon?.get_icon_name()}`);

    written.set_string_list(defaults, 'x-scheme-handler/http', ['demo-browser.desktop']);
    written.save_to_file(mimeappsPath);
    for (let i = 0; i < 40 && webDd.get_selected_item().label !== 'Web Browser'; i++) await wait(25);
    assert(webDd.get_selected_item().label === 'Web Browser',
        'The page follows an external change to the default while open');
    written.load_from_file(mimeappsPath, GLib.KeyFileFlags.NONE);
    assert(written.get_string_list(defaults, 'x-scheme-handler/https')[0] === 'demo-alt.desktop',
        'Refreshing after an external edit does not write other types in the category');

    // Burst of external writes outside the self-write window debounces to one get_all() scan.
    // GLib reports the first write only, until somebody reads the apps again, so the page
    // scans 120 ms after that one. On a busy computer the burst can take longer than that,
    // and then one more scan for each further 120 ms is right.
    await wait(450);
    let burstGetAll = 0;
    const origBurstGetAll = Gio.AppInfo.get_all;
    Gio.AppInfo.get_all = function (...args) {
        burstGetAll++;
        return origBurstGetAll.apply(this, args);
    };
    try {
        const start = GLib.get_monotonic_time();
        for (const id of ['demo-alt.desktop', 'demo-browser.desktop', 'demo-alt.desktop', 'demo-browser.desktop', 'demo-alt.desktop']) {
            written.set_string_list(defaults, 'x-scheme-handler/http', [id]);
            written.save_to_file(mimeappsPath);
            await wait(5);
        }
        const took = (GLib.get_monotonic_time() - start) / 1000;
        for (let i = 0; i < 80 && webDd.get_selected_item().label !== 'Alt Browser'; i++) await wait(25);
        assert(webDd.get_selected_item().label === 'Alt Browser',
            'Debounced burst converges on the latest external default');
        const scans = 1 + Math.floor((took + 60) / 120);
        assert(burstGetAll >= 1 && burstGetAll <= scans,
            `5 external writes within ${Math.round(took)} ms need at most ${scans} get_all() scans, got ${burstGetAll}`);

        // Hidden (unmapped) page defers external refreshes until mapped again.
        burstGetAll = 0;
        const pageWidget = win.get_child();
        pageWidget.set_visible(false);
        await wait(20);
        written.set_string_list(defaults, 'x-scheme-handler/http', ['demo-browser.desktop']);
        written.save_to_file(mimeappsPath);
        await wait(250);
        assert(burstGetAll === 0 && webDd.get_selected_item().label === 'Alt Browser',
            'External changes do not scan apps while the Default apps page is hidden');
        pageWidget.set_visible(true);
        await wait(50);
        assert(burstGetAll === 1 && webDd.get_selected_item().label === 'Web Browser',
            'Showing the hidden page applies the deferred external refresh once');
    } finally {
        Gio.AppInfo.get_all = origBurstGetAll;
    }

    for (const fn of teardowns.splice(0)) fn();

    // After teardown, external mimeapps edits must not refresh the closed page.
    written.set_string_list(defaults, 'x-scheme-handler/http', ['demo-alt.desktop']);
    written.save_to_file(mimeappsPath);
    await wait(200);
    assert(webDd.get_selected_item().label === 'Web Browser',
        'External mimeapps changes after teardown do not refresh the closed page');
    // Restore mimeapps.list for any later checks.
    written.set_string_list(defaults, 'x-scheme-handler/http', ['demo-browser.desktop']);
    written.save_to_file(mimeappsPath);

    // 5. Startup apps page: icons on rows, Add app button, ListView picker, and Escape close.
    win.set_child(startupPage.build(ctx));
    await wait(50);

    assert(!all(win, (c) => c instanceof Gtk.DropDown).length, 'Startup page has no always-visible dropdown');
    const startupIcons = all(win, (c) => c instanceof Gtk.Image && c.has_css_class('startup-app-icon'));
    assert(startupIcons.length === 1, `expected 1 startup row icon, got ${startupIcons.length}`);
    assert(all(win, (c) => c instanceof Gtk.Label && c.get_label().includes('standard autostart entries')).length === 1,
        'Startup footnote stays');

    const addBtn = all(win, (c) => c instanceof Gtk.Button && c.get_label() === 'Add app')[0];
    assert(addBtn, 'Add app button exists');

    // Escape closes the picker even while the SearchEntry holds focus (with text or empty).
    addBtn.emit('clicked');
    await wait(50);
    const escPicker = findPicker(win);
    assert(escPicker, 'Add startup app dialog opened for Escape check');
    const escSearch = all(escPicker, (c) => c instanceof Gtk.SearchEntry)[0];
    assert(escSearch, 'Picker has a SearchEntry');
    assert(isDescendant(escSearch, escPicker.get_focus()), 'SearchEntry holds focus when the picker opens');
    const controllers = escPicker.observe_controllers();
    // Gtk.Window installs a capture-phase key controller of its own, so try each one.
    const captureKeys = [];
    for (let i = 0; i < controllers.get_n_items(); i++) {
        const c = controllers.get_item(i);
        if (c instanceof Gtk.EventControllerKey && c.get_propagation_phase() === Gtk.PropagationPhase.CAPTURE) {
            captureKeys.push(c);
        }
    }
    assert(captureKeys.length, 'Picker installs its Escape EventControllerKey in CAPTURE phase');
    escSearch.set_text('web');
    assert(captureKeys.every((c) => c.emit('key-pressed', Gdk.KEY_a, 0, 0) === false),
        'capture controllers let other keys through to the search entry');
    assert(findPicker(win), 'a non-Escape key leaves the picker open');
    assert(captureKeys.some((c) => c.emit('key-pressed', Gdk.KEY_Escape, 0, 0) === true),
        'a capture controller consumes Escape');
    await wait(50);
    assert(!findPicker(win), 'Escape with the SearchEntry focused closes the picker');

    // Gtk.SearchEntry's own Escape shortcut emits stop-search; that path closes it too.
    addBtn.emit('clicked');
    await wait(50);
    const stopPicker = findPicker(win);
    assert(stopPicker, 'Add startup app dialog reopens for the stop-search check');
    all(stopPicker, (c) => c instanceof Gtk.SearchEntry)[0].emit('stop-search');
    await wait(50);
    assert(!findPicker(win), 'stop-search on the SearchEntry closes the picker');

    // Reopen and verify Gtk.ListView + Gio.ListStore + Gtk.FilterListModel behavior.
    addBtn.emit('clicked');
    await wait(50);
    const picker = findPicker(win);
    assert(picker, 'Add startup app dialog reopens after Escape');

    const listView = all(picker, (c) => c instanceof Gtk.ListView)[0];
    assert(listView, 'Picker uses Gtk.ListView');
    assert(!all(picker, (c) => c instanceof Gtk.ListBox).length, 'Picker no longer uses Gtk.ListBox');
    const selectionModel = listView.get_model();
    assert(selectionModel instanceof Gtk.NoSelection, 'ListView uses Gtk.NoSelection');
    const filterModel = selectionModel.get_model();
    assert(filterModel instanceof Gtk.FilterListModel, 'ListView wraps a Gtk.FilterListModel');
    const baseStore = filterModel.get_model();
    assert(baseStore instanceof Gio.ListStore, 'FilterListModel wraps a Gio.ListStore');

    const modelItems = [];
    for (let i = 0; i < filterModel.get_n_items(); i++) modelItems.push(filterModel.get_item(i));
    const pickerNames = modelItems.map((it) => it.displayName);
    assert(JSON.stringify(pickerNames) === JSON.stringify(['Alt Browser', 'Flatpak Player', 'Notes', 'Web Browser']),
        `expected sorted visible apps without Hidden Tool, got ${JSON.stringify(pickerNames)}`);

    const notesPos = modelItems.findIndex((it) => it.displayName === 'Notes');
    assert(modelItems[notesPos].added, 'Notes is marked added in the picker model');
    // Activating an already-added position must leave the entry and dialog untouched.
    listView.emit('activate', notesPos);
    await wait(30);
    assert(findPicker(win) === picker, 'activating an already-added item keeps the picker open');
    const [, notesBytes] = GLib.file_get_contents(`${GLib.get_user_config_dir()}/autostart/demo-notes.desktop`);
    assert(new TextDecoder().decode(notesBytes).includes('Hidden=true'),
        'activating an already-added item did not overwrite demo-notes.desktop');

    const searchEntry = all(picker, (c) => c instanceof Gtk.SearchEntry)[0];
    const autostartCount = () => {
        const en = Gio.File.new_for_path(`${GLib.get_user_config_dir()}/autostart`)
            .enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
        let n = 0;
        while (en.next_file(null)) n++;
        en.close(null);
        return n;
    };
    const beforeEnter = autostartCount();
    searchEntry.emit('activate');
    await wait(30);
    assert(findPicker(win) === picker && autostartCount() === beforeEnter,
        'Enter in an empty search box adds nothing and keeps the picker open');
    searchEntry.set_text('web');
    // Gtk.SearchEntry debounces search-changed by 150 ms by default.
    for (let i = 0; i < 20 && filterModel.get_n_items() !== 1; i++) await wait(25);
    assert(filterModel.get_n_items() === 1 && filterModel.get_item(0).displayName === 'Web Browser',
        `expected filter to narrow to Web Browser, got ${filterModel.get_n_items()} item(s)`);

    listView.emit('activate', 0);
    await wait(50);

    const afterIcons = all(win, (c) => c instanceof Gtk.Image && c.has_css_class('startup-app-icon'));
    assert(afterIcons.length === 2, `expected 2 startup rows after picking Web Browser, got ${afterIcons.length}`);
    assert(GLib.file_test(`${GLib.get_user_config_dir()}/autostart/demo-browser.desktop`, GLib.FileTest.EXISTS),
        'demo-browser.desktop was copied into autostart');

    // Reopening the picker marks both Notes and Web Browser as Added.
    addBtn.emit('clicked');
    await wait(50);
    const picker2 = findPicker(win);
    assert(picker2, 'Add startup app dialog reopens cleanly');
    const lv2 = all(picker2, (c) => c instanceof Gtk.ListView)[0];
    const fm2 = lv2.get_model().get_model();
    let webAdded = false;
    for (let i = 0; i < fm2.get_n_items(); i++) {
        const it = fm2.get_item(i);
        if (it.displayName === 'Web Browser') webAdded = it.added;
    }
    assert(webAdded, 'newly added Web Browser is now marked Added in the reopened picker');
    // Typing and closing inside the 150 ms search debounce must not filter the closed picker.
    const shownBefore = fm2.get_n_items();
    all(picker2, (c) => c instanceof Gtk.SearchEntry)[0].set_text('zzz');
    all(picker2, (c) => c instanceof Gtk.Button && c.get_label() === 'Cancel')[0].emit('clicked');
    await wait(250);
    assert(fm2.get_n_items() === shownBefore, 'a search pending at close does not filter the closed picker');

    for (const fn of teardowns.splice(0)) fn();
    win.destroy();
    print(`mouse-apps-startup.test.gjs: ${assertions} assertions passed`);
}

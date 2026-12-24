// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/microphone.test.gjs
import GLib from 'gi://GLib';
import { capturePrivacy } from '../extensions/system-control@workspace/extension.js';

const here = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const [, bytes] = GLib.file_get_contents(GLib.build_filenamev([here, 'pw-dump', 'audio-capture.json']));
const sample = new TextDecoder().decode(bytes);
const byId = (objects, id) => objects.find((o) => o.id === id).info;
const edit = (fn) => {
    const objects = JSON.parse(sample);
    fn(objects);
    return JSON.stringify(objects);
};
const removeLinks = (...ids) => edit((objects) => {
    for (const id of ids) objects.splice(objects.findIndex((o) => o.id === id), 1);
});

function check(dump, micApps, label) {
    const actual = capturePrivacy(dump, () => false);
    const expected = micApps === null ? null : { camera: false, micApps };
    if (JSON.stringify(actual) !== JSON.stringify(expected)) {
        throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
    print(`ok ${label}`);
}

check(removeLinks(120), [], 'desktop capture leaves the mic icon off');
check(removeLinks(119), ['Web browser'], 'mic capture lists the app from its client');
check(sample, ['Web browser'], 'simultaneous mic and desktop capture lists only the mic app');
check(removeLinks(119, 120), [], 'unlinked capture streams leave the mic icon off');

check(edit((objects) => {
    const stream = byId(objects, 98).props;
    stream['node.name'] = 'alsa_input.usb-mic';
    stream['target.object'] = 'alsa_input.usb-mic';
    stream['stream.capture.sink'] = false;
    const micStream = byId(objects, 105).props;
    micStream['target.object'] = 'virtual_sink.monitor';
    micStream['stream.capture.sink'] = true;
    micStream['port.monitor'] = true;
}), ['Web browser'], 'both routes follow links despite client claims');

check(edit((objects) => {
    byId(objects, 119)['output-node-id'] = 75;
    byId(objects, 119)['output-port-id'] = 103;
    objects.splice(objects.findIndex((o) => o.id === 120), 1);
}), [], 'a virtual sink monitor leaves the mic icon off');

check(edit((objects) => {
    byId(objects, 81).props['port.monitor'] = true;
}), [], 'a monitor port on a source node leaves the mic icon off');

check(edit((objects) => {
    byId(objects, 119)['output-node-id'] = 48;
    byId(objects, 119)['output-port-id'] = 81;
    byId(objects, 98).props['application.name'] = 'OBS\nStudio\u202e';
}), ['OBS Studio', 'Web browser'], 'two mic apps have plain one-line labels');

check(edit((objects) => {
    objects.push({ ...objects.find((o) => o.id === 120), id: 121 });
}), ['Web browser'], 'multiple links from the mic list an app once');

check(edit((objects) => {
    objects.find((o) => o.id === 48).info.props['media.class'] = 'Audio/Source/Virtual';
}), ['Web browser'], 'a mic routed through a virtual filter source shows the icon');

check('', [], 'an empty graph leaves the mic icon off');
check(sample.slice(0, -5), null, 'a truncated graph gives no reading');

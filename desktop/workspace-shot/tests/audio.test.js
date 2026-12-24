// Checks for the screen recorder's sound choice (audio.js): the three choices and
// their order, reading run-recorder.sh --probe-audio, what a recording uses when a
// device is missing (never more than the user picked, so never the microphone
// unless chosen), and the REC flag.
//
//   dbus-run-session -- gjs -m desktop/workspace-shot/tests/audio.test.js
import System from 'system';
import {
    AUDIO_CHOICES,
    AUDIO_UNCHECKED,
    audioChoice,
    audioFlag,
    cleanAudio,
    effectiveAudio,
    encoderFlag,
    parseAudioProbe,
} from '../audio.js';

let failures = 0;
let passes = 0;
function check(name, ok, detail = '') {
    if (ok) {
        passes += 1;
    } else {
        failures += 1;
        printerr(`FAIL ${name}${detail ? `: ${detail}` : ''}`);
    }
}
const eq = (a, b) => JSON.stringify(a) === JSON.stringify(b);

// The choices.
check('three choices, no audio first', eq(AUDIO_CHOICES.map((c) => c.id), ['none', 'desktop', 'desktop+mic']));
check('labels', eq(AUDIO_CHOICES.map((c) => c.label),
    ['No audio', 'Desktop audio', 'Desktop audio and microphone']));
check('every choice has an icon', AUDIO_CHOICES.every((c) => c.icon.endsWith('-symbolic')));
check('an unknown id gives No audio', audioChoice('mic').id === 'none');
check('cleanAudio keeps a choice', cleanAudio('desktop+mic') === 'desktop+mic');
for (const bad of [undefined, null, '', 'mic', 'DESKTOP', 1, true, {}]) {
    check(`cleanAudio(${JSON.stringify(bad)}) is none`, cleanAudio(bad) === 'none');
}

// The check's output.
const all = parseAudioProbe('desktop ok\ndesktop+mic ok\n');
check('both work', eq(all, { none: null, desktop: null, 'desktop+mic': null }), JSON.stringify(all));
const noMic = parseAudioProbe('desktop ok\ndesktop+mic no no microphone\n');
check('no microphone', noMic.desktop === null && noMic['desktop+mic'] === 'no microphone');
const noServer = parseAudioProbe('desktop no no sound server is running\ndesktop+mic no no sound server is running');
check('no sound server', noServer.desktop === 'no sound server is running' &&
    noServer['desktop+mic'] === 'no sound server is running');
const empty = parseAudioProbe('');
check('no answer offers no sound', empty.none === null && !!empty.desktop && !!empty['desktop+mic']);
const garbage = parseAudioProbe('desktop+mic okay\nmic ok\ndesktop  ok');
check('garbage offers no sound', !!garbage.desktop && !!garbage['desktop+mic'], JSON.stringify(garbage));
check('a reason-less no still says no', parseAudioProbe('desktop no').desktop === 'not available');
check('null input', !!parseAudioProbe(null).desktop);

// What a recording uses.
check('no audio stays no audio', effectiveAudio('none', all) === 'none');
check('desktop when it works', effectiveAudio('desktop', all) === 'desktop');
check('the microphone when picked and there', effectiveAudio('desktop+mic', all) === 'desktop+mic');
check('without a microphone, desktop only', effectiveAudio('desktop+mic', noMic) === 'desktop');
check('without a server, no audio', effectiveAudio('desktop+mic', noServer) === 'none');
check('desktop without a server, no audio', effectiveAudio('desktop', noServer) === 'none');
check('before the check, the saved choice', effectiveAudio('desktop+mic', AUDIO_UNCHECKED) === 'desktop+mic');
check('a bad saved value is no audio', effectiveAudio('mic', all) === 'none');
// The microphone never comes from anything but the user's pick.
for (const saved of ['none', 'desktop', 'bogus', undefined]) {
    for (const avail of [all, noMic, noServer, empty, AUDIO_UNCHECKED, undefined]) {
        check(`no microphone unless picked (${saved})`, effectiveAudio(saved, avail) !== 'desktop+mic');
    }
}

// The REC flags.
check('no flag without sound', audioFlag('none') === '');
check('desktop flag', audioFlag('desktop') === '+audio=desktop ');
check('microphone flag', audioFlag('desktop+mic') === '+audio=desktop+mic ');
check('no flag for anything else', audioFlag('mic') === '' && audioFlag(undefined) === '');
for (const enc of ['vah264enc', 'x264enc', 'openh264enc', 'vp9enc', 'vp8enc']) {
    check(`encoder flag for ${enc}`, encoderFlag(enc) === `+encoder=${enc} `);
}
for (const bad of ['', 'none', 'bogus', 'vah264enc extra', undefined, null]) {
    check(`no encoder flag for ${JSON.stringify(bad)}`, encoderFlag(bad) === '');
}

print(`audio: ${passes} passed, ${failures} failed`);
if (failures) System.exit(1);

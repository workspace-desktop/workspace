// The screen recorder's sound choice, without GTK, so the tests can load it.
//
// Three choices: no audio (the default until the user picks another), desktop audio
// (what the default output plays) and desktop audio with the microphone mixed in.
// The tool remembers the last pick in its state file (selection.js parseSettings).
// run-recorder.sh --probe-audio says which choices can work on this machine right
// now; one that cannot is greyed out, and a remembered pick that cannot work records
// what still can.

/** The choices, in the order the menu lists them. */
export const AUDIO_CHOICES = [
    { id: 'none', label: 'No audio', icon: 'audio-volume-muted-symbolic' },
    { id: 'desktop', label: 'Desktop audio', icon: 'audio-volume-high-symbolic' },
    { id: 'desktop+mic', label: 'Desktop audio and microphone', icon: 'audio-input-microphone-symbolic' },
];

const IDS = AUDIO_CHOICES.map((c) => c.id);

/** A saved choice, or 'none' for anything that is not one. */
export function cleanAudio(v) {
    return IDS.includes(v) ? v : 'none';
}

/** The choice with this id (the first, No audio, for an unknown one). */
export function audioChoice(id) {
    return AUDIO_CHOICES.find((c) => c.id === id) ?? AUDIO_CHOICES[0];
}

/**
 * What can work, from the output of `run-recorder.sh --probe-audio`: a map from
 * each choice to null when it can work, or to the reason it cannot. No audio always
 * works. A choice the output does not mention cannot work ("the sound check failed"):
 * an unclear answer must never arm the microphone.
 */
export function parseAudioProbe(text) {
    const out = { none: null, desktop: 'the sound check failed', 'desktop+mic': 'the sound check failed' };
    for (const line of String(text ?? '').split('\n')) {
        const m = /^(desktop|desktop\+mic) (ok|no)(?: (.*))?$/.exec(line.trim());
        if (!m) continue;
        out[m[1]] = m[2] === 'ok' ? null : (m[3]?.trim() || 'not available');
    }
    return out;
}

/** Before the check has answered: every choice is offered, the recorder checks again. */
export const AUDIO_UNCHECKED = { none: null, desktop: null, 'desktop+mic': null };

/**
 * The choice a recording uses: the saved one when it can work, else the part of it
 * that can (desktop audio without the microphone), else no audio. Never more than
 * the saved choice: the microphone only when the user picked it.
 */
export function effectiveAudio(saved, avail) {
    const id = cleanAudio(saved);
    if (!avail?.[id]) return id;
    if (id === 'desktop+mic' && !avail.desktop) return 'desktop';
    return 'none';
}

/** The REC flag for a choice, with its trailing space, or '' for no audio. */
export function audioFlag(id) {
    return id === 'desktop' || id === 'desktop+mic' ? `+audio=${id} ` : '';
}

const KNOWN_ENCODERS = new Set(['vah264enc', 'x264enc', 'openh264enc', 'vp9enc', 'vp8enc']);

/** The REC flag for an already-probed encoder, with its trailing space, or ''. */
export function encoderFlag(name) {
    return KNOWN_ENCODERS.has(name) ? `+encoder=${name} ` : '';
}

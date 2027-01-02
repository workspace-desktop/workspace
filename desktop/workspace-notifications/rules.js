import { MAX_APP_NAME, clampText } from './limits.js';

export const DEFAULT_RULE = Object.freeze({
    allow: true,
    banners: true,
    sounds: true,
    lockScreen: true,
    priority: 'normal',
});
export const MAX_APPS = 128;

export function appKeyValid(key) {
    return typeof key === 'string' && key.length <= 264 &&
        /^(?:(?:desktop|flatpak|snap|reported-desktop|reported-name|name):[^\p{Cc}]+|unknown)$/u.test(key);
}

// The name in the key of a rule. Saved rules depend on it, so it must not change.
const keyName = (name) => clampText(name, MAX_APP_NAME).replace(/[\p{Cc}\p{Cf}]/gu, ' ').trim();

// The name that people read. The zero width joiner and non-joiner (U+200C, U+200D) stay:
// Persian and Indic names need them.
const clean = (name) => clampText(name, MAX_APP_NAME).replace(/(?![\u200C\u200D])[\p{Cc}\p{Cf}]/gu, ' ').trim();

// snapd names a snap's desktop files <snap>_<app>.desktop, with "+" before the instance key of
// a parallel install.
function snapDesktopIds(instance, claimed) {
    const prefix = `${instance.replace('_', '+')}_`;
    const main = `${prefix}${instance.split('_')[0]}`;
    const own = claimed.startsWith(prefix) && /^[\w-]+$/.test(claimed.slice(prefix.length));
    return own ? [claimed, main] : [main];
}

// `key` is what the rules of an app are stored under. `name` is what the person reads: the
// desktop file's name, else the name the app sent, else its ID. `desktopName` looks a desktop
// file up by ID (desktop-name.js). `fromDesktop` says that the name is the desktop file's,
// `otherApp` that it is the file of another app of a snap than its main one.
export function notificationApp(identity, desktopEntry, appName, desktopName = () => null) {
    const claimed = desktopEntry.length <= 248 ? desktopEntry.replace(/\.desktop$/, '') : '';
    const sent = clean(appName);
    const named = (key, ids, fallback) => {
        for (const id of ids) {
            const found = clean(desktopName(id));
            // The main app of a snap is the last of its IDs; there is no other list with two.
            if (found) return { key, name: found, fromDesktop: true, ...(id !== ids.at(-1) && { otherApp: true }) };
        }
        return { key, name: sent || clampText(fallback, MAX_APP_NAME) };
    };

    // The verified ID decides which desktop file counts, not what the app says about itself.
    const [kind, verified] = identity.split(':');
    if (kind === 'flatpak') return named(identity, [verified], verified);
    if (kind === 'snap') return named(identity, snapDesktopIds(verified, claimed), verified);

    // An unverified sender on an older bus cannot take a verified app's key.
    const prefix = identity === 'host' ? '' : 'reported-';
    if (claimed.length <= 240 && /^[\w.-]+$/.test(claimed) && /[\w]/.test(claimed))
        return named(`${prefix}desktop:${claimed}`, [claimed], claimed);
    const forKey = keyName(appName);
    if (forKey) return { key: `${prefix}name:${forKey}`, name: sent };
    return { key: 'unknown', name: 'Unknown app' };
}

export function ruleFor(config, key) {
    const rule = config?.apps?.[key];
    if (!rule || typeof rule !== 'object') return DEFAULT_RULE;
    return {
        allow: rule.allow !== false,
        banners: rule.banners !== false,
        sounds: rule.sounds !== false,
        lockScreen: rule.lockScreen !== false,
        priority: rule.priority === 'urgent' ? 'urgent' : 'normal',
    };
}

export const showsCards = (rule) => rule.allow && rule.banners;

export function soundsEnabled(config, alertSound) {
    return typeof config?.sounds === 'boolean' ? config.sounds : alertSound !== 'none';
}

export function deliveryFor(rule, urgency, { dnd, sounds, suppressSound }) {
    // Urgent raises an app's priority. Normal keeps an app's own urgency.
    const effectiveUrgency = rule.priority === 'urgent' ? 2 : urgency;
    return {
        urgency: effectiveUrgency,
        history: rule.allow,
        banner: showsCards(rule) && (!dnd || effectiveUrgency === 2),
        sound: rule.allow && rule.sounds && sounds && !dnd && !suppressSound,
    };
}

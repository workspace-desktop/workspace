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

export function notificationApp(identity, desktopEntry, appName) {
    if (identity.startsWith('flatpak:') || identity.startsWith('snap:')) {
        return { key: identity, name: clampText(identity.split(':')[1], MAX_APP_NAME) };
    }

    const desktop = desktopEntry.length <= 248 ? desktopEntry.replace(/\.desktop$/, '') : '';
    const validDesktop = desktop.length <= 240 && /^[\w.-]+$/.test(desktop) && /[\w]/.test(desktop);
    const name = clampText(appName, MAX_APP_NAME).replace(/[\p{Cc}\p{Cf}]/gu, ' ').trim();
    // An unverified sender on an older bus cannot take a verified app's key.
    const prefix = identity === 'host' ? '' : 'reported-';
    if (validDesktop) return { key: `${prefix}desktop:${desktop}`, name: name || clampText(desktop, MAX_APP_NAME) };
    if (name) return { key: `${prefix}name:${name}`, name };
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

// Normal notifications show over a fullscreen window unless the person turned that off.
export const showsOverFullscreen = (config) => config?.overFullscreen !== false;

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

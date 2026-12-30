// Earlier versions of the themes Workspace ships.
//
// Picking a theme in Settings copies its file to the user's theme.css, so an
// update of the bundled file does not reach that copy. A theme.css that is
// still byte for byte one of the versions below was never edited. The theme
// loader then uses the bundled file as it is now, and leaves the user's file
// alone. An edited theme.css matches nothing here and loads as it is.
//
// After a change to a bundled theme, add its new SHA-256 to the end of its
// list and keep the old ones (tests/bundled.test.js prints it). A renamed
// theme keeps its list under the new file name.

export const BUNDLED = {
    'theme.example.css': [
        'bc3e2e2a82c7bd1c2dd19ad9a1a8e19948d994f6afc7848be40a90e7cec4a7a2',
    ],
    'themes/workspace.css': [
        '6a32bfcc9304b9ce33ddc81a98e025b7e89cff31410c56de7a4ece2ee7787503',
        'e99f880127b37e755982681b6d411565b3f925f5297aec22ba6aefa28c11c4bc',
    ],
    'themes/garden.css': [
        'f5481331f5ef36309e6a6506ee0e8192aef075c70a8b55a26501975faf502b25',
    ],
    'themes/mono.css': [
        'c7200b56987dd5ef8f303d0b39b02b6e5c5a8bcd17bd9e023ee97db19eb474a0',
        '4e539370a240744812a57aa9b66ab20081247e2ba4341a628d267e0bb8fecb4a',
    ],
    'themes/nord.css': [
        '9684969a57454abe58515f466b43578bb82d6e4a8f5f839059a742b8b4c122b7',
        '36a23dfe632d6090a8f8b5dc8db5ca848bc6c205a1ea8aff5a58498c3a015baa',
    ],
    'themes/river.css': [
        '0a9e2884190d3088e71b82dc2e9e3d929ef62b57c1f93b54b3dc301af43b4ee4',
        'e34b505ec41d5da5a03dcc6e67e4e9c2ab7479a83475c26c80246e73ef4dc5b7',
        '5ae00ebd88e3a1e58db3a218fd89c6c9613c5921fa5d728dd47a24ffa9b6f703',
        'f5dd0abcd8b1794644640edd2d3ef2bd18ecc490aaf62ea27b9bd22aebc6c70b',
    ],
    'themes/sunset.css': [
        '602a17fa5ef60e485a726321184163316056d85b37c6731e9ff58f5d01d79cf1',
        '5f465fba008e007b43ab636a15069de6bae90fb47834f11688b397c816db4bc9',
    ],
    'themes/meadow.css': [
        '7519e76d144e2b0c5c762df4ce003899c4dd1be206cd393eb993f0bc763b0270',
        '86330210ea35da26b07e7aad14c3b4604a0534248dcc09e12a13eba52f080368',
        '004be38d4bbef4740148fb52df93f10f94d5af27f2efd895386febebbd69880d',
    ],
    'themes/olive.css': [
        '8c4c552c71207373b78cb1864a98734cec194c376e6445ca4cc1ed31e6fcd90d',
        'f85e946fe7f82858e54772c83024e8324176ce5fb7cacf2a712d1f0644043eb8',
        'd5add69649d2378a2d57eab1b519c90ccc670601eb283f0be0ce90d821c5762f',
    ],
    'themes/silver.css': [
        '66bc4e9ea234c405ce17f0d5ccf896985089fc252b2de35af8c7048b3dfa4ba6',
        '3db2019c737cce63eb4ed360e51b3188bbda042b240dcac0013bda1dbb7477b5',
        '6d06c1f1f15ca4fc4e2578f2d0c18be25ed4332f608b07873b66e6d3711901b0',
    ],
};

/** The accent color a bundled theme brings. Choosing it saves the color as `shell.accent`. */
export const THEME_ACCENTS = {
    'themes/meadow.css': '#386bd4',
    'themes/olive.css': '#68783a',
    'themes/silver.css': '#6a719c',
};

/**
 * The file under desktop/config that `text` is an unedited copy of, in its present
 * or an earlier version, or null. `sha256(text)` returns the hex digest.
 */
export function bundledThemeFile(text, sha256) {
    if (!text) return null;
    const sum = sha256(text);
    return Object.keys(BUNDLED).find((file) => BUNDLED[file].includes(sum)) ?? null;
}

/** The theme to load for a theme.css: an unedited copy of a bundled theme follows the bundled file. */
export function currentTheme(GLib, text) {
    const file = bundledThemeFile(text, (t) => GLib.compute_checksum_for_string(GLib.ChecksumType.SHA256, t, -1));
    if (!file) return text;
    try {
        const here = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
        const [ok, bytes] = GLib.file_get_contents(GLib.build_filenamev([here, '..', 'config', file]));
        return ok ? new TextDecoder().decode(bytes) : text;
    } catch (e) {
        return text;
    }
}

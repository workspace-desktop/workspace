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
    ],
    'themes/sunset.css': [
        '602a17fa5ef60e485a726321184163316056d85b37c6731e9ff58f5d01d79cf1',
        '5f465fba008e007b43ab636a15069de6bae90fb47834f11688b397c816db4bc9',
    ],
    'themes/meadow.css': [
        'b899d3c4630ce5b52e4467eb60319f67f924c1bd405ba9a5909f9718519b3997',
    ],
    'themes/olive.css': [
        '761125427eed12f40fa640e00921e96128d3a8232497b3ca928b53d257b8fb5b',
    ],
    'themes/silver.css': [
        '52a03ed71cffe65b8c34d0eedb6f28757ddb9d17785cbaf1e0318af26a839920',
    ],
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

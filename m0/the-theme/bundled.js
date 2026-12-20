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
// theme keeps its list under the new file name: themes/workspace.css was
// themes/bouncepad.css until 2026-12-18.

export const BUNDLED = {
    'theme.example.css': [
        '2d054e90addaaafecc0aa70e663b6382f25dfeb35ddd5758434245a9af728493',
        '4388214be0866b0a0c5223f3aeac2cee56b035585ead1d7db1bc244227d31b1a',
        '9b0f375b56e4822014d103da5e0c1b353805750d4633afb90652642fb558c161',
        'fef1e6808e70a8ec368e794432643e1547c564c546fab33634b5fd046b6edea7',
        '1a89930d7b8ef15e9491683ef4dd7bac9ca92f2ec554970d3f3854f1c5500f73',
    ],
    'themes/workspace.css': [
        'e6e148931170ca9356a73d50d4f3e715452421e634cb514f5dce4e32b91eb9a3',
        '0ba58149eb29795f6e17fe23148cf56966e689cc06b6fdc55dba1ef8465cd7dc',
        'f767dd93f8841ca4b0f5df4c2a38e8fd113556a06ff08ae1cce13b64e7def409',
        'e3258b2191483d16ed1fff65c5f76c437eb0f716ac51c97a5b73ff5c041040a4',
        'f4d2fd6c3cb1df7ffa7c3281376d306916ffdb3e40cfe2d234b1187b33cba5b3',
        '844a67322758c4e82f4ea66a6b47c1f9d18d6b740a6ae663c5ea56c09d2f7982',
        '81c44ff3ef677c2cd95ad70383efc71594c40311d3da38a41072f5941ee253bf',
        '22b7eaaead9c89f6ac59554508d8607b89e8169c641fab8c0ab03e8d19afaa19',
        'e46c1e0d9159db8f4755ce48b90f2a5b5a1697c67f1ab2af30151510297137e5',
        '29bfd4898f93421d432936727d4e5568292662e0501ade407f0bb20ef9737f5b',
        'e52eb3706a301ab57c3ac7fc9b331d0c09b0594ad561a9f64d44f9b12219df19',
        '10aa453b4b46a90d523036cf24610890d8fc0e610765c753f16619248b64e0ba',
        'a462b47bad30a144f95ef0426d3a9db71818979312ca7a2d76dc1a4d9c0f3bda',
        '5b5e2d93447fbc7d874687f93d8604f3ae920f6209b07287c82ce9a1b2d267f8',
        '62b59c141f39072b722acc33edbfaea056aee6dbc255e56e715396d0a085af3c',
        'c60f5bf2a64d20ecba578c3b0320a86544978facc798c6e6cb3d16262a0315ce',
    ],
    'themes/garden.css': [
        'b0bc5f1ce3f38cd87f069ffca039cf72e4cd5a099812fef832733fb264987816',
        '41e645d9139dbcf013777874d390d9b2458ef3620e88e970d077527e3c63f371',
        '51b79a033edf0e394ef6318f50c90d752d10bca588946f06db0b65d30e8b3ae9',
        '0506dd1b2cc687a0eaea919d1f3c304746b22d6e4fa6cb1fe06cb1fa7e74150c',
        '521321aaf92c5690ef81f23ae74f341516bd435be744cc4ef925528abbcbee71',
        '52683e4c676506a94250c82fbacb1f1898b6d9ab995f8b0711d3363a5b036b2f',
        '9745cd53b3216498195142307bdb1aabb461282ebb12ade9fceb706dc21be79d',
        '1877040ad2f8e5453c7aa2ddee8bdb0e03567513667634cf8c729684d4892c4d',
        '54e1116a1c46735bc576f93fb782e4a264367795133cc5c186c0207b86be671f',
    ],
    'themes/mono.css': [
        'a8b3ba0e5310317379c5e63d2b1912b5bbd3925c2c54d8ecadfa102d31e7fccd',
        'e23beab8cc218c9bd983763ec5407d16834cf4ed233ba9dca8601bc97c8598e0',
        'ccecb11a3c6ff91c2b17e5888daeaf4f044c59626dea887c9b8dc664a69a159a',
        'e00f5f584e3046f0f9ba1a74172722b2edcb78570a5d0fbc95ad47cd1830946c',
        '387338ebc7a7b44a3ce4f3207b00cc81254868dbcbeffe4343f29618edb40cc6',
        'a16bc83d5f203cf9606df481f58deb78423e806376b0a7c42e68dd8e41298e31',
        '77893d9fdaa6bfabf955f12ca2bfe765e105a80cea7013e5a5e0ef3a6a71ea4c',
        '85c8c14b5eec119b620d589ca989635da4c359157304bbf1a7e9169cfb02dd33',
    ],
    'themes/nord.css': [
        'b5d9346537f229fb59a04dc9cf66ce001d1e202f6bcffae623d5feaecbd0619a',
        '1c8da7d447c7e693597a05a4bf5929c3af3a1b83e5fba9d95ca9639939aa9125',
        '2b79de835929973155d6d01fd16c84183dd898e91beb449ed462396afbb29649',
        '48201c83a310e2b8538c8bfbc5fcd91d272b22a14afe16ffaf52044267cb8793',
        'f68c30c95eb376674c533ac2d1c0e9d62f418e3e5ae11aebb4a95575b6a6a35b',
        'cfc0b7817310ea149a435abd6f8eccb3183632b6ff67f8c52d70a536093df041',
        'ee7ec640a6f798b89fc97967a23f99b47a4e93bf97ad54902766f1d019dc2f83',
        'a9d924af9fa0e437194c1c3a5df0fb210db0b3fc3273857307daad24264f009d',
    ],
    'themes/plan9.css': [
        '0206bf4fd9defe2ab08de7352c056063fc62b7f7b11343837cfe52af25a36513',
        '50d126e88feae3691c41a597b5f65a911ab4b11e778ab9b0f13ee5be5939ee0a',
        'da65101397dc0b1b9e9b963e70a6920cf343bb36c28ff8635983b905c6a9283d',
        'fb8ee48b9ccc04e4cc98dc652bd308f43a5540866d7991fc5931d19a47d80561',
        'abbc51db9ed67035b762c373f2133b4a7de9ba2fb95f205aad149abea621b8f0',
        'b9ca9f65f49f15b2fa74c31c33fa848267f184809a7763145c8f792fb6c34bd4',
        '238c0eb174c59620dd067d44aa8f889375a7723b69f4a36edb186939703c0542',
        '70090c1caa2b160eac4db3635b3f1fbb3bc1ccd502da120294e80e98552a653b',
        '930d3d2980e7b9d24789054639e7a249e144291cb69041e486fab6081f244085',
        'd7536b1c55149de665f018a84e7687b2123ec0825fb3b19b8af7580ce17b4d27',
        '89a982a4312f379f42e6ae2f03a68d7eaacc0e267ff4f11a1b18114cae6ac4e4',
        '40c53392fc8dba73a8eb4ca18853cc2db067d0c74763938c6bbf382b76ae3cb4',
        '4b8254ea8d37977e031f943e64d9223488a37bedfbc65db8d5c6743c1e7495c6',
        '4ca7a5e79756944a2b106800ec9daa54bf601338e10e95578bfb4c6149357dc9',
        '5155197a2d35c0bfa7a8984213aaf23840338830fb96bb9c7d42a18ce85d4099',
    ],
    'themes/sunset.css': [
        'bd7c6a66b5be3f024b4e9d53aa56232a14c0a7bbf301b4e3e6b50ff874806b39',
        '24983c8c4b2637ee0bd48b96d4c6bb6b3ac5792e0df03930f6b7f23395c0c3ac',
        '4ac65aa68a4b58f9eab46d99d608a8adf34c5fee2df56d494089d56792bb80b9',
        '43d89646784be31049ee084b818b2c24bfce7634ca94e1659c94902896aa391f',
        '5eac684306b2be3b5904b07c970dc2316ef8535dd57a1adafafa9c731d438b62',
        '0fc8045dfb887d64b39fb5b39585ce542c988c1816659f81c8e54d3bea1db8b6',
        '804b68674c8707515206160dd1862fcbcfa2ff6ad6328fae257799eb00ea5b7e',
        'ced9e13b6a00d202585111e85e7404ea5664228ddf14fcfe492b69a3cc80d90f',
    ],
};

/**
 * The file under m0/config that `text` is an unedited copy of, in its present
 * or an earlier version, or null. `sha256(text)` returns the hex digest.
 */
export function bundledThemeFile(text, sha256) {
    if (!text) return null;
    const sum = sha256(text);
    return Object.keys(BUNDLED).find((file) => BUNDLED[file].includes(sum)) ?? null;
}

// A tiny test reporter shared by the node tests in this directory.
let failures = 0;
export const check = (name, ok, detail = '') => {
    if (ok) console.log(`ok - ${name}`);
    else {
        failures++;
        console.log(`FAIL - ${name}${detail ? `: ${detail}` : ''}`);
    }
};
export const finish = () => {
    if (failures) {
        console.log(`${failures} failed`);
        process.exit(1);
    }
    console.log('all passed');
};

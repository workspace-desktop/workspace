import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { deviceName, pairDevice, watchBluezState } from '../lib/bluetooth-pairing.js';
import { ADAPTER, DEVICE, DEVICE_PATH, openMockBluez } from './bluez-mock.js';

function equal(actual, expected) {
    if (actual !== expected) throw new Error(`Expected ${expected}, got ${actual}`);
}

async function rejects(promise, match) {
    try {
        await promise;
    } catch (error) {
        if (match.test(error.message)) return;
        throw error;
    }
    throw new Error(`Expected error matching ${match}`);
}

const delay = ms => new Promise(resolve => {
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        resolve();
        return GLib.SOURCE_REMOVE;
    });
});

const mock = await openMockBluez();
let count = 0;
async function test(name, fn) {
    await fn();
    count++;
    print(`ok ${count} - ${name}`);
}

function startPairing(options = {}) {
    const prompts = [];
    let called;
    const started = new Promise(resolve => { called = resolve; });
    mock.onPair = called;
    const result = pairDevice(ADAPTER, DEVICE, (data, respond) => {
        const prompt = { ...data, respond, closed: false,
            close() { prompt.closed = true; },
            setEntered(entered) { prompt.entered = entered; },
        };
        prompts.push(prompt);
        return prompt;
    }, { busAddress: mock.address, ...options });
    // Fail on connection or registration errors before waiting for a prompt.
    const ready = Promise.race([started, result.then(() => { throw new Error('Pair did not start'); })]);
    return { result, ready, prompts };
}

async function latest(pair, method) {
    for (let attempt = 0; attempt < 100; attempt++) {
        const prompt = pair.prompts.at(-1);
        if (prompt?.method === method) return prompt;
        await delay(5);
    }
    throw new Error(`No prompt for ${method}`);
}

async function assertAgentCleanedUp(expectedUnregistrations) {
    equal(mock.activeAgent, null);
    equal(mock.unregistrations, expectedUnregistrations);
    await rejects(mock.agent('Cancel'), /ServiceUnknown|NameHasNoOwner|UnknownObject/);
}

try {
    for (const [method, signature, args, reply, response, expected] of [
        ['RequestPinCode', '(o)', [], '(s)', '00A1', '00A1'],
        ['RequestPasskey', '(o)', [], '(u)', '000042', 42],
        ['RequestConfirmation', '(ou)', [42], '()', true, undefined],
        ['RequestAuthorization', '(o)', [], '()', true, undefined],
        ['AuthorizeService', '(os)', ['0000110b-0000-1000-8000-00805f9b34fb'], '()', true, undefined],
    ]) {
        await test(`${method} waits for an explicit answer`, async () => {
            const unregsBefore = mock.unregistrations;
            const pair = startPairing();
            await pair.ready;
            let replied = false;
            const request = mock.agent(method, signature, [DEVICE_PATH, ...args], reply)
                .then(r => { replied = true; return r.deepUnpack()[0]; });
            const prompt = await latest(pair, method);
            equal(prompt.name, DEVICE.name);
            equal(prompt.address, DEVICE.mac);
            equal(prompt.value, args[0]);
            equal(replied, false);
            if (method === 'RequestPinCode') prompt.respond('é'.repeat(9));
            if (method === 'RequestPasskey') prompt.respond('123a');
            prompt.respond(response);
            equal(await request, expected);
            equal(prompt.closed, true);
            mock.complete();
            equal(await pair.result, true);
            await assertAgentCleanedUp(unregsBefore + 1);
        });
    }

    await test('DisplayPinCode shows the exact PIN until pairing ends', async () => {
        const unregsBefore = mock.unregistrations;
        const pair = startPairing();
        await pair.ready;
        await mock.agent('DisplayPinCode', '(os)', [DEVICE_PATH, '001234']);
        const prompt = await latest(pair, 'DisplayPinCode');
        equal(prompt.value, '001234');
        equal(prompt.closed, false);
        mock.complete();
        equal(await pair.result, true);
        equal(prompt.closed, true);
        await assertAgentCleanedUp(unregsBefore + 1);
    });

    await test('DisplayPasskey updates the existing dialog and lets the user cancel', async () => {
        const unregsBefore = mock.unregistrations;
        const pair = startPairing();
        await pair.ready;
        await mock.agent('DisplayPasskey', '(ouq)', [DEVICE_PATH, 42, 0]);
        const prompt = await latest(pair, 'DisplayPasskey');
        await mock.agent('DisplayPasskey', '(ouq)', [DEVICE_PATH, 42, 4]);
        equal(pair.prompts.length, 1);
        equal(prompt.entered, 4);
        const before = mock.cancellations;
        prompt.respond(null);
        equal(await pair.result, false);
        equal(mock.cancellations, before + 1);
        equal(prompt.closed, true);
        await assertAgentCleanedUp(unregsBefore + 1);
    });

    await test('The user can decline a confirmation', async () => {
        const unregsBefore = mock.unregistrations;
        const pair = startPairing();
        await pair.ready;
        const request = rejects(mock.agent('RequestConfirmation', '(ou)', [DEVICE_PATH, 42]),
            /org\.bluez\.Error\.Rejected/);
        const prompt = await latest(pair, 'RequestConfirmation');
        prompt.respond(null);
        await request;
        mock.fail();
        equal(await pair.result, false);
        equal(prompt.closed, true);
        await assertAgentCleanedUp(unregsBefore + 1);
    });

    await test('Cancel clears a pending PIN request and ignores its stale answer', async () => {
        const unregsBefore = mock.unregistrations;
        const pair = startPairing();
        await pair.ready;
        const request = rejects(mock.agent('RequestPinCode', '(o)', [DEVICE_PATH], '(s)'),
            /org\.bluez\.Error\.Canceled/);
        const prompt = await latest(pair, 'RequestPinCode');
        await mock.agent('Cancel');
        await request;
        equal(prompt.closed, true);
        prompt.respond('1234');
        const result = rejects(pair.result, /AuthenticationCanceled/);
        mock.fail('org.bluez.Error.AuthenticationCanceled');
        await result;
        await assertAgentCleanedUp(unregsBefore + 1);
    });

    await test('Cancel clears a display prompt', async () => {
        const unregsBefore = mock.unregistrations;
        const pair = startPairing();
        await pair.ready;
        await mock.agent('DisplayPasskey', '(ouq)', [DEVICE_PATH, 42, 2]);
        const prompt = await latest(pair, 'DisplayPasskey');
        await mock.agent('Cancel');
        equal(prompt.closed, true);
        const result = rejects(pair.result, /AuthenticationCanceled/);
        mock.fail('org.bluez.Error.AuthenticationCanceled');
        await result;
        await assertAgentCleanedUp(unregsBefore + 1);
    });

    await test('Release ends the attempt and clears the dialog', async () => {
        const unregsBefore = mock.unregistrations;
        const pair = startPairing();
        await pair.ready;
        await mock.agent('DisplayPinCode', '(os)', [DEVICE_PATH, '000000']);
        const prompt = await latest(pair, 'DisplayPinCode');
        await mock.agent('Release');
        equal(await pair.result, false);
        equal(prompt.closed, true);
        // BlueZ already released the agent, so UnregisterAgent is skipped.
        equal(mock.unregistrations, unregsBefore);
        await rejects(mock.agent('Cancel'), /ServiceUnknown|NameHasNoOwner|UnknownObject/);
    });

    await test('Teardown cancels an outstanding request and calls CancelPairing', async () => {
        const unregsBefore = mock.unregistrations;
        const cancellable = new Gio.Cancellable();
        const pair = startPairing({ cancellable });
        await pair.ready;
        const request = rejects(mock.agent('RequestAuthorization', '(o)', [DEVICE_PATH]),
            /org\.bluez\.Error\.Canceled/);
        const prompt = await latest(pair, 'RequestAuthorization');
        const before = mock.cancellations;
        cancellable.cancel();
        await request;
        equal(await pair.result, false);
        equal(mock.cancellations, before + 1);
        equal(prompt.closed, true);
        await assertAgentCleanedUp(unregsBefore + 1);
    });

    await test('Pair timeout closes the prompt and cancels the device operation', async () => {
        const unregsBefore = mock.unregistrations;
        const before = mock.cancellations;
        const pair = startPairing({ pairTimeoutMs: 500 });
        const result = rejects(pair.result, /Pairing timed out/);
        await pair.ready;
        const request = rejects(mock.agent('RequestPasskey', '(o)', [DEVICE_PATH], '(u)'),
            /org\.bluez\.Error\.Canceled/);
        const prompt = await latest(pair, 'RequestPasskey');
        await request;
        await result;
        equal(mock.cancellations, before + 1);
        equal(prompt.closed, true);
        await assertAgentCleanedUp(unregsBefore + 1);
    });

    await test('A throwing prompt handler rejects the request and unregisters cleanly', async () => {
        const unregsBefore = mock.unregistrations;
        const before = mock.cancellations;
        let called;
        const started = new Promise(resolve => { called = resolve; });
        mock.onPair = called;
        const result = pairDevice(ADAPTER, DEVICE, () => {
            throw new Error('Window gone');
        }, { busAddress: mock.address });
        await started;
        await rejects(mock.agent('RequestConfirmation', '(ou)', [DEVICE_PATH, 42]),
            /org\.bluez\.Error\.Canceled/);
        equal(await result, false);
        equal(mock.cancellations, before + 1);
        await assertAgentCleanedUp(unregsBefore + 1);
    });

    await test('The agent rejects unrelated requests and invalid codes', async () => {
        const pair = startPairing();
        await pair.ready;
        await rejects(mock.agent('RequestAuthorization', '(o)', [DEVICE_PATH], '()', false), /AccessDenied/);
        await rejects(mock.agent('RequestAuthorization', '(o)', ['/org/bluez/hci1/dev_other']), /Rejected/);
        await rejects(mock.agent('RequestConfirmation', '(ou)', [DEVICE_PATH, 1000000]), /Rejected/);
        await rejects(mock.agent('DisplayPinCode', '(os)', [DEVICE_PATH, '123']), /Rejected/);
        await rejects(mock.agent('AuthorizeService', '(os)', [DEVICE_PATH, 'invalid']), /Rejected/);
        equal(pair.prompts.length, 0);
        mock.complete();
        equal(await pair.result, true);
    });

    await test('An unavailable adapter never starts pairing', async () => {
        const before = mock.registrations;
        await rejects(pairDevice('00:00:00:00:00:00', DEVICE, () => {
            throw new Error('Unexpected prompt');
        }, { busAddress: mock.address }), /Scan again/);
        equal(mock.registrations, before);
    });

    await test('Device names are bounded and omit control characters', () => {
        equal(deviceName('<b>Keyboard</b>\n\u202e'), '<b>Keyboard</b>');
        equal(deviceName('🦊'.repeat(100)), '🦊'.repeat(64) + '…');
        equal(deviceName('\u0001\n'), 'Bluetooth device');
    });

    const waitUntil = async (predicate, what) => {
        for (let attempt = 0; attempt < 200; attempt++) {
            if (predicate()) return;
            await delay(10);
        }
        throw new Error(`Timed out waiting for: ${what}`);
    };

    await test('watchBluezState tracks ObjectManager and PropertiesChanged signals without polling', async () => {
        const clientBus = await mock.connectClient();
        const updates = [];
        const monitor = watchBluezState((state) => updates.push(state), {
            bus: clientBus,
            coalesceMs: 10,
        });
        try {
            const callsBefore = mock.managedObjectsCalls;
            monitor.start();
            await waitUntil(() => updates.length === 1, 'initial snapshot');
            equal(mock.managedObjectsCalls, callsBefore + 1);
            equal(updates[0].ready, true);
            equal(updates[0].adapter.address, ADAPTER);
            equal(updates[0].adapter.alias, 'Test adapter');
            equal(updates[0].adapter.powered, true);
            equal(updates[0].devices.length, 1);
            equal(updates[0].devices[0].mac, DEVICE.mac);
            equal(updates[0].devices[0].paired, false);

            // Noisy properties like RSSI or Discovering must not trigger callbacks.
            mock.emitPropertiesChanged(DEVICE_PATH, 'org.bluez.Device1', {
                RSSI: new GLib.Variant('n', -55),
                TxPower: new GLib.Variant('n', 4),
            });
            mock.emitPropertiesChanged('/org/bluez/hci0', 'org.bluez.Adapter1', {
                Discovering: new GLib.Variant('b', true),
            });
            await delay(60);
            equal(updates.length, 1);

            // Meaningful PropertiesChanged updates the device and adapter.
            mock.emitPropertiesChanged(DEVICE_PATH, 'org.bluez.Device1', {
                Paired: new GLib.Variant('b', true),
                Connected: new GLib.Variant('b', true),
            });
            await waitUntil(() => updates.length === 2, 'device Paired/Connected update');
            equal(updates[1].devices[0].paired, true);
            equal(updates[1].devices[0].connected, true);

            mock.emitPropertiesChanged('/org/bluez/hci0', 'org.bluez.Adapter1', {
                Powered: new GLib.Variant('b', false),
                Alias: new GLib.Variant('s', 'Laptop Bluetooth'),
            });
            await waitUntil(() => updates.length === 3, 'adapter Powered/Alias update');
            equal(updates[2].adapter.powered, false);
            equal(updates[2].adapter.alias, 'Laptop Bluetooth');

            // InterfacesAdded and InterfacesRemoved update the device list.
            const speakerPath = '/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF';
            mock.emitInterfacesAdded(speakerPath, {
                'org.bluez.Device1': mock.deviceProps('/org/bluez/hci0', {
                    mac: 'aa:bb:cc:dd:ee:ff',
                    alias: 'Desk speaker',
                    paired: false,
                    connected: false,
                }),
            });
            await waitUntil(() => updates.length === 4, 'InterfacesAdded');
            equal(updates[3].devices.length, 2);
            equal(updates[3].devices[1].mac, 'AA:BB:CC:DD:EE:FF');

            mock.emitInterfacesRemoved(speakerPath, ['org.bluez.Device1']);
            await waitUntil(() => updates.length === 5, 'InterfacesRemoved');
            equal(updates[4].devices.length, 1);

            // Removing the primary adapter falls back to the second adapter.
            mock.emitInterfacesRemoved('/org/bluez/hci0', ['org.bluez.Adapter1']);
            await waitUntil(() => updates.length === 6, 'primary adapter removed');
            equal(updates[5].adapter.address, '10:11:12:13:14:15');

            // Still only the single initial GetManagedObjects call.
            equal(mock.managedObjectsCalls, callsBefore + 1);

            // Stopping unsubscribes all signals and ignores later emissions.
            monitor.stop();
            mock.emitPropertiesChanged('/org/bluez/hci1', 'org.bluez.Adapter1', {
                Powered: new GLib.Variant('b', false),
            });
            await delay(50);
            equal(updates.length, 6);
        } finally {
            monitor.stop();
            await clientBus.close(null);
        }
    });

    await test('watchBluezState replays signals received during GetManagedObjects and handles NameOwnerChanged', async () => {
        const clientBus = await mock.connectClient();
        const updates = [];
        const monitor = watchBluezState((state) => updates.push(state), {
            bus: clientBus,
            coalesceMs: 10,
        });
        try {
            const hold = mock.holdNextGetManagedObjects();
            monitor.start();
            const replyManagedObjects = await hold;
            // Signal arrives while GetManagedObjects is in flight.
            mock.emitPropertiesChanged(DEVICE_PATH, 'org.bluez.Device1', {
                Connected: new GLib.Variant('b', true),
            });
            await delay(30);
            replyManagedObjects();
            await waitUntil(() => updates.length === 1, 'replayed snapshot');
            equal(updates[0].devices[0].connected, true);

            // A read that fails takes nothing away.
            mock.failNextGetManagedObjects();
            const kept = await monitor.sync();
            equal(kept.adapter.address, ADAPTER);
            equal(kept.devices.length, 1);
            updates.length = 1;

            // bluetoothd leaving clears state; returning triggers a resync.
            await mock.releaseBusName();
            await waitUntil(() => updates.length === 2, 'bluetoothd stopped');
            equal(updates[1].adapter, null);
            equal(updates[1].devices.length, 0);

            await mock.acquireBusName();
            await waitUntil(() => updates.length === 3, 'bluetoothd restarted');
            equal(updates[2].adapter.address, ADAPTER);

            // Nothing tells about BlueZ while the page is away, so the old list may not come back.
            monitor.stop();
            await mock.releaseBusName();
            monitor.start();
            await waitUntil(() => updates.length === 4, 'started without bluetoothd');
            equal(updates[3].adapter, null);
            equal(updates[3].devices.length, 0);
            await mock.acquireBusName();
            await waitUntil(() => updates.length === 5, 'bluetoothd is back');
            equal(updates[4].adapter.address, ADAPTER);
        } finally {
            monitor.stop();
            await clientBus.close(null);
        }
    });

    await test('watchBluezState caps tracked unpaired devices while preserving paired devices', async () => {
        const clientBus = await mock.connectClient();
        const updates = [];
        const monitor = watchBluezState((state) => updates.push(state), {
            bus: clientBus,
            maxDevices: 3,
            coalesceMs: 10,
        });
        try {
            monitor.start();
            await waitUntil(() => updates.length === 1, 'initial snapshot');
            // Mark the initial device paired so it must never be evicted.
            mock.emitPropertiesChanged(DEVICE_PATH, 'org.bluez.Device1', {
                Paired: new GLib.Variant('b', true),
            });
            await waitUntil(() => updates.length === 2, 'paired update');

            for (let i = 1; i <= 5; i++) {
                const hex = String(i).padStart(2, '0');
                mock.emitInterfacesAdded(`/org/bluez/hci0/dev_20_00_00_00_00_${hex}`, {
                    'org.bluez.Device1': mock.deviceProps('/org/bluez/hci0', {
                        mac: `20:00:00:00:00:${hex}`,
                        alias: `Beacon ${i}`,
                        paired: false,
                        connected: false,
                    }),
                });
            }
            await waitUntil(() => monitor.snapshot().devices.some(d => d.mac === '20:00:00:00:00:05'), 'latest beacon tracked');
            const snap = monitor.snapshot();
            equal(snap.devices.length, 3);
            equal(snap.devices.some(d => d.mac === DEVICE.mac && d.paired), true);
            equal(snap.devices.some(d => d.mac === '20:00:00:00:00:05'), true);
        } finally {
            monitor.stop();
            await clientBus.close(null);
        }
    });
} finally {
    await mock.close();
}
print(`1..${count}`);

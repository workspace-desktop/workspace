// What the tour says. The W speaks the way estate agents speak. The plain name
// of the feature always stands next to the room's name.

/** Rooms in the order the agent suggests them. */
export const ROOMS = [
    'overview', 'apps', 'spaces', 'snap', 'look', 'quick', 'notify', 'capture',
    'tiling', 'keys', 'bars', 'magic', 'voice', 'snapshots', 'scratch',
];

export const ROOM = {
    look: {
        name: 'Living room', plain: 'Colours and themes', settings: 'appearance',
        where: 'Appearance',
        pitch: 'Move the furniture. Paint the walls. It is your place now.',
        sold: 'Lovely. It was a little beige before.',
    },
    overview: {
        name: 'Front hall', plain: 'Overview', settings: 'multitasking', where: 'Multitasking',
        pitch: 'Every door in the house, from one spot.',
        sold: 'You will never lose a window again. Socks, we cannot promise.',
    },
    spaces: {
        name: 'Spare rooms', plain: 'Workspaces', settings: 'multitasking', where: 'Multitasking',
        pitch: 'Give a big window its own room. Then close the door behind it.',
        sold: 'One job, one room. No more piles on the floor.',
    },
    magic: {
        name: 'Observatory', plain: 'Magic Cursor', settings: 'magic-cursor', where: 'Magic Cursor',
        pitch: 'Point at something and ask about it. It even works on the neighbours.',
        sold: 'It looks only where you point, and only when you ask.',
    },
    bars: {
        name: 'Extension', plain: 'Bars and extensions', settings: 'bars', where: 'Bars',
        pitch: 'Want a shelf over there? Knock down a wall? Go on.',
        sold: 'Planning permission granted.',
    },
    tiling: {
        name: 'Fitted wardrobes', plain: 'Tiling', settings: 'multitasking', where: 'Multitasking',
        pitch: 'Everything stands in line, and you move it with the mouse.',
        sold: 'Nothing sticks out. Very tidy people lived here.',
    },
    apps: {
        name: 'Kitchen', plain: 'Apps and search', settings: 'search', where: 'Search',
        pitch: 'Every app has a drawer. Type a few letters and the right one opens.',
        sold: 'Found before the kettle boiled.',
    },
    quick: {
        name: 'Fuse box', plain: 'Quick settings', settings: 'displays', where: 'Displays',
        pitch: 'Light, sound, network. All the switches in one cupboard.',
        sold: 'Warm light in the evening. Good choice.',
    },
    voice: {
        name: 'Intercom', plain: 'Voice', settings: 'voice', where: 'Voice',
        pitch: 'Hold the key, say it, let go.',
        sold: 'It listens while you hold the key. Then it stops.',
    },
    notify: {
        name: 'Letterbox', plain: 'Notifications', settings: 'notifications', where: 'Notifications',
        pitch: 'News comes through the door. You decide what stays on the mat.',
        sold: 'Answered. The postman is impressed.',
    },
    snap: {
        name: 'Corner sofa', plain: 'Snapping', settings: 'multitasking', where: 'Multitasking',
        pitch: 'Push it against the wall and it stays there.',
        sold: 'You can still vacuum around it.',
    },
    capture: {
        name: 'Darkroom', plain: 'Screenshots and recording', settings: 'multitasking', where: null,
        pitch: 'Draw a box, done. No chemicals.',
        sold: 'It is hanging up to dry.',
    },
    snapshots: {
        name: 'Cellar', plain: 'System snapshots', settings: 'system-snapshots', where: 'System snapshots',
        pitch: 'Last Tuesday, in a jar. Open it when an update goes off.',
        sold: 'Labelled, dated, and it keeps.',
    },
    scratch: {
        name: 'Shed', plain: 'Scratch space', settings: 'scratch', where: 'Scratch space',
        pitch: 'Messy projects live out here. The mess never reaches the house.',
        sold: 'Swept. Your own things are where you left them.',
    },
    keys: {
        name: 'Garden path', plain: 'Shortcuts', settings: 'keyboard', where: 'Keyboard',
        pitch: 'The short way round. The lawn will recover.',
        sold: 'You can still take the long way, with the mouse.',
    },
};

// The opening: headline, honest line. One bar of music each.
export const SHOTS = [
    ['A room with a view.', 'The view is a wallpaper. There are others.'],
    ['Grandfather clock included.', 'It is always right. We checked it against another clock.'],
    ['Windows in every size.', 'They line up if you ask them to.'],
    ['Deceptively spacious.', 'Workspaces. We never run out of rooms.'],
];

// What the W says on the plan after one room, two rooms and so on.
const SAYS = [
    'You have good taste. I say that to everyone, but still.',
    'There is another buyer at three. I made that up.',
    'The neighbours are lovely. One of them is a printer.',
    'Note the light. We paid extra for the light.',
    'Room for a family, or one person with a lot of tabs.',
    'No damp. I checked with a biscuit.',
    'Mind the step. There is no step, I just like saying it.',
    'You could put a piano here. Nobody ever does.',
    'I have shown this house twice today. You ask better questions.',
    'It is bigger on the inside. Legally I have to say it is not.',
    'Never mind the duck. It comes with the garden, not with the house.',
    'You are still here. Most people only come for the biscuits.',
];

export function agentLine(done, total, closed) {
    if (done === 0) return 'Do look around. The last owner left it spotless.';
    if (done >= total) return closed ? 'Welcome home. I will see myself out.' : 'That is all of it. Shall we talk about the keys?';
    if (total - done <= 2) return 'Nearly the whole house. I can smell the paperwork.';
    return SAYS[(done - 1) % SAYS.length];
}

export function findAgent(id, path) {
    return { id, path, kind: id === 'local' ? 'local' : 'cli', name: id, installed: true,
        pictures: true, sendsAway: id !== 'local' };
}

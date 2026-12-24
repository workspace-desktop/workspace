// The places of all widgets as one value, so that Cancel in edit mode can put them
// back. No GTK: the wallpaper process owns edit mode and loads this file.
import { placedIds, readPlace, removePlace, writePlace } from './store.js';

/** { id: place } for every widget on the desktop. */
export const savePlaces = () => Object.fromEntries(placedIds().map((id) => [id, readPlace(id)]));

/** Put every widget back where `places` has it. */
export function restorePlaces(places) {
    for (const id of placedIds()) if (!Object.hasOwn(places, id)) removePlace(id);
    for (const [id, place] of Object.entries(places)) {
        if (JSON.stringify(readPlace(id)) !== JSON.stringify(place)) writePlace(id, place);
    }
}

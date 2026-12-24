// A part of a GLib.Bytes.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

/**
 * `length` bytes of `bytes` from `from` on, as a GLib.Bytes. It shares the memory of
 * `bytes` where GLib offers that to GJS (GLib.Bytes.new_from_bytes, missing in 2.80 and
 * 2.84). There the part is copied, and only the part: toArray would copy everything.
 */
export function bytesPart(bytes, from, length) {
    if (GLib.Bytes.new_from_bytes) return GLib.Bytes.new_from_bytes(bytes, from, length);
    const stream = Gio.MemoryInputStream.new_from_bytes(bytes);
    stream.seek(from, GLib.SeekType.SET, null);
    return stream.read_bytes(length, null);
}

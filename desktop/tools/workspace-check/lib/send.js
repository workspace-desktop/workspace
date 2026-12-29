// Sends the report, once somebody pressed Send.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const REPORT_URL = 'https://workspacedesktop.org/api/check';
const LIMIT_SECONDS = 10;

/** 'sent', 'closed' (no reports are taken yet) or 'failed'. Never rejects. */
export async function sendReport(text, url = GLib.getenv('WORKSPACE_CHECK_URL') || REPORT_URL) {
    const cancel = new Gio.Cancellable();
    const timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, LIMIT_SECONDS, () => { cancel.cancel(); return GLib.SOURCE_CONTINUE; });
    try {
        const Soup = (await import('gi://Soup?version=3.0')).default;
        const session = new Soup.Session({ timeout: LIMIT_SECONDS, user_agent: 'Workspace hardware check' });
        const message = Soup.Message.new('POST', url);
        message.add_flags(Soup.MessageFlags.NO_REDIRECT);
        message.set_request_body_from_bytes('application/json', new GLib.Bytes(new TextEncoder().encode(text)));
        await new Promise((resolve, reject) => session.send_async(message, GLib.PRIORITY_DEFAULT, cancel, (s, res) => {
            try { s.send_finish(res).close(null); resolve(); } catch (e) { reject(e); }
        }));
        const status = message.get_status();
        if (status >= 200 && status < 300) return 'sent';
        return status === 503 || status === 404 ? 'closed' : 'failed';
    } catch (e) {
        return 'failed';
    } finally {
        GLib.source_remove(timer);
    }
}

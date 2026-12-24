// The types of widget.js. For an editor, put this at the top of widget.js:
//   /** @type {import('<this file>').Widget} */
// WIDGETS.md explains each part.

export type Widget = (ctx: Context) => Node | Promise<Node>;

export interface Context {
    event: { name: 'refresh' | 'resize' | 'settings' | (string & {}); value?: any; byUser: boolean };
    /** The user's values by the key in widget.json. */
    settings: Record<string, any>;
    /** Kept between runs. At most 64 KB of plain data. */
    state: Record<string, any>;
    size: { columns: number; rows: number };
    /** Only what permissions.system lists. */
    system: {
        battery?: { percent: number; charging: boolean } | null;
        load?: { percent: number; cores: number };
        memory?: { percent: number; usedGb: number; totalGb: number };
        media?: { playing: boolean; title: string; artist: string; album: string } | null;
    };
    locale: string;
    fetch(url: string, options?: { method?: 'GET' | 'HEAD' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'; headers?: Record<string, string>; body?: any }):
        Promise<{ ok: boolean; status: number; type: string; text(): string; json(): any }>;
    /** Runs a command from permissions.commands. */
    run(name: string): Promise<{ ok: boolean; code: number; text(): string; json(): any }>;
    // These five work only in a run that a click started.
    open(url: string): Promise<void>;
    openApp(id: string, appAction?: string): Promise<void>;
    openPath(settingKey: string): Promise<void>;
    copy(text: string): Promise<void>;
    media(what: 'play-pause' | 'next' | 'previous'): Promise<void>;
}

export type Action =
    | { event: string; value?: any }
    | { open: string }
    | { app: string; appAction?: string }
    | { path: string }
    | { command: string }
    | { copy: string }
    | { media: 'play-pause' | 'next' | 'previous' }
    | { refresh: true };

type Gap = 'none' | 'small' | 'normal' | 'large';
type Size = 'small' | 'normal' | 'large' | 'huge';

interface Any {
    /** Take the free room. */
    grow?: boolean;
    align?: 'start' | 'center' | 'end';
    tone?: 'normal' | 'dim' | 'accent' | 'good' | 'warning' | 'bad';
    /** A short text for people who cannot see the node. */
    describe?: string;
    tooltip?: string;
}

/** A text or a number alone is a text node too. */
export type Node = string | number | (Any & (
    | { type: 'column'; children: Node[]; gap?: Gap; spread?: boolean; action?: Action }
    | { type: 'row'; children: Node[]; gap?: Gap; spread?: boolean; action?: Action }
    | { type: 'grid'; children: Node[]; columns: number; gap?: Gap }
    | { type: 'list'; children: Node[]; empty?: string }
    | { type: 'text'; text: string | number; size?: 'small' | 'normal' | 'large' | 'title'; bold?: boolean; lines?: number }
    | { type: 'number'; value: string | number; unit?: string; size?: 'normal' | 'large' }
    | { type: 'icon'; name?: string; app?: string; letter?: string; size?: Size }
    | { type: 'image'; src: string; describe: string; height?: number; width?: number; fit?: 'contain' | 'cover'; round?: boolean }
    | { type: 'chart'; kind: 'line' | 'area' | 'bar'; values: number[]; describe: string; labels?: string[]; min?: number; max?: number; /** The marked value, or -1 for none. */ highlight?: number }
    | { type: 'ring'; describe: string; value?: number; max?: number; /** Moves by itself from `from` to `to` instead. */ from?: string | number; to?: string | number; seconds?: boolean; text?: string; size?: 'small' | 'normal' | 'large' }
    | { type: 'progress'; describe: string; value?: number; max?: number; from?: string | number; to?: string | number }
    | { type: 'dots'; items: { label?: string; state?: 'on' | 'off' | 'future'; text?: string }[]; describe: string }
    | { type: 'button'; label?: string; icon?: string; style?: 'normal' | 'accent' | 'flat'; action: Action; /** Why it does nothing now. */ disabled?: string }
    | { type: 'link'; text: string; url: string }
    | { type: 'switch'; id: string; label: string; on: boolean; look?: 'switch' | 'tick' | 'task' }
    | { type: 'input'; id: string; label: string; value?: string; button?: string }
    | { type: 'divider' }
    | { type: 'clock'; show?: 'time' | 'date' | 'weekday' | 'day'; zone?: string; size?: Size; seconds?: boolean; bold?: boolean }
    | { type: 'countdown'; to: string | number; done?: string; size?: Size; /** m:ss under an hour. */ seconds?: boolean; /** Runs widget.js once with this event name when it ends. */ event?: string }
));

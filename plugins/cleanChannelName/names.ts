export type Cleaning = "simple" | "advanced" | "off";
export type Casing = "none" | "title" | "capitalize";

export interface Rules {
    cleaning: Cleaning;
    /** What the advanced cleaning never removes. Commas and spaces only separate the characters. */
    keptCharacters: string;
    /** Whether dashes become spaces. */
    spaces: boolean;
    casing: Casing;
}

export const KINDS = {
    text: { label: "Text Channels", types: [0, 5] },
    voice: { label: "Voice Channels", types: [2, 13] },
    forum: { label: "Forums", types: [15] },
    media: { label: "Media Channels", types: [16] },
    category: { label: "Categories", types: [4] },
    announcementThread: { label: "Announcement Threads", types: [10] },
    publicThread: { label: "Public Threads", types: [11] },
    privateThread: { label: "Private Threads", types: [12] },
};
export type Kind = keyof typeof KINDS;
export const KIND_KEYS = Object.keys(KINDS) as Kind[];

/** What each kind of channel does instead of the rules above it. */
export type KindRules = Partial<Record<Kind, Partial<Rules>>>;

export interface ServerRules {
    disabled?: boolean;
    kinds?: KindRules;
}

export interface Config extends Rules {
    ignored: Set<string>;
    kinds: KindRules;
    servers: Record<string, ServerRules>;
}

const KIND_BY_TYPE = new Map(KIND_KEYS.flatMap(kind => KINDS[kind].types.map(type => [type, kind] as const)));
const SPACED_TYPES = new Set([2, 4]);

const SMALL_CAPS: Record<string, string> = {
    "ᴀ": "a", "ʙ": "b", "ᴄ": "c", "ᴅ": "d", "ᴇ": "e", "ꜰ": "f", "ɢ": "g", "ʜ": "h", "ɪ": "i", "ᴊ": "j",
    "ᴋ": "k", "ʟ": "l", "ᴍ": "m", "ɴ": "n", "ᴏ": "o", "ᴘ": "p", "ǫ": "q", "ʀ": "r", "ꜱ": "s", "ᴛ": "t",
    "ᴜ": "u", "ᴠ": "v", "ᴡ": "w", "x": "x", "ʏ": "y", "ᴢ": "z",
};
// A Cyrillic letter many fonts use as the small capital F. The advanced cleaning removes Cyrillic anyway.
const ADVANCED_LETTERS: Record<string, string> = { ...SMALL_CAPS, "ғ": "f" };

// NFKC would write these out as plain punctuation, ︙ as three dots.
const VERTICAL_FORMS = /[⁞︐-︙︰-﹏]/g;
// Latin letters, punctuation, currency signs, emoji and what joins them.
const PLAIN = /[\u0000-\u024f\u2000-\u206f\u20a0-\u20cf\u2122\u2300-\u23ff\u25a0-\u27bf\u2b00-\u2bff\u3000-\u303f\ufe00-\ufe0f\u{1f000}-\u{1ffff}\u{e0000}-\u{e01ff}]/u;

function cleanSimple(name: string, type: number): string {
    const separator = SPACED_TYPES.has(type) ? " " : "-";
    return name
        .normalize("NFKC")
        .replace(/[ᴀʙᴄᴅᴇꜰɢʜɪᴊᴋʟᴍɴᴏᴘǫʀꜱᴛᴜᴠᴡxʏᴢ]/g, m => SMALL_CAPS[m] ?? m)
        .replace(/[^ -~]?\p{Extended_Pictographic}[^ -~]?/gu, "")
        .replace(/-?\|-?/g, separator)
        .replace(/-?[^\p{Letter} -~]-?/gu, separator)
        .replace(/-+/g, "-")
        .replace(/(^-|-$)/g, "");
}

function plainLetters(text: string, kept: Set<string>): string {
    let out = "";
    for (const raw of text.replace(VERTICAL_FORMS, "").normalize("NFKC")) {
        const letter = kept.has(raw) ? raw : ADVANCED_LETTERS[raw] ?? raw;
        if (kept.has(letter) || PLAIN.test(letter)) out += letter;
    }
    return out;
}

function cleanAdvanced(name: string, keptCharacters: string): string {
    const kept = new Set(keptCharacters.replace(/[,\s]/g, ""));
    let out = "";
    // Normalized in one piece up to a kept character, so that combining marks join their letter.
    let pending = "";
    for (const letter of name) {
        if (!kept.has(letter)) {
            pending += letter;
            continue;
        }
        out += plainLetters(pending, kept) + letter;
        pending = "";
    }
    return out + plainLetters(pending, kept);
}

export function transform(name: string, type: number, { cleaning, keptCharacters, spaces, casing }: Rules): string {
    if (cleaning === "off" && !spaces && casing === "none") return name;
    let next = name;
    if (cleaning === "advanced") next = cleanAdvanced(name, keptCharacters) || name;
    else if (cleaning !== "off") next = cleanSimple(name, type) || name;
    if (spaces) next = next.replace(/-/g, " ");
    next = next.replace(/\s+/g, " ").trim();
    if (casing === "title") {
        next = next.toLowerCase().replace(/\p{L}/u, letter => letter.toUpperCase());
    } else if (casing === "capitalize") {
        next = next.toLowerCase().replace(/(^\P{L}*|[\s-])(\p{L})/gu, (_, before: string, letter: string) => before + letter.toUpperCase());
    }
    return next || name;
}

/** The rules of a kind of channel. What a server leaves out comes from the kind, then from the global settings. */
export function rulesFor(config: Pick<Config, keyof Rules | "kinds" | "servers">, kind?: Kind, guildId?: string): Rules {
    const { cleaning, keptCharacters, spaces, casing } = config;
    const server = guildId ? config.servers[guildId]?.kinds : undefined;
    return { cleaning, keptCharacters, spaces, casing, ...kind && config.kinds[kind], ...kind && server?.[kind] };
}

/** The name a channel shows while it is not edited. */
export function cleanName(id: string, name: string, type: number, guildId: string | undefined, config: Config): string {
    if (config.ignored.has(id) || guildId && config.servers[guildId]?.disabled) return name;
    return transform(name, type, rulesFor(config, KIND_BY_TYPE.get(type), guildId));
}

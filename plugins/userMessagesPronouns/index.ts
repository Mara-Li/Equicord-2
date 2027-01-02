import { refreshMessageDecorations } from "@api/MessageDecorations";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings, migratePluginSettings } from "@api/Settings";
import * as Storage from "@api/Storage";
import { UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import definePlugin, { OptionType } from "@utils/types";

const AUTO_MODERATION_ACTION = 24;
const MAX_AGE = 30 * 24 * 60 * 60 * 1000;

const settings = definePluginSettings({
    pronounsFormat: {
        onChange: () => refreshMessageDecorations(),
        type: OptionType.SELECT,
        description: "The format for pronouns to appear in chat",
        options: [
            { label: "Lowercase", value: "LOWERCASE", default: true },
            { label: "Capitalized", value: "CAPITALIZED" },
        ],
    },
    showSelf: {
        onChange: () => refreshMessageDecorations(),
        type: OptionType.BOOLEAN,
        description: "Enable or disable showing pronouns for yourself",
        default: true,
    },
    autoLoad: {
        type: OptionType.BOOLEAN,
        description: "Load missing pronouns in chat. Sends extra requests to Discord.",
        default: false,
        onChange() {
            if (!settings.store.autoLoad) queue.length = 0;
            refreshMessageDecorations();
        },
    },
    autoLoadDelay: {
        type: OptionType.SLIDER,
        description: "Seconds between profile requests",
        markers: [2, 5, 10, 20, 30, 60],
        default: 5,
    },
});

let selfId: string | null = null;
let profiles: Record<string, string> = {};
let expires = 0;
const updates = new Map<string, string>();
type Profiles = Record<string, { pronouns: string; fetchedAt: number }>;
const queue: { id: string; guild?: string; key: string }[] = [];
let attempted = new Set<string>();
let loading = false;
let timer: number | undefined;

function fresh(cache: Profiles, key: string) {
    return Date.now() - cache[key]?.fetchedAt < MAX_AGE;
}

function reset() {
    profiles = {};
    expires = 0;
    selfId = null;
    updates.clear();
    queue.length = 0;
    attempted = new Set();
    loading = false;
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
}

async function loadNext(): Promise<void> {
    if (loading || !settings.store.autoLoad || !selfId) return;
    const pending = queue.pop();
    if (!pending) return;
    const { id, guild, key } = pending;
    const session = attempted;
    const storageKey = `pronouns:${selfId}`;
    const cache = Storage.get<Profiles>(storageKey, {});
    if (fresh(cache, key)) return loadNext();
    attempted.add(key);
    loading = true;
    let delay = Math.max(2, settings.store.autoLoadDelay) * 1000;
    try {
        const { body } = await RestAPI.get<Record<string, any>>({
            url: `/users/${id}/profile`,
            query: { guild_id: guild, with_mutual_guilds: true, with_mutual_friends_count: true },
        });
        if (session !== attempted || body?.user?.id !== id) return;
        const fetchedAt = Date.now();
        const global = body.user_profile?.pronouns;
        const local = body.guild_member_profile?.pronouns;
        cache[id] = { pronouns: typeof global === "string" ? global : "", fetchedAt };
        if (guild) cache[key] = { pronouns: typeof local === "string" ? local : "", fetchedAt };
        const keys = Object.keys(cache);
        if (keys.length > 4096) {
            keys.sort((a, b) => cache[a].fetchedAt - cache[b].fetchedAt);
            for (const old of keys.slice(0, 512)) delete cache[old];
        }
        Storage.set(storageKey, cache);
        refreshMessageDecorations(id);
    } catch (error: any) {
        if (error?.status === 429) delay += 60000;
    } finally {
        if (session === attempted) {
            timer = setTimeout(() => {
                timer = undefined;
                loading = false;
                void loadNext();
            }, delay);
        }
    }
}

migratePluginSettings("UserMessagesPronouns", "PronounDB");

definePlugin({
    name: "UserMessagesPronouns",
    description: "Adds pronouns to chat user messages",
    authors: [Devs.Tyman, Devs.TheKodeToad, Devs.Ven, Devs.Elvyra],
    isVencord: true,
    tags: ["Chat", "Appearance"],
    settings,

    stop: reset,
    renderMessageDecoration({ message, channel }) {
        const author = message.author;
        if (!author?.id || author.bot || author.system || message.type === AUTO_MODERATION_ACTION) return null;
        selfId ??= UserStore.getCurrentUser()?.id ?? null;
        if (!settings.store.showSelf && author.id === selfId) return null;
        if (Date.now() >= expires) {
            profiles = equicord.stores.profilePronouns();
            expires = Date.now() + 60000;
        }
        const guild = message.guild_id ?? channel?.guild_id;
        const key = guild ? `${guild}:${author.id}` : author.id;
        const cache = Storage.get<Profiles>(`pronouns:${selfId}`, {});
        if (selfId && settings.store.autoLoad && !fresh(cache, key) && !attempted.has(key) && !queue.some(item => item.key === key)) {
            if (queue.length >= 50) queue.shift();
            queue.push({ id: author.id, guild, key });
            void loadNext();
        }
        const local = guild && (updates.get(key) ?? profiles[key] ?? cache[key]?.pronouns ?? message.member?.pronouns);
        const raw = local || (updates.get(author.id) ?? profiles[author.id] ?? cache[author.id]?.pronouns ?? author.pronouns);
        const cleaned = raw?.trim().replace(/\n+/g, "");
        if (!cleaned) return null;
        const text = settings.store.pronounsFormat === "LOWERCASE" ? cleaned.toLowerCase() : cleaned;
        return { type: "text", text: `• ${text}`, tooltip: "Pronouns", color: "muted", size: 12 };
    },

    gateway: {
        READY({ user, user_profile }: Record<string, any>) {
            reset();
            selfId = user?.id ?? null;
            const own = user_profile?.pronouns ?? user?.pronouns;
            if (selfId && typeof own === "string") updates.set(selfId, own);
        },
        USER_UPDATE({ id, pronouns }: Record<string, any>) {
            if (!id || typeof pronouns !== "string") return;
            updates.set(id, pronouns);
            refreshMessageDecorations(id);
        },
        GUILD_MEMBER_UPDATE({ guild_id, user, pronouns }: Record<string, any>) {
            if (!guild_id || !user?.id || typeof pronouns !== "string") return;
            updates.set(`${guild_id}:${user.id}`, pronouns);
            refreshMessageDecorations(user.id);
        },
    },
});

import { addMessageAccessory, removeMessageAccessory } from "@api/MessageAccessories";
import { updateMessage } from "@api/MessageUpdater";
import { RestAPI } from "@api/RestAPI";
import { MessageStore, UserStore } from "@api/Stores";
import { getCachedUser } from "@api/Users";
import { Devs } from "@utils/constants";
import { CODE_OR_SPOILER } from "@utils/inlineMarkdown";
import { cacheMentionUser } from "@utils/native";
import definePlugin from "@utils/types";

const MENTION_RE = /<@!?(\d{17,20})>/g;
const userCache = new Map<string, Record<string, any>>();
const badges: [number, string, string, string, string?][] = [
    [0, "staff", "Discord Staff", "5e74e9b61934fc1f67c65515d1f7e60d", "https://discord.com/company"],
    [1, "partner", "Partnered Server Owner", "3f9748e53446a137a052f3454e2de41e", "https://discord.com/partners"],
    [2, "hypesquad", "HypeSquad Events", "bf01d1073931f921909045f3a39fd264", "https://discord.com/hypesquad"],
    [3, "bug_hunter_level_1", "Discord Bug Hunter", "2717692c7dca7289b35297368a940dd0", "https://support.discord.com/hc/en-us/articles/360046057772-Discord-Bugs"],
    [6, "hypesquad_house_1", "HypeSquad Bravery", "8a88d63823d8a71cd5e390baa45efa02", "https://discord.com/settings/hypesquad-online"],
    [7, "hypesquad_house_2", "HypeSquad Brilliance", "011940fd013da3f7fb926e4a1cd2e618", "https://discord.com/settings/hypesquad-online"],
    [8, "hypesquad_house_3", "HypeSquad Balance", "3aa41de486fa12454c3761e8e223442e", "https://discord.com/settings/hypesquad-online"],
    [9, "early_supporter", "Early Supporter", "7060786766c9c840eb3019e725d2b358", "https://discord.com/settings/premium"],
    [14, "bug_hunter_level_2", "Discord Bug Hunter", "848f79194d4be5ff5f81505cbd0ce1e6", "https://support.discord.com/hc/en-us/articles/360046057772-Discord-Bugs"],
    [17, "verified_developer", "Early Verified Bot Developer", "6df5892e0f35b051f8b61eace34f4967"],
    [18, "certified_moderator", "Moderator Programs Alumni", "fee1624003e2fee35cb398e125dc479b", "https://discord.com/safety"],
    [22, "active_developer", "Active Developer", "6bdc42827a38498929a4920da12695d9", "https://support-dev.discord.com/hc/en-us/articles/10113997751447"],
];
const sources = new Map<string, Map<string, string>>();
const queue: string[] = [];
let active: string | undefined;
let timer: number | undefined;
let generation = 0;

function reset() {
    generation++;
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
    active = undefined;
    queue.length = 0;
    sources.clear();
    userCache.clear();
}

function cacheUser(user: Record<string, any>): void {
    if (!user?.username || typeof user.id !== "string") return;
    if (userCache.size >= 1000) {
        const oldest = userCache.keys().next().value;
        if (oldest !== undefined) userCache.delete(oldest);
    }
    const { member, ...account } = user;
    userCache.set(user.id, account);
}

function resolveCachedUser(id: string): Record<string, any> | undefined {
    const fromStore = UserStore.getUser(id);
    if (fromStore?.username) return fromStore;
    const cached = userCache.get(id);
    if (cached) return cached;
    const nativeUser = getCachedUser(id);
    if (nativeUser?.username) {
        return {
            id: nativeUser.id,
            username: nativeUser.username,
            global_name: nativeUser.globalName,
            avatar: nativeUser.avatar,
        };
    }
    return undefined;
}

function visibleContent(content?: string) {
    if (typeof content !== "string" || !content.includes("<@")) return "";
    return content.replace(/\\./g, " ").replace(CODE_OR_SPOILER, " ");
}

async function nextMention() {
    if (timer !== undefined || active) return;
    const id = queue.shift();
    if (!id) return;
    active = id;
    const run = generation;
    let user = resolveCachedUser(id);
    const cached = !!user;
    try {
        if (!user) {
            const { body } = await RestAPI.get<Record<string, any>>({ url: `/users/${id}` });
            if (run !== generation || body?.id !== id || !body.username) return;
            user = body;
            cacheUser(user);
            const flags = user.public_flags ?? user.flags ?? 0;
            const earned: Record<string, string>[] = [];
            for (const [bit, id, description, icon, link] of badges) {
                if (flags & (1 << bit)) earned.push({ id, description, icon, ...(link && { link }) });
            }
            if (user.premium_type || (!user.bot && (user.banner || user.avatar?.startsWith?.("a_")))) {
                earned.push({
                    id: "premium", description: "Subscriber", icon: "2ba85e8026a8614b640c2837bcdfe21b",
                    link: "https://discord.com/settings/premium",
                });
            }
            cacheMentionUser?.(user, earned);
        }
        for (const [messageId, channelId] of sources.get(id) ?? []) {
            const message = MessageStore.getMessage(channelId, messageId);
            if (!message) continue;
            const content = visibleContent(message.content);
            if (!content.includes(`<@${id}>`) && !content.includes(`<@!${id}>`)) continue;
            const mentions = [...(message.mentions ?? [])];
            const index = mentions.findIndex(u => u?.id === id);
            if (index >= 0 && mentions[index].username) continue;
            if (index >= 0) mentions[index] = { ...mentions[index], ...user };
            else mentions.push(user);
            updateMessage(channelId, messageId, { mentions });
        }
        sources.delete(id);
    } catch (error: any) {
        if (run === generation && error?.status === 429) {
            timer = setTimeout(() => {
                if (run !== generation) return;
                active = undefined;
                loadMention(id);
                timer = setTimeout(resume, 300);
            }, (error.body?.retry_after ?? 1) * 1000);
        }
    } finally {
        if (run === generation && timer === undefined) {
            active = undefined;
            if (cached) void nextMention();
            else timer = setTimeout(resume, 300);
        }
    }
}

function resume() {
    timer = undefined;
    void nextMention();
}

function hydrateMentions(msg: Record<string, any>, unresolved?: Set<string>): boolean {
    const content = visibleContent(msg?.content);
    if (!content) return false;
    const existing = new Set<string>();
    if (Array.isArray(msg.mentions)) {
        for (const u of msg.mentions) {
            if (typeof u?.id === "string" && u.username) {
                existing.add(u.id);
                cacheUser(u);
            }
        }
    }
    let changed = false;
    MENTION_RE.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = MENTION_RE.exec(content)) !== null) {
        const id = m[1];
        if (existing.has(id)) continue;
        const cached = resolveCachedUser(id);
        if (cached) {
            if (!Array.isArray(msg.mentions)) msg.mentions = [];
            const index = msg.mentions.findIndex((u: any) => u?.id === id);
            if (index >= 0) msg.mentions[index] = { ...msg.mentions[index], ...cached };
            else msg.mentions.push(cached);
            existing.add(id);
            changed = true;
        } else {
            unresolved?.add(id);
        }
    }
    return changed;
}

function loadMention(id: string) {
    if (!sources.has(id) || id === active) return;
    const index = queue.indexOf(id);
    if (index >= 0) queue.splice(index, 1);
    if (queue.length === 5) queue.pop();
    queue.unshift(id);
    void nextMention();
}

definePlugin({
    name: "ValidUser",
    description: "Resolves unknown mentions from cache or by hovering over the mention icon.",
    authors: [Devs.Ven, Devs.Dolfies],
    isVencord: true,
    tags: ["Chat", "Utility"],
    searchTerms: ["MentionCacheFix"],

    start() {
        addMessageAccessory("ValidUser", ({ message, channelId, messageId }) => {
            if (!message.content?.includes("<@")) return null;
            const copy = { ...message, mentions: Array.isArray(message.mentions) ? [...message.mentions] : [] };
            const unresolved = new Set<string>();
            if (hydrateMentions(copy, unresolved)) updateMessage(channelId, messageId, { mentions: copy.mentions });
            if (!unresolved.size) return null;
            const children: Equicord.UiNode[] = [];
            for (const id of unresolved) {
                const messages = sources.get(id) ?? new Map<string, string>();
                if (messages.size >= 100) messages.delete(messages.keys().next().value!);
                messages.set(messageId, channelId);
                if (sources.size >= 500) sources.delete(sources.keys().next().value!);
                sources.set(id, messages);
                children.push({
                    type: "row", action: id,
                    children: [{ type: "icon", icon: "icons/At.svg", size: 16, tooltip: "Load user " + id, hoverMessageId: id }],
                });
                if (children.length === 5) break;
            }
            return { type: "row", gap: 4, children };
        }, undefined, ({ action }) => {
            if (action) loadMention(action);
        });
    },

    stop() {
        removeMessageAccessory("ValidUser");
        reset();
    },

    gateway: {
        READY: reset,
        "equicord:mention-hover"({ userId }: { userId: string; }) { loadMention(userId); },
        USER_UPDATE(u: Record<string, any>) {
            if (u && typeof u.id === "string") cacheUser(u);
        },
    },

    gatewayBefore: {
        MESSAGE_CREATE(msg: Record<string, any>) {
            if (msg?.author?.id) cacheUser(msg.author);
            if (hydrateMentions(msg)) return msg;
        },
        MESSAGE_UPDATE(msg: Record<string, any>) {
            if (hydrateMentions(msg)) return msg;
        },
    },
});

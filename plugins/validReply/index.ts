import { addMessageAccessory, refreshMessageAccessories, removeMessageAccessory } from "@api/MessageAccessories";
import { updateMessage } from "@api/MessageUpdater";
import { RestAPI } from "@api/RestAPI";
import { MessageStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import definePlugin from "@utils/types";

const msgCache = new Map<string, Record<string, any>>();
const deletedReplies = new Set<string>();
const inFlight = new Set<string>();
const sources = new Map<string, { channelId: string; target: string }>();
const waiters = new Map<string, Array<{ channelId: string; messageId: string }>>();
let generation = 0;

function reset() {
    generation++;
    sources.clear();
    msgCache.clear();
    deletedReplies.clear();
    inFlight.clear();
    waiters.clear();
}

function markDeleted(channelId: string, ids: string[]) {
    if (typeof channelId !== "string" || !Array.isArray(ids)) return;
    for (const id of ids) {
        if (typeof id !== "string") continue;
        sources.delete(id);
        const key = `${channelId}:${id}`;
        msgCache.delete(key);
        deletedReplies.add(key);
        if (deletedReplies.size > 500) deletedReplies.delete(deletedReplies.values().next().value!);
    }
    for (const [messageId, source] of sources) {
        if (!deletedReplies.has(source.target)) continue;
        sources.delete(messageId);
        refreshMessageAccessories(messageId);
    }
}

function rememberMessage(msg: Record<string, any>): void {
    if (typeof msg?.channel_id !== "string" || typeof msg?.id !== "string") return;
    const key = `${msg.channel_id}:${msg.id}`;
    deletedReplies.delete(key);
    if (msgCache.size >= 1500) {
        const oldest = msgCache.keys().next().value;
        if (oldest !== undefined) msgCache.delete(oldest);
    }
    msgCache.set(key, msg);
}

function addWaiter(key: string, channelId?: string, messageId?: string): void {
    if (!channelId || !messageId) return;
    const list = waiters.get(key) ?? [];
    if (!list.some(w => w.channelId === channelId && w.messageId === messageId)) {
        list.push({ channelId, messageId });
        waiters.set(key, list);
    }
}

function fetchReply(channelId: string, messageId: string, parentChannelId?: string, parentMessageId?: string): void {
    const key = `${channelId}:${messageId}`;
    if (msgCache.has(key) || deletedReplies.has(key)) return;
    addWaiter(key, parentChannelId, parentMessageId);
    if (inFlight.has(key)) return;
    inFlight.add(key);
    const run = generation;
    RestAPI.get<any>({ url: `/channels/${channelId}/messages?limit=1&around=${messageId}` })
        .then(res => {
            if (run !== generation || deletedReplies.has(key)) return;
            const found = Array.isArray(res.body) && res.body[0];
            if (!found?.id || found.channel_id !== channelId) return;
            if (found.id === messageId) {
                rememberMessage(found);
                const pending = waiters.get(key);
                if (pending) {
                    for (const w of pending) {
                        updateMessage(w.channelId, w.messageId, { referenced_message: found });
                    }
                }
            } else {
                markDeleted(channelId, [messageId]);
            }
        })
        .catch(() => {})
        .finally(() => {
            if (run !== generation) return;
            inFlight.delete(key);
            waiters.delete(key);
        });
}

function hydrateReply(msg: Record<string, any>, fetchMissing = false): boolean {
    if (!msg?.message_reference?.message_id || msg.referenced_message !== undefined) return false;
    if (msg.message_reference.type === 1) return false;
    const chId = String(msg.message_reference.channel_id ?? msg.channel_id ?? "");
    const refId = String(msg.message_reference.message_id);
    if (!/^\d{17,20}$/.test(chId) || !/^\d{17,20}$/.test(refId)) return false;
    const key = `${chId}:${refId}`;
    if (deletedReplies.has(key)) return false;
    const cached = msgCache.get(key) ?? MessageStore.getMessage(chId, refId);
    if (cached) {
        msg.referenced_message = cached;
        return true;
    }
    if (fetchMissing) fetchReply(chId, refId, msg.channel_id, msg.id);
    return false;
}

function loadReply(messageId?: string) {
    if (!messageId) return;
    const channelId = sources.get(messageId)?.channelId;
    if (!channelId) return;
    const source = MessageStore.getMessage(channelId, messageId);
    if (source && hydrateReply(source, true)) updateMessage(channelId, messageId, { referenced_message: source.referenced_message });
}

definePlugin({
    name: "ValidReply",
    description: "Restores missing reply previews from cached messages or on request.",
    authors: [Devs.newwares],
    isVencord: true,
    tags: ["Chat", "Utility"],

    start() {
        addMessageAccessory("ValidReply", ({ message, channelId, messageId }) => {
            const ref = message.message_reference;
            if (!ref?.message_id || ref.type === 1 || message.referenced_message) return null;
            const target = ref.channel_id ?? channelId;
            if (!/^\d{17,20}$/.test(target) || !/^\d{17,20}$/.test(ref.message_id)) return null;
            if (message.referenced_message === null && message.type === 21) return null;
            if (message.referenced_message === null || deletedReplies.has(`${target}:${ref.message_id}`)) {
                return { type: "text", text: "Original message deleted", color: "muted", size: 12 };
            }
            const copy = { ...message };
            if (hydrateReply(copy)) {
                updateMessage(channelId, messageId, { referenced_message: copy.referenced_message });
                return null;
            }
            if (sources.size >= 500) sources.delete(sources.keys().next().value!);
            sources.set(messageId, { channelId, target: `${target}:${ref.message_id}` });
            return {
                type: "row", action: "load",
                children: [{ type: "icon", icon: "icons/Chat.svg", size: 16, tooltip: "Load reply", hoverMessageId: messageId }],
            };
        }, undefined, ({ messageId, action }) => {
            if (action === "load") loadReply(messageId);
        });
    },

    stop() {
        removeMessageAccessory("ValidReply");
        reset();
    },

    gateway: {
        READY: reset,
        "equicord:reply-hover"({ messageId }: { messageId: string; }) { loadReply(messageId); },
        MESSAGE_DELETE({ channel_id, id }) { markDeleted(channel_id, [id]); },
        MESSAGE_DELETE_BULK({ channel_id, ids }) { markDeleted(channel_id, ids); },
    },

    gatewayBefore: {
        MESSAGE_CREATE(msg: Record<string, any>) {
            rememberMessage(msg);
            if (hydrateReply(msg)) return msg;
        },
        MESSAGE_UPDATE(msg: Record<string, any>) {
            if (typeof msg?.channel_id === "string" && typeof msg?.id === "string") {
                const key = `${msg.channel_id}:${msg.id}`;
                const prev = msgCache.get(key);
                if (prev) msgCache.set(key, { ...prev, ...msg });
            }
            if (hydrateReply(msg)) return msg;
        },
    },
});

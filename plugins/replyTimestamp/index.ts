import { refreshMessageDecorations } from "@api/MessageDecorations";
import { MessageStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import definePlugin from "@utils/types";

const originals = new Map<string, "missing" | "loaded" | "deleted">();

function deleted(channel: string, ids: string[]) {
    let changed = false;
    for (const id of ids) {
        const key = channel + ":" + id;
        const state = originals.get(key);
        if (!state || state === "deleted") continue;
        originals.set(key, "deleted");
        if (state === "loaded") changed = true;
    }
    if (changed) refreshMessageDecorations();
}

function localDate(timestamp: unknown) {
    if (typeof timestamp !== "string") return;
    const date = new Date(timestamp);
    if (Number.isFinite(date.getTime())) return date;
}

definePlugin({
    name: "ReplyTimestamp",
    description: "Shows a timestamp on replied-message previews",
    tags: ["Chat", "Appearance"],
    authors: [Devs.Kyuuhachi],
    isVencord: true,

    gateway: {
        READY() { originals.clear(); },
        MESSAGE_CREATE({ channel_id, id, timestamp }) {
            if (originals.get(channel_id + ":" + id) === "missing" && localDate(timestamp)) refreshMessageDecorations();
        },
        "equicord:messages-loaded"({ channelId }) {
            const prefix = channelId + ":";
            for (const [key, state] of originals) {
                if (state !== "missing" || !key.startsWith(prefix)) continue;
                refreshMessageDecorations();
                break;
            }
        },
        MESSAGE_DELETE({ channel_id, id }) { deleted(channel_id, [id]); },
        MESSAGE_DELETE_BULK({ channel_id, ids }) {
            if (Array.isArray(ids)) deleted(channel_id, ids);
        },
    },

    stop() { originals.clear(); },

    renderMessageDecoration({ message }) {
        const ref = message.message_reference;
        const embedded = message.referenced_message;
        if (embedded === null || embedded?.deleted || ref?.type === 1) return null;
        const channel = ref?.channel_id ?? message.channel_id;
        const id = ref?.message_id ?? embedded?.id;
        const original = !embedded?.timestamp && channel && id
            ? MessageStore.getMessage(channel, id) : embedded;
        const target = localDate(original?.timestamp);
        if (original?.deleted) return null;
        if (channel && id) {
            const key = channel + ":" + id;
            if (originals.get(key) === "deleted") return null;
            if (target || !originals.has(key)) originals.set(key, target ? "loaded" : "missing");
            if (originals.size > 1000) originals.delete(originals.keys().next().value!);
        }
        if (!target) return null;
        const base = localDate(message.timestamp);
        const sameDay = base && base.toDateString() === target.toDateString();
        const time = [target.getHours(), target.getMinutes()].map(n => String(n).padStart(2, "0")).join(":");
        const full = target.toDateString() + " " + time;
        return { type: "text", text: "[" + (sameDay ? time : full) + "]", color: "muted", tooltip: full, size: 12 };
    },
});

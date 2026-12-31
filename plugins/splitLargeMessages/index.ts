import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, PermissionStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { copyToClipboard } from "@utils/clipboard";
import { EquicordDevs, PermissionsBits } from "@utils/constants";
import { insertTextIntoChatInputBox } from "@utils/discord";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

type SplitMode = "characters" | "spaces" | "newlines";

const MESSAGE_LIMIT = 2000;
const NITRO_MESSAGE_LIMIT = 4000;
const SLOWMODE_BUFFER_MS = 250;
const VALID_MODES = new Set<SplitMode>(["characters", "spaces", "newlines"]);

const SEND_DELAY_MARKERS = Array.from({ length: 20 }, (_, i) => (i + 1) * 0.5);
const SLOWMODE_MAX_MARKERS = Array.from({ length: 30 }, (_, i) => i + 1);

const settings = definePluginSettings({
    sendDelay: {
        type: OptionType.SLIDER,
        description: "Minimum delay between each chunk in seconds.",
        markers: SEND_DELAY_MARKERS,
        default: 1,
    },
    splitMode: {
        type: OptionType.SELECT,
        description: "Prefer this boundary when splitting a message.",
        options: [
            { value: "newlines", label: "Newlines", default: true },
            { value: "spaces", label: "Spaces" },
            { value: "characters", label: "Strict character limit" },
        ],
    },
    splitInSlowmode: {
        type: OptionType.BOOLEAN,
        description: "Allow splitting in slowmode when its delay is within the configured maximum.",
        default: false,
    },
    slowmodeMax: {
        type: OptionType.SLIDER,
        description: "Maximum slowmode duration allowed when splitting messages.",
        markers: SLOWMODE_MAX_MARKERS,
        default: 5,
    },
});

let running = false;
const activeTimers = new Set<number>();

function findSplitIndex(content: string, limit: number, mode: SplitMode): number {
    if (mode === "characters") return limit;

    const boundary = mode === "newlines" ? "\n" : " ";
    const preferredBoundary = content.lastIndexOf(boundary, limit - 1);

    if (preferredBoundary > 0) return preferredBoundary + boundary.length;
    if (mode === "newlines") {
        const spaceBoundary = content.lastIndexOf(" ", limit - 1);
        if (spaceBoundary > 0) return spaceBoundary + 1;
    }

    return limit;
}

function splitMessage(content: string, limit: number, mode: SplitMode): string[] {
    if (limit < 2) return [];

    const chunks: string[] = [];
    let remaining = content;

    while (remaining.length > limit) {
        let splitIndex = findSplitIndex(remaining, limit, mode);
        if (!remaining.slice(0, splitIndex).trim()) splitIndex = limit;
        const last = remaining.charCodeAt(splitIndex - 1);
        const next = remaining.charCodeAt(splitIndex);
        if (last >= 0xd800 && last <= 0xdbff && next >= 0xdc00 && next <= 0xdfff) splitIndex--;
        const chunk = remaining.slice(0, splitIndex);
        if (chunk.trim()) chunks.push(chunk);
        remaining = remaining.slice(splitIndex);
    }

    if (remaining.trim()) chunks.push(remaining);
    return chunks;
}

definePlugin({
    name: "SplitLargeMessages",
    description: "Splits oversized messages into Discord-sized chunks before sending.",
    authors: [EquicordDevs.Reycko, EquicordDevs.justjxke],
    tags: ["Chat", "Utility"],
    settings,

    start() {
        running = true;
    },

    stop() {
        running = false;
        for (const id of activeTimers) clearTimeout(id);
        activeTimers.clear();
    },

    onBeforeMessageSend(channelId, message) {
        const limit = UserStore.getCurrentUser()?.premium_type === 2 ? NITRO_MESSAGE_LIMIT : MESSAGE_LIMIT;
        if (!message.content || message.content.length <= limit) return;

        const channel = ChannelStore.getChannel(channelId);
        const slowmode = channel?.rate_limit_per_user ?? 0;
        const bypass = PermissionStore.can(PermissionsBits.MANAGE_MESSAGES, channel) || PermissionStore.can(PermissionsBits.MANAGE_CHANNELS, channel);
        if (!channel || (slowmode > 0 && !bypass && (!settings.store.splitInSlowmode || slowmode > settings.store.slowmodeMax))) {
            showToast?.("Cannot split this message because of the channel's slowmode.", "critical");
            return { cancel: true };
        }

        const mode = settings.store.splitMode as SplitMode;
        const chunks = splitMessage(message.content, limit, VALID_MODES.has(mode) ? mode : "newlines");
        const configuredDelay = Math.max(0.5, Number(settings.store.sendDelay) || 1) * 1000;
        const delayMs = bypass ? configuredDelay : Math.max(configuredDelay, slowmode * 1000 + SLOWMODE_BUFFER_MS);

        async function sendNext(index: number) {
            if (!running || index >= chunks.length) return;
            try {
                await RestAPI.post({ url: `/channels/${channelId}/messages`, body: { content: chunks[index] } });
            } catch {
                const unsent = chunks.slice(index).join("");
                let restored = false;
                if (SelectedChannelStore.getChannelId() === channelId && "insertText" in equicord.native) {
                    try {
                        insertTextIntoChatInputBox(unsent);
                        restored = true;
                    } catch {}
                }
                if (!restored) {
                    copyToClipboard?.(unsent);
                    showToast?.("Unsent message parts copied to clipboard.", "warning");
                }
                showToast?.(`Only ${index}/${chunks.length} message parts were sent.`, "critical");
                return;
            }
            if (!running || index + 1 === chunks.length) return;
            const timer = setTimeout(() => {
                activeTimers.delete(timer);
                void sendNext(index + 1);
            }, delayMs);
            activeTimers.add(timer);
        }

        void sendNext(0);
        return { cancel: true };
    },
});

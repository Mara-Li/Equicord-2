import { addChatPanel, updateChatPanel } from "@api/ChatButtons";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, MessageStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { openChannel, showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    includePings: {
        type: OptionType.BOOLEAN,
        description: "Will also search for messages that @ the author directly",
        default: false,
        restartNeeded: false,
    },
    includeAuthor: {
        type: OptionType.BOOLEAN,
        description: "Will also search for messages that reply to the author in general, not just that exact message",
        default: false,
        restartNeeded: false,
    },
    hideButtonIfNoReply: {
        type: OptionType.BOOLEAN,
        description: "Hides the button if there are no replies to the message",
        default: true,
        restartNeeded: true,
    },
});

let panel: { channelId: string; remove(): void; } | null = null;

function clearNavigator(): void {
    panel?.remove();
    panel = null;
}

function mountNavigator(channelId: string, guildId: string | null, replies: Record<string, any>[]): void {
    let page = 1;
    function render(): Equicord.UiNode {
        const first = Math.max(1, Math.min(page - 2, replies.length - 4));
        return {
            type: "row", gap: 4, align: "center",
            children: [
                { type: "button", id: "prev", label: "‹", tooltip: "Previous reply", action: String(page - 1), disabled: page === 1 },
                ...Array.from({ length: Math.min(5, replies.length) }, (_, i) => {
                    const label = String(first + i);
                    const active = first + i === page;
                    return { type: "button" as const, id: label, label, action: label, active, variant: active ? "primary" as const : "secondary" as const };
                }),
                { type: "button", id: "next", label: "›", tooltip: "Next reply", action: String(page + 1), disabled: page === replies.length },
                { type: "button", id: "close", label: "", icon: "icons/XSmall.svg", tooltip: "Close reply navigator", action: "dismiss" },
            ],
        };
    }

    const remove = addChatPanel("replies", {
        channelId, node: render(),
        onAction({ action }) {
            if (action === "dismiss") return clearNavigator();
            const next = Number(action);
            const reply = replies[next - 1];
            if (!reply) return;
            page = next;
            updateChatPanel("replies", { node: render() });
            openChannel?.(reply.channel_id || channelId, guildId, reply.id);
        },
    });
    panel = { channelId, remove };
}

function compareSnowflakes(a: string, b: string): number {
    if (a.length !== b.length) return a.length - b.length;
    return a < b ? -1 : a > b ? 1 : 0;
}

function findReplies(channelId: string, targetId: string, target: Record<string, any>) {
    const messages = MessageStore.getMessages(channelId, 256)
        .filter(m => m && !m.deleted && typeof m.id === "string");
    const byId = new Map(messages.map(m => [m.id, m]));
    const author = target.author?.id ?? byId.get(targetId)?.author?.id;
    const timestamp = target.timestamp ?? byId.get(targetId)?.timestamp;
    return messages.filter(other => {
        if (other.id === targetId) return false;
        if (timestamp && other.timestamp) {
            if (String(other.timestamp).localeCompare(String(timestamp)) <= 0) return false;
        } else if (compareSnowflakes(other.id, targetId) <= 0) return false;
        const replyTo = other.message_reference?.message_id ?? other.messageReference?.message_id;
        if (replyTo === targetId) return true;
        if (!author) return false;
        if (settings.store.includePings && other.content?.includes(`<@${author}>`)) return true;
        return settings.store.includeAuthor && byId.get(replyTo)?.author?.id === author;
    }).sort((a, b) => a.timestamp && b.timestamp
        ? String(a.timestamp).localeCompare(String(b.timestamp))
        : compareSnowflakes(a.id, b.id));
}

definePlugin({
    name: "FindReply",
    description: "Jumps to the earliest reply to a message in a channel (lets you follow past conversations more easily).",
    tags: ["Chat", "Shortcuts"],
    authors: [Devs.newwares],
    settings,

    stop() {
        clearNavigator();
    },

    gateway: {
        "equicord:channel-select"(data: { channelId?: string; }) {
            if (data?.channelId && data.channelId !== panel?.channelId) {
                clearNavigator();
            }
        },
    },

    messagePopoverButton: {
        icon: "icons/ChatArrowRight.svg",
        render(message) {
            if (!message.id) return null;
            const replies = findReplies(message.channel_id, message.id, message);
            if (settings.store.hideButtonIfNoReply && !replies.length) return null;
            return {
                label: "Jump to Reply",
                icon: "icons/ChatArrowRight.svg",
                onClick(event) {
                    if (!event.channelId || !event.messageId) return;
                    clearNavigator();
                    if (!replies.length) {
                        showToast?.("Couldn't find a reply.", "critical");
                        return;
                    }
                    const rawGuild = event.guildId || ChannelStore.getChannel(event.channelId)?.guild_id || null;
                    const guildId = rawGuild === "@me" ? null : rawGuild;
                    if (replies.length > 1) {
                        mountNavigator(event.channelId, guildId, replies);
                        showToast?.("Use the bottom panel to navigate between replies.");
                    }
                    openChannel?.(replies[0].channel_id || event.channelId, guildId, replies[0].id);
                },
            };
        },
    },
});

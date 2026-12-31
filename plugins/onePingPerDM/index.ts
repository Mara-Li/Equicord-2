import { definePluginSettings } from "@api/Settings";
import { ChannelStore, UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import definePlugin, { OptionType } from "@utils/types";

const SILENT_FLAG = 1 << 12;

const settings = definePluginSettings({
    channelToAffect: {
        type: OptionType.SELECT,
        description: "Select the type of DM for the plugin to affect",
        options: [
            { label: "Both", value: "both_dms", default: true },
            { label: "User DMs", value: "user_dm" },
            { label: "Group DMs", value: "group_dm" },
        ],
    },
    allowMentions: {
        type: OptionType.BOOLEAN,
        description: "Receive audio pings for @mentions",
        default: false,
    },
    allowEveryone: {
        type: OptionType.BOOLEAN,
        description: "Receive audio pings for @everyone and @here in group DMs",
        default: false,
    },
    ignoreUsers: {
        type: OptionType.STRING,
        description: "User IDs (comma + space) whose pings should NEVER be throttled",
        restartNeeded: true,
        default: "",
    },
    alwaysPlaySound: {
        type: OptionType.BOOLEAN,
        description: "Play the message notification sound even when its disabled",
        restartNeeded: true,
        default: false,
    },
});

let selfId: string | null = null;
const dmTypes = new Map<string, number>(); // 1 = DM, 3 = Group DM
const unreadDms = new Map<string, string>();
const pendingSounds = new Map<string, boolean>();

function trackUnread(channel: string, message: string) {
    const latest = unreadDms.get(channel);
    if (!latest || message.length > latest.length || (message.length === latest.length && message > latest))
        unreadDms.set(channel, message);
}

function readThrough(channel: string, message?: string) {
    const latest = unreadDms.get(channel);
    if (!latest || !message || message.length > latest.length || (message.length === latest.length && message >= latest))
        unreadDms.delete(channel);
}

function recordDms(channels: { id?: string; type?: number }[]): void {
    for (const ch of channels) {
        if (typeof ch?.id === "string" && (ch.type === 1 || ch.type === 3)) {
            dmTypes.set(ch.id, ch.type);
        }
    }
    for (const { channel_id, message_id } of equicord.stores.unreadChannels()) {
        if (dmTypes.has(channel_id)) trackUnread(channel_id, message_id);
    }
}

definePlugin({
    name: "OnePingPerDM",
    description: "If unread messages are sent by a user in DMs multiple times, you'll only receive one audio ping. Read the messages to reset the limit",
    authors: [Devs.ProffDea],
    isVencord: true,
    isModified: true,
    tags: ["Notifications", "Customisation"],
    settings,

    start() {
        selfId = UserStore.getCurrentUser()?.id ?? null;
        recordDms(ChannelStore.getChannels());
    },

    stop() {
        selfId = null;
        dmTypes.clear();
        unreadDms.clear();
        pendingSounds.clear();
    },

    gateway: {
        READY(data: { user?: { id?: string }; private_channels?: { id?: string; type?: number }[] }) {
            selfId = data?.user?.id ?? null;
            dmTypes.clear();
            unreadDms.clear();
            pendingSounds.clear();
            if (Array.isArray(data?.private_channels)) recordDms(data.private_channels);
        },
        READY_SUPPLEMENTAL(data: { lazy_private_channels?: { id?: string; type?: number }[] }) {
            if (Array.isArray(data?.lazy_private_channels)) recordDms(data.lazy_private_channels);
        },
        CHANNEL_CREATE(ch: { id?: string; type?: number }) {
            if (typeof ch?.id === "string" && (ch.type === 1 || ch.type === 3)) {
                dmTypes.set(ch.id, ch.type);
            }
        },
        CHANNEL_UPDATE(ch: { id?: string; type?: number }) {
            if (typeof ch?.id === "string" && (ch.type === 1 || ch.type === 3)) {
                dmTypes.set(ch.id, ch.type);
            }
        },
        CHANNEL_DELETE(ch: { id?: string }) {
            if (typeof ch?.id === "string") {
                dmTypes.delete(ch.id);
                unreadDms.delete(ch.id);
            }
        },
        MESSAGE_ACK(data: { channel_id: string; message_id?: string; ack_type?: number; read_state_type?: number }) {
            if (!(data.ack_type ?? data.read_state_type)) readThrough(data.channel_id, data.message_id);
        },
    },

    gatewayBefore: {
        MESSAGE_CREATE(msg: Record<string, any>) {
            if (!msg?.channel_id || !msg.id || !msg.author?.id) return;
            const currentUserId = selfId ?? UserStore.getCurrentUser()?.id;
            if (msg.author.id === currentUserId) {
                readThrough(msg.channel_id, msg.id);
                return;
            }

            const type = dmTypes.get(msg.channel_id) ?? ChannelStore.getChannel(msg.channel_id)?.type;
            const { channelToAffect, allowMentions, allowEveryone, ignoreUsers, alwaysPlaySound } = settings.store;
            const repeat = unreadDms.has(msg.channel_id);
            if (type === 1 || type === 3) trackUnread(msg.channel_id, msg.id);
            if (msg.flags & SILENT_FLAG) return;

            const affected = (type === 1 && channelToAffect !== "group_dm")
                || (type === 3 && channelToAffect !== "user_dm");
            const suppress = affected && repeat
                && !ignoreUsers.split(", ").includes(msg.author.id)
                && !(allowMentions && msg.mentions?.some((user: any) => user.id === currentUserId))
                && !(allowEveryone && msg.mention_everyone);
            if (!suppress && !alwaysPlaySound) return;

            pendingSounds.set(`${msg.channel_id}:${msg.id}`, !suppress);
            if (pendingSounds.size > 1024) pendingSounds.delete(pendingSounds.keys().next().value!);
        },
        "equicord:notification-sound"({ channelId, messageId }: { channelId: string; messageId: string }) {
            const key = `${channelId}:${messageId}`;
            const play = pendingSounds.get(key);
            if (play === undefined) return;
            pendingSounds.delete(key);
            return { play };
        },
    },

    onBeforeRestRequest(req) {
        if (req.method !== "POST") return;
        const ack = req.url.match(/\/channels\/([^/?#]+)\/messages\/([^/?#]+)\/ack(?:\?|$)/);
        if (ack) readThrough(ack[1], ack[2]);
        else if (/\/read-states\/ack-bulk(?:\?|$)/.test(req.url) && Array.isArray(req.body?.read_states)) {
            for (const entry of req.body.read_states) {
                if (entry?.message_id && !entry.read_state_type) readThrough(entry.channel_id, entry.message_id);
            }
        }
    },
});

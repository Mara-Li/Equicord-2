import { mutedUntil } from "@api/Notifications";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { setChannelUnread } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    showOnMutedChannels: {
        onChange: refresh,
        description: "Show unread count on muted channels",
        type: OptionType.BOOLEAN,
        default: false,
    },
    notificationCountLimit: {
        onChange: refresh,
        description: "Show +99 instead of true amount",
        type: OptionType.BOOLEAN,
        default: false,
    },
});

const unread = new Map<string, Set<string>>();
const acknowledgments = new Map<string, string>();
const muted = new Map<string, number>();
let counts: Record<string, number> = {};
let expiry: ReturnType<typeof setTimeout> | undefined;
let next = Infinity;

function refresh() {
    clearTimeout(expiry);
    if (!setChannelUnread) return;
    next = Infinity;
    muted.clear();
    counts = {};
    if (!settings.store.showOnMutedChannels) {
        for (const { channel_overrides } of GuildStore.getGuildSettings()) {
            for (const [id, entry] of Object.entries<Record<string, any>>(channel_overrides ?? {})) {
                if (entry) muted.set(entry.channel_id ?? id, mutedUntil(entry));
            }
        }
    }
    publish();
}

function publish(channelId?: string) {
    if (!setChannelUnread) return;
    const { showOnMutedChannels, notificationCountLimit } = settings.store;
    const now = Date.now();
    for (const id of channelId ? [channelId] : unread.keys()) {
        delete counts[id];
        const messages = unread.get(id);
        if (!messages?.size) continue;
        const channel = ChannelStore.getChannel(id);
        if (!channel?.guild_id || channel.thread_metadata?.archived) continue;
        if (!showOnMutedChannels) {
            const until = Math.max(muted.get(id) ?? 0, channel.member ? mutedUntil(channel.member) : 0);
            if (until > now) {
                if (until < next) {
                    clearTimeout(expiry);
                    next = until;
                    expiry = setTimeout(refresh, Math.min(2147483647, until - now));
                }
                continue;
            }
        }
        counts[id] = messages.size;
    }
    setChannelUnread(counts, notificationCountLimit);
}

function hydrate() {
    unread.clear();
    acknowledgments.clear();
    if (!setChannelUnread) return;
    for (const [channel, ids] of Object.entries(equicord.stores.cachedUnreadMessages())) {
        if (ids.length) unread.set(channel, new Set(ids));
    }
    refresh();
}

function discard({ id }: { id: string; }) {
    acknowledgments.delete(id);
    if (unread.delete(id)) publish(id);
}

function readThrough(channel: string, message: string, manual = false) {
    if (!setChannelUnread || !channel || !/^\d+$/.test(message)) return;
    const previous = acknowledgments.get(channel);
    if (!manual && previous && BigInt(message) <= BigInt(previous)) return;
    acknowledgments.set(channel, message);
    if (manual) {
        const recovered = equicord.stores.cachedUnreadMessages()[channel];
        if (recovered?.length) unread.set(channel, new Set([...(unread.get(channel) ?? []), ...recovered]));
    }
    const ids = unread.get(channel);
    if (!ids) return;
    const through = BigInt(message);
    for (const id of ids) {
        if (BigInt(id) <= through) ids.delete(id);
    }
    if (!ids.size) unread.delete(channel);
    publish(channel);
}

function deleted({ channel_id, id, ids }: Record<string, any>) {
    const entry = unread.get(channel_id);
    if (!entry) return;
    for (const messageId of ids ?? [id]) entry.delete(messageId);
    if (!entry.size) unread.delete(channel_id);
    publish(channel_id);
}

definePlugin({
    name: "UnreadCountBadge",
    description: "Shows unread message count badges on channels in the channel list",
    tags: ["Appearance", "Customisation", "Servers"],
    authors: [Devs.Joona],
    settings,
    start: hydrate,
    stop() {
        clearTimeout(expiry);
        unread.clear();
        acknowledgments.clear();
        muted.clear();
        counts = {};
        setChannelUnread?.(null);
    },
    gateway: {
        READY: hydrate,
        MESSAGE_CREATE({ id, channel_id, guild_id, author }: Record<string, any>) {
            if (!setChannelUnread || !guild_id || !channel_id || !author?.id || typeof id !== "string" || !/^\d+$/.test(id)) return;
            if (author.id === UserStore.getCurrentUser()?.id) return readThrough(channel_id, id);
            const ack = acknowledgments.get(channel_id);
            if (ack && BigInt(id) <= BigInt(ack)) return;
            const ids = unread.get(channel_id) ?? new Set<string>();
            if (ids.has(id)) return;
            ids.add(id);
            unread.set(channel_id, ids);
            publish(channel_id);
        },
        MESSAGE_ACK({ channel_id, message_id, ack_type, read_state_type, manual }: Record<string, any>) {
            if (!(ack_type ?? read_state_type)) readThrough(channel_id, message_id, manual);
        },
        MESSAGE_DELETE: deleted,
        MESSAGE_DELETE_BULK: deleted,
        CHANNEL_DELETE: discard,
        THREAD_DELETE: discard,
        USER_GUILD_SETTINGS_UPDATE: refresh,
        THREAD_UPDATE: refresh,
        THREAD_MEMBER_UPDATE: refresh,
        THREAD_MEMBERS_UPDATE({ id }) {
            if (unread.has(id)) publish(id);
        },
        THREAD_LIST_SYNC: refresh,
        GUILD_CREATE: refresh,
    },
});

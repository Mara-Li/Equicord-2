import * as DataStore from "@api/DataStore";
import { refreshMemberListDecorators } from "@api/MemberListDecorators";
import { isPluginEnabled } from "@api/PluginManager";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings, Settings, SettingsStore } from "@api/Settings";
import { ChannelStore, GuildStore, MessageStore, PermissionStore, PresenceStore, RelationshipStore, UserStore, VoiceStateStore } from "@api/Stores";
import { Devs, EquicordDevs, PermissionsBits } from "@utils/constants";
import { inlineReply } from "@utils/inlineMarkdown";
import { CUSTOM_NICKNAMES_KEY, resolveAuthorNameParts } from "@utils/nameFormat";
import definePlugin, { OptionType } from "@utils/types";
import { timestampFromSnowflake } from "../shared/snowflake";

const settings = definePluginSettings({
    hideMuted: {
        type: OptionType.BOOLEAN,
        description: "Hide message previews and timestamps for muted DMs and group chats.",
        default: false,
        onChange: () => refreshMemberListDecorators(),
    },
});

const mutedChannels = new Map<string, number>();
const previews = new Map<string, Record<string, any>>();
let timer: number | undefined;
let batchTimer: number | undefined;
let session = 0;
const nameSettings = ["plugins.ShowMeYourName.enabled", "plugins.ShowMeYourName.triggerNameRerender"];
let customNicknames: Record<string, string> = {};

async function refreshNicknames() {
    const names = isPluginEnabled("ShowMeYourName") ? await DataStore.get<Record<string, string>>(CUSTOM_NICKNAMES_KEY) : undefined;
    if (timer === undefined) return;
    customNicknames = names ?? {};
    refreshMemberListDecorators();
}

function loadPreviews() {
    const started = ++session;
    clearTimeout(batchTimer);
    previews.clear();
    const channels = ChannelStore.getChannels()
        .filter(c => (c.type === 1 || c.type === 3) && /^\d+$/.test(c.last_message_id))
        .sort((a, b) => Number(BigInt(b.last_message_id) - BigInt(a.last_message_id)))
        .slice(0, 25)
        .filter(c => !MessageStore.getMessages(c.id, 1).length);

    async function nextBatch() {
        if (started !== session) return;
        await Promise.allSettled(channels.splice(0, 5).map(async channel => {
            const { id, last_message_id: last } = channel;
            if (settings.store.hideMuted && (mutedChannels.get(id) ?? 0) > Date.now()) return;
            if (!ChannelStore.getChannel(id) || MessageStore.getMessages(id, 1).length) return;
            const pending = { id: last };
            previews.set(id, pending);
            const response = await RestAPI.get<any[]>({ url: `/channels/${id}/messages`, query: { limit: 1 } }).catch(() => null);
            if (previews.get(id) !== pending) return;
            const message = Array.isArray(response?.body) && response.body[0];
            if (message?.channel_id === id && message.id === last) previews.set(id, { ...message, ...pending });
            else previews.delete(id);
        }));
        if (started !== session) return;
        refreshMemberListDecorators();
        if (channels.length) batchTimer = setTimeout(nextBatch, 3000);
    }
    if (channels.length) void nextBatch();
}

function ingestGuildSettings(entry: Record<string, any>): void {
    if (entry?.guild_id || !Array.isArray(entry?.channel_overrides)) return;
    for (const override of entry.channel_overrides) {
        if (!override?.channel_id) continue;
        const endTime = Date.parse(override.mute_config?.end_time ?? "");
        if (override.muted && !(endTime <= Date.now())) mutedChannels.set(String(override.channel_id), endTime || Infinity);
        else mutedChannels.delete(String(override.channel_id));
    }
}

function truncate(text: string) {
    const chars = Array.from(text);
    return chars.length > 32 ? chars.slice(0, 31).join("") + "…" : text;
}

function formatRelativeTime(timestamp: number): string {
    const diff = Date.now() - timestamp;
    const minutes = Math.floor(diff / 60000);
    const hours = Math.floor(diff / 3600000);
    const days = Math.floor(diff / 86400000);

    if (days >= 365) return `${Math.floor(days / 365)}y`;
    if (days >= 30) return `${Math.floor(days / 30)}mo`;
    if (days > 0) return `${days}d`;
    if (hours > 0) return `${hours}h`;
    return `${Math.max(1, minutes)}m`;
}

definePlugin({
    name: "MessagePeek",
    description: "Shows the last message preview and timestamp in the Direct Messages list.",
    tags: ["Appearance", "Chat"],
    authors: [Devs.prism, EquicordDevs.justjxke],
    settings,

    start() {
        GuildStore.getGuildSettings().forEach(ingestGuildSettings);
        loadPreviews();
        timer = setInterval(() => refreshMemberListDecorators(), 60000);
        for (const key of nameSettings) SettingsStore.addChangeListener(key, refreshNicknames);
        void refreshNicknames();
    },

    renderMemberListDecorator({ channel, type, user }) {
        if (type !== "dm" || !channel?.id) return null;
        const channelId = String(channel.id);
        const muted = settings.store.hideMuted && (mutedChannels.get(channelId) ?? 0) > Date.now();
        const recent = muted ? undefined : MessageStore.getMessages(channelId, 1)[0];
        const last = muted ? undefined : channel.last_message_id;
        const id = last && (!recent || BigInt(last) > BigInt(recent.id)) ? last : recent?.id;
        const timestamp = id ? timestampFromSnowflake(id) : 0;
        const items: Equicord.MemberListDecoration[] = [];
        if (timestamp) items.push({ text: formatRelativeTime(timestamp) });
        if (user?.id && Date.now() - timestamp > 3600000) {
            const presence = PresenceStore.getPresence(user.id);
            if (presence && presence.status !== "offline" && presence.status !== "invisible") {
                const voice = VoiceStateStore.getVoiceStateForUser(user.id);
                const target = voice?.channel_id && ChannelStore.getChannel(voice.channel_id);
                const activity = presence.activities?.find((a: any) => a.type === 4 ? a.state || a.emoji?.name : a.name);
                let text: string | undefined;
                let icon: string | undefined;
                if (target && (target.id === channelId || (target.guild_id && PermissionStore.can(PermissionsBits.VIEW_CHANNEL, target)))) {
                    const name = target.guild_id && target.name;
                    text = voice?.self_stream ? (name ? `Streaming in ${name}` : "Streaming") : (name ? `In ${name}` : "In voice");
                    icon = voice?.self_stream ? "icons/ScreenStream.svg" : "icons/VoiceNormal.svg";
                } else if (activity?.type === 4) {
                    text = [activity.emoji?.name, activity.state].filter(Boolean).join(" ");
                } else if (activity) {
                    const verb = ["Playing", "Streaming", "Listening to", "Watching", "", "Competing in"][activity.type];
                    text = verb ? `${verb} ${activity.name}` : activity.name;
                }
                if (text) {
                    items.push({ belowName: true, icon, size: 12, tooltip: text, text: truncate(text) });
                    return items;
                }
            }
        }
        if (muted) return null;
        const fetched = previews.get(channelId);
        const message = id && id !== recent?.id
            ? MessageStore.getMessage(channelId, id) ?? (fetched?.id === id && fetched?.author ? fetched : undefined)
            : recent;
        if (channel.type === 1 && (user?.system || message?.author?.system)) {
            items.push({ belowName: true, text: "Official Discord Message" });
            return items;
        }
        if (!message || message.deleted) {
            const recipients = channel.recipient_ids ?? channel.recipients;
            if (channel.type === 3 && recipients?.length) items.push({ belowName: true, text: (recipients.length + 1) + " Members" });
            return items;
        }

        const author = message.author;
        const own = author?.id && author.id === UserStore.getCurrentUser()?.id;
        const names = Settings.plugins.ShowMeYourName;
        const preferred = !own && author?.id && names?.enabled && names.memberList !== false && names.styleDirectMessagesList !== false
            ? resolveAuthorNameParts(names, customNicknames, user?.username ? user : author, null, false)?.[0].name
            : undefined;
        const name = own ? "You" : preferred || (author?.id && RelationshipStore.getRelationship(author.id)?.nickname) || author?.global_name || author?.username;
        const parts: Equicord.MemberListDecoration["inline"] = [];
        let text = inlineReply(message, parts).replace(/\s+/g, " ");
        let icon: string | undefined;
        if (/https?:\/\/(?:\S+\.gif|(?:www\.)?(?:tenor|giphy|klipy)\.com\/)/i.test(text)) {
            text = "sent a GIF";
            icon = "icons/Image.svg";
        } else if (!text && message.flags & 8192) {
            text = "voice message";
            icon = "icons/Microphone.svg";
        } else if (!text && message.attachments?.length) {
            const types = new Set<string>(message.attachments.map((a: any) => {
                const type = a.content_type ?? "";
                if (type === "image/gif") return "GIF";
                if (type.startsWith("image/")) return "image";
                return type.startsWith("video/") ? "video" : "file";
            }));
            const kind = types.size === 1 ? [...types][0] : "file";
            const count = message.attachments.length;
            text = count + " " + kind + (count === 1 ? "" : "s");
            icon = kind === "file" ? "icons/Link.svg" : "icons/Image.svg";
        } else if (!text && message.sticker_items?.length) {
            text = message.sticker_items[0].name;
            icon = "icons/Sticker.svg";
        }
        if (!text) return items;
        const preview = name ? name + ": " + text : text;
        const inline = !icon && parts.some(part => part.emoji || part.bold) ? parts : undefined;
        if (inline) {
            if (name) inline.unshift({ text: name + ": " });
            let left = 32;
            for (const [index, part] of inline.entries()) {
                const chars = Array.from(part.text.replace(/\s+/g, " "));
                const length = part.emoji ? 1 : chars.length;
                if (length >= left && (length > left || index < inline.length - 1)) {
                    inline.splice(index, inline.length, { text: chars.slice(0, left - 1).join("") + "…" });
                    break;
                }
                part.text = chars.join("");
                left -= length;
            }
        }
        items.push({
            belowName: true, inline, icon, size: 12,
            showActivityIcons: !!user?.id && isPluginEnabled("BetterActivities"),
            text: truncate(preview),
        });
        return items;
    },

    stop() {
        session++;
        clearTimeout(batchTimer);
        previews.clear();
        if (timer !== undefined) clearInterval(timer);
        timer = undefined;
        for (const key of nameSettings) SettingsStore.removeChangeListener(key, refreshNicknames);
        customNicknames = {};
        mutedChannels.clear();
    },

    gateway: {
        READY(data: { user_guild_settings?: { entries?: Record<string, any>[]; } | Record<string, any>[]; }) {
            mutedChannels.clear();
            const entries = Array.isArray(data?.user_guild_settings) ? data.user_guild_settings : data?.user_guild_settings?.entries ?? [];
            for (const entry of entries) ingestGuildSettings(entry);
            loadPreviews();
            refreshMemberListDecorators();
        },
        USER_GUILD_SETTINGS_UPDATE(entry: Record<string, any>) {
            ingestGuildSettings(entry);
            if (!entry.guild_id) refreshMemberListDecorators();
        },
        MESSAGE_CREATE: refreshDm,
        MESSAGE_UPDATE(data) {
            const preview = previews.get(data.channel_id);
            if (preview && preview.id === data.id) Object.assign(preview, data);
            if (!data.guild_id && data.channel_id) refreshMemberListDecorators();
        },
        CHANNEL_DELETE({ id }) {
            previews.delete(id);
        },
        MESSAGE_DELETE: refreshDm,
        MESSAGE_DELETE_BULK: refreshDm,
        "equicord:messages-loaded"({ channelId }: { channelId: string; }) {
            const channel = ChannelStore.getChannel(channelId);
            if (channel?.type === 1 || channel?.type === 3) refreshMemberListDecorators();
        },
    },
});

function refreshDm(message: Record<string, any>) {
    if (message?.guild_id || !message?.channel_id) return;
    const preview = previews.get(message.channel_id);
    if (preview && (message.author || message.id === preview.id || message.ids?.includes(preview.id))) {
        previews.delete(message.channel_id);
    }
    refreshMemberListDecorators();
}

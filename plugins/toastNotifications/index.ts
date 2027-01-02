import { channelOverrides, mutedUntil, notificationAvatar, showNotification } from "@api/Notifications";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, PresenceStore, RelationshipStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { getLegacyUserSetting } from "@api/UserSettings";
import { Devs, EquicordDevs } from "@utils/constants";
import { messagePreview } from "@utils/inlineMarkdown";
import { openChannel, showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const ID_REGEX = /^\d{17,20}$/;

function parseIdList(str: string): string[] {
    if (!str) return [];
    return str.replace(/\s/g, "").split(",").filter(id => ID_REGEX.test(id));
}

let ignoredUsers: string[] = [];
let notifyFor: string[] = [];

function toastOptions() {
    if (settings.store.useDesktopSettings) return undefined;
    return {
        position: settings.store.position ?? "bottom-left",
        opacity: settings.store.opacity / 100,
        timeout: Math.max(1, settings.store.timeout || 5) * 1000,
        limit: Math.max(1, settings.store.maxNotifications || 3),
    };
}

const settings = definePluginSettings({
    useDesktopSettings: {
        type: OptionType.BOOLEAN,
        description: "Follow Equicord's desktop notification settings instead of always showing a toast.",
        default: false,
    },
    position: {
        type: OptionType.SELECT,
        description: "The position of the toast notification.",
        options: [
            { label: "Bottom Left", value: "bottom-left", default: true },
            { label: "Top Left", value: "top-left" },
            { label: "Top Right", value: "top-right" },
            { label: "Bottom Right", value: "bottom-right" },
        ],
    },
    timeout: {
        type: OptionType.SLIDER,
        description: "Time in seconds notifications will be shown for.",
        default: 5,
        markers: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    },
    opacity: {
        type: OptionType.SLIDER,
        description: "The visible opacity of the notification.",
        default: 100,
        markers: [10, 20, 30, 40, 50, 60, 70, 80, 90, 100],
    },
    maxNotifications: {
        type: OptionType.SLIDER,
        description: "Maximum number of notifications displayed at once.",
        default: 3,
        markers: [1, 2, 3, 4, 5],
    },
    disableInStreamerMode: {
        type: OptionType.BOOLEAN,
        description: "Do not show notifications when streamer mode is enabled.",
        default: true,
    },
    respectDoNotDisturb: {
        type: OptionType.BOOLEAN,
        description: "Do not show notifications when your status is Do Not Disturb.",
        default: false,
    },
    directMessages: {
        type: OptionType.BOOLEAN,
        description: "Show notifications for direct messages.",
        default: true,
    },
    groupMessages: {
        type: OptionType.BOOLEAN,
        description: "Show notifications for group messages.",
        default: true,
    },
    friendServerNotifications: {
        type: OptionType.BOOLEAN,
        description: "Show notifications when friends send messages in servers they share with you.",
        default: true,
    },
    ignoreUsers: {
        type: OptionType.STRING,
        description: "A list of user IDs (separate by commas) to ignore displaying notifications for.",
        default: "",
        onChange: () => {
            ignoredUsers = parseIdList(settings.store.ignoreUsers);
        },
        placeholder: "000000000000000000,111111111111111111,222222222222222222",
    },
    notifyFor: {
        type: OptionType.STRING,
        description: "A list of channel IDs (separate by commas) to always receive notifications from.",
        default: "",
        onChange: () => {
            notifyFor = parseIdList(settings.store.notifyFor);
        },
        placeholder: "000000000000000000,111111111111111111,222222222222222222",
    },
    exampleButton: {
        type: OptionType.COMPONENT,
        description: "Show an example toast notification.",
        render: () => ({
            type: "row",
            gap: 8,
            children: [
                {
                    type: "button",
                    id: "toast-example",
                    label: "Show Example Notification",
                    variant: "primary",
                    size: "small",
                    action: "example",
                },
            ],
        }),
        onAction: (action) => {
            const me = UserStore.getCurrentUser();
            if (action === "example") {
                showNotification({
                    title: "Example Notification",
                    body: "This is an example toast notification!",
                    icon: typeof me?.id === "string" ? notificationAvatar(me) : undefined,
                    permanent: false,
                    noPersist: true,
                    toast: toastOptions(),
                });
            }
        },
    },
});

type ChannelInfo = NonNullable<ReturnType<typeof ChannelStore.getChannel>>;

interface GuildNotifSettings {
    mutedUntil: number;
    messageNotifications: number;
    channelOverrides: Map<string, { mutedUntil: number; messageNotifications?: number }>;
}

let selfId: string | null = null;
let streamerModeEnabled = false;
const guildSettings = new Map<string, GuildNotifSettings>();

function recordGuildSettings(entry: Record<string, any>): void {
    if (!entry) return;
    const id = entry.guild_id ?? "@me";
    const guild: GuildNotifSettings = guildSettings.get(id) ?? { mutedUntil: 0, messageNotifications: 2, channelOverrides: new Map() };
    guild.mutedUntil = mutedUntil(entry, guild.mutedUntil);
    if (typeof entry.message_notifications === "number") guild.messageNotifications = entry.message_notifications;
    const overrides = entry.channel_overrides;
    if (overrides && typeof overrides === "object") {
        guild.channelOverrides.clear();
        for (const [channelId, ov] of channelOverrides(overrides)) {
            guild.channelOverrides.set(channelId, {
                mutedUntil: mutedUntil(ov),
                messageNotifications: typeof ov.message_notifications === "number" ? ov.message_notifications : undefined,
            });
        }
    }
    guildSettings.set(id, guild);
}

function shouldNotifyForGuildMessage(msg: Record<string, any>, ch: ChannelInfo, currentSelfId: string): boolean {
    if (notifyFor.includes(ch.id)) return true;
    if (settings.store.friendServerNotifications && RelationshipStore.getRelationship(msg.author.id)?.type === 1) return true;

    const gs = guildSettings.get(ch.guild_id);
    if (!gs) return false;
    const now = Date.now();
    const override = gs.channelOverrides.get(ch.id);
    if (gs.mutedUntil > now || (override?.mutedUntil ?? 0) > now) return false;
    if (ch.parent_id && (gs.channelOverrides.get(ch.parent_id)?.mutedUntil ?? 0) > now) return false;

    const level = override?.messageNotifications ?? gs.messageNotifications;
    if (level === 2) return false;
    if (level === 0) return true;
    return typeof msg.content === "string" && msg.content.includes(`<@${currentSelfId}>`);
}

definePlugin({
    name: "ToastNotifications",
    description: "Show a pop-up toast notification, configurable for DMs, group, friends, or guild channels.",
    authors: [EquicordDevs.Skully, Devs.Ethan, EquicordDevs.Buzzy],
    tags: ["Appearance", "Customisation", "Notifications"],
    settings,

    start() {
        ignoredUsers = parseIdList(settings.store.ignoreUsers);
        notifyFor = parseIdList(settings.store.notifyFor);
        streamerModeEnabled = Boolean(getLegacyUserSetting("streamer_mode", false));
        const me = UserStore.getCurrentUser();
        if (typeof me?.id === "string") selfId = me.id;
        GuildStore.getGuildSettings().forEach(recordGuildSettings);
    },

    stop() {
        ignoredUsers = [];
        notifyFor = [];
        selfId = null;
        streamerModeEnabled = false;
        guildSettings.clear();
    },

    gateway: {
        READY(data: Record<string, any>) {
            if (typeof data?.user?.id === "string") selfId = data.user.id;
            guildSettings.clear();
            const guilds = data?.user_guild_settings;
            const ugs = Array.isArray(guilds) ? guilds : guilds?.entries;
            if (Array.isArray(ugs)) {
                for (const entry of ugs) recordGuildSettings(entry);
            }
        },
        GUILD_DELETE(g: { id?: string; unavailable?: boolean }) {
            if (g?.id && !g.unavailable) guildSettings.delete(g.id);
        },
        STREAMER_MODE_UPDATE(data: { value?: boolean; enabled?: boolean }) {
            if (typeof data?.value === "boolean") streamerModeEnabled = data.value;
            else if (typeof data?.enabled === "boolean") streamerModeEnabled = data.enabled;
        },
        USER_GUILD_SETTINGS_UPDATE(entry: Record<string, any>) {
            recordGuildSettings(entry);
        },
        MESSAGE_CREATE(msg: Record<string, any>) {
            const currentSelfId = selfId ?? (typeof UserStore.getCurrentUser()?.id === "string" ? UserStore.getCurrentUser()!.id : null);
            if (!currentSelfId || !msg?.channel_id || !msg?.author?.id) return;
            if (msg.author.id === currentSelfId) return;
            if (msg.channel_id === SelectedChannelStore.getChannelId()) return;
            if (ignoredUsers.includes(msg.author.id)) return;
            if (settings.store.respectDoNotDisturb && PresenceStore.getStatus().status === "dnd") return;
            if (settings.store.disableInStreamerMode) {
                const streaming = equicord.native.streamerMode?.() ?? (streamerModeEnabled || getLegacyUserSetting("streamer_mode", false));
                if (streaming) return;
            }

            const ch = ChannelStore.getChannel(msg.channel_id);
            if (!ch) return;
            if (ch.guild_id) {
                if (!shouldNotifyForGuildMessage(msg, ch, currentSelfId)) return;
            } else {
                if (ch.type === 1 && !settings.store.directMessages) return;
                if (ch.type === 3 && !settings.store.groupMessages) return;
                if ((guildSettings.get("@me")?.channelOverrides.get(ch.id)?.mutedUntil ?? 0) > Date.now()) return;
            }

            const author = msg.member?.nick || msg.author.global_name || msg.author.username || "Unknown";
            let place = "";
            let icon: string | undefined;
            if (ch.guild_id) {
                const guild = GuildStore.getGuild(ch.guild_id);
                place = [guild?.name, ch.name && "#" + ch.name].filter(Boolean).join(" › ");
                if (guild?.icon) icon = `https://cdn.discordapp.com/icons/${ch.guild_id}/${guild.icon}.png?size=128`;
            } else if (ch.type === 3) {
                if (ch.icon) icon = `https://cdn.discordapp.com/channel-icons/${ch.id}/${ch.icon}.png?size=128`;
                const recipients = ch.recipients?.slice(0, 3) ?? ch.recipient_ids?.slice(0, 3).map((id: string) => UserStore.getUser(id));
                const rawGroup = ch.name?.trim() || (recipients?.map((user: any) => user?.username).filter(Boolean).join(", ") ?? "");
                place = rawGroup.length > 20 ? `${rawGroup.slice(0, 20)}...` : rawGroup;
            }
            const text = messagePreview(msg);
            const body = text.length > 500 ? `${text.slice(0, 500)}...` : text;
            showNotification({
                title: place || author,
                body: place ? `${author}: ${body}` : body,
                icon: icon ?? notificationAvatar(msg.author),
                noPersist: true,
                toast: toastOptions(),
                onClick() {
                    const current = ChannelStore.getChannel(ch.id);
                    if (!current || current.guild_id !== ch.guild_id || UserStore.getCurrentUser()?.id !== currentSelfId) return;
                    openChannel?.(current.id, current.guild_id);
                },
                onContextMenu() {
                    if (!msg.id || UserStore.getCurrentUser()?.id !== currentSelfId) return;
                    const target = { channel_id: ch.id, message_id: msg.id, guild_id: ch.guild_id ?? null };
                    if (!equicord.stores.unreadChannels([target]).length) return;
                    void RestAPI.post({
                        url: "/read-states/ack-bulk",
                        body: { read_states: [{ channel_id: ch.id, message_id: msg.id, read_state_type: 0 }] },
                    }).catch(() => showToast?.("Could not mark the message as read.", "danger"));
                },
            });
        },
    },
});

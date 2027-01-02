import { addChannelToolbarButton, updateHeaderBarButton } from "@api/HeaderBar";
import { mutedUntil } from "@api/Notifications";
import { isPluginEnabled } from "@api/PluginManager";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, RelationshipStore, UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { avatarUrlFor } from "@utils/mentionAccessory";
import { setChannelTyping } from "@utils/native";
import { trackTyping } from "@utils/typing";
import definePlugin, { OptionType } from "@utils/types";

const IndicatorMode = {
    Dots: 1,
    Avatars: 2,
} as const;

const settings = definePluginSettings({
    includeCurrentChannel: {
        onChange: refresh,
        type: OptionType.BOOLEAN,
        description: "Whether to show the typing indicator for the currently selected channel",
        default: true,
    },
    includeMutedChannels: {
        onChange: refresh,
        type: OptionType.BOOLEAN,
        description: "Whether to show the typing indicator for muted channels.",
        default: false,
    },
    includeIgnoredUsers: {
        onChange: refresh,
        type: OptionType.BOOLEAN,
        description: "Whether to show the typing indicator for ignored users.",
        default: false,
    },
    includeBlockedUsers: {
        onChange: refresh,
        type: OptionType.BOOLEAN,
        description: "Whether to show the typing indicator for blocked users.",
        default: false,
    },
    indicatorMode: {
        onChange: refresh,
        type: OptionType.SELECT,
        description: "How should the indicator be displayed?",
        options: [
            { label: "Avatars and animated dots", value: IndicatorMode.Dots | IndicatorMode.Avatars, default: true },
            { label: "Animated dots", value: IndicatorMode.Dots },
            { label: "Avatars", value: IndicatorMode.Avatars },
        ],
    },
});

const typing = trackTyping(refresh);
const messages = [
    "**{a}** is typing...",
    "**{a}** and **{b}** are typing...",
    "**{a}**, **{b}** and **{c}** are typing...",
    "**Several people** are typing...",
];
let labelLocale: string | undefined;
let labels: Record<string, string> = {};
let remove: (() => void) | undefined;

function refresh() {
    const current = typing.current;
    const guild = current && ChannelStore.getChannel(current)?.guild_id;
    const children: Equicord.UiNode[] = [];
    const rows: Record<string, Equicord.ChannelTypingIndicator> = {};
    if ((setChannelTyping || guild) && typing.channels.size) {
        const locale = equicord.userSettings.getSetting<string>("localization", "locale") ?? "en-US";
        if (locale !== labelLocale) {
            labelLocale = locale;
            labels = locale === "en-US" ? {} : equicord.userSettings.nativeLabels({ chat: messages });
        }
        const { indicatorMode, includeCurrentChannel, includeMutedChannels, includeIgnoredUsers, includeBlockedUsers } = settings.store;
        const self = UserStore.getCurrentUser()?.id;
        const guilds = includeMutedChannels ? [] : GuildStore.getGuildSettings();
        const now = Date.now();
        for (const [id, users] of typing.channels) {
            if (!includeCurrentChannel && id === current) continue;
            const channel = ChannelStore.getChannel(id);
            if (!channel?.guild_id || (!setChannelTyping && (channel.guild_id !== guild || !channel.name))) continue;
            const overrides = guilds.find(g => g.guild_id === channel.guild_id)?.channel_overrides;
            const override = Array.isArray(overrides) ? overrides.find(entry => entry.channel_id === id) : overrides?.[id];
            if (override && mutedUntil(override) > now) continue;
            const visible = [...users.values()].filter(user => {
                if (user.id === self) return false;
                const rel = RelationshipStore.getRelationship(user.id);
                return (includeBlockedUsers || rel?.type !== 2) && (includeIgnoredUsers || !rel?.user_ignored);
            });
            if (!visible.length) continue;
            const [a, b, c] = visible;
            let tooltip: string;
            if (visible.length > 3 && isPluginEnabled("TypingTweaks")) {
                tooltip = `${a.name}, ${b.name}, and ${visible.length - 2} others are typing...`;
            } else {
                const key = messages[Math.min(visible.length, 4) - 1];
                const names = { a, b, c };
                const format = labels[key] ?? (visible.length === 3 ? "{a}, {b}, and {c} are typing..." : key);
                tooltip = format.replace(/\*\*/g, "").replace(/\{([abc])\}/g, (_, id: keyof typeof names) => names[id].name);
            }
            if (setChannelTyping) {
                rows[id] = {
                    tooltip,
                    dots: Boolean(indicatorMode & IndicatorMode.Dots),
                    avatars: indicatorMode & IndicatorMode.Avatars ? visible.slice(0, 3).map(user => ({
                        id: user.id,
                        name: user.name,
                        url: avatarUrlFor(user.id, { avatar: user.avatar, discriminator: user.discriminator, member: { avatar: user.memberAvatar } }, channel.guild_id).url,
                    })) : [],
                };
                continue;
            }
            children.push({ type: "text", text: "#" + channel.name, tooltip, size: 12 });
            if (indicatorMode & IndicatorMode.Avatars) {
                for (const user of visible.slice(0, 3)) {
                    children.push({ type: "avatar", userId: user.id, name: user.name, size: 18 });
                }
            }
            if (indicatorMode & IndicatorMode.Dots) children.push({ type: "text", text: "•••", tooltip, color: "muted", size: 11 });
            if (children.length >= 8) break;
        }
    }
    if (setChannelTyping) return setChannelTyping(rows);
    if (!children.length) {
        remove?.();
        remove = undefined;
        return;
    }
    const node: Equicord.UiNode = { type: "row", gap: 4, children };
    if (remove) updateHeaderBarButton("typing-indicator", { node });
    else remove = addChannelToolbarButton("typing-indicator", { node });
}

definePlugin({
    name: "TypingIndicator",
    description: "Adds an indicator if someone is typing on a channel.",
    tags: ["Notifications", "Appearance", "Servers"],
    authors: [Devs.Nuckyz, Devs.fawn, Devs.Sqaaakoi],
    isVencord: true,
    isModified: true,
    settings,
    gateway: typing.gateway,
    start: refresh,
    stop() {
        typing.clear();
        setChannelTyping?.(null);
    },
});

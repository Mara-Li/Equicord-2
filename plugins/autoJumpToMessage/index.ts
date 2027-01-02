import { mutedUntil } from "@api/Notifications";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore } from "@api/Stores";
import { EquicordDevs } from "@utils/constants";
import { openChannel } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    onlyWhenUnfocused: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Only automatically jump to messages when Discord's window is unfocused.",
    },
});

const mutedGuilds = new Map<string, number>();
const mutedChannels = new Map<string, number>();

function isMuted(mutes: Map<string, number>, id: string): boolean {
    return (mutes.get(id) ?? 0) > Date.now();
}

function ingestGuildSettings(entry: Record<string, any>): void {
    if (!entry || typeof entry !== "object") return;
    const gid = entry.guild_id ? String(entry.guild_id) : null;
    if (gid) mutedGuilds.set(gid, mutedUntil(entry, mutedGuilds.get(gid)));
    for (const [key, ov] of Object.entries<Record<string, any>>(entry.channel_overrides ?? {})) {
        if (ov) mutedChannels.set(String(ov.channel_id ?? key), mutedUntil(ov));
    }
}

definePlugin({
    name: "AutoJumpToMessage",
    description: "Automatically opens the channel from new messages.",
    tags: ["Chat", "Utility"],
    authors: [EquicordDevs.k304],
    settings,

    start() {
        GuildStore.getGuildSettings().forEach(ingestGuildSettings);
    },

    stop() {
        mutedGuilds.clear();
        mutedChannels.clear();
    },

    gateway: {
        READY(data: { user_guild_settings?: { entries?: Record<string, any>[]; } | Record<string, any>[]; }) {
            const entries = Array.isArray(data?.user_guild_settings)
                ? data.user_guild_settings
                : Array.isArray(data?.user_guild_settings?.entries)
                    ? data.user_guild_settings.entries
                    : [];
            mutedGuilds.clear();
            mutedChannels.clear();
            for (const entry of entries) ingestGuildSettings(entry);
        },
        USER_GUILD_SETTINGS_UPDATE(entry: Record<string, any>) {
            ingestGuildSettings(entry);
        },
        "equicord:notification"({ channelId, focused }: Equicord.MessageNotification) {
            if (settings.store.onlyWhenUnfocused && focused) return;
            const channel = ChannelStore.getChannel(channelId);
            const guildId = channel?.guild_id ? String(channel.guild_id) : undefined;
            if (isMuted(mutedChannels, channelId) || isMuted(mutedChannels, String(channel?.parent_id)) || guildId && isMuted(mutedGuilds, guildId)) return;
            openChannel?.(channelId, guildId);
        },
    },
});

import { definePluginSettings, migratePluginToSettings } from "@api/Settings";
import { ChannelStore, GuildStore, RelationshipStore, UserStore } from "@api/Stores";
import { Devs, EquicordDevs } from "@utils/constants";
import { defaultAvatarIndex } from "@utils/mentionAccessory";
import { setTypingTweaks } from "@utils/native";
import { trackTyping } from "@utils/typing";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    showAvatars: {
        onChange: refresh,
        type: OptionType.BOOLEAN,
        default: true,
        description: "Show avatars in the typing indicator",
    },
    showRoleColors: {
        onChange: refresh,
        type: OptionType.BOOLEAN,
        default: true,
        description: "Show role colors in the typing indicator",
    },
    alternativeFormatting: {
        onChange: refresh,
        type: OptionType.BOOLEAN,
        default: true,
        description: "Show a more useful message when several users are typing",
    },
    amITyping: {
        type: OptionType.BOOLEAN,
        default: false,
        onChange: refresh,
        description: "Shows you if other people can see you typing",
    },
});

const typing = trackTyping(refresh);

function avatarUrlFor(userId: string, guildId: string | undefined, memberAvatar?: string | null, userAvatar?: string | null, discriminator?: string): string {
    if (guildId && memberAvatar) {
        const ext = memberAvatar.startsWith("a_") ? "gif" : "png";
        return `https://cdn.discordapp.com/guilds/${guildId}/users/${userId}/avatars/${memberAvatar}.${ext}?size=32`;
    }
    const avatar = userAvatar === undefined ? UserStore.getUser(userId)?.avatar : userAvatar;
    if (avatar) {
        const ext = avatar.startsWith("a_") ? "gif" : "png";
        return `https://cdn.discordapp.com/avatars/${userId}/${avatar}.${ext}?size=32`;
    }
    return `https://cdn.discordapp.com/embed/avatars/${defaultAvatarIndex(userId, discriminator)}.png`;
}

function refresh() {
    const current = typing.current;
    const channel = current && typing.channels.get(current);
    const self = UserStore.getCurrentUser()?.id;
    const users = channel ? [...channel.values()].filter(user => {
        if (user.id === self) return settings.store.amITyping;
        const rel = RelationshipStore.getRelationship(user.id);
        return rel?.type !== 2 && !rel?.user_ignored;
    }) : [];
    if (!current || !users.length) {
        setTypingTweaks?.(null);
        return;
    }

    const { showRoleColors, showAvatars, alternativeFormatting } = settings.store;
    const guild = ChannelStore.getChannel(current)?.guild_id;
    const roles = guild && showRoleColors ? GuildStore.getGuild(guild)?.roles ?? [] : [];
    const payload = users.map(user => {
        let color: string | undefined;
        let highest = -1;
        for (const role of roles) {
            const value = role.colors?.primary_color || role.color;
            if (!value || role.position <= highest || !user.roles.includes(role.id)) continue;
            color = "#" + value.toString(16).padStart(6, "0");
            highest = role.position;
        }
        return {
            id: user.id,
            name: guild ? user.name : RelationshipStore.getRelationship(user.id)?.nickname || user.name,
            avatarUrl: showAvatars ? avatarUrlFor(user.id, guild, user.memberAvatar, user.avatar, user.discriminator) : undefined,
            color,
        };
    });
    setTypingTweaks?.({
        showAvatars,
        showRoleColors,
        alternativeFormatting,
        users: payload,
    });
}

function refreshRoles({ guild_id, id }: Record<string, any>) {
    const channel = typing.current;
    if (channel && typing.channels.has(channel) && ChannelStore.getChannel(channel)?.guild_id === (guild_id ?? id)) refresh();
}

migratePluginToSettings(true, "TypingTweaks", "AmITyping", "amITyping");

definePlugin({
    name: "TypingTweaks",
    description: "Show avatars and role colours in the typing indicator",
    tags: ["Appearance", "Customisation"],
    authors: [Devs.zt, Devs.sadan, EquicordDevs.MrDiamond],
    isVencord: true,
    isModified: true,
    settings,
    gateway: {
        ...typing.gateway,
        GUILD_CREATE(guild) {
            typing.gateway.GUILD_CREATE(guild);
            refreshRoles(guild);
        },
        GUILD_UPDATE: refreshRoles,
        GUILD_ROLE_CREATE: refreshRoles,
        GUILD_ROLE_UPDATE: refreshRoles,
        GUILD_ROLE_DELETE: refreshRoles,
    },
    start: refresh,
    stop() {
        typing.clear();
        setTypingTweaks?.(null);
    },
});

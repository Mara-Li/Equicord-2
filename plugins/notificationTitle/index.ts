import { ChannelStore, GuildStore, MessageStore, RelationshipStore, UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import definePlugin from "@utils/types";

const CHANNEL_DM = 1;
const CHANNEL_GROUP_DM = 3;
const THREAD_TYPES = new Set([10, 11, 12]);
const MESSAGE_TYPE_REPLY = 19;

function getDisplayName(
    guildId: string | undefined,
    user: Record<string, any> | undefined,
    member?: Record<string, any>,
): string {
    if (typeof member?.nick === "string" && member.nick) return member.nick;
    const uid = typeof user?.id === "string" ? user.id : undefined;
    if (guildId && uid) {
        const guild = GuildStore.getGuild(guildId);
        if (Array.isArray(guild?.members)) {
            const gm = guild.members.find((m: any) => (m?.user?.id ?? m?.user_id) === uid);
            if (typeof gm?.nick === "string" && gm.nick) return gm.nick;
        }
    }
    if (uid) {
        const rel = RelationshipStore.getRelationship(uid);
        if (typeof rel?.nickname === "string" && rel.nickname) return rel.nickname;
    }
    const cached = uid ? UserStore.getUser(uid) : undefined;
    return (
        user?.global_name
        || user?.globalName
        || cached?.global_name
        || cached?.globalName
        || user?.username
        || cached?.username
        || "Unknown"
    );
}

function formatChannelName(channel: Record<string, any> | undefined, withPrefix = false): string {
    if (!channel) return "";
    if (channel.type === CHANNEL_GROUP_DM) {
        if (typeof channel.name === "string" && channel.name) return channel.name;
        const meId = UserStore.getCurrentUser()?.id;
        if (Array.isArray(channel.recipients) && channel.recipients.length > 0) {
            const names = channel.recipients
                .filter((r: any) => r && r.id !== meId)
                .map((r: any) => getDisplayName(undefined, r));
            if (names.length > 0) return names.join(", ");
        }
        if (Array.isArray(channel.recipient_ids) && channel.recipient_ids.length > 0) {
            const names = channel.recipient_ids
                .filter((id: any) => typeof id === "string" && id !== meId)
                .map((id: string) => getDisplayName(undefined, UserStore.getUser(id) ?? { id }));
            if (names.length > 0) return names.join(", ");
        }
        return "Group DM";
    }
    const name = typeof channel.name === "string" ? channel.name : "";
    if (!name) return "";
    if (THREAD_TYPES.has(channel.type)) {
        return `"${name}"`;
    }
    // Prefix text/announcement/forum/media channels with `#` when requested.
    const isVoice = channel.type === 2 || channel.type === 13;
    return withPrefix && !isVoice ? `#${name}` : name;
}

function makeTitle(channel: Record<string, any> | undefined, message: Record<string, any>): string {
    const guildId = typeof channel?.guild_id === "string"
        ? channel.guild_id
        : (typeof message.guild_id === "string" ? message.guild_id : undefined);
    const username = getDisplayName(guildId, message.author, message.member);

    let title = username;
    if (message.type === MESSAGE_TYPE_REPLY) {
        const ref = message.message_reference;
        const target = message.referenced_message === undefined && ref?.message_id
            ? MessageStore.getMessage(ref.channel_id ?? message.channel_id, ref.message_id)
            : message.referenced_message;
        if (target?.author) {
            const replyUsername = getDisplayName(guildId, target.author, target.member);
            title = `${username} replying to ${replyUsername}`;
        }
    }

    if (channel?.type !== CHANNEL_DM && (channel || guildId)) {
        const guild = guildId ? GuildStore.getGuild(guildId) : undefined;
        const parent = typeof channel?.parent_id === "string" ? ChannelStore.getChannel(channel.parent_id) : undefined;

        let where = "";
        if (channel) {
            if (THREAD_TYPES.has(channel.type)) {
                const threadLabel = formatChannelName(channel, false);
                const parentLabel = formatChannelName(parent, true);
                where = parentLabel ? `${threadLabel} in ${parentLabel}` : threadLabel;
            } else {
                where = formatChannelName(channel, true);
            }
        }

        if (guild?.name) {
            where = where ? `${where}, ${guild.name}` : String(guild.name);
        }
        if (where) {
            title += `\n(${where})`;
        }
    }

    return title;
}

definePlugin({
    name: "NotificationTitle",
    description: "Makes desktop notifications more informative",
    tags: ["Appearance", "Notifications"],
    authors: [Devs.Kyuuhachi],

    gatewayBefore: {
        "equicord:notification-title"({ channelId, messageId }: { channelId: string; messageId: string }) {
            const message = MessageStore.getMessage(channelId, messageId);
            const channel = ChannelStore.getChannel(channelId);
            if (!message?.author || !channel) return;
            return { title: makeTitle(channel, message) };
        },
    },
});

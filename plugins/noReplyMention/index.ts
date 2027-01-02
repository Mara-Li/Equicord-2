import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, MessageStore, UserStore } from "@api/Stores";
import { Devs, EquicordDevs } from "@utils/constants";
import { memberRoleEvents, memberRoles, updateMember, updateMessageMembers } from "@utils/memberRoles";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    userList: {
        description: "List of user ids to allow or exempt pings for (separated by commas or spaces)",
        type: OptionType.STRING,
        default: "1234567890123445,1234567890123445",
        multiline: true,
    },
    roleList: {
        description: "List of role ids to allow or exempt pings for (separated by commas or spaces)",
        type: OptionType.STRING,
        default: "1234567890123445,1234567890123445",
        multiline: true,
    },
    shouldPingListed: {
        description: "Behaviour",
        type: OptionType.SELECT,
        options: [
            { label: "Do not ping the listed users / roles", value: false },
            { label: "Only ping the listed users / roles", value: true, default: true },
        ],
    },
    inverseShiftReply: {
        description: "Invert Discord's shift replying behaviour (enable to make shift reply mention user)",
        type: OptionType.BOOLEAN,
        default: false,
    },
    dmMentionToggle: {
        description: "Show the reply mention toggle in DMs and group DMs",
        type: OptionType.BOOLEAN,
        default: true,
    },
});

const roleEvents = memberRoleEvents();
const MAX_CACHE = 2000;
const msgAuthors = new Map<string, { authorId: string; guildId?: string }>();

function parseIdList(raw: unknown): Set<string> {
    if (typeof raw !== "string" || !raw) return new Set();
    return new Set(raw.split(/[\s,]+/).filter(Boolean));
}

function cacheMessage(id: unknown, authorId: unknown, guildId: unknown): void {
    if (typeof id !== "string" || typeof authorId !== "string") return;
    if (!msgAuthors.has(id) && msgAuthors.size >= MAX_CACHE) {
        const first = msgAuthors.keys().next().value;
        if (first !== undefined) msgAuthors.delete(first);
    }
    msgAuthors.set(id, {
        authorId,
        guildId: typeof guildId === "string" ? guildId : undefined,
    });
}

function recordMessage(msg: Record<string, any>): void {
    const previous = msgAuthors.get(msg?.id);
    const guildId = msg?.guild_id ?? previous?.guildId;
    const userId = msg?.author?.id ?? previous?.authorId;
    cacheMessage(msg?.id, userId, guildId);
    updateMessageMembers(guildId, userId, msg.member, msg.mentions);
    const ref = msg?.referenced_message;
    if (!ref) return;
    const refGuild = ref.guild_id ?? guildId;
    const refAuthor = ref.author?.id;
    cacheMessage(ref.id, refAuthor, refGuild);
    if (refGuild && refAuthor && !memberRoles.has(`${refGuild}:${refAuthor}`))
        updateMember(refGuild, { user_id: refAuthor, roles: ref.member?.roles });
}

function recordGuildMembers(guildId: unknown, members: unknown): void {
    if (typeof guildId !== "string" || !Array.isArray(members)) return;
    for (const member of members) updateMember(guildId, member);
}

function shouldMention(authorId: string, guildId?: string, cachedRoles?: unknown): boolean {
    const users = parseIdList(settings.store.userList);
    let isListed = users.has(authorId);
    if (guildId && !isListed) {
        const roleSet = parseIdList(settings.store.roleList);
        if (roleSet.size > 0) {
            const current = memberRoles.get(`${guildId}:${authorId}`);
            const roles = current === undefined ? cachedRoles : current;
            if (Array.isArray(roles) && roles.some(role => roleSet.has(role))) {
                isListed = true;
            }
        }
    }
    return settings.store.shouldPingListed ? isListed : !isListed;
}

definePlugin({
    name: "NoReplyMention",
    description: "Disables reply pings by default",
    authors: [Devs.DustyAngel47, Devs.rae, Devs.pylix, Devs.outfoxxed, EquicordDevs.Rockykln],
    isVencord: true,
    tags: ["Chat", "Notifications"],
    settings,

    start() {
        for (const g of GuildStore.getGuilds()) {
            recordGuildMembers(g?.id, g?.members);
        }
    },

    stop() {
        msgAuthors.clear();
        memberRoles.clear();
    },

    gateway: {
        ...roleEvents,
        READY(data, event) {
            msgAuthors.clear();
            roleEvents.READY(data, event);
        },
        GUILD_CREATE(g: { id?: string; members?: unknown }) {
            recordGuildMembers(g?.id, g?.members);
        },
        MESSAGE_CREATE: recordMessage,
        MESSAGE_UPDATE: recordMessage,
    },

    gatewayBefore: {
        "equicord:pending-reply"({ channelId, messageId, authorId, shiftKey, showMentionToggle }: {
            channelId: string;
            messageId: string;
            authorId: string;
            shiftKey: boolean;
            showMentionToggle: boolean;
        }) {
            const channel = ChannelStore.getChannel(channelId);
            const guildId = channel?.guild_id ?? msgAuthors.get(messageId)?.guildId;
            const cached = !guildId || !memberRoles.has(`${guildId}:${authorId}`)
                ? MessageStore.getMessage(channelId, messageId)
                : undefined;
            const ping = shouldMention(authorId, guildId ?? cached?.guild_id, cached?.member?.roles);
            const isPrivate = channel?.type === 1 || channel?.type === 3;
            return {
                shouldMention: settings.store.inverseShiftReply ? shiftKey !== ping : !shiftKey && ping,
                showMentionToggle: showMentionToggle || (settings.store.dmMentionToggle && isPrivate && authorId !== UserStore.getCurrentUser()?.id),
            };
        },
    },
});

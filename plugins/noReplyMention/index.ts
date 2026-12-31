import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, MessageStore, UserStore } from "@api/Stores";
import { Devs, EquicordDevs } from "@utils/constants";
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

const MAX_CACHE = 2000;
const MAX_MEMBERS = 5000;
const msgAuthors = new Map<string, { authorId: string; guildId?: string }>();
const memberRoles = new Map<string, string[]>();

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
    if (typeof guildId === "string" && typeof userId === "string") {
        recordMember(guildId, userId, msg?.member?.roles);
    }
    const ref = msg?.referenced_message;
    if (!ref) return;
    const refGuild = ref.guild_id ?? guildId;
    const refAuthor = ref.author?.id;
    cacheMessage(ref.id, refAuthor, refGuild);
    if (refGuild && refAuthor && !memberRoles.has(`${refGuild}:${refAuthor}`))
        recordMember(refGuild, refAuthor, ref.member?.roles);
}

function recordMember(guildId: string, userId: string, roles: unknown): void {
    if (!Array.isArray(roles)) return;
    const key = `${guildId}:${userId}`;
    if (!memberRoles.has(key) && memberRoles.size >= MAX_MEMBERS) {
        const first = memberRoles.keys().next().value;
        if (first !== undefined) memberRoles.delete(first);
    }
    memberRoles.set(key, roles.map(String));
}

function recordGuildMembers(guildId: unknown, members: unknown): void {
    if (typeof guildId !== "string" || !Array.isArray(members)) return;
    for (const m of members) {
        const uid = m?.user?.id ?? m?.user_id;
        if (typeof uid === "string") recordMember(guildId, uid, m?.roles);
    }
}

function shouldMention(authorId: string, guildId?: string, cachedRoles?: unknown): boolean {
    const users = parseIdList(settings.store.userList);
    let isListed = users.has(authorId);
    if (guildId && !isListed) {
        const roleSet = parseIdList(settings.store.roleList);
        if (roleSet.size > 0) {
            const roles = memberRoles.get(`${guildId}:${authorId}`) ?? cachedRoles;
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
        READY(data: { guilds?: { id?: string; members?: unknown }[]; merged_members?: unknown[] }) {
            msgAuthors.clear();
            memberRoles.clear();
            if (Array.isArray(data?.guilds)) {
                for (const [index, g] of data.guilds.entries()) {
                    recordGuildMembers(g?.id, g?.members);
                    recordGuildMembers(g?.id, data.merged_members?.[index]);
                }
            }
        },
        GUILD_CREATE(g: { id?: string; members?: unknown }) {
            recordGuildMembers(g?.id, g?.members);
        },
        GUILD_MEMBERS_CHUNK(chunk: { guild_id?: string; members?: unknown }) {
            recordGuildMembers(chunk?.guild_id, chunk?.members);
        },
        GUILD_ROLE_DELETE({ guild_id, role_id }: { guild_id: string; role_id: string }) {
            if (!guild_id || !role_id) return;
            for (const [key, roles] of memberRoles) {
                if (key.startsWith(guild_id + ":") && roles.includes(role_id))
                    memberRoles.set(key, roles.filter(id => id !== role_id));
            }
        },
        GUILD_MEMBER_LIST_UPDATE(update: { guild_id?: string; ops?: any[] }) {
            if (typeof update?.guild_id !== "string" || !Array.isArray(update?.ops)) return;
            const guildId = update.guild_id;
            for (const op of update.ops) {
                if (!op || typeof op !== "object") continue;
                if (Array.isArray(op.items)) {
                    for (const entry of op.items) {
                        const m = entry?.member;
                        const uid = m?.user?.id ?? m?.user_id;
                        if (typeof uid === "string") recordMember(guildId, uid, m?.roles);
                    }
                }
                const m = op.item?.member;
                const uid = m?.user?.id ?? m?.user_id;
                if (typeof uid === "string") recordMember(guildId, uid, m?.roles);
            }
        },
        GUILD_MEMBER_ADD(m: { guild_id?: string; user?: { id?: string }; roles?: unknown }) {
            if (typeof m?.guild_id === "string" && typeof m?.user?.id === "string") {
                recordMember(m.guild_id, m.user.id, m.roles);
            }
        },
        GUILD_MEMBER_UPDATE(m: { guild_id?: string; user?: { id?: string }; roles?: unknown }) {
            if (typeof m?.guild_id === "string" && typeof m?.user?.id === "string") {
                recordMember(m.guild_id, m.user.id, m.roles);
            }
        },
        GUILD_MEMBER_REMOVE(m: { guild_id?: string; user?: { id?: string } }) {
            if (typeof m?.guild_id === "string" && typeof m?.user?.id === "string") {
                recordMember(m.guild_id, m.user.id, []);
            }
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

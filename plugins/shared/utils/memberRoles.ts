import { ChannelStore } from "@api/Stores";

export const memberRoles = new Map<string, string[] | null>();
let nicknames: Map<string, string | null> | undefined;

export function updateMember(guildId: string, member: Record<string, any>, removed = false) {
    const userId = member?.user?.id ?? member?.user_id;
    if (!guildId || !userId) return false;
    const key = guildId + ":" + userId;
    if (nicknames && (removed || member.nick === null || typeof member.nick === "string")) {
        nicknames.delete(key);
        if (!removed) nicknames.set(key, member.nick);
        if (nicknames.size > 4096) nicknames.delete(nicknames.keys().next().value!);
    }
    if (!removed && !Array.isArray(member.roles)) return false;
    const previous = memberRoles.get(key);
    if (removed ? previous === null : previous && previous.length === member.roles.length
        && previous.every((role, i) => role === member.roles[i])) return false;
    memberRoles.delete(key);
    memberRoles.set(key, removed ? null : member.roles);
    if (memberRoles.size > 4096) memberRoles.delete(memberRoles.keys().next().value!);
    return true;
}

export function updateMessageMembers(
    guildId: string, authorId: string, member: { roles?: unknown; nick?: unknown } | undefined, mentions: unknown, refresh?: (id: string) => void,
) {
    if (!guildId) return;
    function record(userId: string, roles: unknown, nick: unknown) {
        if (!userId || (!Array.isArray(roles) && (!nicknames || nick === undefined))) return;
        const known = memberRoles.has(guildId + ":" + userId);
        if (updateMember(guildId, { user_id: userId, roles, nick }) && known) refresh?.(userId);
    }
    record(authorId, member?.roles, member?.nick);
    if (!Array.isArray(mentions)) return;
    for (const user of mentions) record(user?.id, user?.member?.roles, user?.member?.nick);
}

export function updateMembers(guildId: string, members: unknown, nested?: unknown) {
    let changed = false;
    if (Array.isArray(nested)) {
        for (const entry of nested) {
            if (entry?.member && updateMember(guildId, { user_id: entry.user_id, ...entry.member })) changed = true;
        }
    }
    if (Array.isArray(members)) {
        for (const member of members) if (updateMember(guildId, member)) changed = true;
    }
    return changed;
}

export function memberRoleEvents(
    refresh: (userId?: string) => void = () => {},
    refreshRoles: () => void = refresh,
    names?: Map<string, string | null>,
): Record<string, Equicord.Listener> {
    nicknames = names;

    function memberChanged(data: Record<string, any>, event: string) {
        if (!updateMember(data.guild_id, data, event === "GUILD_MEMBER_REMOVE")) return;
        refresh(data.user?.id ?? data.user_id);
    }

    function nestedMemberChanged({ guild_id, user_id, member }: Record<string, any>) {
        if (member && updateMember(guild_id, { user_id, ...member })) refresh(member.user?.id ?? member.user_id ?? user_id);
    }

    function messageChanged({ guild_id, channel_id, author, member, mentions }: Record<string, any>) {
        if (!member && !mentions?.length) return;
        const guildId = guild_id ?? (channel_id && ChannelStore.getChannel(channel_id)?.guild_id);
        if (guildId) updateMessageMembers(guildId, author?.id, member, mentions, refresh);
    }

    function resetGuild({ id, members, voice_states }: Record<string, any>, event: string) {
        if (nicknames) {
            for (const key of nicknames.keys()) if (key.startsWith(id + ":")) nicknames.delete(key);
        }
        const count = memberRoles.size;
        for (const key of memberRoles.keys()) {
            if (key.startsWith(id + ":")) memberRoles.delete(key);
        }
        if (event === "GUILD_CREATE") updateMembers(id, members, voice_states);
        if (event === "GUILD_CREATE" || memberRoles.size !== count) refresh();
    }

    function ready({ guilds, merged_members }: Record<string, any>, event: string) {
        let changed = event === "READY";
        if (changed) {
            memberRoles.clear();
            nicknames?.clear();
        }
        if (Array.isArray(guilds)) {
            for (const [index, guild] of guilds.entries()) {
                if (!guild?.id) continue;
                if (updateMembers(guild.id, guild.members, guild.voice_states)) changed = true;
                if (updateMembers(guild.id, merged_members?.[index])) changed = true;
            }
        }
        if (changed) refresh();
    }

    return {
        READY: ready,
        READY_SUPPLEMENTAL: ready,
        PASSIVE_UPDATE_V1({ guild_id, members, voice_states }) {
            if (updateMembers(guild_id, members, voice_states)) refresh();
        },
        PASSIVE_UPDATE_V2({ guild_id, updated_members, updated_voice_states }) {
            if (updateMembers(guild_id, updated_members, updated_voice_states)) refresh();
        },
        MESSAGE_CREATE: messageChanged,
        MESSAGE_UPDATE: messageChanged,
        VOICE_STATE_UPDATE: nestedMemberChanged,
        MESSAGE_REACTION_ADD: nestedMemberChanged,
        THREAD_MEMBERS_UPDATE({ guild_id, added_members }) {
            if (updateMembers(guild_id, undefined, added_members)) refresh();
        },
        GUILD_CREATE: resetGuild,
        GUILD_UPDATE({ roles, partial_updates }) {
            if (Array.isArray(roles) || Array.isArray(partial_updates?.roles)) refreshRoles();
        },
        GUILD_DELETE: resetGuild,
        GUILD_MEMBER_ADD: memberChanged,
        GUILD_MEMBER_UPDATE: memberChanged,
        GUILD_MEMBER_REMOVE: memberChanged,
        GUILD_MEMBERS_CHUNK({ guild_id, members }) {
            if (updateMembers(guild_id, members)) refresh();
        },
        GUILD_MEMBER_LIST_UPDATE({ guild_id, ops }) {
            if (!Array.isArray(ops)) return;
            let changed = false;
            for (const op of ops) {
                for (const item of Array.isArray(op.items) ? op.items : [op.item]) {
                    if (item?.member && updateMember(guild_id, item.member)) changed = true;
                }
            }
            if (changed) refresh();
        },
        GUILD_ROLE_CREATE: () => refreshRoles(),
        GUILD_ROLE_UPDATE: () => refreshRoles(),
        GUILD_ROLE_DELETE({ guild_id, role_id }) {
            for (const [key, roles] of memberRoles) {
                if (key.startsWith(guild_id + ":") && roles?.includes(role_id))
                    memberRoles.set(key, roles.filter(id => id !== role_id));
            }
            refreshRoles();
        },
    };
}

type Member = Record<string, any>;

export function memberEvents(update: (guildId: string, members: Member[]) => void) {
    function batch(guildId: string, members?: Member[], nested?: Member[]) {
        if (!guildId) return;
        const rows: Member[] = [];
        if (Array.isArray(nested)) {
            for (const entry of nested) {
                if (entry?.member) rows.push({ user_id: entry.user_id, ...entry.member });
            }
        }
        if (Array.isArray(members)) {
            for (const member of members) rows.push(member);
        }
        if (rows.length) update(guildId, rows);
    }

    function memberChanged(member: Member) {
        if (member.guild_id) update(member.guild_id, [member]);
    }

    function messageChanged({ guild_id, author, member, mentions }: Member) {
        if (!guild_id) return;
        const members = [];
        if (author?.id && member) members.push({ ...member, user: author });
        if (Array.isArray(mentions)) {
            for (const user of mentions) {
                if (user?.id && user.member) members.push({ ...user.member, user });
            }
        }
        if (members.length) update(guild_id, members);
    }

    function nestedMember(entry: Member) {
        if (entry.member) batch(entry.guild_id, undefined, [entry]);
    }

    return {
        GUILD_CREATE({ id, members }) {
            if (id && Array.isArray(members)) update(id, members);
        },
        READY_SUPPLEMENTAL({ guilds, merged_members }) {
            if (!Array.isArray(guilds)) return;
            for (const [index, guild] of guilds.entries()) {
                if (guild?.id) batch(guild.id, merged_members?.[index], guild.voice_states);
            }
        },
        PASSIVE_UPDATE_V1({ guild_id, members, voice_states }) {
            batch(guild_id, members, voice_states);
        },
        PASSIVE_UPDATE_V2({ guild_id, updated_members, updated_voice_states }) {
            batch(guild_id, updated_members, updated_voice_states);
        },
        VOICE_STATE_UPDATE: nestedMember,
        MESSAGE_CREATE: messageChanged,
        MESSAGE_UPDATE: messageChanged,
        MESSAGE_REACTION_ADD: nestedMember,
        THREAD_MEMBERS_UPDATE({ guild_id, added_members }) {
            batch(guild_id, undefined, added_members);
        },
        GUILD_MEMBER_ADD: memberChanged,
        GUILD_MEMBER_UPDATE: memberChanged,
        GUILD_MEMBER_REMOVE(member) {
            memberChanged({ ...member, roles: [], communication_disabled_until: null });
        },
        GUILD_MEMBERS_CHUNK({ guild_id, members }) {
            if (guild_id && Array.isArray(members)) update(guild_id, members);
        },
        GUILD_MEMBER_LIST_UPDATE({ guild_id, ops }) {
            if (!guild_id || !Array.isArray(ops)) return;
            const members = [];
            for (const op of ops) {
                if (op?.item?.member) members.push(op.item.member);
                if (Array.isArray(op?.items)) {
                    for (const item of op.items) if (item?.member) members.push(item.member);
                }
            }
            if (members.length) update(guild_id, members);
        },
    } satisfies Record<string, Equicord.Listener>;
}

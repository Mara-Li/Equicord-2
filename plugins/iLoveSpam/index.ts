import { updateMessage } from "@api/MessageUpdater";
import { migratePluginSettings } from "@api/Settings";
import { MessageStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import definePlugin from "@utils/types";

const LIKELY_SPAMMER_FLAG = 1 << 20;

function clearSpammerFlag(user: any): boolean {
    if (!user || typeof user !== "object") return false;
    let changed = false;
    for (const key of ["flags", "public_flags"]) {
        const flags = user[key];
        if (typeof flags === "string" && /^\d{1,20}$/.test(flags)) {
            const value = BigInt(flags);
            if (!(value & BigInt(LIKELY_SPAMMER_FLAG))) continue;
            user[key] = String(value - BigInt(LIKELY_SPAMMER_FLAG));
        } else if (typeof flags === "number" && (flags & LIKELY_SPAMMER_FLAG) !== 0) {
            user[key] = flags - LIKELY_SPAMMER_FLAG;
        } else continue;
        changed = true;
    }
    return changed;
}

function scrubThreadMember(entry: any): boolean {
    const changed = clearSpammerFlag(entry?.member?.user);
    return clearSpammerFlag(entry?.presence?.user) || changed;
}

function scrubThreads(threads: any): boolean {
    if (!Array.isArray(threads)) return false;
    let changed = false;
    for (const thread of threads) {
        if (scrubThreadMember(thread?.member)) changed = true;
    }
    return changed;
}

function scrubMessage(msg: any): boolean {
    if (!msg || typeof msg !== "object") return false;
    let changed = clearSpammerFlag(msg.author);
    if (clearSpammerFlag(msg.member?.user)) changed = true;
    if (clearSpammerFlag(msg.interaction?.user)) changed = true;
    if (clearSpammerFlag(msg.interaction?.member?.user)) changed = true;
    if (scrubThreadMember(msg.thread?.member)) changed = true;
    for (let meta = msg.interaction_metadata; meta; meta = meta.triggering_interaction_metadata) {
        if (clearSpammerFlag(meta.user)) changed = true;
        if (clearSpammerFlag(meta.target_user)) changed = true;
    }
    if (msg.referenced_message) {
        if (scrubMessage(msg.referenced_message)) changed = true;
    }
    if (Array.isArray(msg.mentions)) {
        for (const u of msg.mentions) {
            if (clearSpammerFlag(u)) changed = true;
        }
    }
    if (Array.isArray(msg.message_snapshots)) {
        for (const snap of msg.message_snapshots) {
            if (scrubMessage(snap?.message)) changed = true;
        }
    }
    return changed;
}

function scrubMembers(members: any): boolean {
    if (!Array.isArray(members)) return false;
    let changed = false;
    for (const m of members) {
        if (clearSpammerFlag(m?.user)) changed = true;
    }
    return changed;
}

function scrubUsers(users: any): boolean {
    if (!Array.isArray(users)) return false;
    let changed = false;
    for (const u of users) {
        if (clearSpammerFlag(u)) changed = true;
    }
    return changed;
}

function scrubGuild(data: any): boolean {
    let changed = scrubMembers(data?.members);
    if (scrubThreads(data?.threads)) changed = true;
    if (scrubMembers(data?.presences)) changed = true;
    if (Array.isArray(data?.voice_states)) {
        for (const voice of data.voice_states) {
            if (clearSpammerFlag(voice?.member?.user)) changed = true;
        }
    }
    return changed;
}

function scrubMerged(data: any): boolean {
    let changed = scrubMembers(data?.merged_presences?.friends);
    for (const channels of [data?.private_channels, data?.lazy_private_channels]) {
        if (!Array.isArray(channels)) continue;
        for (const channel of channels) {
            if (scrubUsers(channel?.recipients)) changed = true;
        }
    }
    if (Array.isArray(data?.guilds)) {
        for (const guild of data.guilds) {
            if (scrubGuild(guild)) changed = true;
        }
    }
    for (const groups of [data?.merged_members, data?.merged_presences?.guilds]) {
        if (!Array.isArray(groups)) continue;
        for (const group of groups) {
            if (scrubMembers(group)) changed = true;
        }
    }
    return changed;
}

migratePluginSettings("ILoveSpam", "IloveSpam", "iLoveSpam");

definePlugin({
    name: "ILoveSpam",
    description: "Do not hide messages from 'likely spammers'",
    authors: [Devs.botato, Devs.Nyako],
    isVencord: true,
    tags: ["Utility", "Chat"],

    gateway: {
        "equicord:messages-loaded"({ channelId }: { channelId: string; }) {
            if (!channelId) return;
            for (const msg of MessageStore.getMessages(channelId, 256)) {
                if (!msg?.id || !scrubMessage(msg)) continue;
                const { author, member, interaction, interaction_metadata, referenced_message, mentions, message_snapshots, thread } = msg;
                updateMessage(channelId, msg.id, {
                    author, member, interaction, interaction_metadata, referenced_message, mentions, message_snapshots, thread,
                });
            }
        },
    },

    gatewayBefore: {
        MESSAGE_CREATE(data: any) {
            if (scrubMessage(data)) return data;
        },
        MESSAGE_UPDATE(data: any) {
            if (scrubMessage(data)) return data;
        },
        USER_UPDATE(data: any) {
            if (clearSpammerFlag(data)) return data;
        },
        RELATIONSHIP_ADD(data: any) {
            if (clearSpammerFlag(data?.user)) return data;
        },
        RELATIONSHIP_UPDATE(data: any) {
            if (clearSpammerFlag(data?.user)) return data;
        },
        CHANNEL_CREATE(data: any) {
            if (scrubUsers(data?.recipients)) return data;
        },
        CHANNEL_UPDATE(data: any) {
            if (scrubUsers(data?.recipients)) return data;
        },
        CHANNEL_RECIPIENT_ADD(data: any) {
            if (clearSpammerFlag(data?.user)) return data;
        },
        GUILD_MEMBER_ADD(data: any) {
            if (clearSpammerFlag(data?.user)) return data;
        },
        GUILD_MEMBER_UPDATE(data: any) {
            if (clearSpammerFlag(data?.user)) return data;
        },
        GUILD_MEMBERS_CHUNK(data: any) {
            if (scrubGuild(data)) return data;
        },
        GUILD_CREATE(data: any) {
            if (scrubGuild(data)) return data;
        },
        PASSIVE_UPDATE_V1(data: any) {
            if (scrubGuild(data)) return data;
        },
        PASSIVE_UPDATE_V2(data: any) {
            if (scrubGuild({ members: data?.updated_members, voice_states: data?.updated_voice_states })) return data;
        },
        GUILD_MEMBER_LIST_UPDATE(data: any) {
            if (!Array.isArray(data?.ops)) return;
            let changed = false;
            for (const op of data.ops) {
                if (clearSpammerFlag(op?.item?.member?.user)) changed = true;
                if (Array.isArray(op?.items)) {
                    for (const entry of op.items) {
                        if (clearSpammerFlag(entry?.member?.user)) changed = true;
                    }
                }
            }
            if (changed) return data;
        },
        PRESENCE_UPDATE(data: any) {
            if (clearSpammerFlag(data?.user)) return data;
        },
        VOICE_STATE_UPDATE(data: any) {
            if (clearSpammerFlag(data?.member?.user)) return data;
        },
        MESSAGE_REACTION_ADD(data: any) {
            if (clearSpammerFlag(data?.member?.user)) return data;
        },
        THREAD_CREATE(data: any) {
            if (scrubThreadMember(data?.member)) return data;
        },
        THREAD_UPDATE(data: any) {
            if (scrubThreadMember(data?.member)) return data;
        },
        THREAD_MEMBER_UPDATE(data: any) {
            if (scrubThreadMember(data)) return data;
        },
        THREAD_LIST_SYNC(data: any) {
            let changed = scrubThreads(data?.threads);
            if (Array.isArray(data?.members)) {
                for (const entry of data.members) {
                    if (scrubThreadMember(entry)) changed = true;
                }
            }
            if (changed) return data;
        },
        THREAD_MEMBERS_UPDATE(data: any) {
            if (!Array.isArray(data?.added_members)) return;
            let changed = false;
            for (const entry of data.added_members) {
                if (scrubThreadMember(entry)) changed = true;
            }
            if (changed) return data;
        },
        READY_SUPPLEMENTAL(data: any) {
            if (scrubMerged(data)) return data;
        },
        READY(data: any) {
            let changed = scrubUsers(data?.users);
            if (scrubMerged(data)) changed = true;
            if (Array.isArray(data?.relationships)) {
                for (const r of data.relationships) {
                    if (clearSpammerFlag(r?.user)) changed = true;
                }
            }
            if (changed) return data;
        },
    },
});

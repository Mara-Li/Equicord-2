import { ChannelStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { memberEvents } from "@utils/memberEvents";

interface Typist {
    id: string;
    readonly name: string;
    nick?: string | null;
    displayName: string;
    discriminator?: string;
    avatar?: string | null;
    memberAvatar?: string | null;
    roles: string[];
    timer: ReturnType<typeof setTimeout>;
}

export function trackTyping(refresh: () => void) {
    const channels = new Map<string, Map<string, Typist>>();
    let current: string | undefined;

    function remove(channelId: string, userId?: string) {
        const users = channels.get(channelId);
        if (!users) return;
        if (userId) {
            const user = users.get(userId);
            if (!user) return;
            clearTimeout(user.timer);
            users.delete(userId);
        } else {
            for (const user of users.values()) clearTimeout(user.timer);
            users.clear();
        }
        if (!users.size) channels.delete(channelId);
        refresh();
    }

    function clear() {
        for (const users of channels.values()) {
            for (const user of users.values()) clearTimeout(user.timer);
        }
        channels.clear();
        current = undefined;
        refresh();
    }

    const members = memberEvents((guildId, rows) => {
        if (!channels.size) return;
        const updates = new Map<string, Record<string, any>>();
        for (const row of rows) {
            const id = row?.user?.id ?? row?.user_id;
            if (id) updates.set(id, row);
        }
        let changed = false;
        for (const [channelId, users] of channels) {
            for (const typist of users.values()) {
                const member = updates.get(typist.id);
                if (!member) continue;
                const { user, nick, avatar, roles } = member;
                if (ChannelStore.getChannel(channelId)?.guild_id === guildId) {
                    if (nick !== undefined) typist.nick = nick;
                    if (avatar !== undefined) typist.memberAvatar = avatar;
                    if (Array.isArray(roles)) typist.roles = roles;
                } else if (!user?.username && user?.avatar === undefined && !user?.global_name) continue;
                if (user?.avatar !== undefined) typist.avatar = user.avatar;
                typist.discriminator = user?.discriminator ?? typist.discriminator;
                typist.displayName = user?.global_name || user?.username || typist.displayName;
                changed = true;
            }
        }
        if (changed) refresh();
    });

    return {
        channels, clear,
        get current() { return current ?? SelectedChannelStore.getChannelId(); },
        gateway: {
            ...members,
            READY: clear,
            "equicord:channel-select"({ channelId }: { channelId: string; }) {
                current = channelId;
                refresh();
            },
            TYPING_START({ channel_id, user_id, member }: Record<string, any>) {
                if (!channel_id || !user_id || !ChannelStore.getChannel(channel_id)) return;
                const user = member?.user ?? UserStore.getUser(user_id);
                const users = channels.get(channel_id) ?? new Map<string, Typist>();
                const prior = users.get(user_id);
                if (prior) clearTimeout(prior.timer);
                users.set(user_id, {
                    id: user_id,
                    get name() { return this.nick || this.displayName; },
                    nick: member?.nick === undefined ? prior?.nick : member.nick,
                    displayName: user?.global_name || user?.username || prior?.displayName || "Someone",
                    discriminator: user?.discriminator ?? prior?.discriminator,
                    avatar: user?.avatar === undefined ? prior?.avatar : user.avatar,
                    memberAvatar: member?.avatar === undefined ? prior?.memberAvatar : member.avatar,
                    roles: member?.roles ?? prior?.roles ?? [],
                    timer: setTimeout(() => remove(channel_id, user_id), 10000),
                });
                channels.set(channel_id, users);
                refresh();
            },
            MESSAGE_CREATE(message: Record<string, any>) {
                const { channel_id, author } = message;
                if (author?.id) remove(channel_id, author.id);
                if (channels.size) members.MESSAGE_CREATE(message);
            },
            CHANNEL_DELETE({ id }: Record<string, any>) { remove(id); },
            THREAD_DELETE({ id }: Record<string, any>) { remove(id); },
            RELATIONSHIP_ADD: refresh,
            RELATIONSHIP_UPDATE: refresh,
            RELATIONSHIP_REMOVE: refresh,
            USER_GUILD_SETTINGS_UPDATE: refresh,
        },
    };
}

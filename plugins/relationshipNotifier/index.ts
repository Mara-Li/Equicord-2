import * as DataStore from "@api/DataStore";
import { showNotice } from "@api/Notices";
import { showNotification } from "@api/Notifications";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import * as Storage from "@api/Storage";
import { ChannelStore, GuildStore, UserStore } from "@api/Stores";
import { getCachedUser } from "@api/Users";
import { Devs } from "@utils/constants";
import { uniqueUsername } from "@utils/discord";
import { log } from "@utils/Logger";
import { openUserProfile } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

import { openDmForUser } from "../friendTags/search";

const settings = definePluginSettings({
    notices: {
        type: OptionType.BOOLEAN,
        description: "Also show a notice at the top of your screen when removed (use this if you don't want to miss any notifications).",
        default: false,
    },
    openDms: {
        type: OptionType.BOOLEAN,
        description: "Open DMs instead of the user's profile when clicking a notification.",
        default: false,
    },
    offlineRemovals: {
        type: OptionType.BOOLEAN,
        description: "Notify you when starting discord if you were removed while offline.",
        default: true,
    },
    friends: {
        type: OptionType.BOOLEAN,
        description: "Notify when a friend removes you",
        default: true,
    },
    friendRequestCancels: {
        type: OptionType.BOOLEAN,
        description: "Notify when a friend request is cancelled",
        default: true,
    },
    servers: {
        type: OptionType.BOOLEAN,
        description: "Notify when removed from a server",
        default: true,
    },
    groups: {
        type: OptionType.BOOLEAN,
        description: "Notify when removed from a group chat",
        default: true,
    },
    roles: {
        type: OptionType.BOOLEAN,
        description: "Notify when a role is removed from you",
        default: true,
    },
    addedRoles: {
        type: OptionType.BOOLEAN,
        description: "Notify when a role is given to you",
        default: true,
    },
});

type Lists = {
    guilds: Record<string, string>;
    groups: Record<string, string>;
    friends: Record<string, string>;
    requests: Record<string, string>;
};

interface Relationship {
    id: string;
    type: number;
    user?: { username: string; discriminator?: string; };
}

interface Group {
    id: string;
    type: number;
    name?: string | null;
    icon?: string | null;
    recipients?: { username: string; }[];
    recipient_ids?: string[];
}

interface Member {
    user_id?: string;
    user?: { id: string; };
    roles?: string[];
}

interface Guild {
    id: string;
    members?: Member[];
    name?: string;
    icon?: string | null;
    properties?: { name: string; icon?: string | null; };
    unavailable?: boolean;
}

interface Ready {
    user?: { id: string; };
    users?: { id: string; username: string; discriminator?: string; }[];
    guilds?: Guild[];
    private_channels?: Group[];
    relationships?: Relationship[];
    merged_members?: Member[][];
}

let me: string | undefined;
let lists: Lists = { guilds: {}, groups: {}, friends: {}, requests: {} };
const guildIcons = new Map<string, string>();
const groupIcons = new Map<string, string>();
let generation = 0;
let active = false;
let initialCheck: number | undefined;
const selfRemoved = new Set<string>();
const selfRemovedTimers = new Map<string, number>();
const guildRoles = new Map<string, string[]>();
const selfChangedRoles = new Set<string>();

function clearAccount() {
    for (const timer of selfRemovedTimers.values()) clearTimeout(timer);
    selfRemovedTimers.clear();
    selfRemoved.clear();
    guildIcons.clear();
    groupIcons.clear();
    me = undefined;
    lists = { guilds: {}, groups: {}, friends: {}, requests: {} };
}

function ownRoles(members?: Member[], id?: string) {
    if (!id) return;
    const roles = members?.find(m => (m.user_id ?? m.user?.id) === id)?.roles;
    if (Array.isArray(roles)) return roles.map(String);
}

function roleChanges(previous: string[], current: string[]) {
    const before = new Set(previous);
    const after = new Set(current);
    return [previous.filter(id => !after.has(id)), current.filter(id => !before.has(id))];
}

function notify(text: string, userId?: string, iconUrl?: string) {
    const user = userId && getCachedUser(userId);
    const icon = iconUrl ?? (user && user.avatar ? `https://cdn.discordapp.com/avatars/${user.id}/${user.avatar}.png` : undefined);
    const { openDms } = settings.store;
    showNotification({
        title: "Relationship Notifier", body: text, icon,
        onClick: userId ? () => openDms ? openDmForUser(userId) : openUserProfile?.(userId) : undefined,
    });
    if (settings.store.notices) showNotice({ message: text, color: "WARNING" });
}

async function notifyUser(id: string, name: string | undefined, text: (name: string) => string) {
    name = uniqueUsername(UserStore.getUser(id)) ?? name;
    if (name) return notify(text(name), id);
    const current = generation;
    const user = await RestAPI.get(`/users/${id}`).then(res => res.body).catch(() => undefined);
    if (current !== generation) return;
    notify(text(uniqueUsername(user) ?? id), id, user?.avatar ? `https://cdn.discordapp.com/avatars/${id}/${user.avatar}.png` : undefined);
}

function save() {
    if (!me) return;
    void DataStore.setMany([
        [`relationship-notifier-guilds-${me}`, new Map(Object.entries(lists.guilds).map(([id, name]) =>
            [id, { id, name, iconURL: guildIcons.get(id), roles: guildRoles.get(id) }]))],
        [`relationship-notifier-groups-${me}`, new Map(Object.entries(lists.groups).map(([id, name]) =>
            [id, { id, name, iconURL: groupIcons.get(id) }]))],
        [`relationship-notifier-friends-${me}`, { friends: Object.keys(lists.friends), requests: Object.keys(lists.requests) }],
    ]).catch(error => log.warn("Could not save relationships", error));
}

function groupName(group: Group, users?: Map<string, { username: string }>) {
    if (group.name) return group.name;
    if (group.recipients?.length) return group.recipients.map(r => r.username).join(", ");
    return (group.recipient_ids ?? [])
        .map(id => users?.get(id)?.username ?? UserStore.getUser(id)?.username ?? getCachedUser(id)?.username)
        .filter(Boolean).join(", ");
}

function refreshGroup(id: string, update?: Group) {
    if (!(id in lists.groups)) return;
    const channel = { id, type: 3, ...ChannelStore.getChannel(id), ...update };
    const name = groupName(channel);
    if (name) lists.groups[id] = name;
    if (channel.icon) groupIcons.set(id, `https://cdn.discordapp.com/channel-icons/${id}/${channel.icon}.png`);
    else if (channel.icon === null) groupIcons.delete(id);
    save();
}

function track({ id, type, user }: Relationship) {
    const name = uniqueUsername(user) || lists.friends[id] || lists.requests[id] || getCachedUser(id)?.username || "";
    delete lists.friends[id];
    delete lists.requests[id];
    if (type === 1) lists.friends[id] = name;
    if (type === 3) lists.requests[id] = name;
}

function consumeSelfRemoved(id: string): boolean {
    const timer = selfRemovedTimers.get(id);
    if (timer !== undefined) {
        clearTimeout(timer);
        selfRemovedTimers.delete(id);
    }
    return selfRemoved.delete(id);
}

function leftGroup(id: string) {
    const name = lists.groups[id];
    if (name == null) return;
    const icon = groupIcons.get(id);
    delete lists.groups[id];
    groupIcons.delete(id);
    save();
    if (!consumeSelfRemoved(id) && settings.store.groups) notify(`You were removed from the group ${name}.`, undefined, icon);
}

async function syncAndRunChecks(ready?: Ready) {
    if (!active) return;
    const current = ++generation;
    try {
        let userId = ready?.user?.id;
        let guilds = ready?.guilds;
        let channels = ready?.private_channels;
        let relationships = ready?.relationships;
        if (!userId || !guilds || !channels || !relationships) {
            const responses = await Promise.all(
                ["/users/@me", "/users/@me/guilds", "/users/@me/channels", "/users/@me/relationships"].map(url => RestAPI.get(url)),
            );
            if (current !== generation) return;
            userId = responses[0].body.id;
            guilds = responses[1].body;
            channels = responses[2].body;
            relationships = responses[3].body;
        }
        if (!userId || !guilds || !channels || !relationships) return;
        const [oldGuilds, oldGroups, oldFriends] = await DataStore.getMany([
            `relationship-notifier-guilds-${userId}`,
            `relationship-notifier-groups-${userId}`,
            `relationship-notifier-friends-${userId}`,
        ]);
        if (current !== generation) return;
        me = userId;
        const legacy = oldGuilds && oldGroups && oldFriends ? undefined : Storage.get<Lists | undefined>(me);
        guildIcons.clear();
        groupIcons.clear();
        lists = { guilds: {}, groups: {}, friends: {}, requests: {} };
        const users = new Map(ready?.users?.map(u => [u.id, u]));
        for (const g of guilds) {
            const old = oldGuilds?.get(g.id);
            const name = g.properties?.name ?? g.name ?? old?.name ?? legacy?.guilds[g.id];
            if (!name) continue;
            lists.guilds[g.id] = name;
            const icon = g.properties?.icon ?? g.icon;
            if (icon) guildIcons.set(g.id, `https://cdn.discordapp.com/icons/${g.id}/${icon}.png`);
            else if (g.unavailable && old?.iconURL) guildIcons.set(g.id, old.iconURL);
        }
        for (const ch of channels) {
            if (ch.type !== 3) continue;
            lists.groups[ch.id] = groupName(ch, users);
            if (ch.icon) groupIcons.set(ch.id, `https://cdn.discordapp.com/channel-icons/${ch.id}/${ch.icon}.png`);
        }
        for (const rel of relationships) {
            track({ ...rel, user: rel.user ?? users.get(rel.id) });
        }
        save();
        if (!settings.store.offlineRemovals) return;

        if (settings.store.groups) {
            const previous = oldGroups ?? Object.entries(legacy?.groups ?? {}).map(([id, name]) => [id, { name }]);
            for (const [id, group] of previous) {
                if (!(id in lists.groups)) notify(`You are no longer in the group ${group.name}.`, undefined, group.iconURL);
            }
        }
        if (settings.store.servers) {
            const previous = oldGuilds ?? Object.entries(legacy?.guilds ?? {}).map(([id, name]) => [id, { name }]);
            for (const [id, guild] of previous) {
                if (!(id in lists.guilds)) notify(`You are no longer in the server ${guild.name}.`, undefined, guild.iconURL);
            }
        }
        if (settings.store.friends) {
            const removed: string[] = (oldFriends?.friends ?? Object.keys(legacy?.friends ?? {})).filter((id: string) => !(id in lists.friends));
            for (const id of removed) {
                await notifyUser(id, getCachedUser(id)?.username ?? legacy?.friends[id], name => `You are no longer friends with ${name}.`);
                if (current !== generation) return;
            }
        }
        if (settings.store.friendRequestCancels) {
            const kept = new Set(relationships.filter(r => [1, 2, 3, 4].includes(r.type)).map(r => r.id));
            for (const id of oldFriends?.requests ?? Object.keys(legacy?.requests ?? {})) {
                if (kept.has(id)) continue;
                await notifyUser(id, getCachedUser(id)?.username ?? legacy?.requests[id], name => `Friend request from ${name} has been revoked.`);
                if (current !== generation) return;
            }
        }
    } catch (e) {
        log.warn(`could not load your servers, groups and friends: ${e instanceof Error ? e.message : e}`);
    }
}

definePlugin({
    name: "RelationshipNotifier",
    description: "Notifies you when a friend, group chat, or server removes you, or when your server roles change.",
    authors: [Devs.nick],
    isVencord: true,
    tags: ["Friends", "Notifications"],
    settings,
    start() {
        active = true;
        initialCheck = setTimeout(syncAndRunChecks, 5000);
    },
    stop() {
        active = false;
        generation++;
        clearTimeout(initialCheck);
        initialCheck = undefined;
        guildRoles.clear();
        selfChangedRoles.clear();
        clearAccount();
    },
    onBeforeRestRequest(request) {
        const member = /\/guilds\/(\d+)\/members\/(\d+|@me)(?:\/roles\/(\d+))?(?:\?|$)/.exec(request.url);
        if (member && (member[2] === "@me" || member[2] === me)) {
            const [, guildId, , roleId] = member;
            const previous = guildRoles.get(guildId);
            if (!previous) return;
            if (roleId) {
                const method = previous.includes(roleId) ? "DELETE" : "PUT";
                if (request.method === method) selfChangedRoles.add(`${guildId}:${roleId}`);
            } else if (request.method === "PATCH" && Array.isArray(request.body?.roles)) {
                for (const id of roleChanges(previous, request.body.roles).flat()) selfChangedRoles.add(`${guildId}:${id}`);
            }
            return;
        }
        if (request.method !== "DELETE") return;
        const match = /(?:^|\/api\/v\d+)\/(?:users\/@me\/(?:relationships|guilds)|channels)\/(\d+)(?:\?|$)/.exec(request.url);
        const id = match?.[1];
        if (!id) return;
        selfRemoved.add(id);
        const prev = selfRemovedTimers.get(id);
        if (prev !== undefined) clearTimeout(prev);
        selfRemovedTimers.set(id, setTimeout(() => {
            selfRemoved.delete(id);
            selfRemovedTimers.delete(id);
        }, 10000));
    },
    gateway: {
        READY(data: Ready) {
            clearTimeout(initialCheck);
            initialCheck = undefined;
            if (me !== data.user?.id) clearAccount();
            guildRoles.clear();
            selfChangedRoles.clear();
            data?.guilds?.forEach((guild, i) => {
                const roles = ownRoles(data.merged_members?.[i], data.user?.id) ?? ownRoles(guild.members, data.user?.id);
                if (roles) guildRoles.set(guild.id, roles);
            });
            void syncAndRunChecks(data);
        },
        GUILD_MEMBER_UPDATE({ guild_id, user, roles }: { guild_id: string; user: { id: string; }; roles: string[]; }) {
            if (user?.id !== me || !Array.isArray(roles)) return;
            const previous = guildRoles.get(guild_id);
            guildRoles.set(guild_id, roles.map(String));
            save();
            const name = lists.guilds[guild_id];
            if (!previous || name == null) return;
            const [removed, added] = roleChanges(previous, roles).map(ids =>
                ids.filter(id => !selfChangedRoles.delete(`${guild_id}:${id}`))
            );
            if (!removed.length && !added.length) return;
            const guildRolesList: { id: string; name: string; }[] = GuildStore.getGuild(guild_id)?.roles ?? [];
            const names = new Map(guildRolesList.map(role => [role.id, role.name]));
            for (const [ids, enabled, action] of [
                [removed, settings.store.roles, "lost"],
                [added, settings.store.addedRoles, "were given"],
            ] as const) {
                if (!enabled || !ids.length) continue;
                const labels = ids.map(id => `"${names.get(id) ?? id}"`);
                const count = ids.length === 1 ? "1 role" : `${ids.length} roles`;
                notify(`You ${action} ${count} in ${name}: ${labels.join(", ")}`, undefined, guildIcons.get(guild_id));
            }
        },
        GUILD_CREATE(guild: Guild) {
            const name = guild.properties?.name ?? guild.name;
            if (guild.unavailable || !name) return;
            lists.guilds[guild.id] = name;
            const roles = ownRoles(guild.members, me);
            if (roles) guildRoles.set(guild.id, roles);
            const icon = guild.properties?.icon ?? guild.icon;
            if (icon) guildIcons.set(guild.id, `https://cdn.discordapp.com/icons/${guild.id}/${icon}.png`);
            save();
        },
        GUILD_UPDATE(guild: { id: string; name?: string; icon?: string | null; }) {
            if (!guild?.id || !(guild.id in lists.guilds) || (!guild.name && guild.icon === undefined)) return;
            if (guild.name) lists.guilds[guild.id] = guild.name;
            if (guild.icon) guildIcons.set(guild.id, `https://cdn.discordapp.com/icons/${guild.id}/${guild.icon}.png`);
            else if (guild.icon === null) guildIcons.delete(guild.id);
            save();
        },
        GUILD_DELETE({ id, unavailable }: { id: string; unavailable?: boolean; }) {
            const name = lists.guilds[id];
            if (unavailable || name == null) return;
            const icon = guildIcons.get(id);
            delete lists.guilds[id];
            guildIcons.delete(id);
            guildRoles.delete(id);
            save();
            if (!consumeSelfRemoved(id) && settings.store.servers) notify(`You were removed from the server ${name}.`, undefined, icon);
        },
        CHANNEL_CREATE(channel: Group) {
            if (channel.type !== 3) return;
            lists.groups[channel.id] = groupName(channel);
            if (channel.icon) groupIcons.set(channel.id, `https://cdn.discordapp.com/channel-icons/${channel.id}/${channel.icon}.png`);
            save();
        },
        CHANNEL_UPDATE(channel: Group) {
            refreshGroup(channel.id, channel);
        },
        CHANNEL_DELETE({ id, type }: Group) {
            if (type === 3) leftGroup(id);
        },
        CHANNEL_RECIPIENT_ADD({ channel_id }: { channel_id: string; }) {
            refreshGroup(channel_id);
        },
        CHANNEL_RECIPIENT_REMOVE({ channel_id, user }: { channel_id: string; user: { id: string; }; }) {
            if (user.id === me) leftGroup(channel_id);
            else refreshGroup(channel_id);
        },
        RELATIONSHIP_ADD(relationship: Relationship) {
            track(relationship);
            save();
        },
        RELATIONSHIP_UPDATE(relationship: Relationship) {
            if (relationship.type == null) return;
            track(relationship);
            save();
        },
        RELATIONSHIP_REMOVE({ id, type }: Relationship) {
            const wasFriend = Object.hasOwn(lists.friends, id);
            const wasIncoming = Object.hasOwn(lists.requests, id);
            const name = lists.friends[id] || lists.requests[id] || getCachedUser(id)?.username;
            delete lists.friends[id];
            delete lists.requests[id];
            save();
            if (consumeSelfRemoved(id)) return;
            if ((type === 1 || wasFriend) && settings.store.friends) void notifyUser(id, name, name => `${name} removed you as a friend.`);
            else if ((type === 3 || wasIncoming) && settings.store.friendRequestCancels) void notifyUser(id, name, name => `A friend request from ${name} has been removed.`);
        },
    },
});

import { refreshMessageAccessories } from "@api/MessageAccessories";
import { ChannelStore, PermissionStore, UserStore } from "@api/Stores";
import { PermissionsBits } from "@utils/constants";
import { memberEvents } from "@utils/memberEvents";

interface LinkTarget {
    channelId: string;
    parentId?: string;
    recipientId?: string;
    guildId?: string;
    sources: Set<string>;
}

export function linkedChannelEvents(targets: Map<string, LinkTarget>) {
    function refresh({ id }: { id?: string }, event = "", recipients?: Set<string>) {
        if (!id && !recipients?.size) return;
        const sources = new Set<string>();
        for (const [key, target] of targets) {
            const channelChanged = id && (target.channelId === id || target.guildId === id || target.parentId === id);
            if (!channelChanged && !(target.recipientId && recipients?.has(target.recipientId))) continue;
            if (event.endsWith("_DELETE")) targets.delete(key);
            for (const source of target.sources) sources.add(source);
        }
        for (const source of sources) refreshMessageAccessories(source);
    }

    function refreshGuild({ guild_id }: { guild_id: string }) {
        refresh({ id: guild_id });
    }

    return {
        ...memberEvents((guildId, members) => {
            if (!targets.size) return;
            const self = UserStore.getCurrentUser()?.id;
            const ids = new Set<string>(members.map(member => member?.user?.id ?? member?.user_id));
            refresh({ id: self && ids.has(self) ? guildId : undefined }, "", ids);
        }),
        CHANNEL_UPDATE: refresh,
        CHANNEL_DELETE: refresh,
        THREAD_UPDATE: refresh,
        THREAD_LIST_SYNC: refreshGuild,
        THREAD_DELETE: refresh,
        GUILD_CREATE: refresh,
        GUILD_UPDATE: refresh,
        GUILD_DELETE: refresh,
        GUILD_ROLE_CREATE: refreshGuild,
        GUILD_ROLE_UPDATE: refreshGuild,
        GUILD_ROLE_DELETE: refreshGuild,
    };
}

export function linkedChannel(channelId: string) {
    const channel = ChannelStore.getChannel(channelId);
    if (!channel) return;
    if (channel.type === 1 || channel.type === 3 || PermissionStore.can(PermissionsBits.VIEW_CHANNEL, channel)) return channel;
}

export function messageLinks(content: string, ancestors: readonly string[] = []) {
    const links = new Map<string, string>();
    if (!content.includes("/channels/")) return links;
    const text = content.replace(/\|\|[\s\S]*?(?:\|\||$)|\x60{3}[\s\S]*?(?:\x60{3}|$)|\x60{2}[^\n]*?\x60{2}|\x60[^\x60\n]*\x60/g, " ");
    for (const [, channelId, messageId] of text.matchAll(/(?<![<\\])https?:\/\/(?:\w+\.)?discord(?:app)?\.com\/channels\/(?:\d{17,20}|@me)\/(\d{17,20})\/(\d{17,20})\b/g)) {
        if (!ancestors.includes(messageId) && !links.has(messageId)) links.set(messageId, channelId);
        if (links.size === 5) break;
    }
    return links;
}

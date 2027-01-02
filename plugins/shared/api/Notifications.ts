import { defaultAvatarIndex } from "@utils/mentionAccessory";

export const showNotification = equicord.notifications.show.bind(equicord.notifications);
export const openNotificationLog = equicord.notifications.openLog.bind(equicord.notifications);
export const getNotificationLog = equicord.notifications.getLog.bind(equicord.notifications);
export const deleteNotification = equicord.notifications.delete.bind(equicord.notifications);
export const clearNotificationLog = equicord.notifications.clear.bind(equicord.notifications);

export function notificationAvatar(user: Record<string, any>): string {
    return user.avatar
        ? `https://cdn.discordapp.com/avatars/${user.id}/${user.avatar}.png?size=128`
        : `https://cdn.discordapp.com/embed/avatars/${defaultAvatarIndex(user.id, user.discriminator)}.png`;
}

export function* channelOverrides(overrides: Record<string, any>): Generator<[string, Record<string, any>]> {
    for (const [key, entry] of Object.entries(overrides)) {
        const id = Array.isArray(overrides) ? entry?.channel_id : key;
        if (typeof id === "string" && entry && typeof entry === "object") yield [id, entry];
    }
}

export function mutedUntil(entry: Record<string, any>, previous = 0): number {
    if (entry.muted === undefined && entry.mute_config === undefined) return previous;
    if (!(entry.muted ?? previous)) return 0;
    const end = Date.parse(entry.mute_config?.end_time);
    return Number.isNaN(end) ? Infinity : end;
}

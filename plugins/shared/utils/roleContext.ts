import { RestAPI } from "@api/RestAPI";
import { Settings } from "@api/Settings";
import { UserStore } from "@api/Stores";
import { memberRoleEvents, memberRoles } from "@utils/memberRoles";
import { openModal } from "@utils/modal";
import { openExternal } from "@utils/native";

const nicknames = new Map<string, string | null>();
export const roleContextEvents = memberRoleEvents(undefined, undefined, nicknames);

export function memberNickname(guildId: string, userId: string, cached?: string) {
    const key = guildId + ":" + userId;
    return nicknames.has(key) ? nicknames.get(key) : cached;
}

export function roleMemberName(guildId: string, userId: string, member: Record<string, any>) {
    const nick = memberNickname(guildId, userId, member?.nick);
    if (nick) return nick;
    const user = UserStore.getUser(userId);
    return user?.global_name || user?.username || member?.user?.global_name || member?.user?.username || userId;
}

export function clearRoleMembers() {
    memberRoles.clear();
    nicknames.clear();
}

export function formatRoleColor(role: Record<string, any>): string | null {
    const num = Number(role.color || role.colors?.primary_color || 0);
    if (!Number.isFinite(num) || num <= 0) return null;
    return `#${(num & 0xffffff).toString(16).padStart(6, "0")}`;
}

export function viewRoleIcon(role: Record<string, any>, media: boolean) {
    const format = Settings.plugins.BetterRoleContext?.roleIconFileFormat ?? "png";
    const url = `https://cdn.discordapp.com/role-icons/${role.id}/${role.icon}.${format}`;
    openModal({
        body: { type: "image", src: media ? url.replace("cdn.discordapp.com", "media.discordapp.net") : url, width: 128, height: 128 },
        footer: [{ label: "Open in Browser", variant: "secondary", action: "open" }],
        onAction: action => action === "open" && openExternal?.(url),
    });
}

export async function getRoleMemberIds(guildId: string, roleId: string) {
    try {
        const res = await RestAPI.get<string[]>({ url: `/guilds/${guildId}/roles/${roleId}/member-ids` });
        if (res.ok && Array.isArray(res.body) && res.body.every(id => typeof id === "string" && id)) {
            return new Set(res.body);
        }
    } catch {}
}

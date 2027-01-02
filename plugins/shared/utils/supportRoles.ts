import { refreshMessageAccessories } from "@api/MessageAccessories";
import { memberEvents } from "@utils/memberEvents";

export const GUILD_ID = "1173279886065029291";
export const SUPPORT_CHANNEL_ID = "1297590739911573585";
export const HELPER_ROLE_ID = "1509542478905213088";

export const supportRoles = new Map<string, { helper?: boolean; rendered?: boolean; }>();

export function supportMember(id: string) {
    const member = supportRoles.get(id) ?? {};
    supportRoles.delete(id);
    supportRoles.set(id, member);
    if (supportRoles.size > 4096) supportRoles.delete(supportRoles.keys().next().value!);
    return member;
}

export const supportEvents = {
    ...memberEvents((guildId, members) => {
        if (guildId !== GUILD_ID) return;
        let refresh = false;
        for (const member of members) {
            const id = member?.user?.id ?? member?.user_id;
            if (!id || !Array.isArray(member.roles)) continue;
            const helper = member.roles.includes(HELPER_ROLE_ID);
            const current = supportMember(id);
            if (current.helper === helper) continue;
            current.helper = helper;
            if (current.rendered) refresh = true;
        }
        if (refresh) refreshMessageAccessories();
    }),
    GUILD_DELETE({ id }: { id: string; }) {
        if (id === GUILD_ID) supportRoles.clear();
    },
};

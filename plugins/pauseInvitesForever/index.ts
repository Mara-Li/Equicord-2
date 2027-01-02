import { addContextMenuItem } from "@api/ContextMenu";
import { RestAPI } from "@api/RestAPI";
import { GuildStore, PermissionStore } from "@api/Stores";
import { Devs, PermissionsBits } from "@utils/constants";
import { showToast } from "@utils/native";
import definePlugin from "@utils/types";

let removeMenu: (() => void) | null = null;

function isPaused(guildId: string): boolean {
    return Boolean(GuildStore.getGuild(guildId)?.features?.includes("INVITES_DISABLED"));
}

function canPause(guildId: string | undefined): guildId is string {
    return guildId !== undefined && PermissionStore.can(PermissionsBits.MANAGE_ROLES, GuildStore.getGuild(guildId));
}

function setInvitesPaused(guildId: string, pause: boolean): void {
    const features = new Set<string>(GuildStore.getGuild(guildId)?.features);
    if (pause) features.add("INVITES_DISABLED");
    else features.delete("INVITES_DISABLED");
    RestAPI.patch({ url: `/guilds/${guildId}`, body: { features: [...features] } })
        .then(() => showToast?.(pause ? "Paused invites indefinitely." : "Resumed invites.", "success"))
        .catch(() => showToast?.("Failed to update guild invite pause state.", "danger"));
}

definePlugin({
    name: "PauseInvitesForever",
    description: "Brings back the option to pause invites indefinitely that stupit Discord removed.",
    authors: [Devs.Dolfies, Devs.amia],
    isVencord: true,
    tags: ["Servers"],

    start() {
        removeMenu = addContextMenuItem("guild-context", {
            id: "vc-pause-invites-forever",
            label: "Pause Invites Forever",
            icon: "icons/Pause.svg",
            render({ guildId }) {
                if (!canPause(guildId)) return null;
                return { label: isPaused(guildId) ? "Resume Invites" : "Pause Invites Forever" };
            },
            onClick({ guildId }) {
                if (canPause(guildId)) setInvitesPaused(guildId, !isPaused(guildId));
            },
        });
    },

    stop() {
        removeMenu?.();
        removeMenu = null;
    },
});

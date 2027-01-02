import { addContextMenuItem, NavContextMenuPatchCallback } from "@api/ContextMenu";
import { RestAPI } from "@api/RestAPI";
import { GuildStore } from "@api/Stores";
import { getLegacyUserSetting, getUserSettingLazy } from "@api/UserSettings";
import { EquicordDevs } from "@utils/constants";
import { showToast } from "@utils/native";
import definePlugin from "@utils/types";

interface FolderEntry {
    id?: { value: string; } | string | number;
    name?: { value: string; } | string;
    guildIds?: string[];
    guild_ids?: string[];
}

interface GuildNotifState {
    muted: boolean;
    message_notifications: number;
    suppress_everyone: boolean;
    suppress_roles: boolean;
}

const enum UserNotificationSetting {
    ALL_MESSAGES = 0,
    ONLY_MENTIONS = 1,
    NO_MESSAGES = 2,
    SERVER_DEFAULT = 3,
}

const NOTIFICATION_LABELS: Record<number, string> = {
    [UserNotificationSetting.ALL_MESSAGES]: "All Messages",
    [UserNotificationSetting.ONLY_MENTIONS]: "Only @mentions",
    [UserNotificationSetting.NO_MESSAGES]: "Nothing",
};

const guildSettings = new Map<string, GuildNotifState>();
const removeItems: (() => void)[] = [];
const muteActions = [
    { id: "vc-folderNotifications-muteFolder", label: "Mute Folder", muted: true },
    { id: "vc-folderNotifications-unmuteFolder", label: "Unmute Folder", muted: false },
];
let generation = 0;

function getState(guildId: string): GuildNotifState {
    const state = guildSettings.get(guildId) ?? {
        muted: false,
        message_notifications: UserNotificationSetting.SERVER_DEFAULT,
        suppress_everyone: false,
        suppress_roles: false,
    };
    if (state.message_notifications !== UserNotificationSetting.SERVER_DEFAULT) return state;
    return {
        ...state,
        message_notifications: GuildStore.getGuild(guildId)?.default_message_notifications ?? UserNotificationSetting.ONLY_MENTIONS,
    };
}

function ingestEntry(entry: Record<string, any> | undefined): void {
    if (!entry || typeof entry !== "object" || !entry.guild_id) return;
    const id = String(entry.guild_id);
    const prev = getState(id);
    guildSettings.set(id, {
        muted: typeof entry.muted === "boolean" ? entry.muted : prev.muted,
        message_notifications: typeof entry.message_notifications === "number" ? entry.message_notifications : guildSettings.get(id)?.message_notifications ?? UserNotificationSetting.SERVER_DEFAULT,
        suppress_everyone: typeof entry.suppress_everyone === "boolean" ? entry.suppress_everyone : prev.suppress_everyone,
        suppress_roles: typeof entry.suppress_roles === "boolean" ? entry.suppress_roles : prev.suppress_roles,
    });
}

function findFolder({ guildId, folderId }: { guildId?: string; folderId?: string; }) {
    const proto = getUserSettingLazy<FolderEntry[]>("guildFolders", "folders").getSetting();
    const folders = proto?.length ? proto : getLegacyUserSetting<FolderEntry[]>("guild_folders", []);
    if (!Array.isArray(folders)) return null;
    for (const folder of folders) {
        const ids = (folder?.guildIds ?? folder?.guild_ids ?? []).map(String);
        const rawId = typeof folder?.id === "object" ? folder.id?.value : folder?.id;
        if (rawId == null || !/^-?\d+$/.test(String(rawId))) continue;
        const id = BigInt.asUintN(64, BigInt(rawId)).toString();
        if (id === "0" || (folderId ? id !== folderId : !guildId || !ids.includes(guildId))) continue;
        const rawName = typeof folder?.name === "object" ? folder.name?.value : folder?.name;
        return {
            id,
            name: typeof rawName === "string" && rawName.trim() ? rawName.trim() : "1 folder",
            guildIds: ids,
        };
    }
    return null;
}

async function patchGuilds(session: number, folderId: string, event: Equicord.UiClickEvent, patch: Partial<GuildNotifState>): Promise<void> {
    if (session !== generation || (event.target === "folder-context" && event.folderId !== folderId)) return;
    const folder = findFolder({ folderId });
    if (!folder || (event.target === "guild-context" && event.guildId && !folder.guildIds.includes(event.guildId))) return;
    let changed = 0;
    for (const guildId of new Set(folder.guildIds)) {
        if (session !== generation) return;
        const current = getState(guildId);
        if (Object.entries(patch).every(([key, value]) => current[key as keyof GuildNotifState] === value)) continue;
        try {
            await RestAPI.patch({ url: `/users/@me/guilds/${guildId}/settings`, body: patch });
            if (session !== generation) return;
            ingestEntry({ guild_id: guildId, ...patch });
            changed++;
        } catch {
            if (session !== generation) return;
        }
    }
    const label = patch.muted != null ? patch.muted ? "Muted" : "Unmuted"
        : patch.message_notifications != null ? "Updated notification settings for" : "Updated suppression settings for";
    showToast?.(`${label} ${changed} servers in ${folder.name}`, changed > 0 ? "success" : "info");
}

function muteRow(folder: ReturnType<typeof findFolder>, muted: boolean) {
    if (!folder?.guildIds.some(id => getState(id).muted !== muted)) return null;
    const session = generation;
    const folderId = folder.id;
    return {
        onClick(event: Equicord.UiClickEvent) {
            void patchGuilds(session, folderId, event, { muted });
        },
    };
}

function notificationRow(folder: ReturnType<typeof findFolder>, title = "Notification Settings"): Equicord.ContextMenuPatch | null {
    if (!folder?.guildIds.length) return null;
    const session = generation;
    const states = folder.guildIds.map(getState);
    const level = states[0].message_notifications;
    const common = states.every(state => state.message_notifications === level) ? level : undefined;
    const everyone = states.every(state => state.suppress_everyone);
    const roles = states.every(state => state.suppress_roles);
    const folderId = folder.id;

    return {
        label: `${title} (${common === undefined ? "Mixed" : NOTIFICATION_LABELS[common] ?? "Mixed"})`,
        children: [
            ...["allMessages", "onlyMentions", "nothing"].map((id, value) => ({
                id: `vc-folderNotifications-${id}`,
                label: NOTIFICATION_LABELS[value],
                radio: true,
                checked: common === value,
                onClick: (event: Equicord.UiClickEvent) => void patchGuilds(session, folderId, event, { message_notifications: value }),
            })),
            { type: "separator" },
            {
                id: "vc-folderNotifications-suppressEveryone",
                label: "Suppress @everyone and @here",
                checked: everyone,
                onClick: event => void patchGuilds(session, folderId, event, { suppress_everyone: !everyone }),
            },
            {
                id: "vc-folderNotifications-suppressRoleMentions",
                label: "Suppress @role mentions",
                checked: roles,
                onClick: event => void patchGuilds(session, folderId, event, { suppress_roles: !roles }),
            },
        ],
    };
}

const settingsId = "vc-folderNotifications-notificationSettings";

const notificationSettingsContext: NavContextMenuPatchCallback = (children, { guildId }) => {
    if (!guildId) return;
    const folder = findFolder({ guildId });
    const settings = notificationRow(folder, "Folder Notifications");
    if (!settings) return;
    const group: Equicord.ContextMenuRow[] = [];
    for (const { id, label, muted } of muteActions) {
        const row = muteRow(folder, muted);
        if (row) group.push({ id, label, ...row });
    }
    group.push({ id: settingsId, ...settings });
    children.push(group);
};

definePlugin({
    name: "FolderNotificationSettings",
    description: "Adds notification settings to folders for bulk changes",
    tags: ["Servers", "Utility"],
    authors: [EquicordDevs.rusk],

    contextMenus: {
        "guild-context": notificationSettingsContext,
    },

    start() {
        GuildStore.getGuildSettings().forEach(ingestEntry);
        for (const { id, label, muted } of muteActions) {
            removeItems.push(addContextMenuItem("folder-context", {
                id,
                label,
                render: ({ folderId }) => folderId ? muteRow(findFolder({ folderId }), muted) : null,
            }));
        }
        removeItems.push(addContextMenuItem("folder-context", {
            id: settingsId,
            label: "Notification Settings",
            render: ({ folderId }) => folderId ? notificationRow(findFolder({ folderId })) : null,
        }));
    },

    gateway: {
        READY(data: Record<string, any>) {
            generation++;
            guildSettings.clear();
            const settings = data?.user_guild_settings;
            const entries = Array.isArray(settings) ? settings : settings?.entries;
            if (Array.isArray(entries)) {
                for (const entry of entries) ingestEntry(entry);
            }
        },
        USER_GUILD_SETTINGS_UPDATE(data: Record<string, any>) {
            ingestEntry(data);
        },
    },

    stop() {
        generation++;
        for (const remove of removeItems.splice(0)) remove();
        guildSettings.clear();
    },
});

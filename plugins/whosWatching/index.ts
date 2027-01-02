import { definePluginSettings } from "@api/Settings";
import { GuildStore, RelationshipStore, UserStore } from "@api/Stores";
import { addUserAreaButton, updateUserAreaButton } from "@api/UserArea";
import { Devs, EquicordDevs } from "@utils/constants";
import { memberEvents } from "@utils/memberEvents";
import { avatarUrlFor } from "@utils/mentionAccessory";
import { openModal } from "@utils/modal";
import { openUserProfile } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    showPanel: {
        description: "Show the spectator count in the user area alongside the viewer list shortcut.",
        type: OptionType.BOOLEAN,
        default: true,
        onChange: refresh,
    },
});

interface Stream {
    stream_key: string;
    viewer_ids?: string[];
}

const button = "stream-viewers";
let removeButton: (() => void) | undefined;
let panel: Equicord.CustomModalHandle | undefined;
let streamKey = "";
let viewers: string[] = [];
const avatarChanges = new Map<string, string | null>();

function spectators() {
    return viewers.flatMap(id => {
        const user = UserStore.getUser(id);
        if (!user) return [];
        const name = RelationshipStore.getRelationship(id)?.nickname || user.global_name || user.username;
        return [{ id, name }];
    });
}

function render(): Equicord.UiNode {
    if (!viewers.length) return { type: "text", text: "No spectators", color: "muted" };
    const users = spectators();
    const guildId = streamKey.startsWith("guild:") ? streamKey.split(":")[1] : undefined;
    const avatars = new Map<string, string>();
    if (guildId) {
        for (const member of GuildStore.getGuild(guildId)?.members ?? []) {
            const id = member?.user?.id ?? member?.user_id;
            if (id && member.avatar) avatars.set(id, member.avatar);
        }
        for (const [id, avatar] of avatarChanges) {
            if (avatar) avatars.set(id, avatar);
            else avatars.delete(id);
        }
    }
    const missing = viewers.length - users.length;
    return {
        type: "scroll", id: button, maxHeight: 360, gap: 6,
        children: [
            { type: "text", text: `Spectators (${viewers.length})` },
            ...users.map(({ id, name }): Equicord.UiNode => ({
                type: "row", gap: 6, action: id, hover: true, children: [
                    {
                        type: "avatar", userId: id, name, size: 28,
                        src: avatars.has(id) ? avatarUrlFor(id, { member: { avatar: avatars.get(id) } }, guildId).url : undefined,
                    },
                    { type: "text", text: name },
                ],
            })),
            ...(missing ? [{ type: "text" as const, text: "+" + missing, color: "muted" }] : []),
        ],
    };
}

function openViewers() {
    if (panel || !streamKey) return;
    const modal = openModal({
        title: "Stream Spectators",
        body: render(),
        onAction(id) {
            if (viewers.includes(id)) openUserProfile?.(id);
        },
        onClose() {
            if (panel === modal) panel = undefined;
        },
    });
    if (modal.native) panel = modal;
}

function refresh() {
    if (!streamKey) return;
    const names = spectators().map(user => user.name);
    if (names.length < viewers.length) names.push("+" + (viewers.length - names.length));
    const meta = {
        label: String(viewers.length), showLabel: settings.store.showPanel,
        icon: "icons/Eye.svg", tooltip: viewers.length ? [`Spectators (${viewers.length})`, ...names].join("\n") : "No spectators",
        onClick: openViewers,
    };
    if (removeButton) updateUserAreaButton(button, meta);
    else removeButton = addUserAreaButton(button, meta);
    panel?.update({ body: render() });
}

function clear() {
    streamKey = "";
    viewers = [];
    avatarChanges.clear();
    removeButton?.();
    removeButton = undefined;
    panel?.close();
    panel = undefined;
}

function update({ stream_key, viewer_ids }: Stream) {
    const self = UserStore.getCurrentUser()?.id;
    if (!self || typeof stream_key !== "string" || stream_key.split(":").at(-1) !== self) return;
    if (streamKey !== stream_key) {
        clear();
        streamKey = stream_key;
    }
    if (Array.isArray(viewer_ids)) {
        const current = new Set(viewer_ids.filter(id => /^\d+$/.test(id) && id !== self));
        viewers = [...current];
    }
    refresh();
}

function refreshRecipients({ recipients }: { recipients?: { id: string }[] }) {
    if (!viewers.length || !Array.isArray(recipients)) return;
    const ids = new Set(viewers);
    if (recipients.some(user => ids.has(user?.id))) refresh();
}

function updateMembers(guildId: string, members: Record<string, any>[]) {
    if (!streamKey) return;
    const ids = new Set(viewers);
    const local = streamKey.startsWith(`guild:${guildId}:`);
    let changed = false;
    for (const member of members) {
        const id = member?.user?.id ?? member?.user_id;
        if (!id) continue;
        if (ids.has(id)) changed = true;
        if (local && (member.avatar === null || typeof member.avatar === "string")) {
            avatarChanges.set(id, member.avatar);
            if (avatarChanges.size > 1000) avatarChanges.delete(avatarChanges.keys().next().value!);
        }
    }
    if (changed) refresh();
}

const members = memberEvents(updateMembers);

definePlugin({
    name: "WhosWatching",
    description: "See who is watching your screen share from the user area.",
    tags: ["Activity"],
    authors: [EquicordDevs.Fres, Devs.thororen],
    settings,
    gateway: {
        READY: clear,
        USER_UPDATE: refresh,
        RELATIONSHIP_ADD: refresh,
        RELATIONSHIP_UPDATE: refresh,
        RELATIONSHIP_REMOVE: refresh,
        CHANNEL_CREATE: refreshRecipients,
        CHANNEL_UPDATE: refreshRecipients,
        CHANNEL_RECIPIENT_ADD({ user }) {
            if (viewers.includes(user?.id)) refresh();
        },
        ...members,
        READY_SUPPLEMENTAL(data) {
            members.READY_SUPPLEMENTAL(data);
            if (data.lazy_private_channels?.length) refresh();
        },
        MESSAGE_CREATE(message) {
            if (!message.member && viewers.includes(message.author?.id)) refresh();
            members.MESSAGE_CREATE(message);
        },
        GUILD_MEMBER_REMOVE(member) {
            updateMembers(member.guild_id, [{ ...member, avatar: null }]);
        },
        GUILD_DELETE({ id, unavailable }) {
            if (!unavailable && streamKey.startsWith(`guild:${id}:`)) clear();
        },
        CHANNEL_DELETE({ id }) {
            if (streamKey && streamKey.split(":").at(-2) === id) clear();
        },
        CALL_DELETE({ channel_id }) {
            if (streamKey.startsWith(`call:${channel_id}:`)) clear();
        },
        STREAM_CREATE: update,
        STREAM_UPDATE: update,
        STREAM_DELETE({ stream_key }: Stream) {
            if (stream_key === streamKey) clear();
        },
        VOICE_STATE_UPDATE({ user_id, channel_id, self_stream, guild_id, member }) {
            if (user_id === UserStore.getCurrentUser()?.id && (!channel_id || self_stream === false)) clear();
            else updateMembers(guild_id, [{ user_id, ...member }]);
        },
    },
    stop: clear,
});

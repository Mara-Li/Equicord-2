import { refreshMemberListDecorators } from "@api/MemberListDecorators";
import { refreshMessageDecorations } from "@api/MessageDecorations";
import { definePluginSettings, Settings } from "@api/Settings";
import { ChannelStore, PermissionStore, UserStore, VoiceStateStore } from "@api/Stores";
import { Devs, EquicordDevs, PermissionsBits } from "@utils/constants";
import { openChannel, selectVoiceChannel, showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    showInUserProfileModal: {
        type: OptionType.BOOLEAN,
        description: "Show a user's Voice Channel indicator in their profile next to the name",
        default: true,
        restartNeeded: true,
    },
    showInMemberList: {
        type: OptionType.BOOLEAN,
        description: "Show a user's Voice Channel indicator in the member and DMs list",
        default: true,
        restartNeeded: true,
    },
    showInMessages: {
        type: OptionType.BOOLEAN,
        description: "Show a user's Voice Channel indicator in messages",
        default: true,
        restartNeeded: true,
    },
});

const clickTimers = new Map<string, number>();
const channels = new Map<string, string>();
const participantNames = new Map<string, string>();
const renderedGuilds = new Set<string>();

function reset() {
    for (const timer of clickTimers.values()) clearTimeout(timer);
    clickTimers.clear();
    renderedGuilds.clear();
    channels.clear();
    participantNames.clear();
}

function hydrate() {
    renderedGuilds.clear();
    channels.clear();
    participantNames.clear();
    for (const voice of VoiceStateStore.getVoiceStates()) {
        if (voice.user_id && voice.channel_id) channels.set(voice.user_id, voice.channel_id);
    }
    refreshRows();
}

function indicator(userId: string) {
    const voice = VoiceStateStore.getVoiceStateForUser(userId);
    const channel = voice?.channel_id && ChannelStore.getChannel(voice.channel_id);
    if (!voice || !channel) return null;
    if (channel.guild_id) renderedGuilds.add(channel.guild_id);
    const dm = channel.type === 1 || channel.type === 3;
    const hidden = !dm && !PermissionStore.can(PermissionsBits.VIEW_CHANNEL, channel);
    if (hidden && !Settings.plugins.ShowHiddenChannels?.enabled) return null;
    const locked = hidden || (!dm && !PermissionStore.can(PermissionsBits.CONNECT, channel));
    const icon = locked ? "VoiceLock"
        : voice.deaf || voice.self_deaf ? "HeadphonesSlash"
        : voice.mute || voice.self_mute ? "MicrophoneSlash"
        : "VoiceNormal";
    const heading = hidden ? `In a hidden ${channel.type === 13 ? "stage" : "voice"} channel` : "In Voice Chat";
    const users = VoiceStateStore.getVoiceStatesForChannel(channel.id)
        .map(state => UserStore.getUser(state.user_id))
        .filter(user => user != null);
    const names = users.map(user => {
        const name = user.global_name || user.username;
        participantNames.set(user.id, name);
        return name;
    }).sort().slice(0, 13).join(", ");
    const overflow = users.length > 13 ? ` +${users.length - 13} more` : "";
    const tooltip = `${heading}\n#${channel.name || channel.id}\nParticipants (${users.length}): ${names}${overflow}`;
    channels.set(userId, channel.id);
    return { icon: `icons/${icon}.svg`, tooltip };
}

function refreshRows(id?: string) {
    if (settings.store.showInMessages) refreshMessageDecorations(id);
    if (settings.store.showInMemberList) refreshMemberListDecorators(id);
}

function participantChanged(user?: { id: string; username?: string; global_name?: string | null }) {
    if (!user?.username) return;
    const channel = channels.get(user.id);
    const name = user.global_name || user.username;
    if (!channel || participantNames.get(user.id) === name) return;
    participantNames.set(user.id, name);
    refreshChannel({ id: channel });
}

function refreshPermissions({ guild_id, id }: { guild_id?: string; id?: string }) {
    const guild = guild_id ?? id;
    if (guild && renderedGuilds.delete(guild)) refreshRows();
}

function participantUpdate({ guild_id, user }: { guild_id?: string; user?: Parameters<typeof participantChanged>[0] }) {
    if (guild_id && user?.id === UserStore.getCurrentUser()?.id) refreshPermissions({ guild_id });
    participantChanged(user);
}

function refreshChannel({ id: channel }: { id: string }, event?: string) {
    for (const [id, current] of channels) {
        if (current !== channel) continue;
        if (event === "CHANNEL_DELETE" || event === "CALL_DELETE") {
            channels.delete(id);
            participantNames.delete(id);
        }
        refreshRows(id);
    }
}

function voiceIcon(userId: string): Equicord.UiNode | null {
    const props = indicator(userId);
    return props && {
        type: "row", action: userId, tooltip: props.tooltip,
        children: [{ type: "icon", icon: props.icon, size: 16 }],
    };
}

function click(userId: string, detail = 1) {
    const id = channels.get(userId);
    if (!id || VoiceStateStore.getVoiceStateForUser(userId)?.channel_id !== id) return;
    const channel = ChannelStore.getChannel(id);
    if (!channel) return;
    const timer = clickTimers.get(id);
    if (timer !== undefined) clearTimeout(timer);
    clickTimers.delete(id);
    if (detail > 1) {
        if (channel.type !== 1 && channel.type !== 3 && !PermissionStore.can(PermissionsBits.CONNECT, channel)) {
            showToast?.("You cannot join the user's Voice Channel", "critical");
            return;
        }
        if (!selectVoiceChannel?.(id)) showToast?.("Could not join the voice channel.", "critical");
        return;
    }
    clickTimers.set(id, setTimeout(() => {
        clickTimers.delete(id);
        openChannel?.(id, channel.guild_id);
    }, 250));
}

definePlugin({
    name: "UserVoiceShow",
    description: "Shows an indicator when a user is in a Voice Channel",
    tags: ["Voice", "Appearance", "Friends"],
    authors: [Devs.Nuckyz, Devs.LordElias, EquicordDevs.omaw],
    isVencord: true,
    settings,

    start: hydrate,
    stop: reset,

    renderNicknameIcon({ userId }) {
        return settings.store.showInUserProfileModal ? voiceIcon(userId) : null;
    },

    renderMessageDecoration({ message }) {
        return settings.store.showInMessages && message.author?.id ? voiceIcon(message.author.id) : null;
    },

    renderMemberListDecorator({ user }) {
        if (!settings.store.showInMemberList || !user) return null;
        const props = indicator(user.id);
        return props && { ...props, onClick: detail => click(user.id, detail) };
    },

    gateway: {
        "equicord:extension-click"({ slot, owner, action, detail }: Equicord.UiClickEvent) {
            if (owner === "UserVoiceShow" && action && (slot === "nickname_icon" || slot === "message_decoration")) click(action, detail);
        },
        READY() {
            reset();
            hydrate();
        },
        READY_SUPPLEMENTAL: hydrate,
        GUILD_CREATE: hydrate,
        GUILD_DELETE: hydrate,
        GUILD_UPDATE: refreshPermissions,
        GUILD_ROLE_CREATE: refreshPermissions,
        GUILD_ROLE_UPDATE: refreshPermissions,
        GUILD_ROLE_DELETE: refreshPermissions,
        CHANNEL_CREATE: refreshChannel,
        CHANNEL_UPDATE: refreshChannel,
        CHANNEL_DELETE: refreshChannel,
        CALL_DELETE({ channel_id }, event) {
            refreshChannel({ id: channel_id }, event);
        },
        PASSIVE_UPDATE_V1: hydrate,
        PASSIVE_UPDATE_V2({ updated_voice_states, removed_voice_states }) {
            if (updated_voice_states?.length || removed_voice_states?.length) hydrate();
        },
        GUILD_MEMBER_ADD: participantUpdate,
        GUILD_MEMBER_UPDATE: participantUpdate,
        GUILD_MEMBER_REMOVE: participantUpdate,
        RELATIONSHIP_ADD: participantUpdate,
        RELATIONSHIP_UPDATE: participantUpdate,
        CHANNEL_RECIPIENT_ADD: participantUpdate,
        GUILD_MEMBERS_CHUNK({ guild_id, members }) {
            const self = UserStore.getCurrentUser()?.id;
            for (const member of members ?? []) {
                if (self && (member.user?.id ?? member.user_id) === self) refreshPermissions({ guild_id });
                participantChanged(member.user);
            }
        },
        MESSAGE_CREATE({ author }) {
            participantChanged(author);
        },
        USER_UPDATE: participantChanged,
        VOICE_STATE_UPDATE({ user_id, channel_id, member }) {
            if (!user_id) return;
            const previous = channels.get(user_id);
            if (channel_id) channels.set(user_id, channel_id);
            else {
                channels.delete(user_id);
                participantNames.delete(user_id);
            }
            refreshRows(user_id);
            if (previous === channel_id) {
                participantChanged(member?.user);
                return;
            }
            for (const [id, channel] of channels) {
                if (id !== user_id && (channel === previous || channel === channel_id)) refreshRows(id);
            }
        },
    },
});

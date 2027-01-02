import { refreshMemberListDecorators } from "@api/MemberListDecorators";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, PermissionStore, UserStore, VoiceStateStore } from "@api/Stores";
import { addUserAreaButton, updateUserAreaButton } from "@api/UserArea";
import { Devs, EquicordDevs, PermissionsBits } from "@utils/constants";
import { memberRoleEvents, memberRoles, updateMember, updateMembers } from "@utils/memberRoles";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    format: {
        type: OptionType.SELECT,
        description: "Compact or human readable format:",
        options: [
            { label: "30:23:00:42", value: "stopwatch", default: true },
            { label: "30d 23h 00m 42s", value: "human" },
        ],
    },
    allCallTimers: {
        type: OptionType.BOOLEAN,
        description: "Add call timer to all users in a server voice channel",
        restartNeeded: true,
        default: false,
    },
    showWithoutHover: {
        type: OptionType.BOOLEAN,
        description: "Always show the timer without needing to hover",
        restartNeeded: true,
        default: false,
    },
    showRoleColor: {
        type: OptionType.BOOLEAN,
        description: "Show the user's role color (if this plugin in enabled)",
        restartNeeded: false,
        default: false,
    },
    trackSelf: {
        type: OptionType.BOOLEAN,
        description: "Also track yourself",
        restartNeeded: false,
        default: false,
    },
    showSeconds: {
        type: OptionType.BOOLEAN,
        description: "Show seconds in the timer",
        restartNeeded: false,
        default: false,
    },
    watchLargeGuilds: {
        type: OptionType.BOOLEAN,
        description: "Track users in large guilds. This may cause lag if you're in a lot of large guilds with active voice users. Tested with up to 2000 active voice users with no issues.",
        restartNeeded: true,
        default: false,
    },
    showInHoverCard: {
        type: OptionType.BOOLEAN,
        description: "Show how long a user has been connected when hovering over them in a voice channel",
        default: true,
        restartNeeded: true,
    },
});

const buttonId = "call-timer";
let removeButton: (() => void) | undefined;
let tick: number | undefined;
let lastLabel = "";
const rendered = new Map<string, { channel: string; start: number; text: string; }>();

function duration(start: number, seconds: boolean): string {
    const elapsed = Math.max(0, Math.floor((Date.now() - start) / 1000));
    const values = [Math.floor(elapsed / 86400), Math.floor(elapsed / 3600) % 24, Math.floor(elapsed / 60) % 60, elapsed % 60];
    const human = settings.store.format === "human";
    const first = values[0] ? 0 : values[1] || !seconds ? 1 : human && !values[2] ? 3 : 2;
    return values.slice(first, seconds ? 4 : 3).map((value, i) => {
        if (human) return value + "dhms"[first + i];
        return first + i === 0 ? String(value) : String(value).padStart(2, "0");
    }).join(human ? " " : ":");
}

function visibleSession(userId: string) {
    const state = VoiceStateStore.getVoiceStateForUser(userId);
    if (typeof state?.observed_since !== "number") return;
    if (userId !== UserStore.getCurrentUser()?.id) {
        const channel = ChannelStore.getChannel(state.channel_id);
        if (!channel || (channel.type !== 1 && channel.type !== 3 && !PermissionStore.can(PermissionsBits.VIEW_CHANNEL, channel))) return;
    }
    const exact = connectedAt(state.connected_at);
    return { state, start: exact ?? state.observed_since, exact: !!exact };
}

function clearButton() {
    removeButton?.();
    removeButton = undefined;
    lastLabel = "";
}

let readySelf: string | undefined;
let session: { channel: string; guild?: string; start: number; exact: boolean } | null | undefined;

function connectedAt(value?: number) {
    if (!value || value < 0) return;
    const time = value < 1e12 ? value * 1000 : value;
    if (time <= Date.now()) return time;
}

function updateSession(channel?: string, connected?: number, guild?: string) {
    const time = connectedAt(connected);
    if (!channel) session = null;
    else if (time || session?.channel !== channel) session = { channel, guild, start: time ?? Date.now(), exact: !!time };
    refreshSelf();
}

function refreshSelf() {
    const id = readySelf ?? UserStore.getCurrentUser()?.id;
    if (session === null) return clearButton();
    const state = !session && id ? VoiceStateStore.getVoiceStateForUser(id) : undefined;
    const connected = connectedAt(state?.connected_at);
    const start = session?.start ?? connected ?? state?.observed_since;
    if (!start) return clearButton();
    const label = (session?.exact || connected ? "" : "≥") + duration(start, true);
    if (label === lastLabel) return;
    lastLabel = label;
    const meta = { node: { type: "text" as const, text: label, size: 12 }, label, showLabel: true, tooltip: "In voice " + label };
    if (removeButton) updateUserAreaButton(buttonId, meta);
    else removeButton = addUserAreaButton(buttonId, meta);
}

const roleEvents = memberRoleEvents(refreshMemberListDecorators);

function refreshGuild(data: Record<string, any>, event: string) {
    roleEvents[event](data, event);
    if (data.id) refreshConnection(data.id);
}

function passiveUpdate(data: Record<string, any>, event: string) {
    if (!data.guild_id) return;
    const snapshot = event === "PASSIVE_UPDATE_V1";
    const voices = snapshot ? data.voice_states : data.updated_voice_states;
    const rolesChanged = updateMembers(data.guild_id, snapshot ? data.members : data.updated_members, voices);
    const voiceChanged = snapshot || voices?.length || data.removed_voice_states?.length;
    if (settings.store.allCallTimers && (rolesChanged || voiceChanged)) refreshMemberListDecorators();
    if (voiceChanged) refreshConnection(data.guild_id);
}

function refreshConnection(guildId: string) {
    if (session && !session.guild) return;
    const id = readySelf ?? UserStore.getCurrentUser()?.id;
    if (!id) return;
    if (session !== undefined && session?.guild !== guildId && VoiceStateStore.getVoiceStateForUser(id)?.guild_id !== guildId) return;
    session = undefined;
    refreshSelf();
}

function endChannel(channel: string) {
    if (session?.channel === channel) updateSession();
    else if (session === undefined) refreshSelf();
    for (const [id, timer] of rendered) {
        if (timer.channel !== channel) continue;
        rendered.delete(id);
        refreshMemberListDecorators(id);
    }
}

function refreshTimers() {
    refreshSelf();
    for (const [id, previous] of rendered) {
        if (previous.text === duration(previous.start, settings.store.showSeconds)) continue;
        rendered.delete(id);
        refreshMemberListDecorators(id);
    }
}

function renderTimer({ type, user, guildId }: Equicord.DecoratorProps) {
    if (!settings.store.allCallTimers || !user?.id) return null;
    if (!settings.store.trackSelf && user.id === UserStore.getCurrentUser()?.id) return null;
    const voice = visibleSession(user.id);
    if (!voice) return null;
    const { state, start, exact } = voice;
    const text = duration(start, settings.store.showSeconds);
    rendered.set(user.id, { channel: state.channel_id, start, text });
    const tooltip = (exact ? "In voice for " : "In voice for at least ") + text;
    if (!settings.store.showWithoutHover) return { icon: "icons/Clock.svg", tooltip };
    if (type === "voice") guildId = state.guild_id;
    let color: string | undefined;
    if (settings.store.showRoleColor && guildId && state.guild_id === guildId) {
        const guild = GuildStore.getGuild(guildId);
        const current = memberRoles.get(guildId + ":" + user.id);
        const ids = current === undefined
            ? state.member?.roles ?? guild?.members?.find((m: any) => (m.user?.id ?? m.user_id) === user.id)?.roles
            : current;
        let position = -1;
        for (const role of guild?.roles ?? []) {
            if (role.id === guildId || !ids?.includes(role.id) || role.position <= position) continue;
            const rgb = role.colors?.primary_color || role.color;
            if (!Number.isInteger(rgb) || rgb <= 0 || rgb > 0xffffff) continue;
            position = role.position;
            color = "#" + rgb.toString(16).padStart(6, "0");
        }
    }
    return { text, tooltip, color };
}

definePlugin({
    name: "CallTimer",
    description: "Add call timers for all users in voice channels and in the connection status.",
    authors: [Devs.Ven, EquicordDevs.MaxHerbold, Devs.D3SOX],
    isVencord: true,
    isModified: true,
    tags: ["Voice", "Utility"],
    settings,

    start() {
        refreshSelf();
        tick = setInterval(refreshTimers, 1000);
    },
    stop() {
        session = readySelf = undefined;
        clearInterval(tick);
        tick = undefined;
        clearButton();
        rendered.clear();
        memberRoles.clear();
    },
    gateway: {
        ...roleEvents,
        GUILD_CREATE: refreshGuild,
        GUILD_DELETE: refreshGuild,
        PASSIVE_UPDATE_V1: passiveUpdate,
        PASSIVE_UPDATE_V2: passiveUpdate,
        READY({ user }) {
            memberRoles.clear();
            readySelf = user?.id;
            session = undefined;
            rendered.clear();
            refreshSelf();
            refreshMemberListDecorators();
        },
        CALL_CREATE({ channel_id, voice_states }) {
            const self = readySelf ?? UserStore.getCurrentUser()?.id;
            const state = voice_states?.find((row: { user_id: string }) => row.user_id === self);
            if (state) updateSession(channel_id, state.connected_at);
        },
        CALL_DELETE({ channel_id }) {
            endChannel(channel_id);
        },
        CHANNEL_DELETE({ id }) {
            endChannel(id);
        },
        VOICE_STATE_UPDATE({ user_id, channel_id, connected_at, guild_id, member }) {
            if (guild_id && member) updateMember(guild_id, { user_id, ...member });
            if (user_id === (readySelf ?? UserStore.getCurrentUser()?.id)) {
                const state = VoiceStateStore.getVoiceStateForUser(user_id);
                updateSession(channel_id, connected_at ?? (state?.channel_id === channel_id ? state?.connected_at : undefined), guild_id);
            }
            rendered.delete(user_id);
            refreshMemberListDecorators(user_id);
        },
    },
    renderMemberListDecorator: renderTimer,
    renderVoiceUserDecorator: renderTimer,
    renderProfileSection: {
        render({ userId }) {
            if (!settings.store.showInHoverCard) return null;
            const voice = visibleSession(userId);
            if (!voice) return null;
            const prefix = voice.exact ? "In voice for " : "In voice for at least ";
            return { type: "text", text: prefix + duration(voice.start, settings.store.showSeconds), color: "muted" };
        },
    },
});

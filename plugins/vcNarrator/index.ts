import { definePluginSettings, migrateSettingFromStorage, migrateSettingsFromPlugin } from "@api/Settings";
import { ChannelStore, GuildStore, SelectedChannelStore, UserStore, VoiceStateStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { memberEvents } from "@utils/memberEvents";
import { requestSpeechVoices, selfVoiceState, speak } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const STAGE_CHANNEL_TYPE = 13;
interface Voice {
    name: string;
    language: string;
}
let voices: Voice[] | null | undefined;
let language = "";

interface UserIdentity {
    username: string;
    displayName: string;
}

let selfId: string | null = null;
let sessionId: string | null = null;
const userChannels = new Map<string, string>();
let selfVoice: { mute: boolean; deaf: boolean; } | null = null;
const userIdentities = new Map<string, UserIdentity>();
const nicknames = new Map<string, string>();
const channelNames = new Map<string, string>();
const channelTypes = new Map<string, number>();

function resetSession(): void {
    selfId = null;
    sessionId = null;
    userChannels.clear();
    selfVoice = null;
    userIdentities.clear();
    nicknames.clear();
    channelNames.clear();
    channelTypes.clear();
}

function cleanName(str: string): string {
    const replacer = settings.store.latinOnly
        ? /[^\p{Script=Latin}\p{Number}\p{Punctuation}\s]/gu
        : /[^\p{Letter}\p{Number}\p{Punctuation}\s]/gu;

    return str
        .normalize("NFKC")
        .replace(replacer, "")
        .replace(/_{2,}/g, "_")
        .trim();
}

function formatTemplate(
    template: string,
    user: string,
    channel: string,
    displayName = user,
    nickname = displayName,
): string {
    return template
        .replaceAll("{{USER}}", cleanName(user) || (user ? "Someone" : ""))
        .replaceAll("{{CHANNEL}}", cleanName(channel) || "channel")
        .replaceAll("{{DISPLAY_NAME}}", cleanName(displayName) || (displayName ? "Someone" : ""))
        .replaceAll("{{NICKNAME}}", cleanName(nickname) || (nickname ? "Someone" : ""))
        .trim();
}

function narrate(text: string): void {
    if (!text) return;
    const voice = settings.store.voice;
    const rawRate = Number(settings.store.rate);
    const rawVolume = Number(settings.store.volume);
    const rate = Number.isFinite(rawRate) && rawRate > 0 ? rawRate : 1;
    const volume = Number.isFinite(rawVolume) && rawVolume >= 0 ? rawVolume : 1;
    speak?.(text, rate, volume, voice);
}

const SAMPLE_TYPES = ["join", "leave", "move", "mute", "unmute", "deafen", "undeafen"] as const;

function handleAction(action: string, value?: string) {
    if (action === "setVoice") {
        settings.store.voice = (value ?? "").trim();
    } else if (action === "setLanguage") {
        language = value ?? "";
        equicord.refreshSettingsTab();
    } else if (action.startsWith("sample:")) {
        const key = `${action.slice("sample:".length)}Message` as keyof typeof settings.store;
        const tmpl = settings.store[key];
        if (typeof tmpl === "string") {
            const me = UserStore.getCurrentUser();
            const uname = me?.username || "Equicord";
            narrate(formatTemplate(tmpl, uname, "general", me?.global_name || uname, getNick(me?.id) ?? uname));
        }
    }
}

const settings = definePluginSettings({
    voice: {
        type: OptionType.COMPONENT,
        default: "" as string,
        render(): Equicord.UiNode {
            const children: Equicord.UiNode[] = [{ type: "heading", title: "Voice" }];
            const selected = settings.store.voice;
            if (!voices) {
                if (voices === null) children.push({ type: "notice", color: "warn", text: "Could not list installed voices." });
                children.push({ type: "input", id: "vcn-voice", value: selected, placeholder: "System default", action: "setVoice" });
            } else if (!voices.length) {
                children.push({ type: "notice", color: "warn", text: "No speech voices installed." });
            } else {
                if (!voices.some(v => /^en(-|$)/i.test(v.language))) {
                    children.push({ type: "notice", color: "warn", text: "No English speech voices installed." });
                }
                const languages = [...new Set(voices.map(v => v.language))].sort();
                let choices = voices;
                if (voices.length > 20 && languages.length > 1) {
                    const current = language || voices.find(v => v.name === selected)?.language || languages[0];
                    children.push({
                        type: "select", id: "vcn-language", value: current, action: "setLanguage",
                        options: languages.map(value => ({ label: value, value })),
                    });
                    choices = voices.filter(v => v.language === current);
                }
                children.push({
                    type: "select", id: "vcn-voice", value: choices.some(v => v.name === selected) ? selected : "", action: "setVoice",
                    options: [{ label: "System default", value: "" }, ...choices.map(v => ({ label: v.name, value: v.name }))],
                });
            }
            return { type: "stack", gap: 8, children };
        },
        onAction: handleAction,
    },
    volume: {
        type: OptionType.SLIDER,
        description: "Narrator Volume",
        default: 1,
        markers: [0, 0.25, 0.5, 0.75, 1],
        stickToMarkers: false,
    },
    rate: {
        type: OptionType.SLIDER,
        description: "Narrator Speed",
        default: 1,
        markers: [0.1, 0.5, 1, 2, 5, 10],
        stickToMarkers: false,
    },
    sayOwnName: {
        description: "Say own name",
        type: OptionType.BOOLEAN,
        default: false,
    },
    latinOnly: {
        description: "Strip non latin characters from names before saying them",
        type: OptionType.BOOLEAN,
        default: false,
    },
    joinMessage: {
        type: OptionType.STRING,
        description: "Join Message",
        default: "{{USER}} joined",
    },
    leaveMessage: {
        type: OptionType.STRING,
        description: "Leave Message",
        default: "{{USER}} left",
    },
    moveMessage: {
        type: OptionType.STRING,
        description: "Move Message",
        default: "{{USER}} moved to {{CHANNEL}}",
    },
    muteMessage: {
        type: OptionType.STRING,
        description: "Mute Message (only self for now)",
        default: "{{USER}} muted",
    },
    unmuteMessage: {
        type: OptionType.STRING,
        description: "Unmute Message (only self for now)",
        default: "{{USER}} unmuted",
    },
    deafenMessage: {
        type: OptionType.STRING,
        description: "Deafen Message (only self for now)",
        default: "{{USER}} deafened",
    },
    undeafenMessage: {
        type: OptionType.STRING,
        description: "Undeafen Message (only self for now)",
        default: "{{USER}} undeafened",
    },
});

function recordUser(id: string, username?: string, globalName?: string | null): void {
    const prev = userIdentities.get(id);
    const uname = username || prev?.username || id;
    const dname = (globalName === undefined ? prev?.displayName : globalName) || uname;
    userIdentities.set(id, { username: uname, displayName: dname });
}

function recordMember(guildId: string | undefined, m: Record<string, any>): void {
    const id = m?.user?.id ?? m?.user_id;
    if (typeof id !== "string") return;
    if (m.user) recordUser(id, m.user.username, m.user.global_name);
    if (!guildId) return;
    if (m.nick) nicknames.set(`${guildId}:${id}`, m.nick);
    else nicknames.delete(`${guildId}:${id}`);
}

function userChanged({ user }: Record<string, any>) {
    if (user?.id && userIdentities.has(user.id)) recordUser(user.id, user.username, user.global_name);
}

function messageChanged({ guild_id, author, member, mentions }: Record<string, any>) {
    function update(user: Record<string, any>, profile?: Record<string, any>) {
        if (!user?.id) return;
        if (guild_id && profile?.nick !== undefined) recordMember(guild_id, { user, nick: profile.nick });
        else userChanged({ user });
    }

    update(author, member);
    if (Array.isArray(mentions)) {
        for (const user of mentions) update(user, user?.member);
    }
}

function getNick(userId: string): string | undefined {
    const channelId = SelectedChannelStore.getChannelId();
    const guildId = channelId && ChannelStore.getChannel(channelId)?.guild_id;
    return guildId ? nicknames.get(`${guildId}:${userId}`) : undefined;
}

function recordChannel(ch: Record<string, any>): void {
    if (typeof ch?.id !== "string") return;
    if (typeof ch.name === "string") channelNames.set(ch.id, ch.name);
    if (typeof ch.type === "number") channelTypes.set(ch.id, ch.type);
}

function recordVoiceState(vs: Record<string, any>): void {
    if (typeof vs?.user_id === "string" && typeof vs?.channel_id === "string" && vs.channel_id) {
        userChannels.set(vs.user_id, vs.channel_id);
    }
}

function hydrateVoiceStates(): void {
    for (const vs of VoiceStateStore.getVoiceStates()) recordVoiceState(vs);
}

const members = memberEvents((guildId, rows) => {
    for (const member of rows) recordMember(guildId, member);
});

function passiveUpdate(data: Record<string, any>, event: string): void {
    if (event === "PASSIVE_UPDATE_V1") members.PASSIVE_UPDATE_V1(data);
    else members.PASSIVE_UPDATE_V2(data);
    if (event === "PASSIVE_UPDATE_V2" && !data.updated_voice_states?.length && !data.removed_voice_states?.length) return;
    const own = selfId && userChannels.get(selfId);
    userChannels.clear();
    hydrateVoiceStates();
    if (selfId && own) userChannels.set(selfId, own);
    else if (selfId) userChannels.delete(selfId);
}

function recordGuild(g: Record<string, any>): void {
    if (Array.isArray(g?.channels)) {
        for (const ch of g.channels) recordChannel(ch);
    }
    if (Array.isArray(g?.voice_states)) {
        for (const vs of g.voice_states) {
            if (vs?.member) recordMember(g.id, { user_id: vs.user_id, ...vs.member });
            recordVoiceState(vs);
        }
    }
    if (Array.isArray(g?.members)) {
        for (const m of g.members) recordMember(g.id, m);
    }
}

function recordGuilds(data: Record<string, any>): void {
    if (!Array.isArray(data?.guilds)) return;
    for (const [index, g] of data.guilds.entries()) {
        recordGuild(g);
        for (const m of data.merged_members?.[index] ?? []) recordMember(g?.id, m);
    }
}

function getChannelName(channelId: string): string {
    return channelNames.get(channelId) ?? ChannelStore.getChannel(channelId)?.name ?? "voice";
}

function isStageChannel(channelId: string | null): boolean {
    if (!channelId) return false;
    const t = channelTypes.get(channelId) ?? ChannelStore.getChannel(channelId)?.type;
    return t === STAGE_CHANNEL_TYPE;
}

function updateSelfVoice(next: { mute: boolean; deaf: boolean; }, channelId: string | null | undefined): void {
    const prev = selfVoice;
    selfVoice = next;
    if (!prev || !channelId || isStageChannel(channelId)) return;
    if (next.deaf !== prev.deaf) {
        narrate(formatTemplate(next.deaf ? settings.store.deafenMessage : settings.store.undeafenMessage, "", getChannelName(channelId), "", ""));
    } else if (next.mute !== prev.mute) {
        narrate(formatTemplate(next.mute ? settings.store.muteMessage : settings.store.unmuteMessage, "", getChannelName(channelId), "", ""));
    }
}

migrateSettingsFromPlugin("VcNarrator", "VcNarratorCustom", "enabled");

definePlugin({
    name: "VcNarrator",
    description: "Announces when users join, leave, or move voice channels via narrator",
    authors: [Devs.Ven],
    isVencord: true,
    tags: ["Voice", "Accessibility"],
    settings,
    settingsAboutComponent(): Equicord.UiNode {
        const examples: Equicord.UiNode[] = voices?.some(v => /^en(-|$)/i.test(v.language)) ? [
            { type: "heading", title: "Play Example Sounds" },
            {
                type: "row", gap: 6, wrap: true,
                children: SAMPLE_TYPES.map((t): Equicord.UiNode => ({
                    type: "button",
                    id: `vcn-sample-${t}`,
                    label: t.charAt(0).toUpperCase() + t.slice(1),
                    action: `sample:${t}`,
                })),
            },
        ] : [];
        return {
            type: "stack", gap: 8,
            children: [
                { type: "text", text: "You can customise the spoken messages below. You can disable specific messages by setting them to nothing" },
                { type: "text", text: "The special placeholders {{USER}}, {{DISPLAY_NAME}}, {{NICKNAME}} and {{CHANNEL}} will be replaced with the user's name (nothing if it's yourself), the user's display name, the user's nickname on current server and the channel's name respectively" },
                ...examples,
            ],
        };
    },
    onAboutAction: handleAction,

    start() {
        requestSpeechVoices?.();
        const me = UserStore.getCurrentUser();
        if (typeof me?.id === "string") {
            selfId = me.id;
            recordUser(me.id, me.username, me.global_name);
            const myVs = VoiceStateStore.getVoiceStateForUser(me.id);
            if (typeof myVs?.channel_id === "string") {
                userChannels.set(me.id, myVs.channel_id);
                selfVoice = { mute: Boolean(myVs.self_mute), deaf: Boolean(myVs.self_deaf) };
            }
        }
        selfVoice = selfVoiceState?.() ?? selfVoice;
        for (const g of GuildStore.getGuilds()) recordGuild(g);
        for (const ch of ChannelStore.getChannels()) recordChannel(ch);
        hydrateVoiceStates();
    },

    stop() {
        voices = undefined;
        language = "";
        resetSession();
    },

    gateway: {
        ...members,
        RELATIONSHIP_ADD: userChanged,
        RELATIONSHIP_UPDATE: userChanged,
        CHANNEL_RECIPIENT_ADD: userChanged,
        "equicord:speech-voices"(data: { voices: Voice[] | null; }) {
            voices = data.voices;
            if (voices?.length && settings.store.voice && !voices.some(v => v.name === settings.store.voice)) {
                settings.store.voice = "";
            }
            language = "";
            equicord.refreshSettingsTab();
        },
        READY(data: Record<string, any>) {
            resetSession();
            selfVoice = selfVoiceState?.() ?? null;
            if (typeof data?.session_id === "string") {
                sessionId = data.session_id;
            }
            if (typeof data?.user?.id === "string") {
                const uid: string = data.user.id;
                selfId = uid;
                recordUser(uid, data.user.username || "You", data.user.global_name);
            }
            recordGuilds(data);
            hydrateVoiceStates();
        },
        READY_SUPPLEMENTAL(data: Record<string, any>) {
            recordGuilds(data);
            hydrateVoiceStates();
        },
        PASSIVE_UPDATE_V1: passiveUpdate,
        PASSIVE_UPDATE_V2: passiveUpdate,
        GUILD_CREATE(g: Record<string, any>) {
            recordGuild(g);
        },
        GUILD_MEMBER_REMOVE({ guild_id, user }) {
            if (user?.id) nicknames.delete(`${guild_id}:${user.id}`);
        },
        MESSAGE_CREATE: messageChanged,
        MESSAGE_UPDATE: messageChanged,
        "equicord:self-voice-state"(state: { mute: boolean; deaf: boolean; }) {
            updateSelfVoice(state, userChannels.get(selfId ?? UserStore.getCurrentUser()?.id));
        },
        CHANNEL_CREATE(ch: Record<string, any>) {
            recordChannel(ch);
        },
        CHANNEL_UPDATE(ch: Record<string, any>) {
            recordChannel(ch);
        },
        VOICE_STATE_UPDATE(vs: Record<string, any>) {
            const uid = vs?.user_id;
            if (typeof uid !== "string") return;
            const currentSelfId = selfId ?? UserStore.getCurrentUser()?.id ?? null;
            const isSelf = uid === currentSelfId;
            if (isSelf && sessionId && typeof vs.session_id === "string" && vs.session_id !== sessionId) return;
            if (vs.member) recordMember(vs.guild_id, { ...vs.member, user_id: uid });
            const prevCh = userChannels.get(uid) ?? null;
            const nextCh: string | null = typeof vs.channel_id === "string" ? vs.channel_id : null;

            if (nextCh) userChannels.set(uid, nextCh);
            else userChannels.delete(uid);

            if (isSelf) {
                const local = selfVoiceState?.();
                if (local) selfVoice ??= local;
                else updateSelfVoice({ mute: Boolean(vs.self_mute), deaf: Boolean(vs.self_deaf) }, prevCh === nextCh ? nextCh : null);
            }

            const myCh = currentSelfId ? (userChannels.get(currentSelfId) ?? null) : null;
            if (isStageChannel(myCh)) return;

            const storedUser = UserStore.getUser(uid);
            const ident = userIdentities.get(uid) ?? {
                username: storedUser?.username || "Someone",
                displayName: storedUser?.global_name || storedUser?.username || "Someone",
            };
            const uName = isSelf && !settings.store.sayOwnName ? "" : ident.username;
            const dName = uName && ident.displayName;
            const nName = uName && (getNick(uid) ?? dName);

            if (isSelf) {
                if (nextCh && !prevCh) {
                    narrate(formatTemplate(settings.store.joinMessage, uName, getChannelName(nextCh), dName, nName));
                } else if (!nextCh && prevCh) {
                    narrate(formatTemplate(settings.store.leaveMessage, uName, getChannelName(prevCh), dName, nName));
                } else if (nextCh && prevCh && nextCh !== prevCh) {
                    narrate(formatTemplate(settings.store.moveMessage, uName, getChannelName(nextCh), dName, nName));
                }
                return;
            }

            if (!myCh) return;
            if (nextCh === myCh && prevCh !== myCh) {
                narrate(formatTemplate(prevCh ? settings.store.moveMessage : settings.store.joinMessage, uName, getChannelName(myCh), dName, nName));
            } else if (prevCh === myCh && !nextCh) {
                narrate(formatTemplate(settings.store.leaveMessage, uName, getChannelName(myCh), dName, nName));
            } else if (prevCh === myCh && nextCh && nextCh !== myCh) {
                narrate(formatTemplate(settings.store.moveMessage, uName, getChannelName(nextCh), dName, nName));
            }
        },
    },
});

migrateSettingFromStorage("voice", "selectedVoice", voice => typeof voice === "string");

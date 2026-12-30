import { findGroupChildrenByChildId, NavContextMenuPatchCallback } from "@api/ContextMenu";
import * as DataStore from "@api/DataStore";
import { dispatchGatewayEvent } from "@api/Gateway";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, SelectedChannelStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { log } from "@utils/Logger";
import definePlugin, { OptionType } from "@utils/types";

import { cleanName, Config, KindRules, ServerRules } from "./names";
import { CASING_CHOICES, isPageOpen, onPageAction, renderPages, serverMenu } from "./pages";

interface Known {
    name: string;
    type: number;
    guildId?: string;
    /** The name Phoenix was given last. */
    shown: string;
    /** What Discord sent, missing for a channel only known from an earlier start. */
    data?: Record<string, any>;
}

const NAMES_KEY = "ChannelPolish_originals";
// Phoenix holds 64 local events, shared by all plugins. It takes none while it has no connection.
const BATCH = 48;
const RETRY_MS = 30_000;
const GROUP_DM = 3;
const THREADS = new Set([10, 11, 12]);
const WRITTEN_TYPES = new Set([0, 5, 15, 16]);

const settings = definePluginSettings({
    fancy: {
        type: OptionType.BOOLEAN,
        description: "Turn fancy letters into plain ones. Emoji and separators stay, but other writing systems are removed.",
        displayName: "Replace Fancy Letters",
        default: true,
        hidden: isPageOpen,
        onChange: () => applySettings(),
    },
    keptCharacters: {
        type: OptionType.STRING,
        description: "Characters that are never removed, separated by commas.",
        displayName: "Characters to Keep",
        default: "│, ┃, ・, ︙",
        hidden: isPageOpen,
        onChange: () => applySettings(),
    },
    spaces: {
        type: OptionType.BOOLEAN,
        description: "Show spaces instead of dashes.",
        displayName: "Dashes as Spaces",
        default: false,
        hidden: isPageOpen,
        onChange: () => applySettings(),
    },
    casing: {
        type: OptionType.SELECT,
        description: "Title case changes the first word only, as in Hello world. Capitalize changes every word, as in Hello World.",
        displayName: "Letter Case",
        options: CASING_CHOICES,
        default: "none",
        hidden: isPageOpen,
        onChange: () => applySettings(),
    },
    ignoredChannels: {
        type: OptionType.STRING,
        description: "Comma separated list of channel IDs to leave untouched.",
        default: "",
        hidden: isPageOpen,
        onChange: () => applySettings(),
    },
    kinds: {
        type: OptionType.CUSTOM,
        description: "What each kind of channel does instead of the settings above.",
        default: {} as KindRules,
        onChange: () => applySettings(),
    },
    servers: {
        type: OptionType.CUSTOM,
        description: "What each server does instead of the settings above.",
        default: {} as Record<string, ServerRules>,
        onChange: () => applySettings(),
    },
    pages: {
        type: OptionType.COMPONENT,
        displayName: "Kinds of Channel and Servers",
        render: (): Equicord.UiNode => renderPages(settings.store),
        onAction: (action, value) => onPageAction(settings.store, action, value),
    },
});

const channels = new Map<string, Known>();
// The servers whose channels Discord sent in full since the start.
const complete = new Set<string>();
const waiting = new Set<string>();
// The channels handed to Phoenix that it has not taken in yet.
const inFlight = new Set<string>();
let warned = false;
// The original names the channel settings show, where the loader can change them. Plain Equicord cannot.
const told = new Map<string, string>();
let untold: Record<string, string | null> = {};
let telling = false;
let sendTimer: ReturnType<typeof setTimeout> | undefined;
let saveTimer: ReturnType<typeof setTimeout> | undefined;

function getIgnored(): Set<string> {
    return new Set(settings.store.ignoredChannels.split(",").map(id => id.trim()).filter(Boolean));
}

function getConfig(): Config {
    const { fancy, keptCharacters, spaces, casing, kinds, servers } = settings.store;
    return { fancy, keptCharacters, spaces, casing, kinds, servers, ignored: getIgnored() };
}

// Phoenix keeps the changed names in its cache, and at the next start Discord only sends the channels
// that changed. Without the saved names, the original ones would be lost.
function save() {
    clearTimeout(saveTimer);
    saveTimer = undefined;
    const names = [...channels]
        .filter(([, { name, shown, type }]) => name !== shown && !THREADS.has(type))
        .map(([id, { name, type, guildId, shown }]) => [id, { name, type, guildId, shown }]);
    DataStore.set(NAMES_KEY, Object.fromEntries(names)).catch(error => log.error("could not save the original names:", error));
}

function saveSoon() {
    saveTimer ??= setTimeout(save, 1000);
}

/** Has the settings page of a channel show its original name, or with null the one Phoenix has. */
function tellSettings(id: string, name: string | null) {
    if (!equicord.native.setChannelSettingsNames || (told.get(id) ?? null) === name) return;
    if (name === null) told.delete(id);
    else told.set(id, name);
    untold[id] = name;
    if (telling) return;
    telling = true;
    void Promise.resolve().then(() => {
        const names = untold;
        untold = {};
        telling = false;
        equicord.native.setChannelSettingsNames?.(names);
    });
}

function keep(id: string, known: Known) {
    channels.set(id, known);
    tellSettings(id, known.name === known.shown ? null : known.name);
}

function isNamed(ch: any): boolean {
    return typeof ch?.id === "string" && typeof ch.name === "string" && ch.name !== "" && ch.type !== GROUP_DM;
}

/** Notes a channel Discord sent and gives it the name to show. */
function polish(ch: any, guildId: string | undefined, config: Config): boolean {
    if (!isNamed(ch)) return false;
    const { id, name } = ch;
    const type = Number(ch.type) || 0;
    const shown = cleanName(id, name, type, guildId, config);
    const old = channels.get(id);
    keep(id, { name, type, guildId, shown, data: ch });
    if (old ? old.name !== name || old.shown !== shown : shown !== name) saveSoon();
    if (shown === name) return false;
    ch.name = shown;
    return true;
}

function polishList(list: any, guildId: string | undefined, config: Config): boolean {
    if (!Array.isArray(list)) return false;
    let changed = false;
    for (const ch of list) {
        if (polish(ch, guildId, config)) changed = true;
    }
    return changed;
}

function polishSent(ch: any) {
    if (polish(ch, ch?.guild_id, getConfig())) return ch;
}

function forget({ id }: { id: string; }) {
    if (!channels.delete(id)) return;
    tellSettings(id, null);
    saveSoon();
}

/** Keeps the noted channel current, so that sending it to Phoenix again does not bring back old values. */
function note(id: string, changes: Record<string, any>) {
    const data = channels.get(id)?.data;
    if (data) Object.assign(data, changes);
}

function noteUnread(updates: any) {
    if (!Array.isArray(updates)) return;
    for (const { id, last_message_id } of updates) {
        if (last_message_id) note(id, { last_message_id });
    }
}

/** Hands Phoenix a channel under its original name. The interceptors below pick the one it shows. */
function resend({ name, guildId, data }: Known) {
    const { newly_created, member, ...channel } = data!;
    dispatchGatewayEvent(THREADS.has(channel.type) ? "THREAD_UPDATE" : "CHANNEL_UPDATE", { ...channel, name, guild_id: guildId });
}

function sendWaiting() {
    clearTimeout(sendTimer);
    sendTimer = undefined;
    for (const id of waiting) {
        if (inFlight.size >= BATCH) break;
        const known = channels.get(id);
        // One in flight gets its name from the current settings when Phoenix takes it in.
        if (known?.data && !inFlight.has(id)) {
            try {
                resend(known);
            } catch (error) {
                if (!inFlight.size && !warned) {
                    warned = true;
                    log.warn("Phoenix does not take more channels right now, trying again later:", error);
                }
                break;
            }
            inFlight.add(id);
        }
        waiting.delete(id);
    }
    // The next ones go out once Phoenix took these in, see taken. This is only for when it never says so.
    if (waiting.size) sendTimer = setTimeout(retry, RETRY_MS);
}

function retry() {
    inFlight.clear();
    sendWaiting();
}

/** Phoenix took in a channel, one of ours or one Discord sent. */
function taken({ id }: { id: string; }) {
    if (!inFlight.delete(id)) return;
    warned = false;
    if (!inFlight.size && waiting.size) sendWaiting();
}

function queue(guildId: string | undefined, config: Config) {
    for (const [id, known] of channels) {
        if (known.guildId !== guildId || !known.data) continue;
        if (cleanName(id, known.name, known.type, guildId, config) !== known.shown) waiting.add(id);
    }
}

function openServer(): string | undefined {
    return ChannelStore.getChannel(SelectedChannelStore.getChannelId() ?? "")?.guild_id;
}

/** Shows every channel as the settings say now, the open server first. */
function applySettings() {
    clearTimeout(sendTimer);
    waiting.clear();
    const config = getConfig();
    const open = openServer();
    for (const guildId of new Set([open, ...GuildStore.getGuilds().map(({ id }) => String(id))])) {
        if (guildId) queue(guildId, config);
    }
    sendTimer = setTimeout(sendWaiting, 100);
    if (open) void complement(open);
}

/** Asks Discord for the channels of a server it left out at the start, once per start. */
async function complement(guildId: string) {
    if (complete.has(guildId)) return;
    complete.add(guildId);
    try {
        const { body } = await RestAPI.get(`/guilds/${guildId}/channels`);
        for (const ch of body) {
            if (!isNamed(ch) || channels.get(ch.id)?.data) continue;
            const old = channels.get(ch.id);
            // Phoenix still shows the name from the last start, unless the channel was renamed since.
            const shown = old?.name === ch.name ? old!.shown : ch.name;
            keep(ch.id, { name: ch.name, type: Number(ch.type) || 0, guildId, shown, data: ch });
        }
        queue(guildId, getConfig());
        sendTimer ??= setTimeout(sendWaiting, 0);
    } catch (error) {
        log.warn(`could not get the channels of server ${guildId}:`, error);
    }
}

const patchChannelMenu: NavContextMenuPatchCallback = (children, { channelId }) => {
    if (!channelId) return;
    const ignored = getIgnored();
    const isIgnored = ignored.has(channelId);
    const group = findGroupChildrenByChildId("mark-channel-read", children) ?? children;
    group.push({
        id: "vc-channel-polish-ignore",
        label: "Keep Original Name",
        checked: isIgnored,
        onClick: () => {
            if (isIgnored) ignored.delete(channelId);
            else ignored.add(channelId);
            settings.store.ignoredChannels = [...ignored].join(",");
        },
    });
};

/** Whether a saved name is the shown one. Discord writes the names of text channels in lower case with dashes. */
function isShownName(saved: unknown, shown: string, type: number): boolean {
    if (typeof saved !== "string") return false;
    if (saved === shown) return true;
    const written = (name: string) => name.toLowerCase().replace(/\s+/g, "-");
    return WRITTEN_TYPES.has(type) && written(saved) === written(shown);
}

const patchServerMenu = serverMenu(() => settings.store);

definePlugin({
    name: "ChannelPolish",
    description: "Turn fancy letters in channel names into plain ones, and change their dashes and capitals. Turn CleanChannelName off, both change the same names.",
    authors: [Devs.AutumnVN, { name: "Mara-Li", id: "189390243676422144" }],
    tags: ["Appearance", "Customisation", "Chat", "Servers"],
    settings,

    async start() {
        const saved = await DataStore.get<Record<string, Known>>(NAMES_KEY);
        for (const [id, known] of Object.entries(saved ?? {})) {
            if (!channels.has(id)) keep(id, known);
        }
        const open = openServer();
        if (open) void complement(open);
    },

    stop() {
        clearTimeout(sendTimer);
        sendTimer = undefined;
        waiting.clear();
        inFlight.clear();
        const open = openServer();
        const changed = [...channels.values()].filter(({ name, shown, data }) => data && name !== shown);
        changed.sort((a, b) => Number(b.guildId === open) - Number(a.guildId === open));
        for (const known of changed) {
            try {
                resend(known);
                known.shown = known.name;
            } catch {
                log.warn("Phoenix did not take every channel, the others keep the changed name until Discord sends them again");
                break;
            }
        }
        save();
        for (const id of [...told.keys()]) tellSettings(id, null);
        channels.clear();
        complete.clear();
    },

    onBeforeRestRequest({ method, url, body }) {
        // The settings page started from the original name, so a changed one was typed in.
        if (equicord.native.setChannelSettingsNames) return;
        const id = method === "PATCH" ? /\/channels\/(\d+)(?:\?|$)/.exec(url)?.[1] : undefined;
        const known = id && channels.get(id);
        if (!known || known.shown === known.name || body?.name === known.name) return;
        if (isShownName(body?.name, known.shown, known.type)) body.name = known.name;
    },

    contextMenus: {
        "channel-context": patchChannelMenu,
        "channel-category-context": patchChannelMenu,
        "thread-context": patchChannelMenu,
        "guild-context": patchServerMenu,
        "guild-header-popout": patchServerMenu,
    },

    gateway: {
        "equicord:channel-select"({ guildId }: { guildId?: string | null; }) {
            if (guildId) void complement(guildId);
        },
        CHANNEL_UPDATE: taken,
        THREAD_UPDATE: taken,
        CHANNEL_DELETE: forget,
        THREAD_DELETE: forget,
        MESSAGE_CREATE: ({ channel_id, id }: { channel_id: string; id: string; }) => note(channel_id, { last_message_id: id }),
        CHANNEL_UNREAD_UPDATE: (data: any) => noteUnread(data?.channel_unread_updates),
        PASSIVE_UPDATE_V1: (data: any) => noteUnread(data?.channels),
        PASSIVE_UPDATE_V2: (data: any) => noteUnread(data?.updated_channels),
        CHANNEL_PINS_UPDATE: ({ channel_id, last_pin_timestamp }: any) => note(channel_id, { last_pin_timestamp }),
        VOICE_CHANNEL_STATUS_UPDATE: ({ id, status }: any) => note(id, { status }),
    },

    gatewayBefore: {
        READY(data: any) {
            for (const [id, known] of channels) {
                if (known.shown === known.name) channels.delete(id);
                else known.data = undefined;
            }
            complete.clear();
            const config = getConfig();
            let changed = false;
            for (const guild of Array.isArray(data?.guilds) ? data.guilds : []) {
                const { id, partial_updates, threads } = guild;
                if (Array.isArray(guild.channels) && guild.data_mode !== "partial") complete.add(id);
                for (const list of [guild.channels, partial_updates?.channels, threads]) {
                    if (polishList(list, id, config)) changed = true;
                }
            }
            if (changed) return data;
        },
        GUILD_CREATE(data: any) {
            const config = getConfig();
            if (Array.isArray(data?.channels)) complete.add(data.id);
            const inChannels = polishList(data?.channels, data?.id, config);
            const inThreads = polishList(data?.threads, data?.id, config);
            if (inChannels || inThreads) return data;
        },
        CHANNEL_CREATE: polishSent,
        CHANNEL_UPDATE: polishSent,
        THREAD_CREATE: polishSent,
        THREAD_UPDATE: polishSent,
        THREAD_LIST_SYNC(data: any) {
            if (polishList(data?.threads, data?.guild_id, getConfig())) return data;
        },
    },
});

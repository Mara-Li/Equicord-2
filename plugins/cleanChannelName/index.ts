import { updateChannel } from "@api/ChannelUpdater";
import { findGroupChildrenByChildId, NavContextMenuPatchCallback } from "@api/ContextMenu";
import * as DataStore from "@api/DataStore";
import { dispatchGatewayEvent } from "@api/Gateway";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, SelectedChannelStore } from "@api/Stores";
import { Devs, EquicordDevs } from "@utils/constants";
import { log } from "@utils/Logger";
import { setChannelSettingsNames } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

import { cleanName, Config, KindRules, Rules, ServerRules, transform } from "./names";
import { CASING_CHOICES, CLEANING_CHOICES, isPageOpen, onPageAction, renderPages, serverMenu } from "./pages";

interface Original {
    name: string;
    type: number;
    guildId?: string;
    /** The name Phoenix was given last. */
    shown: string;
}

const NAMES_KEY = "CleanChannelName_originals";
const APPLY_MS = 100;
// Phoenix takes in 64 channels at a time, twice a second at worst. Going server by server keeps the open one first.
const NEXT_SERVER_MS = 500;
const GROUP_DM = 3;
const THREADS = new Set([10, 11, 12]);
const OLD_RULES: Rules = { cleaning: "simple", keptCharacters: "", spaces: false, casing: "none" };
const WRITTEN_TYPES = new Set([0, 5, 15, 16]);

const settings = definePluginSettings({
    cleaning: {
        type: OptionType.SELECT,
        description: "Simple removes emoji and separators. Advanced keeps them and only turns fancy letters into plain ones, but removes other writing systems. Off leaves the characters as written.",
        options: CLEANING_CHOICES,
        default: "simple",
        hidden: isPageOpen,
        onChange: () => applySettings(),
    },
    keptCharacters: {
        type: OptionType.STRING,
        description: "Characters the advanced cleaning never removes, separated by commas.",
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
        onChange: () => void applyIgnored(),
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

// The names of the channels shown under another one. Saved, since Phoenix keeps the clean names
// in its cache and Discord only sends the channels that changed at the next start.
const originals = new Map<string, Original>();
let ignored = new Set<string>();
// The channels whose name came from Discord since the start. Phoenix's cache can hold a clean name instead.
const confirmed = new Set<string>();
// The names the channel settings have to be told about, null for a channel shown as it is called.
let untold: Record<string, string | null> = {};
let telling = false;
let saveTimer: ReturnType<typeof setTimeout> | undefined;
let applyTimer: ReturnType<typeof setTimeout> | undefined;
let toApply: string[] = [];

function getIgnored(): Set<string> {
    const out = new Set<string>();
    for (const id of String(settings.store.ignoredChannels ?? "").split(",")) {
        const t = id.trim();
        if (t) out.add(t);
    }
    return out;
}

function getConfig(): Config {
    const { cleaning, keptCharacters, spaces, casing, kinds, servers } = settings.store;
    return { cleaning, keptCharacters, spaces, casing, kinds, servers, ignored: getIgnored() };
}

function save() {
    clearTimeout(saveTimer);
    saveTimer = undefined;
    const lasting = [...originals].filter(([, { type }]) => !THREADS.has(type));
    DataStore.set(NAMES_KEY, Object.fromEntries(lasting)).catch(error => log.error("could not save the original names:", error));
}

function saveSoon() {
    saveTimer ??= setTimeout(save, 1000);
}

/** Gives the channel settings the name to show and save, whatever the rest of Phoenix shows. */
function tellSettings(id: string, name: string | null) {
    if (!setChannelSettingsNames) return;
    untold[id] = name;
    if (telling) return;
    telling = true;
    void Promise.resolve().then(() => {
        const names = untold;
        untold = {};
        telling = false;
        setChannelSettingsNames?.(names);
    });
}

function forget(id: string) {
    if (!originals.delete(id)) return;
    tellSettings(id, null);
    saveSoon();
}

/** Notes what a channel is called and shown as. */
function note(id: string, original: Original) {
    const old = originals.get(id);
    if (original.shown === original.name) {
        forget(id);
    } else if (old?.name !== original.name || old.shown !== original.shown) {
        originals.set(id, original);
        tellSettings(id, original.name);
        saveSoon();
    }
}

function isNamed(ch: any): boolean {
    return typeof ch?.id === "string" && typeof ch.name === "string" && ch.name !== "" && ch.type !== GROUP_DM;
}

/**
 * Shows the name a cached channel should have now, and keeps what another plugin added around the old one.
 * A fresh channel came from Discord as it is, so a name that is not known is its new one.
 */
function show(ch: any, config: Config, fresh = false): "changed" | "same" | "refused" {
    if (!isNamed(ch)) return "same";
    let known = originals.get(ch.id);
    if (fresh && known && !confirmed.has(ch.id) && ch.name !== known.name && ch.name !== known.shown) known = undefined;
    const { name, shown } = known ?? { name: ch.name, shown: ch.name };
    const type = Number(ch.type) || 0;
    const guildId = ch.guild_id ?? known?.guildId;
    const wanted = cleanName(ch.id, name, type, guildId, config);
    const old = ch.name === shown ? shown : [name, shown].find(part => ch.name.includes(part));
    let next = ch.name;
    if (old !== undefined) next = next.replace(old, () => wanted);
    else if (wanted !== shown) next = wanted;
    if (next !== ch.name && !updateChannel(ch.id, { name: next })) return "refused";
    note(ch.id, { name, type, guildId, shown: wanted });
    return next === ch.name ? "same" : "changed";
}

async function refresh(id: string) {
    const channel = ChannelStore.getChannel(id);
    if (channel ? show(channel, getConfig()) !== "refused" : !/^\d+$/.test(id)) return;
    await fetchChannel(id);
}

/** Asks Discord for a channel. The interceptors below pick the name it shows. */
async function fetchChannel(id: string) {
    try {
        const { body } = await RestAPI.get(`/channels/${id}`);
        dispatchGatewayEvent(THREADS.has(body.type) ? "THREAD_UPDATE" : "CHANNEL_UPDATE", body);
    } catch (error) {
        log.warn(`could not refresh channel ${id}:`, error);
    }
}

function applyNextServer() {
    const guildId = toApply.shift();
    if (!guildId) return;
    const config = getConfig();
    let changed = false;
    for (const channel of ChannelStore.getChannels(guildId)) {
        if (show(channel, config) === "changed") changed = true;
    }
    applyTimer = setTimeout(applyNextServer, changed ? NEXT_SERVER_MS : 0);
}

function applyFirst(guildId: string | undefined) {
    if (guildId && toApply.includes(guildId)) toApply = [guildId, ...toApply.filter(id => id !== guildId)];
}

/** Shows every channel as the settings say now, the open server first. */
function applySettings() {
    clearTimeout(applyTimer);
    toApply = GuildStore.getGuilds().map(({ id }) => String(id));
    applyFirst(ChannelStore.getChannel(SelectedChannelStore.getChannelId() ?? "")?.guild_id);
    applyTimer = setTimeout(applyNextServer, APPLY_MS);
}

async function applyIgnored() {
    const before = ignored;
    ignored = getIgnored();
    for (const id of [...before, ...ignored]) {
        if (before.has(id) !== ignored.has(id)) await refresh(id);
    }
}

/** Cleans channels that came in without passing the interceptors. */
function cleanStored(channels: Record<string, any>[]) {
    const config = getConfig();
    for (const ch of channels) show(ch, config, true);
}

const patchChannelContextMenu: NavContextMenuPatchCallback = (children, { channelId }) => {
    if (!channelId) return;
    const list = Array.from(getIgnored());
    const isIgnored = list.includes(channelId);
    const group = findGroupChildrenByChildId("mark-channel-read", children) ?? children;
    group.push({
        id: "vc-clean-channel-name-ignore",
        label: "Keep Original Name",
        checked: isIgnored,
        onClick: () => {
            settings.store.ignoredChannels = (isIgnored ? list.filter(id => id !== channelId) : [...list, channelId]).join(",");
        },
    });
};

/** Notes and cleans a channel Discord sent. */
function cleanChannel(ch: any, guildId: string | undefined, config: Config): boolean {
    if (!isNamed(ch)) return false;
    const { id, name } = ch;
    confirmed.add(id);
    const type = Number(ch.type) || 0;
    const shown = cleanName(id, name, type, guildId, config);
    note(id, { name, type, guildId, shown });
    if (shown === name) return false;
    ch.name = shown;
    return true;
}

function cleanChannelList(list: any[] | undefined, guildId: string | undefined, config: Config): boolean {
    if (!Array.isArray(list)) return false;
    let changed = false;
    for (const ch of list) {
        if (cleanChannel(ch, guildId, config)) changed = true;
    }
    return changed;
}

function cleanSent(ch: any) {
    if (cleanChannel(ch, ch?.guild_id, getConfig())) return ch;
}

/** Whether a saved name is the clean one. Discord writes the names of text channels in lower case with dashes. */
function isSavedName(saved: unknown, clean: string, type: number): boolean {
    if (typeof saved !== "string") return false;
    if (saved === clean) return true;
    const written = (name: string) => name.toLowerCase().replace(/\s+/g, "-");
    return WRITTEN_TYPES.has(type) && written(saved) === written(clean);
}

const patchServerMenu = serverMenu(() => settings.store);

definePlugin({
    name: "CleanChannelName",
    description: "Clean up channel names: emoji, separators, fancy letters, dashes and capitals. The channel settings keep the original name.",
    authors: [Devs.AutumnVN, EquicordDevs.MaraLi],
    tags: ["Appearance", "Customisation", "Chat", "Emotes", "Servers"],
    settings,

    async start() {
        ignored = getIgnored();
        const saved = await DataStore.get<Record<string, Original>>(NAMES_KEY);
        for (const [id, original] of Object.entries(saved ?? {})) {
            // Older versions saved the name alone and only had the simple cleaning.
            if (!originals.has(id)) originals.set(id, { ...original, shown: original.shown ?? transform(original.name, original.type, OLD_RULES) });
        }
        for (const [id, { name }] of originals) tellSettings(id, name);
        cleanStored(ChannelStore.getChannels());
    },

    stop() {
        confirmed.clear();
        clearTimeout(applyTimer);
        const config: Config = { ...getConfig(), cleaning: "off", spaces: false, casing: "none", kinds: {}, servers: {} };
        for (const id of [...originals.keys()]) {
            const channel = ChannelStore.getChannel(id);
            if (channel) show(channel, config);
            tellSettings(id, null);
        }
        save();
    },

    onBeforeRestRequest(request) {
        // The settings have the original name already, so a clean one was typed in.
        if (setChannelSettingsNames) return;
        const id = request.method === "PATCH" ? request.url.match(/\/channels\/(\d+)(?:\?|$)/)?.[1] : undefined;
        const original = id && originals.get(id);
        if (!original) return;
        const { name, type, guildId } = original;
        const clean = cleanName(id, name, type, guildId, getConfig());
        if (clean === name || request.body?.name === name || !isSavedName(request.body?.name, clean, type)) return;
        request.body.name = name;
    },

    contextMenus: {
        "channel-context": patchChannelContextMenu,
        "channel-category-context": patchChannelContextMenu,
        "thread-context": patchChannelContextMenu,
        "guild-context": patchServerMenu,
        "guild-header-popout": patchServerMenu,
    },

    gateway: {
        "equicord:channel-select"({ guildId }: { guildId?: string; }) {
            applyFirst(guildId);
        },
        "equicord:guild-channels"({ guildId }: { guildId: string; }) {
            cleanStored(ChannelStore.getChannels(guildId));
        },
        CHANNEL_DELETE: ({ id }: { id: string; }) => forget(id),
        THREAD_DELETE: ({ id }: { id: string; }) => forget(id),
    },

    gatewayBefore: {
        READY(data: any) {
            const config = getConfig();
            let changed = false;
            for (const { id, channels, partial_updates, threads } of Array.isArray(data?.guilds) ? data.guilds : []) {
                for (const list of [channels, partial_updates?.channels, threads]) {
                    if (cleanChannelList(list, id, config)) changed = true;
                }
            }
            if (changed) return data;
        },
        GUILD_CREATE(data: any) {
            const config = getConfig();
            const chChanged = cleanChannelList(data?.channels, data?.id, config);
            const thChanged = cleanChannelList(data?.threads, data?.id, config);
            if (chChanged || thChanged) return data;
        },
        CHANNEL_CREATE: cleanSent,
        CHANNEL_UPDATE: cleanSent,
        THREAD_CREATE: cleanSent,
        THREAD_UPDATE: cleanSent,
        THREAD_LIST_SYNC(data: any) {
            if (cleanChannelList(data?.threads, data?.guild_id, getConfig())) return data;
        },
    },
});

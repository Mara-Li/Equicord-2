import { updateChannel } from "@api/ChannelUpdater";
import { findGroupChildrenByChildId, NavContextMenuPatchCallback } from "@api/ContextMenu";
import * as DataStore from "@api/DataStore";
import { dispatchGatewayEvent } from "@api/Gateway";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, PermissionStore, UserStore } from "@api/Stores";
import { addSurfacePropsProvider } from "@api/SurfaceClasses";
import { Devs, PermissionsBits } from "@utils/constants";
import { log } from "@utils/Logger";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const SMALL_CAPS: Record<string, string> = {
    "ᴀ": "a", "ʙ": "b", "ᴄ": "c", "ᴅ": "d", "ᴇ": "e", "ꜰ": "f", "ɢ": "g", "ʜ": "h", "ɪ": "i", "ᴊ": "j",
    "ᴋ": "k", "ʟ": "l", "ᴍ": "m", "ɴ": "n", "ᴏ": "o", "ᴘ": "p", "ǫ": "q", "ʀ": "r", "ꜱ": "s", "ᴛ": "t",
    "ᴜ": "u", "ᴠ": "v", "ᴡ": "w", "x": "x", "ʏ": "y", "ᴢ": "z",
};

interface Original {
    name: string;
    type: number;
}

const NAMES_KEY = "CleanChannelName_originals";
const EDIT_IDS = ["edit-channel", "edit-category"];
// Phoenix's ids for the channel list, the buttons of a hovered row and the gear among them.
const CHANNEL_LIST = "channel-list-box";
const ROW_BUTTONS = "ch-actions";
const GEAR = "ch-edit";
// Phoenix does not say when the channel settings close.
const EDIT_MS = 60_000;
// The settings need a moment to cover the window after a click on the gear.
const OPENING_MS = 1000;
const RIGHT_BUTTON = 2;
const GROUP_DM = 3;
const THREADS = new Set([10, 11, 12]);

const settings = definePluginSettings({
    ignoredChannels: {
        type: OptionType.STRING,
        description: "Comma separated list of channel IDs to leave untouched.",
        default: "",
        onChange: () => void applyIgnored(),
    },
});

// The names of the channels whose clean name is another one. Saved, since Phoenix keeps the clean names
// in its cache and Discord only sends the channels that changed at the next start.
const originals = new Map<string, Original>();
let ignored = new Set<string>();
let editing: string | undefined;
let editTimer: ReturnType<typeof setTimeout> | undefined;
let gear: "hovered" | "clicked" | undefined;
let clickedAt = 0;
let warned = false;
let removePointerProvider: (() => void) | undefined;
let saveTimer: ReturnType<typeof setTimeout> | undefined;

function getIgnored(): Set<string> {
    const out = new Set<string>();
    for (const id of String(settings.store.ignoredChannels ?? "").split(",")) {
        const t = id.trim();
        if (t) out.add(t);
    }
    return out;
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

function shownName(id: string, { name, type }: Original, keep = getIgnored()): string {
    return id === editing || keep.has(id) ? name : computeClean(name, type);
}

/** Puts a name in Phoenix's copy of the channel, and keeps what another plugin added around the old one. */
function rename(id: string, { name, type }: Original, wanted: string): boolean {
    const current = String(ChannelStore.getChannel(id)?.name ?? "");
    const old = [name, computeClean(name, type)].find(known => current.includes(known));
    return updateChannel(id, { name: old === undefined ? wanted : current.replace(old, () => wanted) });
}

/** Shows the name a channel should have now. */
async function refresh(id: string) {
    const original = originals.get(id);
    if (!original || rename(id, original, shownName(id, original))) return;
    try {
        // Not sent since the start, so ask for it. The interceptors below pick the name.
        const { body } = await RestAPI.get(`/channels/${id}`);
        dispatchGatewayEvent(THREADS.has(body.type) ? "THREAD_UPDATE" : "CHANNEL_UPDATE", body);
    } catch (error) {
        log.warn(`could not refresh channel ${id}:`, error);
    }
}

async function applyIgnored() {
    const before = ignored;
    ignored = getIgnored();
    for (const id of [...before, ...ignored]) {
        if (before.has(id) !== ignored.has(id)) await refresh(id);
    }
}

function stopEditing() {
    clearTimeout(editTimer);
    const id = editing;
    editing = undefined;
    if (id) void refresh(id);
}

function startEditing(id: string) {
    if (id !== editing) {
        stopEditing();
        if (!originals.has(id) || getIgnored().has(id)) return;
        editing = id;
        void refresh(id);
    }
    clearTimeout(editTimer);
    editTimer = setTimeout(stopEditing, EDIT_MS);
}

function canEditThread(id: string): boolean {
    const channel = ChannelStore.getChannel(id);
    if (!channel || !THREADS.has(channel.type)) return false;
    return channel.owner_id === UserStore.getCurrentUser()?.id || PermissionStore.can(PermissionsBits.MANAGE_THREADS, channel);
}

/** The channel of the row an element of the channel list is in. */
function rowChannel(path: Equicord.SurfaceElement[]): string | undefined {
    return path.find(({ nativeKey }) => nativeKey && ChannelStore.getChannel(nativeKey))?.nativeKey;
}

function onMouseDown(event: Equicord.SurfacePointerEvent) {
    const path = event.composedPath();
    if (!path.some(({ nativeId }) => nativeId === CHANNEL_LIST)) return;
    if (event.button === RIGHT_BUTTON) {
        const id = rowChannel(path);
        if (id && canEditThread(id)) {
            gear = undefined;
            startEditing(id);
        }
    } else if (event.button === 0 && path.some(({ nativeId }) => nativeId === GEAR)) {
        const id = rowChannel(path);
        if (!id) return;
        gear = "clicked";
        clickedAt = Date.now();
        startEditing(id);
    }
}

function leaveGear() {
    // The settings cover the window, so the pointer is back on it once they are closed.
    if (!gear || gear === "clicked" && Date.now() - clickedAt < OPENING_MS) return;
    gear = undefined;
    stopEditing();
}

// Phoenix takes in a new name a moment after it was sent, so waiting for the click would be too late.
function onMouseOver(event: Equicord.SurfacePointerEvent) {
    const path = event.composedPath();
    const onButtons = path.some(({ nativeId }) => nativeId === ROW_BUTTONS);
    const onGear = path.some(({ nativeId }) => nativeId === GEAR);
    const id = onButtons || onGear ? rowChannel(path) : undefined;
    if (onGear && !id && !warned) {
        warned = true;
        log.warn("could not tell which channel a gear is for, its settings show the clean name");
    }
    if (!id || !onGear && !PermissionStore.can(PermissionsBits.MANAGE_CHANNELS, ChannelStore.getChannel(id))) {
        leaveGear();
    } else if (gear !== "clicked" || id !== editing) {
        gear = "hovered";
        startEditing(id);
    }
}

/** Cleans channels that came in without passing the interceptors. */
function cleanStored(channels: Record<string, any>[]) {
    const keep = getIgnored();
    for (const ch of channels) {
        if (originals.get(ch.id)?.name === ch.name || !remember(ch)) continue;
        const original = originals.get(ch.id)!;
        rename(ch.id, original, shownName(ch.id, original, keep));
    }
}

const patchChannelContextMenu: NavContextMenuPatchCallback = (children, { channelId }) => {
    if (!channelId) return;
    if (findGroupChildrenByChildId(EDIT_IDS, children) || canEditThread(channelId)) startEditing(channelId);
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

function computeClean(name: string, type: number): string {
    const separator = type === 2 || type === 4 ? " " : "-";
    const cleaned = name
        .normalize("NFKC")
        .replace(/[ᴀʙᴄᴅᴇꜰɢʜɪᴊᴋʟᴍɴᴏᴘǫʀꜱᴛᴜᴠᴡxʏᴢ]/g, m => SMALL_CAPS[m] ?? m)
        .replace(/[^ -~]?\p{Extended_Pictographic}[^ -~]?/gu, "")
        .replace(/-?\|-?/g, separator)
        .replace(/-?[^\p{Letter} -~]-?/gu, separator)
        .replace(/-+/g, "-")
        .replace(/(^-|-$)/g, "");
    return cleaned || name;
}

/** Notes the original name of a channel. False when it is clean already. */
function remember(ch: any): boolean {
    if (typeof ch?.id !== "string" || typeof ch.name !== "string" || !ch.name || ch.type === GROUP_DM) return false;
    const type = Number(ch.type) || 0;
    if (computeClean(ch.name, type) === ch.name) return false;
    if (originals.get(ch.id)?.name !== ch.name) {
        originals.set(ch.id, { name: ch.name, type });
        saveSoon();
    }
    return true;
}

function forget(id: string) {
    if (originals.delete(id)) saveSoon();
}

function cleanChannel(ch: any, keep: Set<string>): boolean {
    if (!remember(ch)) {
        forget(ch?.id);
        return false;
    }
    const name = shownName(ch.id, originals.get(ch.id)!, keep);
    if (name === ch.name) return false;
    ch.name = name;
    return true;
}

function cleanChannelList(list: any[] | undefined, keep: Set<string>): boolean {
    if (!Array.isArray(list)) return false;
    let changed = false;
    for (const ch of list) {
        if (cleanChannel(ch, keep)) changed = true;
    }
    return changed;
}

definePlugin({
    name: "CleanChannelName",
    description: "Remove emoji and decoration from channel names. Reverts to the original while you're editing the channel.",
    authors: [Devs.AutumnVN],
    tags: ["Appearance", "Customisation", "Chat", "Emotes", "Servers"],
    settings,

    async start() {
        ignored = getIgnored();
        // The whole window, to see the pointer come back once the settings are closed.
        removePointerProvider = addSurfacePropsProvider("base", () => ({
            onMouseDownCapture: onMouseDown,
            onMouseOverCapture: onMouseOver,
            onMouseLeaveCapture: () => { if (gear === "hovered") leaveGear(); },
        }));
        const saved = await DataStore.get<Record<string, Original>>(NAMES_KEY);
        for (const [id, original] of Object.entries(saved ?? {})) {
            if (!originals.has(id)) originals.set(id, original);
        }
        cleanStored(ChannelStore.getChannels());
    },

    stop() {
        removePointerProvider?.();
        for (const [id, original] of originals) {
            if (rename(id, original, original.name)) originals.delete(id);
        }
        save();
    },

    onBeforeRestRequest(request) {
        const id = request.method === "PATCH" ? request.url.match(/\/channels\/(\d+)(?:\?|$)/)?.[1] : undefined;
        const original = id && originals.get(id);
        if (!original || getIgnored().has(id) || request.body?.name !== computeClean(original.name, original.type)) return;
        request.body.name = original.name;
        if (id === editing) showToast?.("Kept the original channel name. Check Keep Original Name in its menu to use the clean one.", "info");
    },

    contextMenus: {
        "channel-context": patchChannelContextMenu,
        "channel-category-context": patchChannelContextMenu,
        "thread-context": patchChannelContextMenu,
    },

    gateway: {
        "equicord:channel-select": stopEditing,
        "equicord:guild-channels"({ guildId }: { guildId: string; }) {
            cleanStored(ChannelStore.getChannels(guildId));
        },
        CHANNEL_DELETE: ({ id }: { id: string; }) => forget(id),
        THREAD_DELETE: ({ id }: { id: string; }) => forget(id),
    },

    gatewayBefore: {
        READY(data: any) {
            const keep = getIgnored();
            let changed = false;
            if (Array.isArray(data?.guilds)) {
                for (const g of data.guilds) {
                    if (cleanChannelList(g?.channels, keep)) changed = true;
                    if (cleanChannelList(g?.partial_updates?.channels, keep)) changed = true;
                    if (cleanChannelList(g?.threads, keep)) changed = true;
                }
            }
            if (changed) return data;
        },
        GUILD_CREATE(data: any) {
            const keep = getIgnored();
            const chChanged = cleanChannelList(data?.channels, keep);
            const thChanged = cleanChannelList(data?.threads, keep);
            if (chChanged || thChanged) return data;
        },
        CHANNEL_CREATE(data: any) {
            if (cleanChannel(data, getIgnored())) return data;
        },
        CHANNEL_UPDATE(data: any) {
            if (cleanChannel(data, getIgnored())) return data;
        },
        THREAD_CREATE(data: any) {
            if (cleanChannel(data, getIgnored())) return data;
        },
        THREAD_UPDATE(data: any) {
            if (cleanChannel(data, getIgnored())) return data;
        },
        THREAD_LIST_SYNC(data: any) {
            if (cleanChannelList(data?.threads, getIgnored())) return data;
        },
    },
});

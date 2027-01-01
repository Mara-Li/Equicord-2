import * as DataStore from "@api/DataStore";
import { plugins } from "@api/PluginManager";
import { Settings, SettingsStore } from "@api/Settings";
import { UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { openModal } from "@utils/modal";
import { listPluginSettings, openExternal, relaunch } from "@utils/native";
import definePlugin from "@utils/types";

const KNOWN_KEY = "NewPluginsManager_knownSettings";
const KNOWN_PLUGINS_KEY = "NewPluginsManager_knownPlugins";
const LEGACY_KEY = "NewPluginsManager_KnownPlugins";

type PluginSettings = Record<string, string[]>;
type PluginChange = { name: string; isNew: boolean };

let hasSeen = false;
let fallbackTimer: number | undefined;
let running = false;
let closeChanges: (() => void) | undefined;

function showChanges(changes: PluginChange[], known: PluginSettings): void {
    const title = `New Plugins and Settings (${changes.length})`;
    let editing = false;
    let saving = false;
    const original = new Map<string, boolean>();
    const pending = new Set<string>();
    const cards: Equicord.UiNode[] = [];
    const required: Equicord.UiNode[] = [];
    for (const { name, isNew } of changes) {
        const plugin = plugins[name];
        const group = plugin?.required ? required : cards;
        if (relaunch && plugin?.requiresRestart && !plugin.required)
            original.set(`plugins.${name}.enabled`, Settings.plugins[name]?.enabled ?? plugin.enabledByDefault);
        group.push({ type: "plugin_card", name, isNew });
    }
    cards.push(...required);
    const rows: Equicord.UiNode[] = [];
    for (let i = 0; i < cards.length; i += 2) {
        const children: Equicord.UiNode[] = [];
        for (const card of [cards[i], cards[i + 1]]) {
            children.push({
                type: "stack", width: 250, flexGrow: 1, flexShrink: 1,
                children: card ? [card] : [],
            });
        }
        rows.push({ type: "row", gap: 16, wrap: true, align: "stretch", children });
    }

    const body = (): Equicord.UiNode => ({
        type: "stack",
        minWidth: 0,
        width: cards.length > 1 ? 640 : undefined,
        flexShrink: 1,
        gap: 16,
        children: [
            {
                type: "stack",
                gap: 8,
                children: [
                    { type: "text", text: "New plugins have been added since your last visit. Enable any you'd like or continue to dismiss.", color: "muted", size: 13 },
                    {
                        type: "row",
                        gap: 4,
                        wrap: true,
                        children: [
                            { type: "text", text: "Equicord is Open Source Software. If you enjoy using it, consider supporting us", size: 13 },
                            { type: "row", action: "sponsor", children: [{ type: "text", text: "here", color: "link", size: 13 }] },
                        ],
                    },
                ],
            },
            {
                type: "scroll",
                id: "new-plugins",
                maxHeight: 408,
                reservedHeight: 260,
                gap: 16,
                children: cards.length > 1 ? rows : cards,
            },
            {
                type: "row",
                gap: 8,
                justify: "between",
                flexShrink: 0,
                children: [
                    { type: "button", id: "hide", label: "Don't show this again", variant: "secondary", action: "hide" },
                    { type: "button", id: "continue", label: pending.size ? "Restart" : "Continue", variant: "primary", action: pending.size ? "restart" : "continue" },
                ],
            },
        ],
    });

    function onToggle(value: boolean, path: string) {
        const restart = pending.size > 0;
        if (original.get(path) === value) pending.delete(path);
        else pending.add(path);
        if (!editing && restart !== (pending.size > 0)) modal.update({ body: body() });
    }

    function cleanup() {
        for (const path of original.keys()) SettingsStore.removeChangeListener(path, onToggle);
        if (closeChanges === close) closeChanges = undefined;
    }

    const modal = openModal({
        title,
        size: "md",
        body: body(),
        async onAction(action) {
            if (saving || closeChanges !== close) return;
            if (action === "sponsor") {
                openExternal?.("https://github.com/sponsors/thororen1234");
            } else if (action === "hide") {
                Settings.plugins.NewPluginsManager.enabled = false;
            } else if (action === "continue" || action === "restart") {
                if ((action === "restart") !== (pending.size > 0)) return;
                saving = true;
                try {
                    await DataStore.set(KNOWN_KEY, known);
                } finally {
                    saving = false;
                }
                if (closeChanges !== close) return;
                close();
                if (action === "restart" && pending.size) relaunch?.();
            } else if (action === "back") {
                editing = false;
                modal.update({ title, size: "md", body: body() });
            } else if (action.startsWith("settings:")) {
                const name = action.slice("settings:".length);
                if (!changes.some(change => change.name === name)) return;
                editing = true;
                modal.update({
                    title: name,
                    size: "lg",
                    body: {
                        type: "stack",
                        gap: 12,
                        children: [
                            { type: "plugin_settings", name },
                            { type: "button", id: "back", label: "Back", action: "back" },
                        ],
                    },
                });
            }
        },
        onClose: cleanup,
    });

    function close() {
        cleanup();
        modal.close();
    }

    if (modal.native) {
        closeChanges = close;
        for (const path of original.keys()) SettingsStore.addChangeListener(path, onToggle);
        hasSeen = true;
    }
}

async function checkForNewPlugins(): Promise<void> {
    if (!running || hasSeen) return;
    const saved = await DataStore.get<PluginSettings>(KNOWN_KEY);
    const imported = saved ? undefined : await DataStore.get<[string, string[]][]>("NewPluginsManager_KnownSettings");
    const previousNames = saved || imported ? undefined : (await DataStore.get<string[]>(KNOWN_PLUGINS_KEY))
        ?? (await DataStore.get<string[]>(LEGACY_KEY));
    if (!running || hasSeen) return;

    const current = Object.entries(listPluginSettings?.() ?? {});
    if (!current.length) return;
    const changes: PluginChange[] = [];
    const known = new Map(Array.isArray(imported) ? imported : Object.entries(saved ?? {}));
    for (const name of previousNames ?? []) known.set(name, []);

    for (const [name, keys] of current) {
        const settings = keys.filter(key => key !== "enabled");
        const previous = known.get(name);
        if ((saved || imported) && (!previous || settings.some(setting => !previous.includes(setting)))) {
            changes.push({ name, isNew: previous === undefined });
        }
        known.set(name, [...new Set([...(previous ?? []), ...settings])]);
    }

    const updated = Object.fromEntries(known);
    if (changes.length) {
        changes.sort((a, b) => Number(b.isNew) - Number(a.isNew) || a.name.localeCompare(b.name));
        showChanges(changes, updated);
    } else {
        hasSeen = true;
        if (!saved) await DataStore.set(KNOWN_KEY, updated);
    }
}

definePlugin({
    name: "NewPluginsManager",
    description: "Utility that notifies you when new plugins are added to Equicord",
    tags: ["Utility"],
    authors: [Devs.Sqaaakoi],
    enabledByDefault: true,

    start() {
        running = true;
        hasSeen = false;
        if (UserStore.getCurrentUser()?.id) {
            fallbackTimer = setTimeout(() => {
                fallbackTimer = undefined;
                void checkForNewPlugins();
            }, 1500);
        }
    },

    stop() {
        running = false;
        if (fallbackTimer !== undefined) {
            clearTimeout(fallbackTimer);
            fallbackTimer = undefined;
        }
        closeChanges?.();
    },

    gateway: {
        READY() {
            if (fallbackTimer !== undefined) {
                clearTimeout(fallbackTimer);
                fallbackTimer = undefined;
            }
            void checkForNewPlugins();
        },
    },
});

import { findGroupChildrenByChildId, NavContextMenuPatchCallback } from "@api/ContextMenu";
import { GuildStore } from "@api/Stores";

import { Config, Kind, KIND_KEYS, KindRules, KINDS, Rules, rulesFor, ServerRules } from "./names";

type Store = Omit<Config, "ignored">;
type Choice = { label: string; value: string; };

const MOST_SERVERS = 8;
const FANCY_CHOICES = [
    { label: "Replaced", value: "true" },
    { label: "As Written", value: "false" },
] as const;
export const CASING_CHOICES = [
    { label: "Title Case", value: "title" },
    { label: "Capitalize Each Word", value: "capitalize" },
    { label: "Unchanged", value: "none" },
] as const;
const SPACES_CHOICES = [
    { label: "Dashes", value: "false" },
    { label: "Spaces", value: "true" },
] as const;

let shownKind: Kind | undefined;
let shownServer: string | undefined;
let search = "";

function setServer(store: Store, guildId: string, changes: ServerRules) {
    const { [guildId]: old, ...servers } = store.servers;
    const next = { ...old, ...changes };
    if (next.disabled || next.kinds && Object.keys(next.kinds).length) servers[guildId] = next;
    store.servers = servers;
}

/** An empty value follows the settings above again. */
function setRule(store: Store, kind: Kind, guildId: string | undefined, key: keyof Rules, value: string) {
    const { [kind]: old, ...others } = (guildId ? store.servers[guildId]?.kinds : store.kinds) ?? {};
    const { [key]: _, ...rules } = old ?? {} as Partial<Rules>;
    const next = value.trim() ? { ...rules, [key]: key === "spaces" || key === "fancy" ? value === "true" : value } : rules;
    const kinds: KindRules = Object.keys(next).length ? { ...others, [kind]: next } : others;
    if (guildId) setServer(store, guildId, { kinds });
    else store.kinds = kinds;
}

function serverName(guildId: string): string {
    return GuildStore.getGuild(guildId)?.name ?? `Unknown Server (${guildId})`;
}

function linkRow(label: string, detail: string, action: string): Equicord.UiNode {
    return {
        type: "row",
        gap: 8,
        align: "center",
        justify: "between",
        children: [
            { type: "text", text: label, weight: 600, flexGrow: 1 },
            { type: "text", text: detail, size: 12, color: "muted" },
            { type: "button", id: action, label: "Edit", variant: "secondary", size: "small", action },
        ],
    };
}

function kindRows(own: KindRules | undefined): Equicord.UiNode[] {
    return KIND_KEYS.map(kind => linkRow(KINDS[kind].label, own?.[kind] ? "Own Settings" : "", `kind:${kind}`));
}

function ruleSelect(title: string, key: keyof Rules, choices: readonly Choice[], own: Partial<Rules> | undefined, above: Rules): Equicord.UiNode[] {
    const followed = choices.find(({ value }) => value === String(above[key]))?.label;
    return [
        { type: "text", text: title, weight: 600 },
        {
            type: "select",
            id: key,
            value: String(own?.[key] ?? ""),
            options: [{ label: `Default (${followed})`, value: "" }, ...choices],
            action: `rule:${key}`,
        },
    ];
}

function pageHeader(title: string): Equicord.UiNode {
    return {
        type: "row",
        gap: 8,
        align: "center",
        justify: "between",
        children: [
            { type: "text", text: title, size: 16, weight: 500, flexGrow: 1 },
            { type: "button", id: "back", label: "Back", variant: "secondary", size: "small", action: "back" },
        ],
    };
}

function renderKind(store: Store, kind: Kind, guildId?: string): Equicord.UiNode[] {
    const own = (guildId ? store.servers[guildId]?.kinds : store.kinds)?.[kind];
    const above = guildId ? rulesFor(store, kind) : rulesFor(store);
    return [
        pageHeader(guildId ? `${serverName(guildId)}, ${KINDS[kind].label}` : KINDS[kind].label),
        ...ruleSelect("Fancy Letters", "fancy", FANCY_CHOICES, own, above),
        ...ruleSelect("Dashes", "spaces", SPACES_CHOICES, own, above),
        ...ruleSelect("Letter Case", "casing", CASING_CHOICES, own, above),
        { type: "text", text: "Characters to Keep", weight: 600 },
        { type: "text", text: "When fancy letters are replaced. Leave empty to use the default list.", size: 12, color: "muted" },
        {
            type: "input",
            // The field keeps its text while its id stays, so each page needs its own.
            id: `kept:${guildId ?? ""}:${kind}`,
            value: own?.keptCharacters ?? "",
            placeholder: above.keptCharacters,
            action: "rule:keptCharacters",
        },
    ];
}

function renderServer(store: Store, guildId: string): Equicord.UiNode[] {
    const server = store.servers[guildId];
    return [
        pageHeader(serverName(guildId)),
        { type: "switch", id: "server-enabled", label: "Enabled on This Server", description: "Turn off to show the original names of this server.", value: !server?.disabled, action: "server-enabled" },
        ...server?.disabled ? [] : kindRows(server?.kinds),
        { type: "button", id: "server-reset", label: "Use Global Settings", variant: "danger_secondary", size: "small", disabled: !server, action: "server-reset" },
    ];
}

function renderHome(store: Store): Equicord.UiNode[] {
    const query = search.trim().toLowerCase();
    const found = query
        ? GuildStore.getGuilds()
            .filter(({ id, name }) => id === query || String(name ?? "").toLowerCase().includes(query))
            .slice(0, MOST_SERVERS)
            .map(({ id }) => String(id))
        : Object.keys(store.servers);
    const detail = (id: string) => store.servers[id]?.disabled ? "Original Names" : store.servers[id] ? "Own Settings" : "";
    return [
        { type: "heading", title: "Kinds of Channel", description: "Each kind follows the settings above, unless you change it here." },
        ...kindRows(store.kinds),
        { type: "heading", title: "Servers", description: "Search a server to give it its own settings." },
        { type: "input", id: "server-search", value: search, placeholder: "Server name or ID", action: "server-search" },
        ...found.map(id => linkRow(serverName(id), detail(id), `server:${id}`)),
        ...query && !found.length ? [{ type: "text", text: "No servers found.", size: 12, color: "muted" } as const] : [],
    ];
}

/** Whether a kind or a server is open, which hides the global settings. */
export function isPageOpen(): boolean {
    return Boolean(shownKind || shownServer);
}

export function renderPages(store: Store): Equicord.UiNode {
    let children: Equicord.UiNode[];
    if (shownKind) children = renderKind(store, shownKind, shownServer);
    else if (shownServer) children = renderServer(store, shownServer);
    else children = renderHome(store);
    return { type: "stack", gap: 8, children };
}

export function onPageAction(store: Store, action: string, value = "") {
    const [name, target] = action.split(":");
    if (name === "back") {
        if (shownKind) shownKind = undefined;
        else shownServer = undefined;
    } else if (name === "kind") {
        shownKind = target as Kind;
    } else if (name === "server") {
        shownServer = target;
    } else if (name === "server-search") {
        search = value;
    } else if (name === "rule" && shownKind) {
        setRule(store, shownKind, shownServer, target as keyof Rules, value);
    } else if (name === "server-enabled" && shownServer) {
        setServer(store, shownServer, { disabled: value !== "true" });
    } else if (name === "server-reset" && shownServer) {
        setServer(store, shownServer, { disabled: false, kinds: {} });
    }
}

export function serverMenu(getStore: () => Store): NavContextMenuPatchCallback {
    return (children, { guildId }) => {
        // Folders open the same menu, without this row.
        if (!guildId || !findGroupChildrenByChildId("privacy", children)) return;
        const store = getStore();
        const server = store.servers[guildId];
        const disabled = Boolean(server?.disabled);
        const kindMenu = (kind: Kind): Equicord.ContextMenuChildItem => {
            const rules = rulesFor(store, kind, guildId);
            const choices = (key: keyof Rules, options: readonly Choice[], prefix: string) => options.map(({ label, value }) => ({
                id: `vc-channel-polish-${kind}-${key}-${value}`,
                label: `${prefix}: ${label}`,
                radio: true,
                checked: String(rules[key]) === value,
                onClick: () => setRule(getStore(), kind, guildId, key, value),
            }));
            return {
                id: `vc-channel-polish-${kind}`,
                label: KINDS[kind].label,
                disabled,
                children: [
                    {
                        id: `vc-channel-polish-${kind}-fancy`,
                        label: "Replace Fancy Letters",
                        checked: rules.fancy,
                        onClick: () => setRule(getStore(), kind, guildId, "fancy", String(!rules.fancy)),
                    },
                    {
                        id: `vc-channel-polish-${kind}-spaces`,
                        label: "Dashes as Spaces",
                        checked: rules.spaces,
                        onClick: () => setRule(getStore(), kind, guildId, "spaces", String(!rules.spaces)),
                    },
                    { type: "separator" },
                    ...choices("casing", CASING_CHOICES, "Case"),
                ],
            };
        };
        children.push({
            id: "vc-channel-polish-server",
            label: "Channel Polish",
            children: [
                {
                    id: "vc-channel-polish-server-enabled",
                    label: "Enabled on This Server",
                    checked: !disabled,
                    onClick: () => setServer(getStore(), guildId, { disabled: !disabled }),
                },
                { type: "separator" },
                ...KIND_KEYS.map(kindMenu),
                { type: "separator" },
                {
                    id: "vc-channel-polish-server-reset",
                    label: "Use Global Settings",
                    disabled: !server,
                    onClick: () => setServer(getStore(), guildId, { disabled: false, kinds: {} }),
                },
            ],
        });
    };
}

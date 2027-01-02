import { addHeaderBarButton } from "@api/HeaderBar";
import { openModal } from "@utils/modal";
import { sendGatewayPayload } from "@api/Gateway";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { GuildStore, RelationshipStore, UserStore } from "@api/Stores";
import { getCachedUser } from "@api/Users";
import { Devs } from "@utils/constants";
import { memberEvents } from "@utils/memberEvents";
import { openUserProfile } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    sortByAffinity: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Whether to sort implicit relationships by their affinity to you.",
        onChange: refresh,
    },
});

interface Affinity {
    user_id?: string;
    otherUserId?: string;
    other_user_id?: string;
    communication_rank?: number;
    communicationRank?: number;
}

let ranks: Map<string, number> | undefined;
let status = "";
let search = "";
let limit = 25;
let generation = 0;
let lookup: ReturnType<typeof setTimeout> | undefined;
const missing = new Set<string>();
const names = new Map<string, { name: string; username?: string; }>();

function reset() {
    clearTimeout(lookup);
    lookup = undefined;
    missing.clear();
    names.clear();
    generation++;
    ranks = undefined;
    status = search = "";
    limit = 25;
}

let panel: Equicord.CustomModalHandle | undefined;
let removeButton: (() => void) | undefined;

function affinityRanks(items: Affinity[]) {
    const users = new Map<string, number>();
    const self = UserStore.getCurrentUser()?.id;
    for (const item of items) {
        const id = item.user_id ?? item.other_user_id ?? item.otherUserId;
        if (!id || !/^\d+$/.test(id) || id === self) continue;
        const rank = item.communication_rank ?? item.communicationRank ?? Number.MAX_SAFE_INTEGER;
        users.set(id, Math.min(users.get(id) ?? rank, rank));
    }
    return users;
}

function implicitUsers(affinities: Map<string, number>) {
    const rows = [];
    for (const [id, rank] of affinities) {
        const type = RelationshipStore.getRelationship(id)?.type;
        if (type && type !== 5) continue;
        const user = UserStore.getUser(id);
        const cached = user?.username ? undefined : getCachedUser(id);
        const username = user?.username || cached?.username;
        const name = user?.global_name || cached?.globalName || username;
        rows.push({ id, name, username, rank: rank === Number.MAX_SAFE_INTEGER ? 0 : rank });
    }
    return rows;
}

function loadNames() {
    const guilds = GuildStore.getGuilds().map(g => g.id).filter(Boolean);
    const ids = [...missing];
    const nonce = String(BigInt(Date.now() - 1420070400000) << 22n);
    status = guilds.length ? "" : "No servers to search.";
    let offset = 0;
    function requestMembers() {
        lookup = undefined;
        while (guilds.length && missing.size) {
            const guild_id = guilds[guilds.length - 1];
            const user_ids = ids.slice(offset, offset + 100).filter(id => missing.has(id));
            offset += 100;
            if (offset >= ids.length) {
                guilds.pop();
                offset = 0;
            }
            if (!user_ids.length) continue;
            try {
                sendGatewayPayload(8, { guild_id, user_ids, presences: true, nonce });
            } catch {
                status = "Could not request members.";
                break;
            }
            lookup = setTimeout(requestMembers, 1000);
            break;
        }
        if (lookup === undefined) refresh();
    }
    requestMembers();
}

function render(modal: boolean): Equicord.UiNode {
    if (!ranks && !status) {
        const request = generation;
        const account = UserStore.getCurrentUser()?.id;
        status = "Loading relationships...";
        RestAPI.get<{ user_affinities: Affinity[]; }>({ url: "/users/@me/affinities/users" }).then(({ ok, body }) => {
            if (request !== generation) return;
            if (account !== UserStore.getCurrentUser()?.id) {
                reset();
                panel?.close();
                panel = undefined;
                return;
            }
            if (!ok || !Array.isArray(body?.user_affinities)) throw new Error("Affinities unavailable");
            ranks = affinityRanks(body.user_affinities);
            status = "";
            for (const user of implicitUsers(ranks)) {
                if (!user.name) missing.add(user.id);
            }
            if (missing.size) loadNames();
        }).catch(() => {
            if (request === generation) status = "Could not load relationships.";
        }).finally(() => {
            if (request === generation) refresh();
        });
    }
    const heading = { type: "heading" as const, title: "Implicit Relationships" };
    const children: Equicord.UiNode[] = [
        { type: "row", gap: 8, children: [
            { type: "input", id: "search", value: search, placeholder: "Search users", action: "search" },
            { type: "button", id: "refresh", label: "Refresh", action: "refresh" },
        ] },
    ];
    if (!modal) children.unshift(heading);
    if (!ranks) children.push({ type: "text", text: status, color: "muted" });
    else {
        const query = search.trim().toLowerCase();
        const users = [];
        missing.clear();
        names.clear();
        for (const { id, rank, name, username } of implicitUsers(ranks)) {
            if (!name) {
                missing.add(id);
                continue;
            }
            names.set(id, { name, username });
            if (!`${name} ${username ?? ""} ${id}`.toLowerCase().includes(query)) continue;
            users.push({ id, name, username, rank });
        }
        heading.title += ` (${users.length})`;
        if (missing.size && status) children.push({ type: "text", text: status, color: "muted" });
        if (missing.size) children.push({
            type: "button", id: "load-names", label: lookup === undefined ? "Load Names" : "Loading Names...",
            action: "load-names", disabled: lookup !== undefined,
        });
        const byRank = settings.store.sortByAffinity;
        users.sort((a, b) => (byRank ? a.rank - b.rank : 0) || a.name.localeCompare(b.name));
        for (const { id, name, username } of users.slice(0, limit)) {
            children.push({
                type: "row", gap: 8, align: "center", children: [
                    { type: "avatar", userId: id, name, size: 28 },
                    { type: "text", text: modal && username && username !== name ? name + " (@" + username + ")" : name, flexGrow: 1 },
                    { type: "button", id: "profile-" + id, label: "Show Profile", action: id, size: "small" },
                ],
            });
        }
        if (users.length > limit) children.push({ type: "button", id: "more", label: "Show More", action: "more" });
        if (!users.length) children.push({ type: "text", text: query ? "No matches" : "No implicit relationships", color: "muted" });
    }
    if (modal) return { type: "scroll", id: "implicit-users", maxHeight: 440, gap: 8, children };
    return { type: "stack", gap: 10, children };
}

function handleAction(action: string, value?: string) {
    if (action === "refresh") reset();
    else if (action === "load-names" && lookup === undefined && missing.size) {
        loadNames();
    } else if (action === "search") {
        search = value ?? "";
        limit = 25;
    } else if (action === "more") limit += 25;
    else if (ranks?.has(action)) openUserProfile?.(action);
}

function refresh() {
    equicord.refreshSettingsTab();
    panel?.update({ body: render(true) });
}

function nameChanged(user?: { id: string; username?: string; global_name?: string | null; }) {
    if (!user?.username) return false;
    const previous = names.get(user.id);
    if (!previous) return missing.has(user.id);
    return previous.username !== user.username || previous.name !== (user.global_name || user.username);
}

function refreshName(data: Record<string, any>) {
    if (nameChanged(data.author ?? data.user ?? data.member?.user)) refresh();
}

function showImplicit() {
    if (panel || !UserStore.getCurrentUser()?.id) return;
    const modal = openModal({
        title: "Implicit Relationships",
        body: render(true),
        onAction(action, value) {
            handleAction(action, value);
            refresh();
        },
        onClose() {
            if (panel !== modal) return;
            panel = undefined;
            reset();
        },
    });
    if (modal.native) panel = modal;
}

definePlugin({
    name: "ImplicitRelationships",
    description: "Shows people you interact with who are outside your friends list.",
    tags: ["Friends", "Servers"],
    authors: [Devs.Dolfies],
    isVencord: true,
    settings,
    start() {
        removeButton = addHeaderBarButton("implicit-relationships", {
            location: "friendstoolbar",
            label: "Implicit",
            showLabel: true,
            tooltip: "Implicit Relationships",
            onClick: showImplicit,
        });
    },
    stop() {
        removeButton?.();
        removeButton = undefined;
        reset();
        panel?.close();
        panel = undefined;
    },
    gateway: {
        READY() {
            reset();
            panel?.close();
            panel = undefined;
        },
        RELATIONSHIP_ADD: refresh,
        RELATIONSHIP_UPDATE: refresh,
        RELATIONSHIP_REMOVE: refresh,
        ...memberEvents((_, members) => {
            if (members.some(member => nameChanged(member?.user))) refresh();
        }),
        MESSAGE_CREATE: refreshName,
        MESSAGE_UPDATE: refreshName,
        VOICE_STATE_UPDATE: refreshName,
    },
    toolboxActions: {
        "Implicit Relationships": showImplicit,
        "Open Relationships Settings": () => equicord.openSettingsTab(),
    },
    settingsTab: { render: () => render(false), onAction: handleAction },
});

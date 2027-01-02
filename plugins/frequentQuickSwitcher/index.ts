import { addKeyListener, KeyboardEvent, removeKeyListener } from "@api/Keyboard";
import { isPluginEnabled } from "@api/PluginManager";
import { listServerListElements } from "@api/ServerList";
import { ChannelStore, FrecencyStore, GuildStore, UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { openModal } from "@utils/modal";
import { openChannel } from "@utils/native";
import definePlugin from "@utils/types";
import { loadTags, openDmForUser, queryTaggedUsers } from "../friendTags/search";

const MAX_RESULTS = 20;

let picker: { modal: Equicord.CustomModalHandle; refresh(): void; } | undefined;

function formatChannelLabel(channel: Record<string, any>): { title: string; subtitle: string; } {
    if (channel.guild_id) {
        const guild = GuildStore.getGuild(String(channel.guild_id));
        return {
            title: `#${channel.name || channel.id}`,
            subtitle: guild?.name ? String(guild.name) : `Server ${channel.guild_id}`,
        };
    }
    if (channel.name) {
        return { title: String(channel.name), subtitle: "Group DM" };
    }
    const recipients: any[] = Array.isArray(channel.recipients) && channel.recipients.length
        ? channel.recipients : Array.isArray(channel.recipient_ids) ? channel.recipient_ids : [];
    const users = recipients.map(recipient => {
        const id = typeof recipient === "string" ? recipient : recipient?.id;
        return (id && UserStore.getUser(id)) || recipient;
    });
    const names = users.map(user => user?.global_name || user?.username).filter(Boolean);
    return {
        title: names.length ? names.join(", ") : `DM ${channel.id}`,
        subtitle: channel.type === 3 || recipients.length > 1 ? "Group DM" : "Direct Message",
    };
}

function getFrequentChannels(synced: Equicord.FrecencySettings | undefined) {
    const hidden = new Set(listServerListElements()
        .filter(entry => entry.meta.position === "guild" && entry.meta.hideGuild && !entry.hidden)
        .map(entry => entry.target));
    const out: { id: string; name: string; title: string; subtitle: string; uses: number; }[] = [];
    for (const [id, item] of Object.entries(synced?.guildAndChannelFrecency?.guildAndChannels ?? {})) {
        const ch = ChannelStore.getChannel(id);
        if (!ch || ch.guild_id && hidden.has(String(ch.guild_id))) continue;
        out.push({ id, name: ch.name ?? "", uses: item.totalUses, ...formatChannelLabel(ch) });
    }
    return out.sort((a, b) => b.uses - a.uses);
}

function closePicker() {
    picker?.modal.close();
    picker = undefined;
}

function refreshPicker() {
    picker?.refresh();
}

function openFrequentSwitcher(): void {
    if (picker) return;
    let query = "";
    let synced = FrecencyStore.getCurrentValue();
    let channels = getFrequentChannels(synced);
    let tags: Record<string, string[]> | undefined;
    const buildBody = (): Equicord.UiNode => {
        const q = query.trim().toLowerCase();
        const tagged = q.includes("&") ? tags : undefined;
        const results = tagged
            ? queryTaggedUsers(tagged, q).slice(0, MAX_RESULTS).map(item => ({
                id: item.userId,
                label: `${item.label} · ${item.tags.map(tag => "&" + tag).join(", ")}`,
            }))
            : channels.filter(item => item.name.includes(query))
                .slice(0, MAX_RESULTS).map(item => ({
                    id: item.id,
                    label: `${item.title} · ${item.subtitle} (${item.uses})`,
                }));
        const rows: Equicord.UiNode[] = results.length
            ? results.map(item => ({
                type: "button",
                id: `fqs-open-${item.id}`,
                label: item.label,
                variant: "secondary",
                action: tagged ? `dm:${item.id}` : `open:${item.id}`,
            }))
            : [{
                type: "text",
                text: tagged ? "No matching tagged users." : query || channels.length
                    ? "No frequent channels match that filter."
                    : "Visit channels to build your frequent channels list.",
                color: "muted",
            }];
        return {
            type: "stack",
            gap: 8,
            children: [
                { type: "input", id: "fqs-query", value: query, placeholder: tags ? "Filter channels or search &tags..." : "Filter frequent channels...", action: "query" },
                { type: "scroll", maxHeight: 340, gap: 6, children: rows },
            ],
        };
    };

    const modal = openModal({
        title: "Frequent Channels",
        size: "md",
        body: buildBody(),
        onClose() {
            if (picker?.modal === modal) picker = undefined;
        },
        onAction(action, value) {
            if (picker?.modal !== modal) return;
            if (action === "query") {
                query = value ?? "";
                modal.update({ body: buildBody() });
            } else if (tags && action.startsWith("dm:")) {
                const id = action.slice(3);
                if (!queryTaggedUsers(tags, query).some(item => item.userId === id)) {
                    modal.update({ body: buildBody() });
                    return;
                }
                closePicker();
                void openDmForUser(id);
            } else if (action.startsWith("open:")) {
                const id = action.slice(5);
                const ch = ChannelStore.getChannel(id);
                if (ch) {
                    openChannel?.(id, ch.guild_id ? String(ch.guild_id) : null);
                    closePicker();
                }
            }
        },
    });
    if (!modal.native) return;
    picker = {
        modal,
        refresh() {
            synced = FrecencyStore.getCurrentValue() ?? synced;
            channels = getFrequentChannels(synced);
            modal.update({ body: buildBody() });
        },
    };
    if (isPluginEnabled("FriendTags")) {
        void loadTags().then(value => {
            if (picker?.modal !== modal) return;
            tags = value;
            modal.update({ body: buildBody() });
        });
    }
    if (!synced) {
        void FrecencyStore.load().then(value => {
            if (picker?.modal !== modal) return;
            synced = value;
            refreshPicker();
        }).catch(() => {});
    }
}

function handleKeydown(e: KeyboardEvent): void {
    if (e.textInputFocused || e.code !== "KeyK" || !(e.ctrlKey || e.metaKey) || e.altKey) return;
    e.preventDefault();
    if (!e.repeat) openFrequentSwitcher();
}

definePlugin({
    name: "FrequentQuickSwitcher",
    description: "Rewrites and filters the quick switcher results to be your most frequent channels",
    tags: ["Shortcuts", "Servers"],
    authors: [Devs.Samwich],

    toolboxActions: {
        "Open Frequent Channels": () => openFrequentSwitcher(),
    },

    headerBarButton: {
        icon: "icons/Clock.svg",
        render: () => ({
            icon: "icons/Clock.svg",
            label: "Frequent Channels",
            tooltip: "Frequent Channels (Ctrl+K)",
            onClick: openFrequentSwitcher,
        }),
    },

    gateway: {
        READY: closePicker,
        READY_SUPPLEMENTAL: refreshPicker,
        GUILD_CREATE: refreshPicker,
        GUILD_UPDATE: refreshPicker,
        GUILD_DELETE: refreshPicker,
        RELATIONSHIP_ADD: refreshPicker,
        RELATIONSHIP_UPDATE: refreshPicker,
        RELATIONSHIP_REMOVE: refreshPicker,
        CHANNEL_CREATE: refreshPicker,
        CHANNEL_UPDATE: refreshPicker,
        CHANNEL_DELETE: refreshPicker,
        CHANNEL_RECIPIENT_ADD: refreshPicker,
        CHANNEL_RECIPIENT_REMOVE: refreshPicker,
        THREAD_CREATE: refreshPicker,
        THREAD_UPDATE: refreshPicker,
        THREAD_DELETE: refreshPicker,
        THREAD_LIST_SYNC: refreshPicker,
        USER_SETTINGS_PROTO_UPDATE(data) {
            if ((data.settings ?? data).type === 2) refreshPicker();
        },
    },

    start() {
        addKeyListener("keydown", handleKeydown);
    },

    stop() {
        closePicker();
        removeKeyListener("keydown", handleKeydown);
    },
});

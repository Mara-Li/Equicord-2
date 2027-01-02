import { addChatBarButton } from "@api/ChatButtons";
import { ChannelStore, DraftStore, GuildStore, UserStore } from "@api/Stores";
import { EquicordDevs } from "@utils/constants";
import { memberEvents } from "@utils/memberEvents";
import { openModal } from "@utils/modal";
import { openChannel } from "@utils/native";
import definePlugin from "@utils/types";

interface DraftEntry {
    channelId: string;
    name: string;
    location: string;
    content: string;
    timestamp: number;
    available: boolean;
}

let removeBtn: (() => void) | undefined;
let modal: Equicord.CustomModalHandle | undefined;
let search = "";
let account: string | undefined;
const recipientNames = new Map<string, string>();

function getChannelDetails(channel: any, channelId: string) {
    if (!channel) {
        return { name: `Unknown channel (${channelId})`, location: "Channel unavailable" };
    }

    if (channel.type === 1 || channel.type === 3) {
        const members = channel.recipients ?? channel.recipient_ids;
        const recipients = (Array.isArray(members) ? members : []).map(recipient => {
            const id = recipient?.id ?? recipient;
            const user = UserStore.getUser(id) ?? recipient;
            const name = user?.global_name || user?.username || String(id);
            if (!channel.name) recipientNames.set(id, name);
            return name;
        }).join(", ");
        return {
            name: channel.name || recipients || "Direct message",
            location: channel.type === 3 ? "Group message" : "Direct message",
        };
    }

    const guild = GuildStore.getGuild(channel.guild_id);
    const parent = channel.parent_id ? ChannelStore.getChannel(channel.parent_id) : undefined;
    const location = [guild?.name || "Server", parent?.name].filter(Boolean).join(" / ");
    return { name: `#${channel.name}`, location };
}

function getDrafts(): DraftEntry[] {
    recipientNames.clear();
    if (!UserStore.getCurrentUser()?.id) return [];
    const drafts: DraftEntry[] = [];
    for (const { channelId, draft, timestamp } of DraftStore.getDrafts()) {
        if (!draft.trim()) continue;
        const channel = ChannelStore.getChannel(channelId);
        const { name, location } = getChannelDetails(channel, channelId);
        drafts.push({ channelId, name, location, content: draft, timestamp, available: !!channel });
    }

    return drafts.sort((a, b) => b.timestamp - a.timestamp || a.channelId.localeCompare(b.channelId));
}

function buildBody(): Equicord.UiNode {
    const drafts = getDrafts();
    const query = search.trim().toLocaleLowerCase();
    const results = query ? drafts.filter(draft =>
        [draft.name, draft.location, draft.content, draft.channelId].some(value => value.toLocaleLowerCase().includes(query))
    ) : drafts;
    const count = query ? `${results.length} of ${drafts.length}` : drafts.length;
    const emptyMessage = drafts.length ? "No matching drafts." : "No unsent drafts.";

    return {
        type: "stack",
        gap: 12,
        children: [
            { type: "input", id: "draft-search", label: "Search drafts", autoFocus: true, value: search, placeholder: "Search channels, servers, or draft text", action: "search" },
            { type: "text", text: `${count} ${drafts.length === 1 ? "draft" : "drafts"}`, size: 12, color: "muted" },
            results.length
                ? {
                    type: "scroll",
                    maxHeight: 420,
                    gap: 8,
                    children: results.map(draft => ({
                        type: "card",
                        bordered: true,
                        padding: 14,
                        children: [{
                            type: "row",
                            gap: 16,
                            align: "center",
                            justify: "between",
                            children: [
                                {
                                    type: "stack",
                                    gap: 4,
                                    flexGrow: 1,
                                    children: [
                                        { type: "text", text: draft.name, weight: 600 },
                                        { type: "text", text: draft.location, size: 12, color: "muted" },
                                        { type: "text", text: draft.content.length > 500 ? draft.content.slice(0, 500).replace(/[\uD800-\uDBFF]$/, "") + "…" : draft.content },
                                    ],
                                },
                                { type: "button", id: `draft-jump-${draft.channelId}`, label: "Jump", size: "small", disabled: !draft.available, action: `jump:${draft.channelId}` },
                            ],
                        }],
                    })),
                }
                : { type: "text", text: emptyMessage, color: "muted" },
        ],
    };
}

function closeDraftNavigator() {
    modal?.close();
    modal = undefined;
    recipientNames.clear();
    account = undefined;
    search = "";
}

function refreshDrafts() {
    if (!modal) return;
    if (account !== UserStore.getCurrentUser()?.id) return closeDraftNavigator();
    modal.update({ body: buildBody() });
}

function recipientChanged(id?: string) {
    if (!id || !recipientNames.has(id)) return false;
    const user = UserStore.getUser(id);
    return user && recipientNames.get(id) !== (user.global_name || user.username || id);
}

function refreshRecipient(data: Record<string, any>) {
    if (recipientChanged(data.author?.id ?? data.member?.user?.id ?? data.user?.id ?? data.id)) refreshDrafts();
}

function openDraftNavigator() {
    closeDraftNavigator();
    account = UserStore.getCurrentUser()?.id;
    const opened = openModal({
        title: "Draft Navigator",
        size: "md",
        body: buildBody(),
        footer: [{ id: "draft-close", label: "Close", variant: "secondary", action: "close" }],
        onAction(action, value) {
            if (modal !== opened) return;
            if (action === "close" || account !== UserStore.getCurrentUser()?.id) return closeDraftNavigator();
            if (action.startsWith("jump:")) {
                const [, channelId] = action.split(":");
                const channel = ChannelStore.getChannel(channelId);
                if (!channel) return refreshDrafts();
                openChannel?.(channelId, channel.guild_id || null);
                return closeDraftNavigator();
            }
            if (action === "search") search = value ?? "";
            opened.update({ body: buildBody() });
        },
        onClose() {
            if (modal !== opened) return;
            modal = undefined;
            recipientNames.clear();
            account = undefined;
            search = "";
        },
    });
    if (opened.native) modal = opened;
}

definePlugin({
    name: "DraftNavigator",
    description: "Search unsent drafts, preview their text, and jump to the channel.",
    tags: ["Chat", "Utility"],
    authors: [EquicordDevs.rot],

    toolboxActions: {
        "Open Draft Navigator": openDraftNavigator,
    },

    settingsAboutComponent: () => ({
        type: "button", id: "open-draft-navigator", label: "Open Draft Navigator", action: "open",
    }),
    onAboutAction(action) {
        if (action === "open") openDraftNavigator();
    },

    start() {
        removeBtn = addChatBarButton("draft-navigator", {
            chat: "any",
            icon: "icons/Paper.svg",
            tooltip: "Draft Navigator",
            onClick: openDraftNavigator,
        });
    },

    stop() {
        removeBtn?.();
        removeBtn = undefined;
        closeDraftNavigator();
    },

    gateway: {
        ...memberEvents((_, members) => {
            if (recipientNames.size && members.some(m => recipientChanged(m?.user?.id))) refreshDrafts();
        }),
        "equicord:draft-change": refreshDrafts,
        READY: refreshDrafts,
        READY_SUPPLEMENTAL: refreshDrafts,
        USER_UPDATE: refreshDrafts,
        MESSAGE_CREATE: refreshRecipient,
        VOICE_STATE_UPDATE: refreshRecipient,
        RELATIONSHIP_ADD: refreshRecipient,
        RELATIONSHIP_UPDATE: refreshRecipient,
        GUILD_CREATE: refreshDrafts,
        GUILD_UPDATE: refreshDrafts,
        GUILD_DELETE: refreshDrafts,
        CHANNEL_CREATE: refreshDrafts,
        CHANNEL_UPDATE: refreshDrafts,
        CHANNEL_DELETE: refreshDrafts,
        CHANNEL_RECIPIENT_ADD: refreshDrafts,
        CHANNEL_RECIPIENT_REMOVE: refreshDrafts,
        THREAD_LIST_SYNC: refreshDrafts,
        THREAD_CREATE: refreshDrafts,
        THREAD_UPDATE: refreshDrafts,
        THREAD_DELETE: refreshDrafts,
    },
});

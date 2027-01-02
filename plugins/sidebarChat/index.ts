import { NavContextMenuPatchCallback } from "@api/ContextMenu";
import { addHeaderBarButton, updateHeaderBarButton } from "@api/HeaderBar";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, MessageStore, PermissionStore, RelationshipStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { Devs, EquicordDevs, PermissionsBits } from "@utils/constants";
import { messagePreview } from "@utils/inlineMarkdown";
import { openChannel, openExternal, showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    persistSidebar: {
        type: OptionType.BOOLEAN,
        description: "Keep the sidebar chat open across Discord restarts",
        default: true,
        onChange(value: boolean) {
            if (!value) settings.store.sidebarChannelId = "";
            else if (activeChannelId) settings.store.sidebarChannelId = activeChannelId;
        },
    },
    persistPopoutWindows: {
        type: OptionType.BOOLEAN,
        description: "Restore open popout chats after Discord restarts.",
        default: true,
        onChange(value: boolean) {
            if (!value) {
                settings.store.persistedPopoutWindowIds = [];
                return;
            }
            syncPersistedPopoutWindows(true);
        },
    },
    persistedPopoutWindowIds: {
        type: OptionType.CUSTOM,
        description: "Persisted popout chat channel IDs.",
        default: [] as string[],
        hidden: true,
    },
    popoutAlwaysOnTop: {
        type: OptionType.BOOLEAN,
        description: "Keep popout chat windows above all others.",
        default: true,
    },
    sidebarChannelId: {
        type: OptionType.STRING,
        default: "",
        hidden: true,
    },
});

const BUTTON_ID = "sidebar-chat";
const cleanups: (() => void)[] = [];
const openPopoutChannelIds = new Set<string>();
let running = false;
let activeChannelId = "";
let activeGuildId: string | undefined;
let activeRecipientId: string | undefined;
let previousChannelId = "";
type Message = Record<string, any>;
type Change = (messages: Message[]) => Message[];
let sidebarMessages: Message[] = [];
let pending: Change[] | undefined;

function canOpenChannel(channelId: string): boolean {
    const ch = ChannelStore.getChannel(channelId);
    if (!ch) return true;
    return ch.type !== 4 && ch.type !== 14;
}

function canViewChannel(channelId: string | undefined): boolean {
    const channel = channelId ? ChannelStore.getChannel(channelId) : undefined;
    return Boolean(channel && channel.type !== 4 && (PermissionStore.can(PermissionsBits.VIEW_CHANNEL, channel) || channel.type === 3));
}

function syncPersistedPopoutWindows(persistOverride?: boolean): void {
    const persist = persistOverride ?? settings.store.persistPopoutWindows;
    settings.store.persistedPopoutWindowIds = persist ? [...openPopoutChannelIds] : [];
}

function togglePopoutChannel(channelId: string): void {
    if (!channelId || !canOpenChannel(channelId)) return;
    if (openPopoutChannelIds.has(channelId)) {
        openPopoutChannelIds.delete(channelId);
        syncPersistedPopoutWindows();
        renderPanel();
        return;
    }
    openPopoutChannelIds.add(channelId);
    syncPersistedPopoutWindows();
    const guild = ChannelStore.getChannel(channelId)?.guild_id ?? "@me";
    openExternal?.(`discord://-/channels/${guild}/${channelId}`);
    renderPanel();
}

function findDmChannelId(userId: string): string | undefined {
    const existing = ChannelStore.getChannels().find(ch => {
        if (ch?.type !== 1) return false;
        const recipients: any[] = Array.isArray(ch.recipients) ? ch.recipients : [];
        const recipientIds: string[] = Array.isArray(ch.recipient_ids) ? ch.recipient_ids.map(String) : [];
        return recipientIds.includes(userId) || recipients.some(r => String(r?.id) === userId);
    });
    return existing?.id ? String(existing.id) : undefined;
}

async function resolveDmChannelId(userId: string): Promise<string | null> {
    const existing = findDmChannelId(userId);
    if (existing) return existing;
    try {
        const res = await RestAPI.post<{ id?: string; }>({
            url: "/users/@me/channels",
            body: { recipient_id: userId },
        });
        return res.body?.id ? String(res.body.id) : null;
    } catch {
        return null;
    }
}

function panel(name: string, recipientName?: string): Equicord.UiNode | null {
    if (!activeChannelId) return null;
    const isPopout = openPopoutChannelIds.has(activeChannelId);
    const controls: Equicord.UiNode[] = [
        {
            type: "button",
            id: "switch-sidebar-channel",
            label: "Switch Channels",
            icon: "icons/ArrowsLeftRight.svg",
            variant: "secondary",
            size: "small",
            action: "switch",
        },
        {
            type: "button",
            id: "open-sidebar-channel",
            label: isPopout ? "Close Popout" : "Popout Chat",
            icon: isPopout ? "icons/XSmall.svg" : "icons/WindowLaunch.svg",
            variant: "secondary",
            size: "small",
            action: "popout",
        },
        {
            type: "button",
            id: "close-sidebar",
            label: "Close",
            icon: "icons/XSmall.svg",
            variant: "danger_secondary",
            size: "small",
            action: "close",
        },
    ];

    return {
        type: "stack",
        gap: 6,
        children: [
            { type: "heading", title: name },
            ...(sidebarMessages.length
                ? sidebarMessages.map(message => ({
                    type: "row" as const, gap: 4, align: "center" as const,
                    children: [
                        {
                            type: "text" as const, flexGrow: 1,
                            text: `${(activeRecipientId && message.author?.id === activeRecipientId && recipientName)
                                || message.author?.global_name || message.author?.username || "Unknown"}: `
                                + (messagePreview(message) || "No text").slice(0, 160),
                        },
                        {
                            type: "button" as const, label: "", id: `jump-${message.id}`, action: `jump:${message.id}`,
                            icon: "icons/ChatArrowRight.svg", tooltip: "Jump to Message",
                        },
                    ],
                }))
                : [{ type: "text" as const, text: "No recent messages.", color: "muted" as const }]),
            { type: "row", gap: 6, children: controls },
        ],
    };
}

function renderPanel() {
    const active = Boolean(activeChannelId);
    const channel = active ? ChannelStore.getChannel(activeChannelId) : undefined;
    activeGuildId = channel?.guild_id ?? undefined;
    const dm = channel?.type === 1 || channel?.type === 3;
    const recipient = dm ? channel.recipients?.[0] : undefined;
    const id = dm ? recipient?.id ?? channel.recipient_ids?.[0] : undefined;
    activeRecipientId = channel?.type === 1 ? id : undefined;
    const user = (id && UserStore.getUser(id)) || recipient;
    const recipientName = (id && RelationshipStore.getRelationship(id)?.nickname) || user?.global_name || user?.username;
    const name = channel?.name || recipientName || (dm ? "DM" : "Chat");
    updateHeaderBarButton(BUTTON_ID, {
        icon: active ? "icons/PanelClosed.svg" : "icons/PanelOpen.svg",
        tooltip: active ? `Sidebar Chat: ${name}` : "Open Sidebar Chat",
        active,
        color: active ? "brand" : "default",
        popout: panel(name, recipientName),
    });
}

function changeMessages(change: Change) {
    pending?.push(change);
    sidebarMessages = change(sidebarMessages);
    renderPanel();
}

async function openSidebar(channelId: string) {
    if (!running || !canOpenChannel(channelId)) return;
    pending = undefined;
    if (activeChannelId && activeChannelId !== channelId) {
        previousChannelId = activeChannelId;
    }
    activeChannelId = channelId;
    if (settings.store.persistSidebar) settings.store.sidebarChannelId = channelId;
    sidebarMessages = MessageStore.getMessages(channelId, 8);
    renderPanel();
    if (sidebarMessages.length === 8) return;
    const changes: Change[] = [];
    pending = changes;
    try {
        const response = await RestAPI.get<Message[]>({ url: `/channels/${channelId}/messages`, query: { limit: 8 } });
        if (pending !== changes || !Array.isArray(response.body)) return;
        const history = response.body.slice(0, 8).reverse();
        sidebarMessages = changes.reduce((messages, change) => change(messages), history);
        renderPanel();
    } catch (error) {
        if (pending === changes && !sidebarMessages.length) showToast?.(`Could not load sidebar chat: ${String(error)}`, "warning");
    } finally {
        if (pending === changes) pending = undefined;
    }
}

async function openSidebarForUser(userId: string) {
    const channelId = await resolveDmChannelId(userId);
    if (!running) return;
    if (channelId) {
        await openSidebar(channelId);
        return;
    }
    showToast?.("SidebarChat: could not open DM channel for user.", "warning");
}

async function togglePopoutForUser(userId: string) {
    const channelId = await resolveDmChannelId(userId);
    if (!running) return;
    if (channelId) {
        togglePopoutChannel(channelId);
        return;
    }
    showToast?.("SidebarChat: could not open DM channel for popout.", "warning");
}

const channelContextPatch: NavContextMenuPatchCallback = (children, { channelId }) => {
    if (!channelId || !canViewChannel(channelId)) return;
    children.push([
        {
            id: `${BUTTON_ID}-channel`,
            label: "Open Sidebar Chat",
            onClick() {
                void openSidebar(channelId);
            },
        },
        {
            id: `${BUTTON_ID}-popout-channel`,
            label: openPopoutChannelIds.has(channelId) ? "Close popout chat" : "Popout chat",
            onClick() {
                togglePopoutChannel(channelId);
            },
        },
    ]);
};

function closeSidebar() {
    pending = undefined;
    if (activeChannelId) previousChannelId = activeChannelId;
    activeChannelId = "";
    settings.store.sidebarChannelId = "";
    sidebarMessages = [];
    renderPanel();
}

function refreshChannel(channel: { id?: string; }) {
    if (activeChannelId && channel.id === activeChannelId) renderPanel();
}

function refreshRecipient(user?: { id?: string; }) {
    if (activeRecipientId && user?.id === activeRecipientId) renderPanel();
}

function removeChannel(channel: { id?: string; }) {
    const id = String(channel?.id ?? "");
    if (!id) return;
    if (openPopoutChannelIds.delete(id)) syncPersistedPopoutWindows();
    if (id === activeChannelId) closeSidebar();
    if (id === previousChannelId) previousChannelId = "";
}

definePlugin({
    name: "SidebarChat",
    description: "Open a channel or DM as a sidebar or a popout.",
    tags: ["Appearance", "Chat", "Servers"],
    authors: [Devs.Joona, EquicordDevs.justjxke],
    settings,
    contextMenus: {
        "user-context": (children, { userId }) => {
            if (!userId || userId === UserStore.getCurrentUser()?.id) return;
            const channelId = findDmChannelId(userId);
            children.push([
                {
                    id: `${BUTTON_ID}-user`,
                    label: "Open Sidebar Chat",
                    onClick() {
                        void openSidebarForUser(userId);
                    },
                },
                {
                    id: `${BUTTON_ID}-popout-user`,
                    label: channelId && openPopoutChannelIds.has(channelId) ? "Close popout chat" : "Popout chat",
                    onClick() {
                        void togglePopoutForUser(userId);
                    },
                },
            ]);
        },
        "channel-context": channelContextPatch,
        "thread-context": channelContextPatch,
        "gdm-context": channelContextPatch,
    },

    toolboxActions: {
        "Open Previous Chat"() {
            if (previousChannelId) void openSidebar(previousChannelId);
        },
    },

    start() {
        running = true;
        if (settings.store.persistPopoutWindows && Array.isArray(settings.store.persistedPopoutWindowIds)) {
            for (const id of settings.store.persistedPopoutWindowIds) {
                if (typeof id === "string" && id) openPopoutChannelIds.add(id);
            }
        }
        cleanups.push(
            addHeaderBarButton(BUTTON_ID, {
                icon: "icons/PanelOpen.svg",
                tooltip: "Open Sidebar Chat",
                active: false,
                color: "default",
                onClick({ action, channelId }) {
                    if (action?.startsWith("jump:")) {
                        const messageId = action.slice(5);
                        if (activeChannelId && sidebarMessages.some(m => m.id === messageId)) {
                            openChannel?.(activeChannelId, ChannelStore.getChannel(activeChannelId)?.guild_id ?? null, messageId);
                        }
                    } else if (action === "close") closeSidebar();
                    else if (action === "switch") {
                        const main = SelectedChannelStore.getChannelId() ?? channelId;
                        if (!activeChannelId || !main || main === activeChannelId || !canOpenChannel(main)) return;
                        if (openChannel?.(activeChannelId, ChannelStore.getChannel(activeChannelId)?.guild_id ?? null)) {
                            void openSidebar(main);
                        }
                    } else if ((action === "popout" || action === "open") && activeChannelId) {
                        togglePopoutChannel(activeChannelId);
                    } else if (activeChannelId && (!channelId || activeChannelId === channelId)) {
                        closeSidebar();
                    } else if (channelId) {
                        void openSidebar(channelId);
                    } else if (previousChannelId) {
                        void openSidebar(previousChannelId);
                    }
                },
            }),
        );
        if (settings.store.persistSidebar && settings.store.sidebarChannelId) void openSidebar(settings.store.sidebarChannelId);
    },

    stop() {
        running = false;
        pending = undefined;
        syncPersistedPopoutWindows();
        openPopoutChannelIds.clear();
        activeChannelId = "";
        activeRecipientId = undefined;
        previousChannelId = "";
        sidebarMessages = [];
        cleanups.splice(0).forEach(remove => remove());
    },

    gateway: {
        READY() {
            if (activeChannelId) renderPanel();
        },
        READY_SUPPLEMENTAL({ lazy_private_channels }) {
            if (!activeChannelId || !Array.isArray(lazy_private_channels)) return;
            if (lazy_private_channels.some(channel => channel?.id === activeChannelId)) renderPanel();
        },
        GUILD_CREATE({ id }) {
            if (activeChannelId && ChannelStore.getChannel(activeChannelId)?.guild_id === id) renderPanel();
        },
        GUILD_DELETE({ id }) {
            if (activeGuildId && activeGuildId === id) removeChannel({ id: activeChannelId });
        },
        CHANNEL_CREATE: refreshChannel,
        CHANNEL_UPDATE: refreshChannel,
        THREAD_CREATE: refreshChannel,
        THREAD_UPDATE: refreshChannel,
        THREAD_LIST_SYNC({ guild_id }) {
            if (activeChannelId && ChannelStore.getChannel(activeChannelId)?.guild_id === guild_id) renderPanel();
        },
        CHANNEL_DELETE: removeChannel,
        THREAD_DELETE: removeChannel,
        RELATIONSHIP_ADD: refreshRecipient,
        RELATIONSHIP_UPDATE: refreshRecipient,
        RELATIONSHIP_REMOVE: refreshRecipient,
        USER_UPDATE: refreshRecipient,
        CHANNEL_RECIPIENT_ADD({ user }) {
            refreshRecipient(user);
        },
        VOICE_STATE_UPDATE({ member }) {
            refreshRecipient(member?.user);
        },
        GUILD_MEMBER_ADD({ user }) {
            refreshRecipient(user);
        },
        GUILD_MEMBER_UPDATE({ user }) {
            refreshRecipient(user);
        },
        GUILD_MEMBERS_CHUNK({ members }) {
            if (!activeRecipientId || !Array.isArray(members)) return;
            if (members.some(member => member?.user?.id === activeRecipientId)) renderPanel();
        },
        MESSAGE_CREATE(message) {
            if (message.channel_id !== activeChannelId) return refreshRecipient(message.author);
            changeMessages(messages => [...messages.filter(entry => entry.id !== message.id), message].slice(-8));
        },
        MESSAGE_UPDATE(message) {
            if (message.channel_id !== activeChannelId) return;
            changeMessages(messages => messages.map(entry => entry.id === message.id ? { ...entry, ...message } : entry));
        },
        MESSAGE_DELETE(message) {
            if (message.channel_id !== activeChannelId) return;
            changeMessages(messages => messages.filter(entry => entry.id !== message.id));
        },
        MESSAGE_DELETE_BULK(data) {
            if (data.channel_id !== activeChannelId || !Array.isArray(data.ids)) return;
            const removed = new Set(data.ids.map(String));
            changeMessages(messages => messages.filter(entry => !removed.has(String(entry.id))));
        },
    },
});

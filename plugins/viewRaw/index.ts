import { addContextMenuItem } from "@api/ContextMenu";
import { addMessagePopoverButton, updateMessagePopoverButton } from "@api/MessagePopover";
import { definePluginSettings, migratePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, UserProfileStore, UserStore } from "@api/Stores";
import { copyToClipboard } from "@utils/clipboard";
import { Devs } from "@utils/constants";
import { openModal } from "@utils/modal";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";
import { getContextMessage } from "./messageContext";

const SENSITIVE_KEYS = new Set([
    "email",
    "phone",
    "token",
    "mfa_enabled",
    "storeCountry",
    "store_country",
    "personalConnectionId",
    "personal_connection_id",
]);

let running = false;
let removeMessageContext: (() => void) | null = null;
const cleanups: (() => void)[] = [];

function getPopoverTooltip(): string {
    return settings.store.clickMethod === "Right"
        ? "Copy Raw (Left Click) / View Raw (Right Click)"
        : "View Raw (Left Click) / Copy Raw (Right Click)";
}

function syncMessageContextMenu(): void {
    if (!running) return;
    if (settings.store.messageContextMenu) {
        if (!removeMessageContext) {
            removeMessageContext = addContextMenuItem("message", {
                icon: "icons/AngleBrackets.svg",
                id: "vc-view-message-raw",
                label: "View Raw",
                requires: "message",
                onClick: handleViewRaw("message"),
            });
        }
    } else if (removeMessageContext) {
        removeMessageContext();
        removeMessageContext = null;
    }
}

const settings = definePluginSettings({
    clickMethod: {
        description: "Change the button to view the raw content/data of any message.",
        type: OptionType.SELECT,
        options: [
            { label: "Left Click to view the raw content.", value: "Left", default: true },
            { label: "Right click to view the raw content.", value: "Right" },
        ],
        onChange() {
            if (!running) return;
            updateMessagePopoverButton("view-raw", {
                tooltip: getPopoverTooltip(),
                clickMethod: settings.store.clickMethod,
            });
        },
    },
    messageContextMenu: {
        description: "Show in message context menu",
        type: OptionType.BOOLEAN,
        default: false,
        onChange() {
            syncMessageContextMenu();
        },
    },
    sortKeys: {
        description: "Alphabetically sort the keys of the raw data.",
        type: OptionType.BOOLEAN,
        default: true,
    },
    stripSensitiveData: {
        description: "Remove sensitive data from the raw data, such as your email and phone number.",
        type: OptionType.BOOLEAN,
        default: true,
    },
});

function sanitize(value: any): any {
    if (value instanceof Date) return value.toJSON();
    if (Array.isArray(value)) return value.map(sanitize);
    if (!value || typeof value !== "object") return value;
    const keys = Object.keys(value);
    if (settings.store.sortKeys) keys.sort((a, b) => a.localeCompare(b));
    const out: Record<string, any> = {};
    for (const k of keys) {
        if (settings.store.stripSensitiveData && SENSITIVE_KEYS.has(k)) continue;
        out[k] = sanitize(value[k]);
    }
    return out;
}

function cleanMessage(msg: Record<string, any>): Record<string, any> {
    const copy = sanitize(msg);
    if (copy && typeof copy === "object") {
        delete copy.editHistory;
        delete copy.deleted;
        delete copy.firstEditTimestamp;
        if (Array.isArray(copy.attachments)) {
            for (const att of copy.attachments) {
                if (att && typeof att === "object") delete att.deleted;
            }
        }
    }
    return copy;
}

function renderRole({ guildId, channelId, roleId }: Equicord.ContextMenuContext) {
    guildId ||= channelId && ChannelStore.getChannel(channelId)?.guild_id;
    if (!guildId || !roleId) return null;
    const roles = GuildStore.getGuild(guildId)?.roles;
    const role = Array.isArray(roles) ? roles.find(item => String(item.id) === roleId) : roles?.[roleId];
    return role ? { onClick: handleViewRaw("role", role) } : null;
}

function handleViewRaw(kind: "message" | "guild" | "channel" | "role" | "user" | "profile", source?: "left" | "right" | object) {
    return async (event: Equicord.UiClickEvent) => {
        let data: any = source;
        if (kind === "message") {
            data = await getContextMessage(event);
        } else if (kind === "guild") {
            data = event.guildId ? GuildStore.getGuild(event.guildId) : undefined;
        } else if (kind === "channel") {
            data = event.channelId ? ChannelStore.getChannel(event.channelId) : undefined;
        } else if (kind === "user") {
            data = event.userId ? UserStore.getUser(event.userId) : undefined;
        }

        if (!data) return;

        const wantsCopy = (source === "left" && settings.store.clickMethod === "Right")
            || (source === "right" && settings.store.clickMethod === "Left");
        if (kind === "message" && wantsCopy) {
            const message = (data.messageSnapshots ?? data.message_snapshots)?.[0]?.message ?? data;
            const content = message.content;
            if (typeof content !== "string" || !content) {
                showToast?.("Can't copy empty message.", "critical");
                return;
            }
            if (copyToClipboard?.(content)) showToast?.("Copied to clipboard!", "success");
            return;
        }

        const cleaned = kind === "message" ? cleanMessage(data) : sanitize(data);
        const formatted = JSON.stringify(cleaned, null, 4);
        const rawContent = kind === "message" ? data.content : undefined;
        const typeLabel = kind.charAt(0).toUpperCase() + kind.slice(1);

        const children: Equicord.UiNode[] = [];
        if (typeof rawContent === "string" && rawContent) {
            children.push(
                { type: "text", text: "Message Content", size: 12, weight: 600, color: "muted" },
                { type: "code", text: rawContent, selectable: true },
                { type: "text", text: `${typeLabel} Data`, size: 12, weight: 600, color: "muted" },
            );
        }
        children.push({ type: "code", text: formatted, language: "json", selectable: true });

        const footer: Equicord.CustomModalFooterButton[] = [{
            id: "viewraw-copy-json",
            label: `Copy ${typeLabel} Data`,
            variant: "secondary",
            action: "copy-json",
        }];
        if (typeof rawContent === "string" && rawContent) {
            footer.push({
                id: "viewraw-copy-content",
                label: "Copy Raw Content",
                variant: "secondary",
                action: "copy-content",
            });
        }

        openModal({
            title: `Raw ${typeLabel} Data`,
            size: "xl",
            body: { type: "scroll", id: "viewraw-body", maxHeight: 520, gap: 8, children },
            footer,
            onAction(action) {
                if (action === "copy-content" && typeof rawContent === "string") {
                    if (copyToClipboard?.(rawContent)) {
                        showToast?.("Content copied to clipboard!", "success");
                    }
                } else if (action === "copy-json") {
                    if (copyToClipboard?.(formatted)) {
                        showToast?.(`${typeLabel} data copied to clipboard!`, "success");
                    }
                }
            },
        });
    };
}

migratePluginSettings("ViewRaw", "ViewRawVariant");
definePlugin({
    name: "ViewRaw",
    description: "Copy and view the raw content/data of any message, channel or guild",
    tags: ["Chat", "Developers"],
    authors: [Devs.KingFish, Devs.Ven, Devs.rad, Devs.ImLvna],
    isVencord: true,
    settings,

    start() {
        running = true;
        cleanups.push(
            addMessagePopoverButton("view-raw", {
                icon: "icons/AngleBrackets.svg",
                tooltip: getPopoverTooltip(),
                label: "View Raw",
                clickMethod: settings.store.clickMethod,
                onClick: handleViewRaw("message", "left"),
                onContextMenu: handleViewRaw("message", "right"),
            }),
            addContextMenuItem("guild-context", { icon: "icons/AngleBrackets.svg", id: "vc-view-guild-raw", label: "View Raw", requires: "guild", onClick: handleViewRaw("guild") }),
            addContextMenuItem("guild-settings-role-context", { icon: "icons/AngleBrackets.svg", id: "vc-view-role-raw", label: "View Raw", render: renderRole }),
            addContextMenuItem("dev-context", { icon: "icons/AngleBrackets.svg", id: "vc-view-role-raw", label: "View Raw", render: renderRole }),
            addContextMenuItem("channel-context", { icon: "icons/AngleBrackets.svg", id: "vc-view-channel-raw", label: "View Raw", requires: "channel", onClick: handleViewRaw("channel") }),
            addContextMenuItem("thread-context", { icon: "icons/AngleBrackets.svg", id: "vc-view-thread-raw", label: "View Raw", requires: "channel", onClick: handleViewRaw("channel") }),
            addContextMenuItem("gdm-context", { icon: "icons/AngleBrackets.svg", id: "vc-view-gdm-raw", label: "View Raw", requires: "channel", onClick: handleViewRaw("channel") }),
            addContextMenuItem("user-context", { icon: "icons/AngleBrackets.svg", id: "vc-view-user-raw", label: "View Raw", requires: "user", onClick: handleViewRaw("user") }),
            addContextMenuItem("user-profile-overflow-menu", {
                icon: "icons/AngleBrackets.svg",
                id: "vc-view-profile-raw",
                label: "View Raw",
                render({ userId, guildId }) {
                    if (!userId) return null;
                    const profile = UserProfileStore.getGuildMemberProfile(userId, guildId) ?? UserProfileStore.getUserProfile(userId);
                    return profile ? { onClick: handleViewRaw("profile", profile) } : null;
                },
            }),
        );
        syncMessageContextMenu();
    },

    stop() {
        running = false;
        removeMessageContext?.();
        removeMessageContext = null;
        while (cleanups.length) cleanups.pop()?.();
    },
});

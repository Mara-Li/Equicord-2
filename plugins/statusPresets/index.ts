import { getUserSettingLazy } from "@api/UserSettings";
import { definePluginSettings } from "@api/Settings";
import * as Storage from "@api/Storage";
import { UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

interface DiscordStatus {
    emojiInfo: { animated: boolean; id: string | null; name: string; } | null;
    text: string;
    clearAfter: "TODAY" | number | null;
}

let draftText = "";
let draftEmoji = "";
let draftClearAfter = "NEVER";

function parseEmojiInput(raw: string): DiscordStatus["emojiInfo"] {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    const custom = /^<(a?):([A-Za-z0-9_~]+):(\d+)>$/.exec(trimmed);
    if (custom) return { animated: !!custom[1], id: custom[3], name: custom[2] };
    return { animated: false, id: null, name: trimmed };
}

function nextMidnight(timestamp: number) {
    const now = new Date(timestamp);
    return new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1).getTime();
}

function statusLabel({ emojiInfo, text }: DiscordStatus) {
    if (!emojiInfo) return text;
    const emoji = emojiInfo.id ? `:${emojiInfo.name || emojiInfo.id}:` : emojiInfo.name;
    return `${emoji} ${text}`.trim();
}

function keepStatus(status: DiscordStatus) {
    settings.store.StatusPresets = { ...settings.store.StatusPresets, [status.text]: status };
    showToast?.("Successfully Saved Status", "success");
}

function hasNitro() {
    return Number(UserStore.getCurrentUser()?.premium_type ?? 0) > 0;
}

function setStatus(status: DiscordStatus): void {
    if (status.emojiInfo?.id != null && !hasNitro()) return;
    const now = Date.now();
    const expires = status.clearAfter === "TODAY" ? nextMidnight(now) : status.clearAfter == null ? 0 : now + status.clearAfter;
    void getUserSettingLazy("status", "customStatus").updateSetting({
        text: status.text.trim(),
        expiresAtMs: String(expires),
        emojiId: status.emojiInfo?.id ?? "0",
        emojiName: status.emojiInfo?.name ?? "",
        createdAtMs: String(now),
    });
}

const settings = definePluginSettings({
    StatusPresets: {
        type: OptionType.COMPONENT,
        description: "Status Presets",
        default: {} as Record<string, DiscordStatus>,
        render: (): Equicord.UiNode => {
            const map = settings.store.StatusPresets;
            const entries = Object.entries(map);
            const children: Equicord.UiNode[] = [
                { type: "heading", title: "Saved Status Presets", description: "Save custom statuses and apply them here." },
                {
                    type: "row",
                    gap: 8,
                    children: [
                        { type: "input", id: "sp-emoji", value: draftEmoji, placeholder: "Emoji (optional)", action: "draftEmoji" },
                        { type: "input", id: "sp-text", value: draftText, placeholder: "Custom status text", action: "draftText" },
                    ],
                },
                {
                    type: "row",
                    gap: 8,
                    children: [
                        {
                            type: "select",
                            id: "sp-clear",
                            value: draftClearAfter,
                            grow: true,
                            options: [
                                { label: "Don't clear", value: "NEVER" },
                                { label: "Today", value: "TODAY" },
                                { label: "30 minutes", value: String(30 * 60_000) },
                                { label: "1 hour", value: String(60 * 60_000) },
                                { label: "4 hours", value: String(4 * 60 * 60_000) },
                            ],
                            action: "draftClearAfter",
                        },
                        { type: "button", id: "sp-save", label: "Keep", variant: "primary", size: "small", action: "save" },
                    ],
                },
            ];
            for (const [name, p] of entries) {
                if (!p) continue;
                children.push({
                    type: "row",
                    gap: 8,
                    justify: "between",
                    children: [
                        { type: "text", text: statusLabel(p), size: 13 },
                        {
                            type: "row",
                            gap: 4,
                            children: [
                                { type: "button", id: `sp-apply-${name}`, label: "Apply", variant: "positive", size: "small", action: `apply:${name}` },
                                { type: "button", id: `sp-del-${name}`, label: "Delete Preset", variant: "danger_secondary", size: "small", action: `delete:${name}` },
                            ],
                        },
                    ],
                });
            }
            return { type: "card", gap: 8, padding: 10, bordered: true, children };
        },
        onAction: (action, value) => {
            if (action === "draftText") draftText = value ?? "";
            else if (action === "draftEmoji") draftEmoji = (value ?? "").trim();
            else if (action === "draftClearAfter" && value) draftClearAfter = value;
            else if (action === "save" && (draftText.trim() || draftEmoji)) {
                keepStatus({
                    emojiInfo: parseEmojiInput(draftEmoji),
                    text: draftText.trim(),
                    clearAfter: draftClearAfter === "NEVER" ? null : draftClearAfter === "TODAY" ? "TODAY" : Number(draftClearAfter),
                });
                draftText = "";
                draftEmoji = "";
                draftClearAfter = "NEVER";
            } else if (action.startsWith("apply:")) {
                const preset = settings.store.StatusPresets[action.slice("apply:".length)];
                if (preset) setStatus(preset);
            } else if (action.startsWith("delete:")) {
                const next = { ...settings.store.StatusPresets };
                delete next[action.slice("delete:".length)];
                settings.store.StatusPresets = next;
            }
        },
    },
});

definePlugin({
    name: "StatusPresets",
    description: "Allows you to remember your statuses and set them later",
    authors: [Devs.iamme],
    tags: ["Activity", "Utility"],
    settings,

    contextMenus: {
        account(children) {
            for (const group of children) {
                if (!Array.isArray(group)) continue;
                const index = group.findIndex(row => row.label === "Set Custom Status" || row.label === "Edit Custom Status");
                if (index < 0) continue;
                const current = getUserSettingLazy("status", "customStatus").getSetting();
                const items: Equicord.ContextMenuRow[] = [];
                const text = current?.text?.trim() ?? "";
                const id = current?.emojiId && current.emojiId !== "0" ? current.emojiId : null;
                if (current && (text || id || current.emojiName)) items.push({
                    id: "status-presets-keep", label: "Keep Current Status",
                    onClick() {
                        const emojiInfo = id || current.emojiName ? { id, name: current.emojiName || "", animated: false } : null;
                        const expires = Number(current.expiresAtMs);
                        const created = Number(current.createdAtMs) || Date.now();
                        const clearAfter = expires === nextMidnight(created) ? "TODAY" : expires > created ? expires - created : null;
                        keepStatus({ text, emojiInfo, clearAfter });
                    },
                });
                const remove: Equicord.ContextMenuRow[] = [];
                for (const [key, status] of Object.entries(settings.store.StatusPresets)) {
                    if (!status) continue;
                    const label = statusLabel(status);
                    items.push({
                        id: "status-presets-apply-" + remove.length, label,
                        disabled: status.emojiInfo?.id != null && !hasNitro(),
                        onClick: () => setStatus(status),
                    });
                    remove.push({
                        id: "status-presets-delete-" + remove.length, label,
                        onClick() {
                            const next = { ...settings.store.StatusPresets };
                            delete next[key];
                            settings.store.StatusPresets = next;
                        },
                    });
                }
                if (remove.length) items.push({ id: "status-presets-remove", label: "Delete Preset", children: remove });
                if (items.length) group.splice(index + 1, 0, { id: "status-presets", label: "Status Presets", children: items });
                return;
            }
        },
    },

    start() {
        const saved = Storage.get<Record<string, DiscordStatus>>("StatusPresets", {});
        if (Object.keys(saved).length && !Object.keys(settings.store.StatusPresets).length) {
            settings.store.StatusPresets = saved;
            Storage.delete("StatusPresets");
        }
    },

    stop() {
        draftText = "";
        draftEmoji = "";
        draftClearAfter = "NEVER";
    },
});

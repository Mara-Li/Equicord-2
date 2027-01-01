import { RestAPI } from "@api/RestAPI";
import { copyToClipboard } from "@utils/clipboard";
import { Devs } from "@utils/constants";
import { confirmAction, openModal } from "@utils/modal";
import { showToast } from "@utils/native";
import definePlugin from "@utils/types";

interface FriendInvite {
    code: string;
    expires_at?: string | null;
    uses: number;
    max_uses: number;
}

const url = "/users/@me/invites";
let panel: Equicord.CustomModalHandle | undefined;
let confirming = false;
let invites: FriendInvite[] = [];
let loading = false;
let loadedOnce = false;
let errorText = "";
const copyTimers = new Map<string, number>();

function openCodes() {
    if (panel) return;
    const modal = openModal({
        title: "Your Friend Codes",
        body: buildPanelBody(),
        onAction(action) {
            if (loading || panel !== modal) return;
            if (confirming) {
                if (action === "confirm") void request("revoke");
                else if (action === "cancel") {
                    confirming = false;
                    modal.update({ body: buildPanelBody() });
                }
            } else if (action === "revoke" && invites.length) {
                confirming = true;
                modal.update({ body: {
                    type: "stack", gap: 10, children: [
                        { type: "text", text: "Revoke all friend codes? Anyone with an existing link will lose access to it." },
                        { type: "button", id: "cancel", action: "cancel", label: "Cancel" },
                        { type: "button", id: "confirm", action: "confirm", label: "Revoke All Friend Codes", variant: "danger" },
                    ],
                } });
            } else handleAction(action);
        },
        onClose() {
            if (panel !== modal) return;
            panel = undefined;
            confirming = false;
        },
    });
    if (!modal.native) return;
    panel = modal;
    void request("load");
}

function refreshPanels(): void {
    const body = buildPanelBody();
    equicord.ui.addFriend.update("friend-codes", { node: body });
    if (!confirming) panel?.update({ body });
    equicord.refreshSettingsTab();
}

function buildPanelBody(): Equicord.UiNode {
    const children: Equicord.UiNode[] = [
        {
            type: "row",
            gap: 8,
            justify: "between",
            wrap: true,
            align: "center",
            children: [
                { type: "heading", title: `Friend Codes (${invites.length})` },
                {
                    type: "row",
                    gap: 6,
                    children: [
                        { type: "button", id: "fc-refresh", label: "Refresh", icon: "icons/Refresh.svg", variant: "secondary", size: "small", disabled: loading, action: "refresh" },
                        { type: "button", id: "fc-create", label: "Create Friend Code", icon: "icons/PlusSmall.svg", variant: "positive", size: "small", disabled: loading, action: "create" },
                        { type: "button", id: "fc-revoke", label: "Revoke All", icon: "icons/Trash.svg", variant: "critical-primary", size: "small", disabled: loading || invites.length === 0, action: "revoke" },
                    ],
                },
            ],
        },
    ];

    if (errorText) {
        children.push({ type: "notice", color: "danger", text: errorText });
    }

    if (loading && !invites.length) {
        children.push({ type: "text", text: "Loading friend codes...", color: "muted" });
    } else if (!invites.length) {
        children.push({ type: "text", text: "You have no friend codes yet.", color: "muted" });
    } else {
        for (const invite of invites) {
            const ms = invite.expires_at ? Date.parse(invite.expires_at) : NaN;
            const expiry = Number.isFinite(ms) ? `Expires <t:${Math.floor(ms / 1000)}:R>` : "No expiry";
            children.push({
                type: "card",
                padding: 10,
                bordered: true,
                children: [
                    {
                        type: "row",
                        gap: 8,
                        justify: "between",
                        align: "center",
                        children: [
                            {
                                type: "stack",
                                gap: 2,
                                flexGrow: 1,
                                children: [
                                    { type: "text", text: invite.code, weight: 600 },
                                    {
                                        type: "markdown",
                                        text: `${expiry} · ${invite.uses ?? 0}/${invite.max_uses || "∞"} uses`,
                                        size: 12,
                                        color: "muted",
                                    },
                                ],
                            },
                            {
                                type: "button",
                                id: `fc-copy-${invite.code}`,
                                label: copyTimers.has(invite.code) ? "Copied!" : "Copy",
                                icon: "icons/Copy.svg",
                                variant: copyTimers.has(invite.code) ? "positive" : "primary",
                                size: "small",
                                action: `copy:${invite.code}`,
                            },
                        ],
                    },
                ],
            });
        }
    }

    return { type: "stack", gap: 10, children };
}

async function request(action: "load" | "create" | "revoke"): Promise<void> {
    if (loading || action === "revoke" && !invites.length) return;
    loadedOnce = loading = true;
    confirming = false;
    errorText = "";
    refreshPanels();
    try {
        if (action === "create") {
            const { body } = await RestAPI.post<FriendInvite>({ url, body: {} });
            if (!body?.code) throw new Error("Missing friend code");
            invites.push(body);
        } else if (action === "revoke") {
            await RestAPI.del({ url });
            invites = [];
            showToast?.("Revoked all friend codes.", "success");
        } else {
            const { body } = await RestAPI.get<FriendInvite[]>({ url });
            if (!Array.isArray(body)) throw new Error("Missing friend codes");
            invites = body.filter(invite => invite?.code);
        }
    } catch {
        errorText = action === "create" ? "Failed to create a friend code." : `Failed to ${action} friend codes.`;
    } finally {
        loading = false;
        refreshPanels();
    }
}

function handleAction(action: string): void {
    if (action === "refresh" || action === "mount" && !loadedOnce) {
        void request("load");
    } else if (action === "create") {
        void request("create");
    } else if (action === "revoke" && invites.length && !loading) {
        confirmAction({
            title: "Revoke All Friend Codes",
            body: "Revoke every active friend code on your account?",
            confirmText: "Revoke All",
            onConfirm: () => request("revoke"),
        });
    }
    if (!action.startsWith("copy:")) return;
    const code = action.slice(5);
    if (!invites.some(invite => invite.code === code)) return;
    if (!copyToClipboard?.(`https://discord.gg/${code}`)) {
        showToast?.("Could not copy friend code.", "warning");
        return;
    }
    const timer = copyTimers.get(code);
    if (timer !== undefined) clearTimeout(timer);
    copyTimers.set(code, setTimeout(() => {
        copyTimers.delete(code);
        refreshPanels();
    }, 1000));
    refreshPanels();
}

definePlugin({
    name: "FriendCodes",
    description: "Create, copy and revoke friend codes from Add Friend.",
    tags: ["Friends", "Utility"],
    authors: [Devs.HypedDomi],
    toolboxActions: { "Your Friend Codes": openCodes },
    settingsAboutComponent() {
        if (!loadedOnce) void request("load");
        return buildPanelBody();
    },

    onAboutAction: handleAction,

    start() {
        equicord.ui.addFriend.add("friend-codes", {
            onAction({ action }) {
                if (action) handleAction(action);
            },
        });
    },

    stop() {
        confirming = false;
        for (const timer of copyTimers.values()) clearTimeout(timer);
        copyTimers.clear();
        invites = [];
        loading = loadedOnce = false;
        errorText = "";
        panel?.close();
        panel = undefined;
    },
});

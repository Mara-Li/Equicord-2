import { sendGatewayPayload } from "@api/Gateway";
import { dismissNotice, getCurrentNotice, listNotices, showNotice } from "@api/Notices";
import { definePluginSettings } from "@api/Settings";
import { PresenceStore, UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import definePlugin, { OptionType } from "@utils/types";

const nativeTimeout = equicord.native.hasNativeIdleTimeout?.() === true;

const settings = definePluginSettings({
    idleTimeout: {
        description: "Minutes before Discord goes idle (0 to disable auto-idle)",
        type: OptionType.SLIDER,
        markers: [0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60],
        stickToMarkers: false,
        restartNeeded: true,
        default: 10,
        onChange(minutes) {
            if (nativeTimeout) return;
            if (!minutes) return resetIdle();
            if (!pendingIdle) return;
            clearTimeout(pendingIdle.timer);
            const remaining = pendingIdle.since + minutes * 60_000 - Date.now();
            pendingIdle.timer = setTimeout(pendingIdle.expire, Math.max(0, remaining));
        },
    },
    offlineTimeout: {
        description: "Minutes of inactivity before going from idle to invisible (0 to disable)",
        type: OptionType.SLIDER,
        markers: [0, 30, 60, 90, 120, 150, 180, 210, 240],
        default: 0,
        stickToMarkers: false,
        onChange(minutes) {
            updateOfflineTimer(minutes);
        },
    },
    remainInIdle: {
        description: "When you come back to Discord, remain idle until you confirm you want to go online",
        type: OptionType.BOOLEAN,
        default: true,
        onChange(enabled) {
            if (!enabled) {
                idleSince = null;
                manualOnlineConfirmed = true;
                if (remainNoticeId) {
                    dismissNotice(remainNoticeId);
                    remainNoticeId = null;
                }
            }
        },
    },
});

const BACK_ONLINE_MESSAGE = "Welcome back! Click the button to go online. Click the X to stay idle until reload.";

let manualOnlineConfirmed = false;
let idleSince: number | null = null;
let remainNoticeId: string | null = null;
let pendingIdle: { timer: number; since: number; expire: () => void; } | undefined;
let inactive: { account: string; since: number; afk: boolean; invisible: boolean; timer?: number; } | undefined;

function clearInactivity() {
    clearTimeout(inactive?.timer);
    inactive = undefined;
}

function updateOfflineTimer(minutes: number) {
    const idle = inactive;
    if (!idle) return;
    clearTimeout(idle.timer);
    const remaining = minutes * 60_000 - (Date.now() - idle.since);
    if (idle.invisible && (!minutes || remaining > 0)) {
        if (UserStore.getCurrentUser()?.id !== idle.account) return;
        const current = PresenceStore.getStatus();
        if (current.status !== "idle" && current.status !== "invisible") return;
        sendGatewayPayload(3, { status: "idle", since: idle.since, afk: idle.afk, activities: current.activities });
        idle.invisible = false;
    }
    if (!minutes || idle.invisible) return;
    idle.timer = setTimeout(() => {
        if (inactive !== idle || UserStore.getCurrentUser()?.id !== idle.account) return;
        const current = PresenceStore.getStatus();
        if (current.status !== "idle") return;
        sendGatewayPayload(3, { status: "invisible", since: idle.since, afk: idle.afk, activities: current.activities });
        idle.invisible = true;
    }, Math.max(0, remaining));
}

function trackIdle(since: number, afk: boolean) {
    idleSince ??= since;
    manualOnlineConfirmed = false;
    const account = UserStore.getCurrentUser()?.id;
    if (!account) return clearInactivity();
    if (inactive && inactive.account === account && inactive.since === since) {
        inactive.afk = afk;
        return;
    }
    clearTimeout(inactive?.timer);
    inactive = { account, since, afk, invisible: false };
    updateOfflineTimer(settings.store.offlineTimeout);
}

function resetIdle() {
    clearInactivity();
    clearTimeout(pendingIdle?.timer);
    pendingIdle = undefined;
    if (remainNoticeId) dismissNotice(remainNoticeId);
    remainNoticeId = null;
    idleSince = null;
    manualOnlineConfirmed = false;
}

function confirmBackOnline(): void {
    clearInactivity();
    manualOnlineConfirmed = true;
    idleSince = null;
    if (remainNoticeId) {
        dismissNotice(remainNoticeId);
        remainNoticeId = null;
    }
    const current = PresenceStore.getStatus();
    try {
        sendGatewayPayload(3, {
            status: "online",
            since: null,
            activities: Array.isArray(current?.activities) ? current.activities : [],
            afk: false,
        });
    } catch {}
}

definePlugin({
    name: "CustomIdle",
    description: "Allows you to set the time before Discord goes idle (or disable auto-idle)",
    tags: ["Activity", "Customisation"],
    authors: [Devs.newwares],
    isVencord: true,
    requiresRestart: true,
    settings,

    stop: resetIdle,

    gateway: {
        READY: resetIdle,
    },

    gatewaySendBefore: {
        PRESENCE_UPDATE(d: Record<string, any>) {
            if (!d || typeof d !== "object") return;
            const timeoutMinutes = Number(settings.store.idleTimeout ?? 10);
            if (!nativeTimeout && timeoutMinutes === 0) {
                resetIdle();
                if (d.status !== "idle" || (d.afk !== true && d.since == null)) return;
                d.status = "online";
                d.since = null;
                return d;
            }

            if (d.status !== "online" && d.status !== "idle") {
                resetIdle();
                return;
            }

            clearTimeout(pendingIdle?.timer);
            pendingIdle = undefined;
            if (d.status === "idle") {
                const now = Date.now();
                const since = typeof d.since === "number" && d.since > 0 && d.since <= now ? d.since : null;
                const remaining = since === null ? 0 : since + timeoutMinutes * 60_000 - now;
                if (!nativeTimeout && since !== null && remaining > 0) {
                    clearInactivity();
                    const idle = { ...d };
                    const account = UserStore.getCurrentUser()?.id;
                    const expire = () => {
                        if (pendingIdle?.expire !== expire) return;
                        pendingIdle = undefined;
                        if (!account || UserStore.getCurrentUser()?.id !== account) return;
                        const current = PresenceStore.getStatus();
                        if (current?.status === "invisible" || current?.status === "dnd") return;
                        try {
                            sendGatewayPayload(3, { ...idle, activities: current?.activities ?? idle.activities });
                            trackIdle(since, idle.afk === true);
                        } catch {}
                    };
                    pendingIdle = { timer: setTimeout(expire, remaining), since, expire };
                    d.status = "online";
                    d.since = null;
                    return d;
                }
                trackIdle(since ?? idleSince ?? now, d.afk === true);
                if (inactive?.invisible) {
                    d.status = "invisible";
                    return d;
                }
                return;
            }

            clearInactivity();
            if (idleSince !== null && d.status === "online") {
                if (!settings.store.remainInIdle) {
                    idleSince = null;
                    if (remainNoticeId) {
                        dismissNotice(remainNoticeId);
                        remainNoticeId = null;
                    }
                    return;
                }
                if (!manualOnlineConfirmed) {
                    d.status = "idle";
                    d.since = idleSince;
                    const alreadyQueued =
                        getCurrentNotice()?.message === BACK_ONLINE_MESSAGE ||
                        listNotices().some(n => n.message === BACK_ONLINE_MESSAGE);
                    if (!remainNoticeId && !alreadyQueued) {
                        remainNoticeId = showNotice({
                            message: BACK_ONLINE_MESSAGE,
                            buttonText: "Exit idle",
                            color: "DEFAULT",
                            callback: () => confirmBackOnline(),
                        });
                    }
                    return d;
                }
            }
        },
    },
});

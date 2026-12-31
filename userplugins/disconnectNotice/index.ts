import { dismissNotice, showNotice } from "@api/Notices";
import { showNotification } from "@api/Notifications";
import { definePluginSettings } from "@api/Settings";
import { log } from "@utils/Logger";
import { relaunch } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const CHECK_MS = 5_000;
// Phoenix sends a heartbeat about every 41 seconds while it has a connection, and none without one.
const HEARTBEAT_LIMIT_MS = 60_000;

/** When Phoenix started to sign in again, until Discord answers with READY or RESUMED. */
let signingInSince: number | null = null;
let lastHeartbeat: number | null = null;
let lastCheck = 0;
let lostSince: number | null = null;
let noticeId: string | null = null;
let timer: number | undefined;

const settings = definePluginSettings({
    delay: {
        type: OptionType.SLIDER,
        description: "Seconds Discord gets to reconnect by itself before you are told.",
        displayName: "Delay",
        markers: [5, 10, 15, 30, 60, 120],
        stickToMarkers: false,
        default: 15,
    },
    notification: {
        type: OptionType.BOOLEAN,
        description: "Also show a notification, so you notice it when Discord is in the background.",
        displayName: "Notification",
        default: true,
    },
});

function hideNotice() {
    if (noticeId) dismissNotice(noticeId);
    noticeId = null;
}

function onLost(since: number) {
    lostSince = since;
    const time = new Date(since).toTimeString().slice(0, 5);
    const message = `Discord has been disconnected since ${time}. New messages do not arrive.`;
    log.info(`DisconnectNotice: disconnected since ${time}`);
    noticeId = showNotice({
        message,
        color: "DANGER",
        ...relaunch && { buttonText: "Restart Discord", callback: () => relaunch!() },
    });
    if (settings.store.notification) showNotification({ title: "Discord is disconnected", body: message });
}

function onSignIn() {
    signingInSince ??= Date.now();
}

function onConnected() {
    signingInSince = null;
    // Counts as a heartbeat only once one was seen, so a build that hides them never looks disconnected.
    if (lastHeartbeat !== null) lastHeartbeat = Date.now();
    if (lostSince === null) return;
    log.info(`DisconnectNotice: connected again after ${Math.round((Date.now() - lostSince) / 1000)} s`);
    lostSince = null;
    hideNotice();
}

function check() {
    const now = Date.now();
    // The computer slept, so give Discord the time to notice and reconnect.
    if (now - lastCheck > CHECK_MS * 4) {
        if (signingInSince !== null) signingInSince = now;
        if (lastHeartbeat !== null) lastHeartbeat = now;
    }
    lastCheck = now;
    if (lostSince !== null) return;
    if (signingInSince !== null && now - signingInSince >= settings.store.delay * 1000) onLost(signingInSince);
    else if (lastHeartbeat !== null && now - lastHeartbeat >= HEARTBEAT_LIMIT_MS) onLost(lastHeartbeat);
}

definePlugin({
    name: "DisconnectNotice",
    description: "Tell you when Discord lost its connection and does not get it back by itself.",
    authors: [{ name: "Mara-Li", id: "189390243676422144" }],
    tags: ["Notifications", "Utility"],
    settings,

    start() {
        signingInSince = lastHeartbeat = lostSince = null;
        lastCheck = Date.now();
        timer = setInterval(check, CHECK_MS);
    },

    stop() {
        clearInterval(timer);
        hideNotice();
    },

    gateway: {
        READY: onConnected,
        RESUMED: onConnected,
    },

    gatewaySend: {
        IDENTIFY: onSignIn,
        RESUME: onSignIn,
        HEARTBEAT() {
            lastHeartbeat = Date.now();
        },
    },
});

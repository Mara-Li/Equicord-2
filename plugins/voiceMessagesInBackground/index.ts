import { createAudioPlayer } from "@api/AudioPlayer";
import { addChannelToolbarButton, updateHeaderBarButton } from "@api/HeaderBar";
import { migratePluginSettings } from "@api/Settings";
import { ChannelStore, MessageStore, SelectedChannelStore } from "@api/Stores";
import { EquicordDevs } from "@utils/constants";
import { openChannel } from "@utils/native";
import definePlugin from "@utils/types";

const id = "VoiceMessagesInBackground";
const speeds = [0.5, 0.75, 1, 1.25, 1.5, 2];

migratePluginSettings(id, "Voice Messages In-Background");

interface Playback {
    channelId: string;
    messageId: string;
    position: number;
    duration: number;
    paused: boolean;
    attached: boolean;
    player: Equicord.AudioPlayer;
}

let active: Playback | undefined;
let removeButton: (() => void) | undefined;
let timer: number | undefined;
let speed = 1;

function time(seconds: number) {
    const value = Math.floor(seconds);
    return Math.floor(value / 60) + ":" + String(value % 60).padStart(2, "0");
}

function refresh() {
    if (!active || active.attached) return;
    const { position, duration, paused, channelId } = active;
    const channel = ChannelStore.getChannel(channelId)?.name || "Direct message";
    updateHeaderBarButton(id, {
        visible: true,
        node: {
            type: "row", gap: 6, height: 32, align: "center", children: [
                { type: "icon", icon: "icons/Microphone.svg", size: 17 },
                {
                    type: "stack", action: "toggle", hover: true, padding: 4, tooltip: paused ? "Resume voice message" : "Pause voice message",
                    children: [{ type: "icon", icon: paused ? "icons/Play.svg" : "icons/Pause.svg", size: 16 }],
                },
                {
                    type: "stack", gap: 0, action: "origin", hover: true, tooltip: "Return to " + channel,
                    children: [{ type: "text", text: "Voice message", size: 12 }, { type: "text", text: channel, size: 11, color: "muted" }],
                },
                { type: "text", text: time(position), size: 12 },
                { type: "stack", width: 112, children: [{
                    type: "slider", id: "position", action: "seek", value: position,
                    markers: [0, Math.max(duration, position, 1)], stickToMarkers: false,
                }] },
                { type: "text", text: time(duration), size: 12 },
                { type: "button", id: "speed", label: speed + "×", action: "speed", variant: "secondary", size: "small", tooltip: "Change playback speed" },
                { type: "button", id: "stop", label: "×", action: "stop", variant: "secondary", size: "small", tooltip: "Close voice message player" },
            ],
        },
    });
}

function stopPlayback() {
    if (!active) return;
    const { player } = active;
    active = undefined;
    clearInterval(timer);
    timer = undefined;
    player.delete();
    updateHeaderBarButton(id, { visible: false, node: null });
}

function changeChannel(channelId?: string | null) {
    if (!active || !channelId) return;
    if (channelId === active.channelId) {
        if (!active.attached) stopPlayback();
        return;
    }
    if (!active.attached) return;
    active.attached = false;
    active.player.seek(active.position);
    active.player.unmute();
    if (!active.paused) active.player.play();
    refresh();
}

definePlugin({
    name: "VoiceMessagesInBackground",
    description: "Keeps voice messages playing across chats with a synchronized mini player.",
    tags: ["Voice", "Media", "Chat"],
    authors: [EquicordDevs.ELJoOker],

    start() {
        removeButton = addChannelToolbarButton(id, {
            visible: false,
            onAction({ action, value }) {
                if (!active || active.attached) return;
                if (action === "stop") return stopPlayback();
                if (action === "origin") return openChannel?.(active.channelId);
                if (action === "toggle") {
                    active.paused = !active.paused;
                    if (active.paused) active.player.pause();
                    else active.player.play();
                } else if (action === "speed") {
                    speed = speeds[(speeds.indexOf(speed) + 1) % speeds.length];
                    active.player.speed = speed;
                } else if (action === "seek" && Number.isFinite(Number(value))) {
                    active.position = Math.max(0, Math.min(active.duration || Number(value), Number(value)));
                    active.player.seek(active.position);
                }
                refresh();
            },
        }, 30);
    },

    gateway: {
        "equicord:channel-select"({ channelId }) {
            changeChannel(channelId);
        },
        "equicord:voice-playback"({ channelId, messageId, playing, position }) {
            if (!Number.isFinite(position) || position < 0) return;
            if (active && active.messageId === messageId) {
                if (!active.attached) return;
                active.position = position;
                active.paused = !playing;
                if (!playing && active.duration > 0 && position >= active.duration - 0.1) stopPlayback();
                return;
            }
            if (!playing) return;
            stopPlayback();
            const message = MessageStore.getMessage(channelId, messageId);
            if (!message || !(Number(message.flags) & (1 << 13))) return;
            const attachment = message.attachments?.[0];
            if (!attachment?.url) return;
            const player = createAudioPlayer(attachment.url, {
                persistent: true, preload: true, speed,
                onEnded() { if (active?.player === player) stopPlayback(); },
                onError() { if (active?.player === player) stopPlayback(); },
            });
            const state: Playback = {
                player, channelId, messageId, position, duration: Number(attachment.duration_secs) || 0,
                attached: true, paused: false,
            };
            active = state;
            player.mute();
            player.seek(position);
            void player.duration?.then(value => {
                if (active !== state || !Number.isFinite(value) || value <= 0) return;
                state.duration = value;
                if (state.paused && state.position >= value - 0.1) return stopPlayback();
                refresh();
            }).catch(() => { if (active === state) stopPlayback(); });
            timer = setInterval(() => {
                if (active !== state) return;
                changeChannel(SelectedChannelStore.getChannelId());
                if (active !== state || state.attached || state.paused) return;
                void player.time?.then(value => {
                    if (active !== state || state.paused || !Number.isFinite(value)) return;
                    state.position = value;
                    refresh();
                }).catch(() => { if (active === state) stopPlayback(); });
            }, 200);
        },
        MEDIA_PLAYBACK_RATE_UPDATE({ playbackType, rate }) {
            if (playbackType !== "voice_message" || !speeds.includes(rate)) return;
            speed = rate;
            if (active) active.player.speed = speed;
            refresh();
        },
    },

    stop() {
        stopPlayback();
        removeButton?.();
        removeButton = undefined;
        speed = 1;
    },
});

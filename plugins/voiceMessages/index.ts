import { addContextMenuItem } from "@api/ContextMenu";
import { pickFiles } from "@api/Files";
import { isPluginEnabled } from "@api/PluginManager";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings, Settings } from "@api/Settings";
import { ChannelStore, PermissionStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { Devs, PermissionsBits } from "@utils/constants";
import { openModal } from "@utils/modal";
import { showToast, voiceMessageReply, voiceRecording } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";
import { DISCORD_EPOCH } from "../shared/snowflake";

const settings = definePluginSettings({
    noiseSuppression: {
        type: OptionType.BOOLEAN,
        description: "Noise Suppression",
        default: true,
    },
});

function canSend(channelId?: string) {
    const channel = channelId && ChannelStore.getChannel(channelId);
    return !!channel && (!channel.guild_id || (PermissionStore.can(PermissionsBits.SEND_VOICE_MESSAGES, channel)
        && PermissionStore.can(PermissionsBits.SEND_MESSAGES, channel)));
}

let generation = 0;

let removeMenu: (() => void) | null = null;
let closePreview: (() => void) | undefined;

definePlugin({
    name: "VoiceMessages",
    description: "Record or upload voice messages from the attachment menu.",
    tags: ["Voice"],
    authors: [Devs.Ven, Devs.Vap, Devs.Nickyux],
    isVencord: true,
    isModified: true,
    settings,

    start() {
        removeMenu = addContextMenuItem("channel-attach", {
            icon: "icons/Microphone.svg",
            id: "vc-send-vmsg",
            label: "Send Voice Message",
            render({ channelId, hasVoiceRecorder }) {
                if (!canSend(channelId)) return null;
                return { label: hasVoiceRecorder ? "Send Audio File as Voice Message" : "Send Voice Message" };
            },
            onClick(event) {
                const channelId = event.channelId;
                const userId = UserStore.getCurrentUser()?.id;
                if (!channelId || !userId || !canSend(channelId)) return;
                closePreview?.();
                const token = ++generation;
                const current = () => generation === token && SelectedChannelStore.getChannelId() === channelId
                    && UserStore.getCurrentUser()?.id === userId;
                let picked: { bytes: Uint8Array; duration: number; waveform: string; progress(position: number): void; } | undefined;
                let preview: Equicord.AudioPlayer | undefined;
                let timer: number | undefined;
                let finishRecording: ((file?: Equicord.PickedFile) => void) | undefined;
                let revision = 0;
                function stopTimer() {
                    clearInterval(timer);
                    timer = undefined;
                    revision++;
                }
                function dispose() {
                    stopTimer();
                    finishRecording?.();
                    preview?.delete();
                    preview = undefined;
                    if (token !== generation) return;
                    generation++;
                    closePreview = undefined;
                }
                let busy = false;
                function controls(): Equicord.CustomModalFooterButton[] {
                    return [
                        ...(voiceRecording ? [{ label: "Record", action: "record-open" }] : []),
                        { label: "Upload File", action: "choose" },
                        ...(preview ? [{ label: timer != null ? "Pause" : "Play", action: "preview" }] : []),
                        { label: "Send", variant: "primary", action: "send", disabled: !picked },
                    ];
                }
                function refresh() {
                    if (current()) modal.update({ footer: controls() });
                }
                const modal = openModal({
                    title: "Voice Message",
                    size: "md",
                    body: { type: "text", text: "Preview" },
                    footer: controls(),
                    async onAction(action, value) {
                        if (!current() || busy) return;
                        if (action === "preview" && preview) {
                            if (timer != null) {
                                stopTimer();
                                preview.pause();
                            } else {
                                preview.play();
                                let reading = false;
                                timer = setInterval(async () => {
                                    if (!current()) {
                                        stopTimer();
                                        preview?.pause();
                                        return;
                                    }
                                    if (reading) return;
                                    reading = true;
                                    const read = revision;
                                    const position = await preview?.time?.catch(() => null);
                                    reading = false;
                                    if (read === revision && position != null && Number.isFinite(position)) picked?.progress(position);
                                }, 200);
                            }
                            refresh();
                            return;
                        }
                        if (action.startsWith("seek:") && preview && picked) {
                            const fraction = Number(action.slice(5));
                            if (fraction >= 0 && fraction < 1) {
                                revision++;
                                const position = fraction * picked.duration;
                                preview.seek(position);
                                picked.progress(position);
                            }
                            return;
                        }
                        if (action === "choose" || action === "drop" || action === "record-open") {
                            const dropId = action === "drop" ? Number(value) : undefined;
                            if (dropId != null && (!Number.isSafeInteger(dropId) || dropId <= 0)) return;
                            busy = true;
                            stopTimer();
                            preview?.pause();
                            try {
                                let file: Equicord.PickedFile | undefined;
                                if (action === "record-open") {
                                    preview?.stop();
                                    file = await new Promise<Equicord.PickedFile | undefined>(resolve => {
                                        finishRecording = resolve;
                                        let last = "";
                                        function poll() {
                                            if (!current()) {
                                                if (generation === token) closePreview?.();
                                                return resolve(undefined);
                                            }
                                            try {
                                                const state = voiceRecording?.(modal.id);
                                                if (!state || state.file || state.error) {
                                                    if (state?.error) showToast?.(state.error, "danger");
                                                    return resolve(state?.file);
                                                }
                                                const key = JSON.stringify(state);
                                                if (last === key) return;
                                                last = key;
                                                const { devices, seconds } = state;
                                                const footer: Equicord.CustomModalFooterButton[] = [{ label: "Cancel", action: "record-cancel" }];
                                                let body: Equicord.UiNode;
                                                if (devices) {
                                                    body = {
                                                        type: "stack", gap: 8, children: [
                                                            { type: "text", text: "Start recording with" },
                                                            ...devices.map((label, i) => ({
                                                                type: "button" as const, id: "mic-" + i, label, action: "record-mic:" + i,
                                                            })),
                                                        ],
                                                    };
                                                } else if (seconds != null) {
                                                    body = { type: "text", text: "Recording " + Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0") };
                                                    footer.push({ label: "Stop", action: "record-stop", variant: "danger" });
                                                } else {
                                                    body = { type: "text", text: state.finishing ? "Finishing recording" : "Looking for microphones" };
                                                }
                                                modal.update({ body, footer });
                                            } catch {
                                                showToast?.("Could not read the recording.", "danger");
                                                resolve(undefined);
                                            }
                                        }
                                        timer = setInterval(poll, 200);
                                        poll();
                                    });
                                    stopTimer();
                                    finishRecording = undefined;
                                    if (!file && current()) {
                                        if (picked) picked.progress(0);
                                        else modal.update({ body: { type: "text", text: "Preview" } });
                                    }
                                } else {
                                    file = (await pickFiles({ accept: ".ogg,.opus,.wav,.mp3,.flac,.m4a,.aac,.webm", audio: true, dropId }))?.[0];
                                }
                                if (!current()) return;
                                if (!file) {
                                    if (dropId) showToast?.("Drop an audio file.", "danger");
                                    return;
                                }
                                const { bytes, name, audio } = file;
                                const decoder = new TextDecoder();
                                const opus = decoder.decode(bytes.subarray(0, 4)) === "OggS"
                                    && decoder.decode(bytes.subarray(28, 36)) === "OpusHead";
                                let duration = audio?.duration;
                                if (opus) {
                                    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
                                    let skip = 0;
                                    let serial = 0;
                                    let samples = 0;
                                    for (let offset = 0; offset < bytes.length;) {
                                        if (decoder.decode(bytes.subarray(offset, offset + 4)) !== "OggS" || bytes[offset + 4] !== 0) throw new Error();
                                        const segments = view.getUint8(offset + 26);
                                        const body = offset + 27 + segments;
                                        let end = body;
                                        for (let i = offset + 27; i < body; i++) end += view.getUint8(i);
                                        if (end > bytes.length) throw new Error();
                                        if (offset === 0) {
                                            if (end - body < 19 || decoder.decode(bytes.subarray(body, body + 8)) !== "OpusHead") throw new Error();
                                            skip = view.getUint16(body + 10, true);
                                            serial = view.getUint32(offset + 14, true);
                                        }
                                        if (view.getUint32(offset + 14, true) !== serial) throw new Error();
                                        if (end === bytes.length && (bytes[offset + 5] & 4)) {
                                            samples = Number(view.getBigUint64(offset + 6, true)) - skip;
                                        }
                                        offset = end;
                                    }
                                    if (!Number.isSafeInteger(samples) || samples <= 0) throw new Error();
                                    duration ??= samples / 48000;
                                }
                                if (!duration) throw new Error();
                                preview?.delete();
                                const player = file.preview?.({
                                    onEnded() {
                                        if (preview !== player || finishRecording || !current()) return;
                                        stopTimer();
                                        picked?.progress(0);
                                        refresh();
                                    },
                                    onError() {
                                        if (preview !== player || finishRecording || !current()) return;
                                        stopTimer();
                                        refresh();
                                        showToast?.("Could not play this file.", "danger");
                                    },
                                });
                                preview = player;
                                const waveform = audio?.waveform ?? "AAAAAAAAAAAA";
                                const bins = atob(waveform);
                                const count = Math.min(64, bins.length);
                                const heights: number[] = [];
                                for (let i = 0; i < count; i++) {
                                    let peak = 0;
                                    for (let j = Math.floor(i * bins.length / count); j < Math.floor((i + 1) * bins.length / count); j++) {
                                        peak = Math.max(peak, bins.charCodeAt(j));
                                    }
                                    heights.push(Math.max(3, 32 * peak / 255));
                                }
                                picked = {
                                    bytes, duration, waveform,
                                    progress(seconds) {
                                        const position = Math.max(0, Math.min(seconds, this.duration));
                                        const time = player ? position.toFixed(1) + " / " : "";
                                        const children: Equicord.UiNode[] = [{ type: "text", text: name + " (" + time + this.duration.toFixed(1) + " s)" }];
                                        if (player) children.push({
                                            type: "row", gap: 0, justify: "center",
                                            children: heights.map((height, i) => ({
                                                type: "stack", height: 36, width: 4, align: "center", justify: "center",
                                                action: "seek:" + i / count,
                                                children: [{
                                                    type: "stack", width: 3, height, radius: 2, children: [],
                                                    background: i / count < position / this.duration ? "brand" : "muted",
                                                }],
                                            })),
                                        });
                                        if (!opus) children.push({ type: "text", text: "Only Ogg Opus voice messages are playable on iOS." });
                                        modal.update({ body: { type: "stack", gap: 8, children } });
                                    },
                                };
                                picked.progress(0);
                            } catch {
                                if (current()) showToast?.("Could not decode this file. Choose an Ogg Opus file or install FFmpeg for other formats.", "danger");
                            } finally {
                                busy = false;
                                refresh();
                            }
                            return;
                        }
                        if (action !== "send" || !picked || !canSend(channelId)) return;
                        const { bytes, duration, waveform } = picked;
                        const toggle = isPluginEnabled("SilentMessageToggle") && Settings.uiElements.chatBarButtons.SilentMessageToggle?.enabled !== false
                            ? Settings.plugins.SilentMessageToggle : undefined;
                        const silent = toggle?.silent;
                        const flags = (1 << 13) | (silent ? 1 << 12 : 0);
                        const filename = "voice-message.ogg";
                        const path = "/channels/" + channelId;
                        busy = true;
                        stopTimer();
                        preview?.stop();
                        modal.update({ footer: [{ label: "Uploading", action, disabled: true }] });
                        try {
                            const reply = voiceMessageReply?.(channelId, userId);
                            const reservation = await RestAPI.post({
                                url: path + "/attachments",
                                body: { files: [{ id: "0", filename, file_size: bytes.length, original_content_type: "audio/ogg" }] },
                            });
                            if (!current() || !canSend(channelId)) return;
                            const slot = reservation.body?.attachments?.[0];
                            if (!reservation.ok || !slot?.upload_url || !slot.upload_filename) throw new Error();
                            const uploaded = await fetch(slot.upload_url, { method: "PUT", body: bytes });
                            if (!current() || !canSend(channelId)) return;
                            if (!uploaded.ok) throw new Error();
                            const latest = voiceMessageReply?.(channelId, userId);
                            if (reply?.messageId !== latest?.messageId || reply?.authorId !== latest?.authorId
                                || reply?.shouldMention !== latest?.shouldMention || reply?.showMentionToggle !== latest?.showMentionToggle) {
                                showToast?.("The reply changed. Check it before sending again.", "warning");
                                return;
                            }
                            const guildId = ChannelStore.getChannel(channelId)?.guild_id;
                            const sent = await RestAPI.post({
                                url: path + "/messages",
                                body: {
                                    flags, channel_id: channelId, content: "",
                                    nonce: String((BigInt(Date.now()) - DISCORD_EPOCH) << 22n),
                                    sticker_ids: [], type: 0,
                                    ...(reply ? {
                                        message_reference: {
                                            type: 0, channel_id: channelId, message_id: reply.messageId, ...(guildId ? { guild_id: guildId } : {}),
                                        },
                                        allowed_mentions: { parse: [], replied_user: reply.shouldMention && reply.authorId !== userId },
                                    } : { message_reference: null }),
                                    attachments: [{ id: "0", filename, uploaded_filename: slot.upload_filename, duration_secs: duration, waveform }],
                                },
                            });
                            if (!sent.ok) throw new Error();
                            if (!current()) return;
                            if (silent && toggle.autoDisable !== false) toggle.silent = false;
                            closePreview?.();
                            if (reply) {
                                try {
                                    voiceMessageReply?.(channelId, userId, reply);
                                } catch {
                                    showToast?.("Voice message sent. Could not clear the reply.", "warning");
                                }
                            }
                        } catch {
                            if (current()) showToast?.("Could not send the voice message.", "danger");
                        } finally {
                            busy = false;
                            refresh();
                        }
                    },
                    onClose: dispose,
                });
                if (modal.native) closePreview = () => {
                    dispose();
                    modal.close();
                };
            },
        });
    },

    stop() {
        closePreview?.();
        generation++;
        removeMenu?.();
        removeMenu = null;
    },
});
